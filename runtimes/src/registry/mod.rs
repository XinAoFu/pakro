use crate::args::BackendArg;
use crate::toolset::ToolVersionOptions;
use std::collections::BTreeSet;
use std::sync::LazyLock as Lazy;

static PYTHON_BACKENDS: &[RegistryBackend] = &[RegistryBackend {
    full: "core:python",
    platforms: &[],
    min_version: None,
    max_version: None,
    attestations_since: None,
    options: &[],
}];

static PYTHON_ENTRIES: &[(&str, RegistryTool)] = &[(
    "python",
    RegistryTool {
        short: "python",
        description: Some("CPython runtime"),
        url: Some("https://www.python.org"),
        deprecated: None,
        backends: PYTHON_BACKENDS,
        bins: &["python", "python3"],
        aliases: &[],
        overrides: &[],
        test: &None,
        os: &[],
        idiomatic_files: &[],
        detect: &[],
    },
)];

static BAKED_REGISTRY: Registry = Registry {
    entries: PYTHON_ENTRIES,
};

#[cfg(any(test, debug_assertions))]
pub fn baked_registry() -> &'static Registry {
    &BAKED_REGISTRY
}

pub static REGISTRY: Lazy<&'static Registry> = Lazy::new(|| &BAKED_REGISTRY);

pub struct Registry {
    entries: &'static [(&'static str, RegistryTool)],
}

impl Registry {
    pub fn get(&self, name: &str) -> Option<&'static RegistryTool> {
        self.entries
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v)
    }

    pub(crate) fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &'static RegistryTool)> {
        self.entries.iter().map(|(name, tool)| (*name, tool))
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &'static str> {
        self.entries.iter().map(|(name, _)| *name)
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &'static RegistryTool> {
        self.entries.iter().map(|(_, tool)| tool)
    }
}

#[derive(Debug, Clone)]
pub struct RegistryTool {
    pub short: &'static str,
    pub description: Option<&'static str>,
    pub url: Option<&'static str>,
    pub deprecated: Option<&'static str>,
    pub backends: &'static [RegistryBackend],
    pub bins: &'static [&'static str],
    pub aliases: &'static [&'static str],
    pub overrides: &'static [&'static str],
    pub test: &'static Option<RegistryToolTest>,
    pub os: &'static [&'static str],
    pub idiomatic_files: &'static [RegistryIdiomaticFile],
    pub detect: &'static [&'static str],
}

#[derive(Debug, Clone)]
pub struct RegistryIdiomaticFile {
    pub path: &'static str,
    pub version_regex: Option<&'static str>,
    pub version_json_path: Option<&'static str>,
    pub version_expr: Option<&'static str>,
    pub deprecated: Option<&'static str>,
}

impl RegistryIdiomaticFile {
    pub(crate) fn has_parser(&self) -> bool {
        self.version_regex.is_some()
            || self.version_json_path.is_some()
            || self.version_expr.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct RegistryToolTest {
    pub cmd: &'static str,
    pub expected: &'static str,
    pub tools: &'static [&'static str],
}

#[derive(Debug, Clone)]
pub struct RegistryBackend {
    pub full: &'static str,
    pub platforms: &'static [&'static str],
    pub min_version: Option<&'static str>,
    pub max_version: Option<&'static str>,
    pub attestations_since: Option<&'static str>,
    pub options: &'static [(&'static str, &'static str)],
}

impl RegistryTool {
    pub fn provides_bin(&self, bin_name: &str) -> bool {
        self.bins.contains(&bin_name)
    }

    pub fn backends(&self) -> Vec<&'static str> {
        self.backends.iter().map(|b| b.full).collect()
    }

    pub(crate) fn registry_backends_where(&self, keep: impl Fn(&str) -> bool) -> Vec<&'static str> {
        self.backends
            .iter()
            .map(|b| b.full)
            .filter(|f| keep(f))
            .collect()
    }

    pub fn backends_for_version(&self, _version: Option<&str>) -> Vec<&'static str> {
        self.backends()
    }

    pub(crate) fn backend_supports_version(&self, full: &str, _version: &str) -> bool {
        self.backends.iter().any(|b| b.full == full)
    }

    pub fn is_supported_os(&self) -> bool {
        true
    }

    pub(crate) fn ba(&self) -> Option<BackendArg> {
        self.backends()
            .first()
            .map(|full| BackendArg::new(self.short.to_string(), Some((*full).to_string())))
    }

    pub(crate) fn backend_options(&self, _full: &str) -> ToolVersionOptions {
        ToolVersionOptions::default()
    }
}

pub async fn refresh() {}

pub(crate) fn has_backend_overrides() -> bool {
    false
}

pub(crate) fn shorts_for_full(full: &str) -> &'static Vec<&'static str> {
    static PY: Lazy<Vec<&'static str>> = Lazy::new(|| vec!["python"]);
    static EMPTY: Lazy<Vec<&'static str>> = Lazy::new(Vec::new);
    if full == "core:python" {
        &PY
    } else {
        &EMPTY
    }
}

pub fn full_to_url(full: &str) -> String {
    full.to_string()
}

pub(crate) fn url_like(s: &str) -> bool {
    s.contains("://")
}

pub fn tool_enabled<T: Ord>(
    enable_tools: Option<&BTreeSet<T>>,
    disable_tools: &BTreeSet<T>,
    tool: &T,
) -> bool {
    if let Some(enable_tools) = enable_tools
        && !enable_tools.contains(tool)
    {
        return false;
    }
    !disable_tools.contains(tool)
}
