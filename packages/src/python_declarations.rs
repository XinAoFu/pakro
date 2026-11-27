//! Minimal PEP 517/518 `[build-system]` parser for third-party Python source distributions.

use pakro_index::python_requirements::{
    PythonRequirementLimits, PythonRequirementSyntax, parse_python_requirement,
};
use std::sync::Arc;
use thiserror::Error;

pub(crate) type PythonDeclarationResult<T> = Result<T, PythonDeclarationError>;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum PythonDeclarationError {
    #[error("invalid pyproject TOML document")]
    InvalidToml,
    #[error("invalid [build-system] field: {0}")]
    InvalidField(&'static str),
    #[error("invalid build requirement syntax")]
    InvalidRequirement,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PythonProjectLimits {
    pub requirements: PythonRequirementLimits,
}

pub(crate) enum PythonBuildBackend {
    LegacyUnspecified,
    Explicit {
        module: String,
        object: Option<String>,
    },
}

impl PythonBuildBackend {
    pub(crate) fn module(&self) -> Option<&str> {
        match self {
            Self::LegacyUnspecified => None,
            Self::Explicit { module, .. } => Some(module),
        }
    }

    pub(crate) fn object(&self) -> Option<&str> {
        match self {
            Self::LegacyUnspecified => None,
            Self::Explicit { object, .. } => object.as_deref(),
        }
    }
}

pub(crate) struct PythonBackendPath(String);

impl PythonBackendPath {
    pub(crate) fn raw_for_source_binding(&self) -> &str {
        &self.0
    }
}

pub(crate) struct PythonBuildSystem {
    requires: Vec<Arc<PythonRequirementSyntax>>,
    backend: PythonBuildBackend,
    backend_paths: Vec<PythonBackendPath>,
}

impl PythonBuildSystem {
    pub(crate) fn requires(&self) -> impl Iterator<Item = &PythonRequirementSyntax> {
        self.requires.iter().map(Arc::as_ref)
    }

    pub(crate) fn backend(&self) -> &PythonBuildBackend {
        &self.backend
    }

    pub(crate) fn backend_paths(&self) -> &[PythonBackendPath] {
        &self.backend_paths
    }
}

pub(crate) struct ParsedPythonProject {
    build: PythonBuildSystem,
}

impl ParsedPythonProject {
    pub(crate) fn build_system(&self) -> &PythonBuildSystem {
        &self.build
    }
}

pub(crate) fn parse_pyproject(
    raw: &str,
    limits: PythonProjectLimits,
) -> PythonDeclarationResult<ParsedPythonProject> {
    let doc: toml::Value = toml::from_str(raw).map_err(|_| PythonDeclarationError::InvalidToml)?;
    let Some(root) = doc.as_table() else {
        return Err(PythonDeclarationError::InvalidToml);
    };
    let Some(build_val) = root.get("build-system") else {
        let default_req = parse_python_requirement("setuptools>=40.8.0", limits.requirements)
            .map_err(|_| PythonDeclarationError::InvalidRequirement)?;
        return Ok(ParsedPythonProject {
            build: PythonBuildSystem {
                requires: vec![Arc::new(default_req)],
                backend: PythonBuildBackend::LegacyUnspecified,
                backend_paths: Vec::new(),
            },
        });
    };
    let Some(build_table) = build_val.as_table() else {
        return Err(PythonDeclarationError::InvalidField("build-system"));
    };

    let requires_arr = build_table
        .get("requires")
        .and_then(toml::Value::as_array)
        .ok_or(PythonDeclarationError::InvalidField("requires"))?;
    let mut requires = Vec::with_capacity(requires_arr.len());
    for item in requires_arr {
        let text = item
            .as_str()
            .ok_or(PythonDeclarationError::InvalidField("requires"))?;
        let parsed = parse_python_requirement(text, limits.requirements)
            .map_err(|_| PythonDeclarationError::InvalidRequirement)?;
        requires.push(Arc::new(parsed));
    }

    let backend = match build_table.get("build-backend") {
        None => PythonBuildBackend::LegacyUnspecified,
        Some(value) => {
            let text = value
                .as_str()
                .ok_or(PythonDeclarationError::InvalidField("build-backend"))?;
            parse_build_backend(text)?
        }
    };

    let mut backend_paths = Vec::new();
    if let Some(paths_val) = build_table.get("backend-path") {
        let paths_arr = paths_val
            .as_array()
            .ok_or(PythonDeclarationError::InvalidField("backend-path"))?;
        for item in paths_arr {
            let text = item
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(PythonDeclarationError::InvalidField("backend-path"))?;
            backend_paths.push(PythonBackendPath(text.to_owned()));
        }
    }

    Ok(ParsedPythonProject {
        build: PythonBuildSystem {
            requires,
            backend,
            backend_paths,
        },
    })
}

fn parse_build_backend(raw: &str) -> PythonDeclarationResult<PythonBuildBackend> {
    let (module, object) = match raw.split_once(':') {
        Some((m, o)) => (m, Some(o)),
        None => (raw, None),
    };
    if !is_dotted_identifier(module) {
        return Err(PythonDeclarationError::InvalidField("build-backend"));
    }
    if let Some(obj) = object
        && !is_dotted_identifier(obj)
    {
        return Err(PythonDeclarationError::InvalidField("build-backend"));
    }
    Ok(PythonBuildBackend::Explicit {
        module: module.to_owned(),
        object: object.map(str::to_owned),
    })
}

fn is_dotted_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.split('.').all(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) if first.is_ascii_alphabetic() || first == '_' => {
                    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
                }
                _ => false,
            }
        })
}
