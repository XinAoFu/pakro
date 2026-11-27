//! Direct Conda post-link and activation script runner in the unpublished staging layout.

use crate::packages::python_environment::prefix::{
    UnpublishedPrefix,
    verify::TreeInventory,
};
use crate::programs::OperationContext;
pub(crate) mod activation;
use eyre::{Context, Result, ensure};
use pakro_util::cmd::CmdLineRunner;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

pub(crate) struct CondaScriptResult {
    activation: Option<activation::ActivationPlan>,
    pub(crate) inventory: TreeInventory,
}

impl CondaScriptResult {
    pub(crate) fn activation(&self) -> Option<&activation::ActivationPlan> {
        self.activation.as_ref()
    }
}

pub(crate) async fn run_post_link(
    context: &OperationContext,
    record: &rattler_conda_types::RepoDataRecord,
    prefix: &mut UnpublishedPrefix,
    _runtime: Option<(&Path, &Path)>,
) -> Result<CondaScriptResult> {
    run(context, Script::PostLink(record), prefix)
        .await
        .wrap_err_with(|| {
            let name = record.package_record.name.as_normalized();
            format!("Conda package {name}, script bin/.{name}-post-link.sh")
        })
}

pub(crate) async fn run_activation(
    context: &OperationContext,
    package: &str,
    activate: &[&Path],
    deactivate: &[&Path],
    prefix: &mut UnpublishedPrefix,
    _runtime: Option<(&Path, &Path)>,
) -> Result<CondaScriptResult> {
    run(context, Script::Activation(activate, deactivate), prefix)
        .await
        .wrap_err_with(|| {
            format!(
                "Conda package {package}, scripts {}",
                activate
                    .iter()
                    .chain(deactivate)
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

#[derive(Clone, Copy)]
enum Script<'a> {
    PostLink(&'a rattler_conda_types::RepoDataRecord),
    Activation(&'a [&'a Path], &'a [&'a Path]),
}

async fn run(
    context: &OperationContext,
    script: Script<'_>,
    owner: &mut UnpublishedPrefix,
) -> Result<CondaScriptResult> {
    context.checkpoint()?;
    fs::create_dir_all(context.requested_cache_root())?;
    let workspace = tempfile::Builder::new()
        .prefix("conda-script-")
        .tempdir_in(context.requested_cache_root())?;
    let work = workspace.path().join("work");
    let home = work.join("home");
    let temp = work.join("tmp");
    for directory in [&work, &home, &temp] {
        fs::create_dir(directory)?;
    }
    let prefix = owner.final_path().to_owned();
    let mut shell = PathBuf::from("/bin/sh");
    let mut env = BTreeMap::<String, String>::from([
        (
            "PATH".into(),
            format!("{}:/usr/bin:/bin", prefix.join("bin").display()),
        ),
        ("HOME".into(), home.to_string_lossy().into_owned()),
        ("TMPDIR".into(), temp.to_string_lossy().into_owned()),
        ("TMP".into(), temp.to_string_lossy().into_owned()),
        ("TEMP".into(), temp.to_string_lossy().into_owned()),
        ("PREFIX".into(), prefix.to_string_lossy().into_owned()),
        ("LANG".into(), "C".into()),
        ("LC_ALL".into(), "C".into()),
    ]);

    let (arguments, capture_activation) = match script {
        Script::PostLink(record) => {
            let path = prefix.join("bin").join(format!(
                ".{}-post-link.sh",
                record.package_record.name.as_normalized()
            ));
            let bytes = fs::read(&path)?;
            if bytes.starts_with(b"#!") {
                let line = bytes
                    .split(|byte| *byte == b'\n')
                    .next()
                    .unwrap_or_default();
                let interpreter = std::str::from_utf8(&line[2..])?.trim();
                if interpreter == "/bin/bash" || interpreter == "/usr/bin/env bash" {
                    shell = PathBuf::from("/bin/bash");
                }
            }
            env.insert(
                "PKG_NAME".into(),
                record.package_record.name.as_normalized().into(),
            );
            env.insert(
                "PKG_VERSION".into(),
                record.package_record.version.to_string(),
            );
            env.insert(
                "PKG_BUILDNUM".into(),
                record.package_record.build_number.to_string(),
            );
            (
                vec![
                    "-c".into(),
                    "umask 022; exec \"$@\"".into(),
                    "pakro-conda".into(),
                    shell.to_string_lossy().into_owned(),
                    path.to_string_lossy().into_owned(),
                ],
                false,
            )
        }
        Script::Activation(active, inactive) => {
            env.insert("CONDA_PREFIX".into(), prefix.to_string_lossy().into_owned());
            let mut body = String::from("umask 022\nenv -0 > \"$1\" || exit\nshift\n");
            let mut args = vec![
                "-c".into(),
                String::new(),
                "pakro-conda-activation".into(),
                work.join("env-before").to_string_lossy().into_owned(),
            ];
            for path in active {
                body.push_str(". \"$1\" || exit\nshift\n");
                args.push(prefix.join(path).to_string_lossy().into_owned());
            }
            body.push_str("env -0 > \"$1\" || exit\nshift\n");
            args.push(work.join("env-after").to_string_lossy().into_owned());
            for path in inactive.iter().rev() {
                body.push_str(". \"$1\" || exit\nshift\n");
                args.push(prefix.join(path).to_string_lossy().into_owned());
            }
            args[1] = body;
            (args, true)
        }
    };

    let timeout = context
        .policy()
        .deadline
        .checked_duration_since(std::time::Instant::now())
        .unwrap_or(Duration::from_secs(60))
        .min(Duration::from_secs(60));
    let mut cmd = CmdLineRunner::new(&shell)
        .args(&arguments)
        .current_dir(&work)
        .env_clear()
        .with_timeout(timeout);
    for (k, v) in &env {
        cmd = cmd.env(k, v);
    }
    let output = tokio::select! {
        _ = context.cancellation_token().cancelled_owned() => eyre::bail!("Conda script cancelled"),
        result = cmd.output_isolated(OUTPUT_LIMIT) => result.context("Conda script execution failed")?,
    };
    ensure!(
        output.status.success(),
        "Conda script failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let activation = if capture_activation {
        let before = activation::parse_snapshot(&fs::read(work.join("env-before"))?)?;
        let after = activation::parse_snapshot(&fs::read(work.join("env-after"))?)?;
        Some(activation::ActivationPlan::from_observations(
            &before,
            &after,
            &prefix,
            workspace.path(),
        )?)
    } else {
        None
    };

    let inventory = owner.record_script_output(!capture_activation)?;
    Ok(CondaScriptResult {
        activation,
        inventory,
    })
}
