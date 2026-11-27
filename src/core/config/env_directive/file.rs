use crate::config::env_directive::{EnvDirectiveContext, EnvResults};
use crate::env_diff::EnvMap as TeraEnvMap;
use crate::file::display_path;
use crate::{Result, file};
use eyre::{WrapErr, bail, eyre};
use indexmap::IndexMap;
use std::{
    fs,
    path::{Path, PathBuf},
};

// use indexmap so source is after value for `pakro env --json` output
type EnvMap = IndexMap<String, String>;

#[derive(serde::Serialize, serde::Deserialize)]
struct Env<V> {
    #[serde(default = "IndexMap::new")]
    sops: IndexMap<String, V>,
    #[serde(flatten)]
    env: IndexMap<String, V>,
}

impl EnvResults {
    pub(super) async fn file(
        ctx: &mut EnvDirectiveContext<'_>,
        input: String,
        expand: bool,
    ) -> Result<IndexMap<PathBuf, EnvMap>> {
        let mut out = IndexMap::new();
        let s = ctx.parse_template("_.file", &input)?;
        let expand = expand && crate::config::Settings::get().env_shell_expand;
        let mut acc: TeraEnvMap = ctx.exec_env.clone();
        for p in xx::file::glob(ctx.normalize_path(s.into())).unwrap_or_default() {
            let ext = p
                .extension()
                .map(|e| e.to_string_lossy().to_string())
                .unwrap_or_default();
            let mut loaded = match ext.as_str() {
                "json" => Self::json(&p).await?,
                "yaml" => Self::yaml(&p).await?,
                "toml" => Self::toml(&p).await?,
                _ => Self::dotenv(&p, &acc, expand).await?,
            };
            if expand && matches!(ext.as_str(), "json" | "yaml" | "toml") {
                for (k, v) in loaded.iter_mut() {
                    let mut missing = Vec::new();
                    let expanded = super::shell_expand_env(&*v, &acc, &mut missing);
                    super::warn_unexpanded_vars(missing, k, &p);
                    *v = expanded;
                    acc.insert(k.clone(), v.clone());
                }
            } else {
                for (k, v) in &loaded {
                    acc.insert(k.clone(), v.clone());
                }
            }
            out.insert(p, loaded);
        }
        Ok(out)
    }

    async fn json(p: &Path) -> Result<EnvMap> {
        let errfn = || eyre!("failed to parse json file: {}", display_path(p));
        if let Ok(raw) = file::read_to_string(p) {
            let raw = file::strip_utf8_bom(&raw);
            let f: Env<serde_json::Value> = serde_json::from_str(raw).wrap_err_with(errfn)?;
            if !f.sops.is_empty() {
                bail!("SOPS-encrypted env files are not supported: {}", display_path(p));
            }
            f.env
                .into_iter()
                .map(|(k, v)| {
                    Ok((
                        k,
                        match v {
                            serde_json::Value::String(s) => s,
                            serde_json::Value::Number(n) => n.to_string(),
                            serde_json::Value::Bool(b) => b.to_string(),
                            _ => bail!("unsupported json value: {v:?}"),
                        },
                    ))
                })
                .collect()
        } else {
            Ok(EnvMap::new())
        }
    }

    async fn yaml(p: &Path) -> Result<EnvMap> {
        let errfn = || eyre!("failed to parse yaml file: {}", display_path(p));
        if let Ok(raw) = file::read_to_string(p) {
            let f: Env<serde_yaml::Value> = serde_yaml::from_str(&raw).wrap_err_with(errfn)?;
            if !f.sops.is_empty() {
                bail!("SOPS-encrypted env files are not supported: {}", display_path(p));
            }
            f.env
                .into_iter()
                .map(|(k, v)| {
                    Ok((
                        k,
                        match v {
                            serde_yaml::Value::String(s) => s,
                            serde_yaml::Value::Number(n) => n.to_string(),
                            serde_yaml::Value::Bool(b) => b.to_string(),
                            _ => bail!("unsupported yaml value: {v:?}"),
                        },
                    ))
                })
                .collect()
        } else {
            Ok(EnvMap::new())
        }
    }

    async fn toml(p: &Path) -> Result<EnvMap> {
        let errfn = || eyre!("failed to parse toml file: {}", display_path(p));
        if let Ok(raw) = file::read_to_string(p) {
            let f: Env<toml::Value> = toml::from_str(&raw).wrap_err_with(errfn)?;
            if !f.sops.is_empty() {
                bail!("SOPS-encrypted env files are not supported: {}", display_path(p));
            }
            f.env
                .into_iter()
                .map(|(k, v)| {
                    Ok((
                        k,
                        match v {
                            toml::Value::String(s) => s,
                            toml::Value::Integer(n) => n.to_string(),
                            toml::Value::Boolean(b) => b.to_string(),
                            _ => bail!("unsupported toml value: {v:?}"),
                        },
                    ))
                })
                .collect()
        } else {
            Ok(EnvMap::new())
        }
    }

    async fn dotenv(p: &Path, acc: &TeraEnvMap, expand: bool) -> Result<EnvMap> {
        let errfn = || eyre!("failed to parse dotenv file: {}", display_path(p));
        // Read here rather than letting dotenvy open the file, so a byte-order mark can be taken
        // off before the parser sees it. A mark belongs to the first key's name as far as dotenvy
        // is concerned, and one bad line fails the whole file — so a `.env` saved by an editor
        // that writes one is rejected entirely, naming a character nobody can see.
        //
        // `decode_text` rather than `read_to_string`: the latter is UTF-8 only, and Windows
        // PowerShell 5.1's `>` and `Out-File` write UTF-16LE by default, so a `.env` saved with
        // the shell that ships with the OS used to be thrown away here without a word.
        let Ok(bytes) = fs::read(p) else {
            // Unchanged: a file that cannot be opened yields nothing rather than an error, which
            // is what the original `if let Ok(..)` did. A glob can match a file that has since
            // gone, and that is not worth a diagnostic.
            return Ok(EnvMap::new());
        };
        let content = match file::decode_text(&bytes) {
            Ok(content) => content,
            Err(err) => {
                // Read and then discarded is a different thing from never opened, and it is the
                // silence this exists to end: the user wrote a file pakro looked at and dropped.
                warn!("ignoring {}: {err:#}", display_path(p));
                return Ok(EnvMap::new());
            }
        };
        // `${VAR}` resolves against earlier assignments in this file first, so a file's own
        // values are never shadowed by variables that happen to be set already (e.g. exported
        // by `pakro activate` from another `.env`). Only then do the surrounding values apply:
        // everything loaded so far when `expand = true`, otherwise the process environment.
        let outer: Vec<(String, String)> = if expand {
            acc.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        } else {
            crate::env::vars_safe().collect()
        };
        let mut env = EnvMap::new();
        for (k, v) in pakro_dotenv::parse(&content, true, outer).wrap_err_with(errfn)? {
            env.insert(k, v);
        }
        Ok(env)
    }
}
