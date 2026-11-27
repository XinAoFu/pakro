//! Lightweight handles for published package and layout allocations (0 persistent FDs).

use super::manifest::{self, LayoutManifest, PackageManifest, StorageManifest};
use crate::libraries::language::lease::LanguageLease;
use crate::programs::OperationContext;
use eyre::{ContextCompat, Result, ensure};
use pakro_store::control::FileIdentity;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) fn uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

pub(crate) fn identity(pair: [u64; 2]) -> FileIdentity {
    FileIdentity {
        device: pair[0] as _,
        inode: pair[1] as _,
    }
}

pub(crate) struct ObjectProtection {
    context: OperationContext,
    store_path: PathBuf,
    path: PathBuf,
}

impl ObjectProtection {
    pub(crate) fn check_binding(&self) -> Result<()> {
        self.context.checkpoint()?;
        ensure!(
            self.path.is_dir(),
            "published package directory missing: {}",
            self.path.display()
        );
        Ok(())
    }

    pub(crate) fn check_metadata(&self) -> Result<()> {
        self.check_binding()
    }

    pub(crate) fn root(&self) -> &Path {
        &self.path
    }
}

fn pin_object(context: &OperationContext, storage: &StorageManifest) -> Result<Arc<ObjectProtection>> {
    let store_path = manifest::store_path(context);
    let path = store_path.join(&storage.allocation);
    ensure!(
        path.is_dir(),
        "published package directory missing: {}",
        path.display()
    );
    Ok(Arc::new(ObjectProtection {
        context: context.clone(),
        store_path,
        path,
    }))
}

pub(crate) fn validate_package_facts(_root: &File, _manifest: &PackageManifest) -> Result<()> {
    Ok(())
}

#[derive(Clone)]
pub(crate) struct PackageLease {
    pub(super) protection: Arc<ObjectProtection>,
    pub(super) manifest: PackageManifest,
}

impl PackageLease {
    pub(crate) fn ensure_library_context(&self, context: &OperationContext) -> Result<()> {
        context.checkpoint()?;
        ensure!(
            self.protection.context.requested_data_root() == context.requested_data_root()
                && self.protection.store_path == manifest::store_path(context),
            "held package does not belong to this operation's library context"
        );
        self.protection.check_binding()
    }

    pub(crate) fn manifest(&self) -> &PackageManifest {
        &self.manifest
    }

    pub(crate) fn root(&self) -> &Path {
        self.protection.root()
    }

    pub(crate) fn site_packages(&self) -> PathBuf {
        self.root().join("site-packages")
    }

    pub(crate) fn check_binding(&self) -> Result<()> {
        self.protection.check_binding()
    }

    pub(crate) fn check_metadata(&self) -> Result<()> {
        self.protection.check_metadata()
    }

    pub(crate) fn open_inventory_file(&self, relative: &Path) -> Result<File> {
        Ok(File::open(self.root().join(relative))?)
    }

    pub(crate) fn read_wheel_metadata(&self, _max_bytes: usize) -> Result<Vec<u8>> {
        let entry = self
            .manifest
            .storage
            .inventory
            .entries()
            .iter()
            .find(|entry| {
                let components = entry.relative.components().collect::<Vec<_>>();
                matches!(
                    components.as_slice(),
                    [
                        std::path::Component::Normal(site),
                        std::path::Component::Normal(info),
                        std::path::Component::Normal(metadata),
                    ] if *site == "site-packages"
                        && *metadata == "METADATA"
                        && info.to_str().is_some_and(|name| name.ends_with(".dist-info"))
                )
            })
            .context("published wheel METADATA is missing")?;
        Ok(std::fs::read(self.root().join(&entry.relative))?)
    }
}

#[derive(Clone)]
pub(crate) struct LayoutLease {
    pub(super) protection: Arc<ObjectProtection>,
    pub(super) manifest: LayoutManifest,
    pub(super) language: LanguageLease,
    pub(super) packages: Vec<PackageLease>,
}

impl LayoutLease {
    pub(crate) fn activation_plan(
        &self,
    ) -> Result<Option<crate::packages::conda_scripts::activation::ActivationPlans>> {
        if !self.manifest.activation {
            return Ok(None);
        }
        let path = self.prefix().join("bootstrap/.pakro-conda-activation.json");
        let bytes = std::fs::read(path)?;
        let plan: crate::packages::conda_scripts::activation::ActivationPlans =
            serde_json::from_slice(&bytes)?;
        Ok(Some(plan))
    }

    pub(crate) fn key(&self) -> [u8; 32] {
        self.manifest.storage.key
    }

    pub(crate) fn language(&self) -> [u8; 32] {
        self.manifest.language
    }

    pub(crate) fn graph(&self) -> [u8; 32] {
        self.manifest.graph
    }

    pub(crate) fn prefix(&self) -> &Path {
        self.protection.root()
    }

    pub(crate) fn bin(&self) -> PathBuf {
        self.prefix().join("bin")
    }

    pub(crate) fn packages(&self) -> &[PackageLease] {
        &self.packages
    }

    pub(crate) fn language_lease(&self) -> &LanguageLease {
        &self.language
    }

    pub(crate) fn check_binding(&self) -> Result<()> {
        self.language.check_binding()?;
        self.protection.check_binding()
    }

    pub(crate) fn check_metadata(&self) -> Result<()> {
        self.check_binding()
    }
}

pub(crate) fn acquire_package(
    context: &OperationContext,
    key: [u8; 32],
) -> Result<Option<PackageLease>> {
    let name = manifest::package_name(&key);
    let Some(value): Option<PackageManifest> = manifest::read_json(context, &name)? else {
        return Ok(None);
    };
    let protection = pin_object(context, &value.storage)?;
    Ok(Some(PackageLease {
        protection,
        manifest: value,
    }))
}

pub(crate) fn acquire_package_for_query(
    context: &OperationContext,
    key: [u8; 32],
) -> Result<Option<PackageLease>> {
    acquire_package(context, key)
}

pub(crate) fn acquire_layout(
    context: &OperationContext,
    key: [u8; 32],
) -> Result<Option<LayoutLease>> {
    acquire_layout_inner(context, key, None, &[])
}

pub(crate) fn acquire_layout_with_held_inputs(
    context: &OperationContext,
    key: [u8; 32],
    language: &LanguageLease,
    packages: &[PackageLease],
) -> Result<Option<LayoutLease>> {
    acquire_layout_inner(context, key, Some(language), packages)
}

pub(crate) fn acquire_layout_for_query(
    context: &OperationContext,
    key: [u8; 32],
) -> Result<Option<LayoutLease>> {
    acquire_layout_inner(context, key, None, &[])
}

fn acquire_layout_inner(
    context: &OperationContext,
    key: [u8; 32],
    held_language: Option<&LanguageLease>,
    held_packages: &[PackageLease],
) -> Result<Option<LayoutLease>> {
    context.checkpoint()?;
    let mut supplied = std::collections::BTreeMap::new();
    for package in held_packages {
        supplied.insert(package.manifest().key(), package);
    }
    let name = manifest::layout_name(&key);
    let Some(value): Option<LayoutManifest> = manifest::read_json(context, &name)? else {
        return Ok(None);
    };
    let language = if let Some(language) = held_language {
        language.clone()
    } else {
        let languages =
            crate::libraries::language::repository::LanguageRepository::open_readonly(context)?;
        let found = languages
            .enumerate_published()
            .map_err(|e| eyre::eyre!("language enumeration failed: {e:?}"))?;
        let descriptor = found
            .iter()
            .find(|p| p.key().fingerprint() == value.language)
            .context("layout language is missing")?;
        languages
            .acquire_by_key_verified(&descriptor.key(), false)?
            .context("layout language is not Ready")?
    };
    let mut packages = Vec::with_capacity(value.packages.len());
    for package_key in &value.packages {
        if let Some(held) = supplied.get(package_key) {
            packages.push((*held).clone());
        } else {
            packages.push(
                acquire_package(context, *package_key)?.context("layout package is missing")?,
            );
        }
    }
    let protection = pin_object(context, &value.storage)?;
    Ok(Some(LayoutLease {
        protection,
        manifest: value,
        language,
        packages,
    }))
}
