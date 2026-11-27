// Shared helper functions for backend options & identity.
use crate::backend::platform_target::PlatformTarget;
use crate::toolset::{ToolVersion, ToolVersionOptions};

/// Returns all possible aliases for the current platform (os, arch),
/// with the preferred spelling first (macos/x64, linux/x64, etc).
pub(crate) fn platform_aliases() -> Vec<(String, String)> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let mut aliases = vec![];

    let os_aliases = match os {
        "macos" | "darwin" => vec!["macos", "darwin"],
        "linux" => vec!["linux"],
        "windows" => vec!["windows"],
        _ => vec![os],
    };

    let arch_aliases = match arch {
        "x86_64" | "amd64" => vec!["x64", "amd64", "x86_64"],
        "aarch64" | "arm64" => vec!["arm64", "aarch64"],
        _ => vec![arch],
    };

    for os in &os_aliases {
        for arch in &arch_aliases {
            aliases.push((os.to_string(), arch.to_string()));
        }
    }
    aliases
}

/// Looks up a value in ToolVersionOptions using nested platform key format.
pub(crate) fn lookup_platform_key(opts: &ToolVersionOptions, key_type: &str) -> Option<String> {
    for (os, arch) in platform_aliases() {
        for prefix in ["platforms", "platform"] {
            let nested_key = format!("{prefix}.{os}-{arch}.{key_type}");
            if let Some(val) = opts.get_nested_string(&nested_key) {
                return Some(val);
            }
            let flat_key = format!("{prefix}_{os}_{arch}_{key_type}");
            if let Some(val) = opts.get_string(&flat_key) {
                return Some(val);
            }
        }
    }
    None
}

pub(crate) const LISTING_ONLY_OPT_KEYS: &[&str] = &["prerelease"];

pub(crate) fn request_identity_options<B: crate::backend::Backend + ?Sized>(
    backend: &B,
    tv: &ToolVersion,
) -> std::collections::BTreeMap<String, String> {
    let mut options = backend
        .resolve_lockfile_options(&tv.request, &PlatformTarget::from_current())
        .unwrap_or_default();
    let ignored = backend.identity_ignored_options();
    let request_options = tv.request.options();
    for (key, value) in request_options.opts_as_strings() {
        if crate::toolset::EPHEMERAL_OPT_KEYS.contains(&key.as_str())
            || LISTING_ONLY_OPT_KEYS.contains(&key.as_str())
            || ignored.contains(&key.as_str())
            || is_platform_scoped_option(&key)
        {
            continue;
        }
        options.entry(key).or_insert(value);
    }
    for (key, value) in current_platform_options(&request_options) {
        options.entry(key).or_insert(value);
    }
    options
}

fn is_platform_scoped_option(key: &str) -> bool {
    PLATFORM_PREFIXES.iter().any(|prefix| {
        key == *prefix
            || key
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('_'))
    })
}

const PLATFORM_PREFIXES: [&str; 2] = ["platforms", "platform"];

fn current_platform_options(opts: &ToolVersionOptions) -> Vec<(String, String)> {
    let aliases = platform_aliases();
    let text = |value: &toml::Value| match value {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut out: Vec<(String, String)> = vec![];
    let mut push = |name: &str, value: String| {
        let key = format!("platforms.current.{name}");
        if !out.iter().any(|(k, _)| *k == key) {
            out.push((key, value));
        }
    };
    for (os, arch) in &aliases {
        let platform = format!("{os}-{arch}");
        for prefix in PLATFORM_PREFIXES {
            if let Some(toml::Value::Table(table)) = opts.opts.get(prefix)
                && let Some(entry) = table.get(&platform)
            {
                match entry {
                    toml::Value::Table(inner) => {
                        for (name, value) in inner {
                            push(name, text(value));
                        }
                    }
                    other => push("", text(other)),
                }
            }
            let flat = format!("{prefix}_{os}_{arch}_");
            for (key, value) in &opts.opts {
                if let Some(name) = key.strip_prefix(&flat) {
                    push(name, text(value));
                }
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
pub(crate) fn test_tool_version(
    backend: &dyn crate::backend::Backend,
    version: &str,
    options: &[(&str, &str)],
) -> ToolVersion {
    let mut request_options = ToolVersionOptions::default();
    for (key, value) in options {
        request_options.opts.insert(
            (*key).to_string(),
            toml::Value::String((*value).to_string()),
        );
    }
    let request = crate::toolset::ToolRequest::new_with_options(
        backend.ba().clone(),
        version,
        request_options,
        crate::toolset::ToolSource::Argument,
    )
    .unwrap();
    ToolVersion::new(request, version.to_string())
}

#[cfg(test)]
pub(crate) fn test_identity_options(
    backend: &dyn crate::backend::Backend,
    version: &str,
    options: &[(&str, &str)],
) -> std::collections::BTreeMap<String, String> {
    backend.install_identity_options(&test_tool_version(backend, version, options))
}
