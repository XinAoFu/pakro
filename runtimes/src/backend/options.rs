use crate::toolset::ToolVersionOptions;
#[cfg(test)]
use eyre::{Result, bail};

/// The ordering policy a backend applies to remote versions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum VersionOrder {
    #[default]
    Source,
    Semver,
}

impl VersionOrder {
    #[cfg(test)]
    pub(crate) fn from_options(options: &ToolVersionOptions) -> Result<Self> {
        Self::from_options_or(options, Self::Source)
    }

    #[cfg(test)]
    pub(crate) fn from_options_or(options: &ToolVersionOptions, default: Self) -> Result<Self> {
        match options.opts.get("version_order") {
            None => Ok(default),
            Some(toml::Value::String(value)) => match value.as_str() {
                "source" => Ok(Self::Source),
                "semver" => Ok(Self::Semver),
                _ => bail!("version_order must be \"source\" or \"semver\""),
            },
            Some(_) => bail!("version_order must be \"source\" or \"semver\""),
        }
    }

    pub(crate) fn order(self, versions: Vec<String>) -> Vec<String> {
        self.order_by(versions, String::as_str)
    }

    pub(crate) fn order_by<T, F>(self, versions: Vec<T>, version: F) -> Vec<T>
    where
        F: for<'a> Fn(&'a T) -> &'a str,
    {
        if self == Self::Source {
            return versions;
        }

        let mut opaque = Vec::new();
        let mut semantic = Vec::new();
        for (source_index, value) in versions.into_iter().enumerate() {
            let version = version(&value);
            let normalized = version
                .strip_prefix('v')
                .or_else(|| version.strip_prefix('V'))
                .unwrap_or(version);
            match semver::Version::parse(normalized) {
                Ok(parsed) => semantic.push((source_index, value, parsed)),
                Err(_) => opaque.push(value),
            }
        }
        semantic.sort_by(|(left_index, _, left), (right_index, _, right)| {
            left.cmp_precedence(right)
                .then_with(|| left_index.cmp(right_index))
        });
        opaque.extend(semantic.into_iter().map(|(_, value, _)| value));
        opaque
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BackendOptions<'a> {
    raw: &'a ToolVersionOptions,
}

impl<'a> BackendOptions<'a> {
    pub(crate) fn new(raw: &'a ToolVersionOptions) -> Self {
        Self { raw }
    }

    pub(crate) fn bool(&self, key: &str) -> bool {
        self.bool_with_default(key, false)
    }

    pub(crate) fn bool_with_default(&self, key: &str, default: bool) -> bool {
        self.raw
            .opts
            .get(key)
            .map_or(default, |value| bool_value_or_default(key, value, default))
    }
}

pub(crate) fn is_truthy(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1")
}

pub(crate) fn is_falsey(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "false" | "0")
}

pub(crate) fn bool_value_or_default(key: &str, value: &toml::Value, default: bool) -> bool {
    bool_value(key, value).unwrap_or(default)
}

pub(crate) fn bool_value(key: &str, value: &toml::Value) -> Option<bool> {
    let parsed = match value {
        toml::Value::Boolean(value) => Some(*value),
        toml::Value::String(value) => parse_bool_str(value),
        toml::Value::Integer(0) => Some(false),
        toml::Value::Integer(1) => Some(true),
        _ => None,
    };
    if parsed.is_none() {
        warn_invalid_bool_value(key, value);
    }
    parsed
}

fn parse_bool_str(value: &str) -> Option<bool> {
    if is_truthy(value) {
        Some(true)
    } else if is_falsey(value) {
        Some(false)
    } else {
        None
    }
}

fn warn_invalid_bool_value(key: &str, value: impl std::fmt::Display) {
    warn!(
        "invalid boolean value for tool option `{key}`: {value}; expected true, false, 1, or 0; using default"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn opts_with_value(key: &str, value: toml::Value) -> ToolVersionOptions {
        let mut opts = ToolVersionOptions::default();
        opts.opts.insert(key.to_string(), value);
        opts
    }

    #[test]
    fn test_bool_parses_consistent_formats() {
        assert!(
            BackendOptions::new(&opts_with_value("flag", toml::Value::Boolean(true))).bool("flag")
        );
        assert!(
            !BackendOptions::new(&opts_with_value("flag", toml::Value::Boolean(false)))
                .bool("flag")
        );
        assert!(
            BackendOptions::new(&opts_with_value("flag", toml::Value::String("TRUE".into())))
                .bool("flag")
        );
        assert!(
            !BackendOptions::new(&opts_with_value(
                "flag",
                toml::Value::String("FALSE".into())
            ))
            .bool("flag")
        );
        assert!(
            BackendOptions::new(&opts_with_value("flag", toml::Value::String("1".into())))
                .bool("flag")
        );
        assert!(
            !BackendOptions::new(&opts_with_value("flag", toml::Value::String("0".into())))
                .bool("flag")
        );
        assert!(
            BackendOptions::new(&opts_with_value("flag", toml::Value::Integer(1))).bool("flag")
        );
        assert!(
            !BackendOptions::new(&opts_with_value("flag", toml::Value::Integer(0))).bool("flag")
        );
    }

    #[test]
    fn test_bool_invalid_values_fall_back_to_default() {
        assert!(!BackendOptions::new(&ToolVersionOptions::default()).bool("missing"));
        assert!(
            !BackendOptions::new(&opts_with_value("flag", toml::Value::String("00".into())))
                .bool("flag")
        );
        assert!(
            BackendOptions::new(&opts_with_value("flag", toml::Value::String("00".into())))
                .bool_with_default("flag", true)
        );
        assert!(
            BackendOptions::new(&opts_with_value("flag", toml::Value::Integer(2)))
                .bool_with_default("flag", true)
        );
        assert_eq!(bool_value("flag", &toml::Value::String("00".into())), None);
    }

    #[test]
    fn test_version_order_parses_options() {
        assert_eq!(
            VersionOrder::from_options(&ToolVersionOptions::default()).unwrap(),
            VersionOrder::Source
        );
        assert_eq!(
            VersionOrder::from_options(&opts_with_value(
                "version_order",
                toml::Value::String("semver".into())
            ))
            .unwrap(),
            VersionOrder::Semver
        );
        assert_eq!(
            VersionOrder::from_options(&opts_with_value(
                "version_order",
                toml::Value::String("chronological".into())
            ))
            .unwrap_err()
            .to_string(),
            "version_order must be \"source\" or \"semver\""
        );
    }

    #[test]
    fn test_semver_order_ranks_semver_after_opaque_versions() {
        let versions = ["2.0.0", "nightly", "1.0.0", "edge", "3.0.0"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            VersionOrder::Semver.order(versions),
            ["nightly", "edge", "1.0.0", "2.0.0", "3.0.0"]
        );
    }

    #[test]
    fn test_semver_order_preserves_equal_precedence_and_opaque_order() {
        let versions = ["nightly", "edge", "1.0.0+002", "1.0.0+001", "1.0.0"]
            .map(String::from)
            .to_vec();
        assert_eq!(VersionOrder::Semver.order(versions.clone()), versions);
    }

    #[test]
    fn test_semver_order_accepts_v_prefixed_versions() {
        let versions = ["v11.11.0", "nightly", "v10.99.0", "v10.34.5"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            VersionOrder::Semver.order(versions),
            ["nightly", "v10.34.5", "v10.99.0", "v11.11.0"]
        );
    }

    #[test]
    fn test_semver_order_by_preserves_associated_metadata() {
        #[derive(Debug, PartialEq, Eq)]
        struct Item {
            version: String,
            metadata: usize,
        }

        let items = vec![
            Item {
                version: "2.0.0".into(),
                metadata: 2,
            },
            Item {
                version: "1.0.0".into(),
                metadata: 1,
            },
        ];
        assert_eq!(
            VersionOrder::Semver.order_by(items, |item| item.version.as_str()),
            vec![
                Item {
                    version: "1.0.0".into(),
                    metadata: 1,
                },
                Item {
                    version: "2.0.0".into(),
                    metadata: 2,
                },
            ]
        );
    }
}
