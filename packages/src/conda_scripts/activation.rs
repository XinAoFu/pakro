//! Saved changes observed while preparing a Conda project layout.
use eyre::{ContextCompat, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivationPlan {
    schema: u32,
    changes: BTreeMap<String, Option<Vec<Part>>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    conditional_copies: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) ignored_shells: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Part {
    Literal(String),
    Prefix,
}

fn valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !matches!(
            key,
            "PATH"
                | "HOME"
                | "PWD"
                | "OLDPWD"
                | "SHELL"
                | "SHLVL"
                | "_"
                | "PREFIX"
                | "CONDA_PREFIX"
                | "TMP"
                | "TEMP"
                | "TMPDIR"
                | "PYTHONDONTWRITEBYTECODE"
        )
        && !key.starts_with("PAKRO_")
        && !key.starts_with("__PAKRO_")
        && !key.starts_with("LD_")
        && !key.starts_with("DYLD_")
}

pub(super) fn parse_snapshot(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= 1024 * 1024 && bytes.last() == Some(&0),
        "Conda activation environment snapshot is invalid or too large"
    );
    let mut env = BTreeMap::new();
    for item in bytes[..bytes.len() - 1].split(|byte| *byte == 0) {
        let text = std::str::from_utf8(item)?;
        let (name, value) = text
            .split_once('=')
            .context("invalid Conda activation environment entry")?;
        ensure!(
            !name.is_empty() && env.insert(name.to_owned(), value.to_owned()).is_none(),
            "duplicate Conda activation environment entry"
        );
    }
    Ok(env)
}

impl ActivationPlan {
    pub(super) fn from_observations(
        before: &BTreeMap<String, String>,
        after: &BTreeMap<String, String>,
        staging: &Path,
        workspace: &Path,
    ) -> Result<Self> {
        let stage = staging
            .to_str()
            .context("Conda staging prefix is not UTF-8")?;
        let workspace = workspace
            .to_str()
            .context("Conda staging workspace is not UTF-8")?;
        let names: BTreeSet<_> = before.keys().chain(after.keys()).collect();
        let mut changes = BTreeMap::new();
        for name in names {
            let old = before.get(name);
            let new = after.get(name);
            if old == new {
                continue;
            }
            ensure!(
                valid_key(name),
                "Conda activation modifies unsupported environment key {name}"
            );
            let value = if let Some(value) = new {
                let mut parts = Vec::new();
                let mut remainder = value.as_str();
                while let Some((head, tail)) = remainder.split_once(stage) {
                    ensure!(
                        !head.contains(workspace),
                        "Conda activation captured a temporary workspace path"
                    );
                    if !head.is_empty() {
                        parts.push(Part::Literal(head.to_owned()));
                    }
                    parts.push(Part::Prefix);
                    remainder = tail;
                }
                ensure!(
                    !remainder.contains(workspace),
                    "Conda activation captured a temporary workspace path"
                );
                if !remainder.is_empty() {
                    parts.push(Part::Literal(remainder.to_owned()));
                }
                Some(parts)
            } else {
                None
            };
            changes.insert(name.clone(), value);
        }
        let plan = Self {
            schema: 1,
            changes,
            conditional_copies: BTreeMap::new(),
            ignored_shells: false,
        };
        Ok(plan)
    }
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(self.schema == 1, "invalid Conda activation plan");
        ensure!(
            self.conditional_copies
                .iter()
                .all(|(destination, source)| valid_key(destination)
                    && valid_key(source)
                    && !self.changes.contains_key(destination)),
            "invalid Conda conditional environment copy"
        );
        for (name, parts) in &self.changes {
            ensure!(
                valid_key(name),
                "unsupported Conda activation environment key"
            );
            if let Some(parts) = parts {
                ensure!(
                    parts.iter().all(|part| match part {
                        Part::Literal(value) => !value.contains('\0'),
                        Part::Prefix => true,
                    }),
                    "invalid Conda activation value"
                );
            }
        }
        Ok(())
    }
    pub(crate) fn bind(
        &self,
        prefix: &Path,
        original: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, Option<String>>> {
        let prefix = prefix
            .to_str()
            .context("Conda layout prefix is not UTF-8")?;
        let mut output: BTreeMap<_, _> = self
            .changes
            .iter()
            .map(|(name, parts)| {
                (
                    name.clone(),
                    parts.as_ref().map(|parts| {
                        let mut value = String::new();
                        for part in parts {
                            match part {
                                Part::Literal(text) => value.push_str(text),
                                Part::Prefix => value.push_str(prefix),
                            }
                        }
                        value
                    }),
                )
            })
            .collect();
        for (destination, source) in &self.conditional_copies {
            if let Some(value) = original.get(source).filter(|value| !value.is_empty()) {
                output.insert(destination.clone(), Some(value.clone()));
            }
        }
        Ok(output)
    }
}

/// New layouts retain package order; existing single-package records remain readable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum ActivationPlans {
    Legacy(ActivationPlan),
    Packages(indexmap::IndexMap<String, ActivationPlan>),
}
impl ActivationPlans {
    pub(crate) fn validate(&self) -> Result<()> {
        match self {
            Self::Legacy(plan) => plan.validate(),
            Self::Packages(plans) => {
                for plan in plans.values() {
                    plan.validate()?;
                }
                Ok(())
            }
        }
    }
    pub(crate) fn bind(
        &self,
        prefix: &Path,
        original: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, Option<String>>> {
        let plans = match self {
            Self::Legacy(plan) => return plan.bind(prefix, original),
            Self::Packages(plans) => plans,
        };
        let mut changes = BTreeMap::new();
        let mut owners = BTreeMap::new();
        for (package, plan) in plans {
            for (key, value) in plan.bind(prefix, original)? {
                if let Some(previous) = owners.insert(key.clone(), package) {
                    eyre::bail!(
                        "Conda packages {previous} and {package} both modify environment variable {key}"
                    );
                }
                changes.insert(key, value);
            }
        }
        Ok(changes)
    }
}
