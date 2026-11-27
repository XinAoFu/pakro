use crate::args::{BackendArg, ToolArg};
use crate::config::Config;
use eyre::{Result, ensure};
use std::str::FromStr;

/// Install the exact Python and package versions declared by this project.
/// Contents are shared in the Pakro library; project declarations are not edited.
#[derive(Debug, Default, usage_rs::Args)]
#[usage(
    visible_alias = "i",
    verbatim_doc_comment,
    example("pakro install python@3.13.16"),
    example("pakro install"),
    example("pakro install --dry-run"),
    example("pakro install --update-lock"),
    example("pakro install --update-lock --dry-run")
)]
pub(crate) struct Install {
    #[usage(value_name = "PYTHON@VERSION")]
    tool: Option<Vec<ToolArg>>,
    #[usage(long, short = 'n')]
    dry_run: bool,
    /// Resolve the current declarations explicitly, preferring compatible locked artifacts.
    #[usage(long)]
    update_lock: bool,
    #[usage(long, short, env = "PAKRO_JOBS")]
    jobs: Option<usize>,
    #[usage(long)]
    raw: bool,
}

enum PreparedInput {
    Exact(crate::programs::python::PythonExactInstall),
    Project(crate::programs::python::PythonProjectInstall),
}

pub(super) struct PreparedInstall {
    input: PreparedInput,
    config: std::sync::Arc<Config>,
    dry_run: bool,
    update_lock: bool,
}
impl Install {
    pub(super) fn inherit_root_dry_run(&mut self, dry_run: bool) {
        self.dry_run |= dry_run;
    }
    fn validate_update_options(&self) -> Result<()> {
        ensure!(
            !self.update_lock || self.tool.as_ref().is_none_or(Vec::is_empty),
            "--update-lock uses only current project declarations; remove explicit runtime or package arguments"
        );
        ensure!(
            !self.update_lock
                || crate::packages::request::CLI_PACKAGE_ARGS
                    .get()
                    .is_none_or(Vec::is_empty),
            "--update-lock does not accept temporary package requests; edit the project configuration first"
        );
        Ok(())
    }
    async fn input(self) -> Result<PreparedInstall> {
        self.validate_update_options()?;
        let config = super::read_config_for_admission().await?;
        // Config supplies the frozen effective settings and its original read
        // receipt. Freeze project/catalog facts immediately, before the first
        // asynchronous runtime/package classification can yield to forget.
        let admission = crate::programs::python::capture_install_admission()?;
        let tools = self.tool.clone().unwrap_or_default();
        let exact = match tools.as_slice() {
            [one] if crate::programs::python::is_python_backend(&one.ba) => one.version.clone(),
            [one, two]
                if crate::programs::python::is_python_backend(&one.ba)
                    && one.version.is_none()
                    && two.version.is_none() =>
            {
                Some(two.short.clone())
            }
            _ => None,
        };
        let mut extra = crate::packages::request::CLI_PACKAGE_ARGS
            .get()
            .cloned()
            .unwrap_or_default();
        if exact.is_none() {
            let requests = config.get_tool_request_set().await?;
            let runtimes = requests
                .iter()
                .filter_map(|(backend, requests, _)| {
                    crate::programs::python::is_python_backend(backend)
                        .then(|| {
                            requests
                                .first()
                                .map(|request| ("python".to_owned(), request.version().to_owned()))
                        })
                        .flatten()
                })
                .collect::<Vec<_>>();
            let (kept, bare) =
                crate::packages::split_bare_packages(tools.clone(), &runtimes, |name| {
                    BackendArg::from_str(name)
                        .ok()
                        .and_then(|backend| backend.backend().ok())
                        .is_some()
                })
                .map_err(|error| eyre::eyre!("{error}"))?;
            ensure!(
                kept.is_empty()
                    || matches!(kept.as_slice(), [tool] if crate::programs::python::is_python_backend(&tool.ba) && tool.version.is_none()),
                "installation currently supports one shared Python target or its exact package pins"
            );
            extra.extend(bare);
        }
        ensure!(
            extra.iter().all(|request| request.runtime_name == "python"),
            "only shared Python package bindings are supported"
        );
        for tool in tools
            .iter()
            .filter(|tool| crate::programs::python::is_python_backend(&tool.ba))
        {
            ensure!(
                tool.ba.opts.is_none() && tool.ba.full() == tool.ba.full_without_opts(),
                "Python installation options are not supported"
            );
        }
        if let Some(version) = &exact {
            ensure!(
                crate::programs::directory::is_exact_python_version(version),
                "Python installation requires a complete exact version, e.g. 3.13.16"
            );
        }
        let input = if let Some(version) = exact {
            PreparedInput::Exact(admission.exact(&version, &extra)?)
        } else {
            let project = admission.project(&extra, self.update_lock)?
                .ok_or_else(|| eyre::eyre!("declare an exact Python version in pakro.toml before installing project packages"))?;
            ensure!(
                project.only_python_tools(),
                "this installation path prepares Python-only project declarations"
            );
            PreparedInput::Project(project)
        };
        Ok(PreparedInstall {
            input,
            config,
            dry_run: self.dry_run,
            update_lock: self.update_lock,
        })
    }
    pub(super) async fn preflight(self) -> Result<PreparedInstall> {
        self.validate_update_options()?;
        self.input().await
    }
}

impl PreparedInstall {
    pub(super) async fn run(self) -> Result<()> {
        let Self {
            input,
            config,
            dry_run,
            update_lock,
        } = self;
        match input {
                PreparedInput::Exact(request) => {
                    if dry_run {
                        request.recheck_admission()?;
                        pakroprintln!(
                            "Would install Python {} and its matching declared packages",
                            request.version()
                        );
                        Ok(())
                    } else {
                        request.install(config).await
                    }
                }
                PreparedInput::Project(project) => {
                    if dry_run {
                        project.recheck_admission()?;
                        if update_lock {
                            for line in project.preview_update()? {
                                pakroprintln!("{line}");
                            }
                        } else {
                            pakroprintln!(
                                "Would install the declared Python {} and its exact project packages",
                                project.version()
                            );
                        }
                        Ok(())
                } else {
                    project.install(config).await
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p3_update_intent_rejects_explicit_target() {
        let mut update = Install {
            update_lock: true,
            dry_run: true,
            ..Default::default()
        };
        assert!(update.validate_update_options().is_ok());
        update.tool = Some(vec!["python@3.13.16".parse().unwrap()]);
        assert!(
            update
                .validate_update_options()
                .unwrap_err()
                .to_string()
                .contains("project declarations")
        );
    }
}
