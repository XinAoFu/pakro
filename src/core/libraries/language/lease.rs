//! Lightweight shared runtime handle (0 persistent file descriptors).

use super::manifest::LanguageManifest;
use super::repository::LanguageInstallSpec;
use crate::packages::python_resolution::source::locked_graph::FrozenRegistryTarget;
use crate::programs::OperationContext;
use crate::python_runtime::{PythonRuntimeDescriptor, RuntimeProtection};
use eyre::{ContextCompat, Result, ensure};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) fn matches_source_pin_facts(
    spec: &LanguageInstallSpec,
    source_build: Option<&super::source::SourcePythonBuildRecord>,
    request: &str,
    pin: &crate::lockfile::PlatformInfo,
    settings: &crate::config::Settings,
) -> Result<bool> {
    let expected = crate::plugins::core::python::pinned_shared_language_spec(
        request,
        pin,
        spec.patch_sysconfig(),
        settings,
    )?;
    if expected.key() != spec.key()
        || expected.plan().filename() != spec.plan().filename()
        || expected.plan().source_digest() != spec.plan().source_digest()
        || pin.source_python.as_ref() != source_build
    {
        return Ok(false);
    }
    Ok(true)
}

#[derive(Clone)]
pub(crate) struct LanguageLease {
    pub(super) inner: Arc<LeaseInner>,
}

pub(super) struct LeaseInner {
    pub context: OperationContext,
    pub path: PathBuf,
    pub key_name: String,
    pub spec: LanguageInstallSpec,
    pub manifest: LanguageManifest,
    pub target: FrozenRegistryTarget,
}

impl std::fmt::Debug for LeaseInner {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("LanguageProtection")
            .field("key", &self.key_name)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LanguageLease {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_tuple("LanguageLease").field(&self.inner).finish()
    }
}

impl LeaseInner {
    pub(super) fn check_present(&self) -> Result<()> {
        self.context.checkpoint()?;
        ensure!(
            self.path.is_dir(),
            "language payload missing at {}",
            self.path.display()
        );
        Ok(())
    }
}

impl RuntimeProtection for LeaseInner {
    fn check_binding(&self) -> Result<()> {
        self.check_present()
    }
}

pub(in crate::libraries) struct LanguageMaterialization<'a> {
    language: &'a LanguageLease,
}

impl LanguageMaterialization<'_> {
    pub(in crate::libraries) fn language(&self) -> &LanguageLease {
        self.language
    }

    pub(in crate::libraries) fn check_binding(&self) -> Result<()> {
        self.language.check_binding()
    }
}

impl LanguageLease {
    pub(crate) fn check_held_binding(&self) -> Result<()> {
        self.inner.check_present()
    }

    pub(crate) fn ensure_library_context(&self, context: &OperationContext) -> Result<()> {
        context.checkpoint()?;
        ensure!(
            self.inner.context.requested_data_root() == context.requested_data_root(),
            "held language belongs to another operation library root"
        );
        self.inner.check_present()
    }

    pub(in crate::libraries) fn with_package_materialization<T>(
        &self,
        prepare: impl FnOnce(&LanguageMaterialization<'_>) -> Result<T>,
    ) -> Result<T> {
        let scope = LanguageMaterialization { language: self };
        prepare(&scope)
    }

    pub(crate) fn key(&self) -> super::identity::LanguageKey {
        self.inner.spec.key()
    }

    pub(crate) fn shared_target_identity(&self) -> Result<super::identity::TargetIdentity> {
        self.inner.spec.plan().shared_target_identity()
    }

    pub(crate) fn root(&self) -> &Path {
        &self.inner.path
    }

    pub(crate) fn entrypoint(&self) -> &Path {
        &self.inner.manifest.descriptor.executable
    }

    pub(crate) fn spec(&self) -> &LanguageInstallSpec {
        &self.inner.spec
    }

    pub(crate) fn descriptor(&self) -> &PythonRuntimeDescriptor {
        &self.inner.manifest.descriptor
    }

    pub(crate) fn runtime_dependencies(&self) -> &[[u8; 32]] {
        &self.inner.manifest.runtime_dependencies
    }

    pub(crate) fn target(&self) -> &FrozenRegistryTarget {
        &self.inner.target
    }

    pub(crate) fn source_pin(&self) -> Result<crate::lockfile::PlatformInfo> {
        let plan = self.inner.spec.plan();
        Ok(crate::lockfile::PlatformInfo {
            install: self
                .inner
                .manifest
                .source_build
                .as_ref()
                .map(|_| "source".into())
                .or_else(|| self.inner.manifest.conda.as_ref().map(|_| "conda".into())),
            source_python: self.inner.manifest.source_build.clone(),
            url: Some(plan.url().to_string()),
            checksum: plan
                .source_digest()
                .map(|digest| digest.to_string().replacen('-', ":", 1)),
            ..Default::default()
        })
    }

    pub(crate) fn matches_source_pin(
        &self,
        request: &str,
        pin: &crate::lockfile::PlatformInfo,
        settings: &crate::config::Settings,
    ) -> Result<bool> {
        matches_source_pin_facts(
            &self.inner.spec,
            self.inner.manifest.source_build.as_ref(),
            request,
            pin,
            settings,
        )
    }

    pub(crate) fn lock_version(&self) -> Result<String> {
        let descriptor = self.descriptor();
        if let Some(record) = &self.inner.manifest.conda {
            return Ok(record.package_record.version.to_string());
        }
        if let Some(record) = &self.inner.manifest.source_build {
            return Ok(record.version.clone());
        }
        match descriptor.implementation {
            crate::python_runtime::PythonImplementation::CPython => {
                let (version, build, _, _) = crate::plugins::core::python::native::pbs_filename(
                    self.inner.spec.plan().filename(),
                )?
                .context("protected CPython source lacks its exact PBS identity")?;
                Ok(format!("{version}+{build}"))
            }
            crate::python_runtime::PythonImplementation::PyPy => Ok(format!(
                "pypy{}.{}-{}",
                descriptor.language_version.major,
                descriptor.language_version.minor,
                descriptor.implementation_version.full_version(),
            )),
        }
    }

    pub(crate) fn check_binding(&self) -> Result<()> {
        self.inner.check_present()
    }

    pub(crate) fn check_metadata(&self) -> Result<()> {
        self.inner.check_present()
    }
}

#[cfg(test)]
pub(crate) mod pin_tests {
    use super::*;
    use crate::libraries::language::source::{SourcePythonBuildInput, SourcePythonBuildRecord};
    use crate::packages::python_environment::model::{NativeProgramRecord, NativeToolchainRecord};
    use crate::plugins::core::python::native::pipeline::RuntimeInstallPlan;
    use crate::plugins::core::python::native::{RuntimeArchiveTarget, RuntimePlatform};

    pub(crate) fn source_facts() -> (
        LanguageInstallSpec,
        SourcePythonBuildRecord,
        crate::lockfile::PlatformInfo,
    ) {
        let platform = if cfg!(target_os = "macos") {
            RuntimePlatform::Macos
        } else if cfg!(target_env = "musl") {
            RuntimePlatform::LinuxMusl
        } else {
            RuntimePlatform::LinuxGnu
        };
        let target = RuntimeArchiveTarget::new(std::env::consts::ARCH, platform).unwrap();
        let mut toolchain = NativeToolchainRecord::test_record();
        toolchain.platform = format!(
            "{}-{}-{}",
            if cfg!(target_os = "macos") {
                "macos"
            } else {
                "linux"
            },
            std::env::consts::ARCH,
            if cfg!(target_os = "macos") {
                "none"
            } else if cfg!(target_env = "musl") {
                "musl"
            } else {
                "gnu"
            }
        );
        toolchain.programs = ["ar", "cc", "cxx", "linker", "make"]
            .into_iter()
            .enumerate()
            .map(|(index, role)| NativeProgramRecord {
                role: role.into(),
                sha256: [index as u8 + 31; 32],
                version: "portable fixture 1".into(),
            })
            .collect();
        let source = pakro_index::artifact::SourceArtifact::new(
            "Python-3.15.0.tar.xz",
            "https://www.python.org/ftp/python/3.15.0/Python-3.15.0.tar.xz",
            pakro_store::Digest::Sha256([71; 32]),
        )
        .unwrap();
        let input = SourcePythonBuildInput::new("3.15.0", source, target, toolchain, None).unwrap();
        let record = input.record([72; 32], [73; 32]).unwrap();
        let spec =
            LanguageInstallSpec::from_plan(&RuntimeInstallPlan::from_source(&input).unwrap(), false)
                .unwrap();
        let pin = crate::lockfile::PlatformInfo {
            install: Some("source".into()),
            source_python: Some(record.clone()),
            url: Some(record.url.clone()),
            checksum: Some(record.artifact.replacen('-', ":", 1)),
            ..Default::default()
        };
        (spec, record, pin)
    }
}
