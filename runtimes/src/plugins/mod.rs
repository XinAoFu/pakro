use eyre::{Result, bail};
use std::path::PathBuf;
use std::sync::LazyLock as Lazy;

pub mod core;

#[derive(Debug, Clone, Copy, PartialEq, strum::EnumString, strum::Display)]
pub enum PluginType {
    Asdf,
}

#[derive(Debug)]
pub enum PluginEnum {}

impl PluginEnum {
    pub fn name(&self) -> &str {
        match *self {}
    }

    pub(crate) fn path(&self) -> PathBuf {
        match *self {}
    }

    pub fn get_plugin_type(&self) -> PluginType {
        match *self {}
    }

    pub fn is_installed(&self) -> bool {
        match *self {}
    }
}

pub(crate) static VERSION_REGEX: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(
        r"(^Available versions:|-src|-dev|-latest|-stm|[-\\.]rc|-alpha|-beta|[-\\.]pre|-next|snapshot|master)",
    )
    .unwrap()
});

pub(crate) static PEP440_PRERELEASE_REGEX: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"^\d+(\.\d+)*(a|b|rc)\d+$").unwrap());

pub(crate) fn is_python_prerelease(version: &str) -> bool {
    PEP440_PRERELEASE_REGEX.is_match(version)
}

pub fn get(short: &str) -> Result<PluginEnum> {
    bail!("external plugins are not supported in pakro: {short}")
}
