//! Persistent facts. These records describe content and never grant IO rights.
use crate::packages::python_environment::prefix::verify::TreeInventory;
use crate::programs::OperationContext;
use eyre::{Result, ensure};
use pakro_store::control::{ControlLimits, ControlNamespace, ReadStore, RootLimits};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StorageManifest {
    pub schema: u32,
    pub key: [u8; 32],
    pub allocation: String,
    pub lock: [u64; 2],
    pub root_identity: [u64; 2],
    pub inventory: TreeInventory,
}
impl StorageManifest {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(self.schema == 1, "unsupported package storage manifest");
        ensure!(
            self.allocation.len() == 34
                && self.allocation.starts_with("g-")
                && self.allocation.as_bytes()[2..]
                    .iter()
                    .all(u8::is_ascii_hexdigit),
            "invalid package allocation"
        );
        for pair in [self.lock, self.root_identity] {
            let actual = super::lease::identity(pair);
            ensure!(
                [actual.device as u64, actual.inode as u64] == pair,
                "package physical identity exceeds this platform's representation"
            );
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageFacts {
    pub key: [u8; 32],
    pub name: String,
    pub version: String,
    pub artifact: String,
    pub source: String,
    pub dependencies: Vec<[u8; 32]>,
}
pub(crate) const PACKAGE_FACTS_FILE: &str = ".pakro-package-facts.json";

pub(crate) fn package_facts_bytes(
    facts: &PackageFacts,
    language: &Option<[u8; 32]>,
    filename: &str,
) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&(1u32, facts, language, filename))?;
    ensure!(
        bytes.len() as u64 <= ControlLimits::default().max_file_bytes,
        "package facts exceed their bounded metadata budget"
    );
    Ok(bytes)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageManifest {
    pub facts: PackageFacts,
    pub language: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conda: Option<rattler_conda_types::RepoDataRecord>,
    pub filename: String,
    pub storage: StorageManifest,
}
impl PackageManifest {
    pub(crate) fn validate_metadata(&self) -> Result<()> {
        self.storage.validate()?;
        ensure!(
            self.facts.key == self.storage.key,
            "package manifest key differs"
        );
        Ok(())
    }

    pub(crate) fn name(&self) -> &str {
        &self.facts.name
    }
    pub(crate) fn version(&self) -> &str {
        &self.facts.version
    }
    pub(crate) fn artifact(&self) -> Result<pakro_store::Digest> {
        Ok(self.facts.artifact.parse()?)
    }
    pub(crate) fn key(&self) -> [u8; 32] {
        self.facts.key
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayoutManifest {
    pub language: [u8; 32],
    pub graph: [u8; 32],
    pub packages: Vec<[u8; 32]>,
    pub storage: StorageManifest,
    #[serde(
        default = "legacy_layout_recipe",
        skip_serializing_if = "is_legacy_layout_recipe"
    )]
    pub(in crate::libraries) recipe: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(in crate::libraries::package) activation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::libraries::package) projection:
        Option<super::layouts::projection::NativeProjection>,
}

impl LayoutManifest {
    pub(crate) fn validate_metadata(&self) -> Result<()> {
        self.storage.validate()?;
        ensure!(!self.activation || (matches!(self.recipe, 6 | 7) && self.storage.inventory.contains_file(std::path::Path::new("bootstrap/.pakro-conda-activation.json"))),
            "Conda activation plan is absent from the layout inventory");
        super::layouts::projection::validate_metadata(self.recipe, self.projection.as_ref())?;
        ensure!(
            self.storage.key
                == super::layouts::layout_key_for(self.recipe, self.language, self.graph)?
                && !self.packages.is_empty()
                && self.packages.len() <= 65536
                && self.packages.windows(2).all(|pair| pair[0] < pair[1]),
            "layout identity or package list differs"
        );
        Ok(())
    }
}

fn is_false(value: &bool) -> bool { !*value }

fn legacy_layout_recipe() -> u32 {
    1
}
fn is_legacy_layout_recipe(recipe: &u32) -> bool {
    *recipe == 1
}

pub(crate) fn store_path(context: &OperationContext) -> std::path::PathBuf {
    context.requested_data_root().join("packages")
}
pub(crate) fn package_name(key: &[u8; 32]) -> String {
    format!("package-{}.json", hex::encode(key))
}
pub(crate) fn layout_name(key: &[u8; 32]) -> String {
    format!("layout-{}.json", hex::encode(key))
}
pub(crate) fn read_json<T: DeserializeOwned>(
    context: &OperationContext,
    name: &str,
) -> Result<Option<T>> {
    context.checkpoint()?;
    let Some(read) = ReadStore::open_readonly(
        &store_path(context),
        super::lease::uid(),
        RootLimits::default(),
        context.policy().deadline,
    )?
    else {
        return Ok(None);
    };
    let control = read.control(ControlLimits::default())?;
    control
        .read(ControlNamespace::Catalog, name)?
        .map(|s| serde_json::from_slice(s.bytes()).map_err(Into::into))
        .transpose()
}
#[cfg(test)]
pub(crate) fn read_package(
    context: &OperationContext,
    key: &[u8; 32],
) -> Result<Option<PackageManifest>> {
    read_json(context, &package_name(key))
}
pub(crate) fn enumerate_published(context: &OperationContext) -> Result<Vec<PackageManifest>> {
    context.checkpoint()?;
    let Some(read) = ReadStore::open_readonly(
        &store_path(context),
        super::lease::uid(),
        RootLimits::default(),
        context.policy().deadline,
    )?
    else {
        return Ok(Vec::new());
    };
    let control = read.control(ControlLimits::default())?;
    let mut result = Vec::new();
    for name in control.list_names(ControlNamespace::Catalog, 65536, 8 * 1024 * 1024)? {
        if !name.starts_with("package-") {
            continue;
        }
        let snapshot = control
            .read(ControlNamespace::Catalog, &name)?
            .ok_or_else(|| eyre::eyre!("package manifest disappeared"))?;
        let manifest: PackageManifest = serde_json::from_slice(snapshot.bytes())?;
        result.push(manifest);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_language_keeps_legacy_package_fact_bytes() {
        let facts = PackageFacts {
            key: [1; 32],
            name: "example".into(),
            version: "1.0".into(),
            artifact: "sha256:abc".into(),
            source: "pypi".into(),
            dependencies: vec![],
        };
        let language = [2; 32];
        let legacy = serde_json::to_vec(&(1u32, &facts, &language, "example.whl")).unwrap();
        assert_eq!(
            package_facts_bytes(&facts, &Some(language), "example.whl").unwrap(),
            legacy
        );
    }
}
