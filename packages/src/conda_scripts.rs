//! Supervised Conda scripts in their owned, unpublished final layout.
//!
//! The watcher owns failure cleanup until complete output has been admitted.

use crate::packages::python_environment::prefix::{
    UnpublishedPrefix,
    verify::{PrefixInventoryLimits, TreeInventory, TreeInventoryKind, observe_tree_inventory},
};
use crate::programs::OperationContext;
pub(crate) mod activation;
use eyre::{Context, ContextCompat, Result, ensure};
use pakro_util::{
    native_build::{
        NativeBuildConfig, NativeBuildSession, NativeProgramIdentity, NativeWorkspaceOwnership,
    },
    native_exec,
    sandbox::SandboxConfig,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Output,
};

const SCRIPT_LIMIT: usize = 1024 * 1024;
const OUTPUT_LIMIT: usize = 1024 * 1024;
const TOOLS: &[&str] = &[
    "sh", "env", "awk", "basename", "cat", "chmod", "cp", "cut", "dirname", "expr", "find", "grep",
    "head", "ln", "ls", "mkdir", "mv", "pwd", "rm", "rmdir", "sed", "sort", "tail", "test",
    "touch", "tr", "uname", "wc", "xargs",
];

struct Workspace {
    path: PathBuf,
    ownership: NativeWorkspaceOwnership,
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if self.ownership.is_delegated() {
            return;
        }
        // Scripts may have made their private staging directories readonly.
        for entry in walkdir::WalkDir::new(&self.path)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            if entry.file_type().is_dir() {
                let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o700));
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) struct CondaScriptResult {
    workspace: Workspace,
    output: Output,
    programs: Vec<NativeProgramIdentity>,
    activation: Option<activation::ActivationPlan>,
    pub(crate) inventory: TreeInventory,
}
impl CondaScriptResult {
    pub(crate) fn output(&self) -> &Output { &self.output }
    pub(crate) fn programs(&self) -> &[NativeProgramIdentity] { &self.programs }
    pub(crate) fn activation(&self) -> Option<&activation::ActivationPlan> { self.activation.as_ref() }
}

pub(crate) async fn run_post_link(
    context: &OperationContext,
    record: &rattler_conda_types::RepoDataRecord,
    prefix: &mut UnpublishedPrefix,
    runtime: Option<(&Path, &Path)>,
) -> Result<CondaScriptResult> {
    run(context, Script::PostLink(record), prefix, runtime).await.wrap_err_with(|| {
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
    runtime: Option<(&Path, &Path)>,
) -> Result<CondaScriptResult> {
    run(context, Script::Activation(activate, deactivate), prefix, runtime)
        .await.wrap_err_with(|| format!(
            "Conda package {package}, scripts {}", activate.iter().chain(deactivate)
                .map(|path| path.display().to_string()).collect::<Vec<_>>().join(", ")
        ))
}

#[derive(Clone, Copy)]
enum Script<'a> {
    Inline(&'a [u8]),
    PostLink(&'a rattler_conda_types::RepoDataRecord),
    Activation(&'a [&'a Path], &'a [&'a Path]),
}

async fn run(
    context: &OperationContext,
    script: Script<'_>,
    owner: &mut UnpublishedPrefix,
    runtime: Option<(&Path, &Path)>,
) -> Result<CondaScriptResult> {
    context.checkpoint()?;
    ensure!(
        native_exec::SUPPORTED,
        "Conda script isolation is unavailable on this platform"
    );
    if let Script::Inline(bytes) = script {
        ensure!(
            !bytes.is_empty() && bytes.len() <= SCRIPT_LIMIT,
            "Conda script exceeds its input limit"
        );
    }
    fs::create_dir_all(context.requested_cache_root())?;
    let path = tempfile::Builder::new()
        .prefix("conda-script-")
        .tempdir_in(context.requested_cache_root())?
        .keep()
        .canonicalize()?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    let workspace = Workspace { path, ownership: owner.script_owner() };
    let work = workspace.path.join("work");
    let prefix = owner.final_path().to_owned();
    let home = work.join("home");
    let temp = work.join("tmp");
    for directory in [&work, &home, &temp] {
        fs::create_dir(directory)?;
    }
    let prepared_inventory = observe_tree_inventory(owner, PrefixInventoryLimits::default())?;
    let mut shell = PathBuf::from("/bin/sh");
    context.checkpoint()?;
    let mut activation_inventory = None;
    let script_path = match script {
        Script::Inline(bytes) => {
            let path = work.join("script.sh");
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(bytes)?;
            path
        }
        Script::PostLink(record) => {
            let path = prefix.join("bin").join(format!(
                ".{}-post-link.sh",
                record.package_record.name.as_normalized()
            ));
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                metadata.is_file() && metadata.len() > 0 && metadata.len() <= SCRIPT_LIMIT as u64,
                "Conda post-link script is not a bounded regular file"
            );
            let bytes = fs::read(&path)?;
            if bytes.starts_with(b"#!") {
                let line = bytes
                    .split(|byte| *byte == b'\n')
                    .next()
                    .unwrap_or_default();
                let interpreter = std::str::from_utf8(&line[2..])?.trim();
                shell = match interpreter {
                    "/bin/sh" | "/usr/bin/env sh" => "/bin/sh".into(),
                    "/bin/bash" | "/usr/bin/env bash" => "/bin/bash".into(),
                    _ => eyre::bail!("Conda post-link interpreter {interpreter} is not supported"),
                };
            }
            path
        }
        Script::Activation(activate, deactivate) => {
            for relative in activate.iter().chain(deactivate) {
                let path = prefix.join(relative);
                let metadata = fs::symlink_metadata(&path)?;
                ensure!(
                    metadata.is_file()
                        && metadata.len() > 0
                        && metadata.len() <= SCRIPT_LIMIT as u64,
                    "Conda activation script is not a bounded regular file"
                );
            }
            activation_inventory = Some(prepared_inventory.clone());
            work.join("activation.sh")
        }
    };
    let tools = workspace.path.join("tools");
    let bin = tools.join("bin");
    fs::create_dir(&tools)?;
    fs::create_dir(&bin)?;
    let gate = tools.join(native_exec::GATE_LIBRARY_NAME);
    fs::write(&gate, native_exec::GATE_LIBRARY_BYTES)?;
    fs::set_permissions(&gate, fs::Permissions::from_mode(0o444))?;
    let shell_inputs = pakro_util::native_build::native_shell_inputs()?;
    let shell = shell.canonicalize()?;
    let mut programs: BTreeSet<PathBuf> = shell_inputs.programs.into_iter().collect();
    let mut reads = shell_inputs.read_inputs;
    reads.extend([workspace.path.clone(), prefix.clone(), shell.clone()]);
    programs.insert(shell.clone());
    programs.extend(prepared_inventory.entries().iter().filter(|entry| {
        matches!(entry.kind, TreeInventoryKind::File { .. }) && entry.mode & 0o111 != 0
    }).map(|entry| prefix.join(&entry.relative)));
    if let Some((python, root)) = runtime {
        programs.insert(python.to_owned());
        reads.push(root.to_owned());
    }
    for name in TOOLS {
        let found = ["/usr/bin", "/bin"]
            .into_iter()
            .map(|directory| Path::new(directory).join(name))
            .find(|candidate| candidate.is_file());
        let Some(found) = found else {
            ensure!(
                *name != "sh" && *name != "env",
                "required system POSIX tool {name} is unavailable"
            );
            continue;
        };
        let program = found.canonicalize()?;
        std::os::unix::fs::symlink(&program, bin.join(name))?;
        reads.push(program.clone());
        programs.insert(program);
    }
    for name in [
        "/System/Library",
        "/usr/lib",
        "/lib",
        "/lib64",
        "/dev/null",
        "/dev/urandom",
    ] {
        let path = Path::new(name);
        if path.exists() {
            reads.push(path.to_owned());
        }
    }
    #[cfg(test)]
    let bootstrap = PathBuf::from(
        std::env::var_os("PAKRO_TEST_BINARY")
            .context("PAKRO_TEST_BINARY must name the new native main")?,
    )
    .canonicalize()?;
    #[cfg(not(test))]
    let bootstrap = std::env::current_exe()?.canonicalize()?;
    let unshare = if cfg!(target_os = "linux") {
        Some(
            Path::new("/usr/bin/unshare")
                .canonicalize()
                .context("util-linux unshare is required")?,
        )
    } else {
        None
    };
    let config = NativeBuildConfig {
        bootstrap,
        fixed_programs: programs.into_iter().collect(),
        sandbox: SandboxConfig {
            allow_read: reads,
            allow_write: vec![work.clone(), prefix.clone()],
            ..Default::default()
        },
        workspace: workspace.path.clone(),
        unpublished_output: Some(prefix.clone()),
        exec_pool: workspace.path.join("exec-pool"),
        generated_roots: vec![work.clone()],
        requests: workspace.path.join("requests"),
        responses: workspace.path.join("responses"),
        unshare,
    };
    let as_text = |path: &Path| -> Result<String> {
        Ok(path
            .to_str()
            .context("Conda staging path is not UTF-8")?
            .to_owned())
    };
    let mut env = BTreeMap::from([
        ("PATH".into(), format!("{}:{}", as_text(&bin)?, as_text(&prefix.join("bin"))?)),
        ("HOME".into(), as_text(&home)?),
        ("TMPDIR".into(), as_text(&temp)?),
        ("TMP".into(), as_text(&temp)?),
        ("TEMP".into(), as_text(&temp)?),
        ("PREFIX".into(), as_text(&prefix)?),
        ("LANG".into(), "C".into()),
        ("LC_ALL".into(), "C".into()),
        ("PAKRO_NATIVE_GATE_LIBRARY".into(), as_text(&gate)?),
    ]);
    env.insert(
        if cfg!(target_os = "macos") {
            "DYLD_INSERT_LIBRARIES"
        } else {
            "LD_PRELOAD"
        }
        .into(),
        as_text(&gate)?,
    );
    if let Script::PostLink(record) = script {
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
    }
    let arguments = if let Script::Activation(active, inactive) = script {
        env.insert("CONDA_PREFIX".into(), as_text(&prefix)?);
        let mut body = String::from("umask 022\nenv -0 > \"$1\" || exit\nshift\n");
        let mut arguments = vec!["-c".into(), String::new(), "pakro-conda-activation".into(), as_text(&work.join("env-before"))?];
        for path in active {
            body.push_str(". \"$1\" || exit\nshift\n");
            arguments.push(as_text(&prefix.join(path))?);
        }
        body.push_str("env -0 > \"$1\" || exit\nshift\n");
        arguments.push(as_text(&work.join("env-after"))?);
        for path in inactive.iter().rev() {
            body.push_str(". \"$1\" || exit\nshift\n");
            arguments.push(as_text(&prefix.join(path))?);
        }
        arguments[1] = body;
        arguments
    } else {
        vec!["-c".into(), "umask 022; exec \"$@\"".into(), "pakro-conda".into(), as_text(&shell)?, as_text(&script_path)?]
    };
    let mut session = NativeBuildSession::start_owned(config, workspace.ownership.clone()).await?;
    let programs = session.program_identities().to_vec();
    let deadline = context.policy().deadline.min(
        std::time::Instant::now() + std::time::Duration::from_secs(60),
    );
    let result: Result<_> = async {
        let output = session.run(&shell, &arguments, &work, &env, deadline, OUTPUT_LIMIT,
            &context.cancellation_token()).await?;
        ensure!(output.status.success(), "Conda script failed: {}", String::from_utf8_lossy(&output.stderr));
        let inventory = owner.record_script_output(!matches!(script, Script::Activation(..)))?;
        let activation = if let Some(before_inventory) = activation_inventory {
            ensure!(inventory == before_inventory, "Conda activation script changed its prepared layout");
            let read_snapshot = |name: &str| -> Result<BTreeMap<String, String>> {
                let path = work.join(name);
                let metadata = fs::symlink_metadata(&path)?;
                ensure!(metadata.is_file() && metadata.len() <= 1024 * 1024,
                    "invalid Conda activation snapshot");
                activation::parse_snapshot(&fs::read(path)?)
            };
            Some(activation::ActivationPlan::from_observations(
                &read_snapshot("env-before")?, &read_snapshot("env-after")?, &prefix, &workspace.path,
            )?)
        } else { None };
        Ok((output, activation, inventory))
    }.await;
    match result {
        Ok((output, activation, inventory)) => {
            session.close().await?;
            Ok(CondaScriptResult { workspace, output, programs, activation, inventory })
        }
        Err(error) => {
            let stopped = session.stop().await.is_ok();
            let output_removed = matches!(fs::symlink_metadata(&prefix), Err(ref error) if error.kind() == std::io::ErrorKind::NotFound);
            let workspace_removed = matches!(fs::symlink_metadata(&workspace.path), Err(ref error) if error.kind() == std::io::ErrorKind::NotFound);
            Err(error.wrap_err(format!(
                "Conda script execution failed (fixed limit: 60 seconds). This installation was not committed; the previous lock and project registration are unchanged. Child processes confirmed stopped: {}. Unpublished output removed: {}. Private workspace removed: {}. Review the script output, choose a compatible package version or dependency, then rerun the original command.",
                if stopped { "yes" } else { "no; retain the owned directories for inspection" },
                output_removed, workspace_removed,
            )))
        }
    }
}

#[cfg(test)]
#[path = "conda_scripts/tests.rs"]
mod tests;
