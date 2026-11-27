//! Direct configure/build/install of official CPython source archives.

use super::*;
use crate::config::SettingsExt;
use crate::libraries::language::repository::{
    LanguageInstallSpec, LanguageRepository, LanguageReservation,
};
use crate::packages::python_source_build::toolchain::{FrozenNativeToolchain, NativeToolRole};
use crate::packages::python_source_build::{SourceBuildLimits, extract_raw_source};
use crate::plugins::core::python::native::pipeline::RuntimeInstallPlan;
use crate::programs::OperationContext;
use crate::python_runtime::{self, PythonRuntimeHandle};
use eyre::{Context, ContextCompat, Result, ensure};
use pakro_index::artifact::{ArtifactTransport, NetworkPolicy};
use pakro_util::cmd::CmdLineRunner;
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

async fn run_cmd(
    context: &OperationContext,
    program: &Path,
    arguments: &[String],
    cwd: &Path,
    environment: &BTreeMap<String, String>,
    phase: &str,
) -> Result<std::process::Output> {
    context.checkpoint()?;
    let remaining = context
        .policy()
        .deadline
        .checked_duration_since(std::time::Instant::now())
        .context("source CPython build deadline expired")?;
    let mut cmd = CmdLineRunner::new(program)
        .args(arguments)
        .current_dir(cwd)
        .env_clear()
        .with_timeout(remaining);
    for (k, v) in environment {
        cmd = cmd.env(k, v);
    }
    let output = tokio::select! {
        _ = context.cancellation_token().cancelled_owned() => eyre::bail!("source CPython {phase} cancelled"),
        result = cmd.output_isolated(OUTPUT_LIMIT) => result.with_context(|| format!("source CPython {phase} failed"))?,
    };
    if !output.status.success() {
        let stdout =
            String::from_utf8_lossy(&output.stdout[output.stdout.len().saturating_sub(8192)..]);
        let stderr =
            String::from_utf8_lossy(&output.stderr[output.stderr.len().saturating_sub(8192)..]);
        eyre::bail!(
            "source CPython {phase} exited {}: {stdout}\n{stderr}",
            output.status
        );
    }
    Ok(output)
}

pub(crate) async fn install_source(
    context: &OperationContext,
    version: &str,
    pin: Option<&crate::lockfile::PlatformInfo>,
    update: bool,
) -> Result<LanguageKey> {
    context.checkpoint()?;
    ensure!(
        context.policy().writes.libraries,
        "operation policy forbids source CPython installation"
    );
    let parts = version
        .split('.')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        parts.len() == 3
            && parts[0] == 3
            && (11..=15).contains(&parts[1])
            && version == format!("{}.{}.{}", parts[0], parts[1], parts[2]),
        "source CPython requires a full ordinary supported release version"
    );
    let original = pin
        .map(|pin| super::input_from_pin(version, pin))
        .transpose()?
        .flatten();
    ensure!(
        !context.policy().locked || original.is_some(),
        "strict source CPython installation needs its complete original build result"
    );
    if !update && let Some(pin) = pin {
        let spec = crate::plugins::core::python::pinned_shared_language_spec(
            version,
            pin,
            false,
            context.settings(),
        )?;
        if let Some(ready) = LanguageRepository::open_readonly(context)?.acquire_existing(&spec)? {
            return Ok(ready.key());
        }
    }
    let source = if let Some(original) = &original {
        original.source.clone()
    } else {
        let filename = format!("Python-{version}.tar.xz");
        let url = format!("https://www.python.org/ftp/python/{version}/{filename}");
        let digest = if version == "3.13.16" {
            "sha256-f4b1bfb3c79b5bb11b8d228a12504163b4c0dab4d679828d8f5f26b6cb6ab35d".parse()?
        } else {
            pakro_store::Digest::Sha256([0u8; 32])
        };
        SourceArtifact::new(filename, &url, digest)?
    };
    let transport = ArtifactTransport::new(
        reqwest::Client::builder()
            .connect_timeout(context.settings().http_timeout())
            .read_timeout(context.settings().http_timeout())
            .timeout(context.settings().http_download_timeout()),
    )?;
    let request = crate::plugins::core::python::native::transport::download_source(
        &source,
        context.settings().url_replacements.as_ref(),
    )?;
    let cache = context.requested_cache_root().join("python/cpython-source-v1");
    let mut artifact = tokio::select! {
        _ = context.cancellation_token().cancelled_owned() => eyre::bail!("source CPython acquisition cancelled"),
        result = tokio::time::timeout_at(context.policy().deadline.into(), crate::artifact_snapshot::acquire_verified_artifact(
            &request, &cache, &transport, if context.policy().offline { NetworkPolicy::Offline } else { NetworkPolicy::Allowed },
            SourceBuildLimits::default().max_archive_bytes)) => result.context("source CPython acquisition timed out")??,
    };
    let raw = extract_raw_source(
        &mut artifact,
        &context.requested_cache_root().join("python/source-builds"),
        context.policy().deadline,
        SourceBuildLimits::default(),
    )?;
    let workspace = raw.workspace_path().to_owned();
    let frozen = FrozenNativeToolchain::discover_cpython(
        context,
        &[
            NativeToolRole::Cc,
            NativeToolRole::Cxx,
            NativeToolRole::Ar,
            NativeToolRole::Linker,
            NativeToolRole::Make,
        ],
    )
    .await?;
    let mut tools = crate::packages::python_source_build::native::prepare_cpython_tools(
        &workspace.join("native-tools"),
        &frozen,
        context,
    )?;
    let recipe = if update {
        SOURCE_RECIPE
    } else {
        original.as_ref().map_or(SOURCE_RECIPE, |input| input.recipe)
    };
    if recipe == 2 {
        tools
            .record
            .configuration
            .insert("cpython-test-modules".into(), "disabled".into());
    }
    let target = if tools.record.platform.starts_with("macos-") {
        RuntimePlatform::Macos
    } else if tools.record.platform.ends_with("-musl") {
        RuntimePlatform::LinuxMusl
    } else {
        RuntimePlatform::LinuxGnu
    };
    let mut input = SourcePythonBuildInput::with_recipe(
        version,
        source,
        RuntimeArchiveTarget::new(std::env::consts::ARCH, target)?,
        tools.record.clone(),
        if update {
            None
        } else {
            original.as_ref().and_then(|o| o.expected_output)
        },
        recipe,
    )?;
    if !update {
        input.expected_runtime_target = original.as_ref().and_then(|o| o.expected_runtime_target);
    }
    let spec = LanguageInstallSpec::from_plan(&RuntimeInstallPlan::from_source(&input)?, false)?;
    if let Some(ready) = LanguageRepository::open_readonly(context)?.acquire_existing(&spec)? {
        return Ok(ready.key());
    }

    let work = workspace.join("native-work");
    fs::create_dir(&work)?;
    let build = work.join("build");
    fs::create_dir(&build)?;
    let staging = work.join("staging");
    fs::create_dir(&staging)?;
    let home = work.join("home");
    fs::create_dir(&home)?;
    let temporary = work.join("tmp");
    fs::create_dir(&temporary)?;

    let mut environment = tools.environment.clone();
    let linker = frozen
        .programs
        .get("linker")
        .context("native linker was not frozen")?;
    let linker_alias = tools.bin.join("ld");
    if linker_alias.symlink_metadata().is_ok() {
        fs::remove_file(&linker_alias)?;
    }
    std::os::unix::fs::symlink(&linker.path, &linker_alias)?;
    for (name, value) in [
        ("CC", "cc"),
        ("CXX", "c++"),
        ("AR", "ar"),
        ("LD", "ld"),
        ("RANLIB", "ranlib"),
        ("INSTALL", "install"),
        ("PYTHON_FOR_REGEN", "false"),
        ("OPENSSL_CONF", "/dev/null"),
    ] {
        environment.insert(name.into(), value.into());
    }
    for (name, path) in [
        ("HOME", &home),
        ("TMPDIR", &temporary),
        ("TMP", &temporary),
        ("TEMP", &temporary),
    ] {
        environment.insert(name.into(), path.to_string_lossy().into_owned());
    }
    environment.insert(
        "_PYTHON_PROJECT_BASE".into(),
        build.to_string_lossy().into_owned(),
    );
    environment.insert(
        "CFLAGS_NODIST".into(),
        format!(
            "-O2 -g0 -ffile-prefix-map={}={LOGICAL_PREFIX}/src -ffile-prefix-map={}={LOGICAL_PREFIX}/build",
            raw.root().display(),
            build.display()
        ),
    );

    let mut configure = PathBuf::new();
    for _ in build.strip_prefix(&workspace)?.components() {
        configure.push("..");
    }
    configure.push(raw.root().strip_prefix(&workspace)?);
    configure.push("configure");
    let shell = PathBuf::from("/bin/sh");
    let mut configure_arguments = vec![
        configure.to_string_lossy().into_owned(),
        format!("--prefix={LOGICAL_PREFIX}"),
        format!("--exec-prefix={LOGICAL_PREFIX}"),
        "--with-ensurepip=no".into(),
        "--disable-optimizations".into(),
        "--without-lto".into(),
    ];
    if !input.includes_test_modules() {
        configure_arguments.push("--disable-test-modules".into());
    }
    if let Some(sdk) = frozen.input_bindings.get("sdk") {
        let prefix = if sdk.join("usr/include/openssl/ssl.h").is_file() {
            Some(sdk.join("usr"))
        } else if sdk.join("include/openssl/ssl.h").is_file() {
            Some(sdk.clone())
        } else {
            None
        };
        if let Some(prefix) = prefix {
            configure_arguments.push(format!("--with-openssl={}", prefix.display()));
        }
    }
    run_cmd(
        context,
        &shell,
        &configure_arguments,
        &build,
        &environment,
        "configure",
    )
    .await?;

    let makefile = fs::read_to_string(build.join("Makefile"))?;
    let suffix = makefile
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == "BUILDEXE")
        .map_or("", |(_, value)| value.trim());
    let pth_names = [
        "python._pth",
        "python.exe._pth",
        "_bootstrap_python._pth",
        "_bootstrap_python.exe._pth",
    ];
    let paths = format!("{}\n{}\n", raw.root().join("Lib").display(), build.display());
    for name in pth_names {
        fs::write(build.join(name), &paths)?;
    }
    let make = frozen
        .programs
        .get("make")
        .context("Make was not frozen")?
        .path
        .clone();
    let jobs = format!("-j{}", std::thread::available_parallelism().map_or(2, |n| n.get()));
    let fixed_make = [
        jobs,
        "MAKE=make".into(),
        "SHELL=sh".into(),
        "PYTHON_FOR_REGEN=false".into(),
    ];
    let mut arguments = fixed_make.to_vec();
    arguments.push(format!("python{suffix}"));
    run_cmd(context, &make, &arguments, &build, &environment, "interpreter build").await?;

    let mut arguments = fixed_make.to_vec();
    arguments.push("pybuilddir.txt".into());
    run_cmd(context, &make, &arguments, &build, &environment, "build metadata").await?;
    let directory = fs::read_to_string(build.join("pybuilddir.txt"))?;
    let directory = Path::new(directory.trim());
    ensure!(
        !directory.is_absolute()
            && directory
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "generated CPython build directory is invalid"
    );
    let paths = format!("{paths}{}\n", build.join(directory).display());
    for name in pth_names {
        fs::write(build.join(name), &paths)?;
    }
    let mut arguments = fixed_make.to_vec();
    arguments.push("all".into());
    run_cmd(context, &make, &arguments, &build, &environment, "standard-library build").await?;

    let mut arguments = fixed_make.to_vec();
    arguments.extend(["install".into(), format!("DESTDIR={}", staging.display())]);
    run_cmd(context, &make, &arguments, &build, &environment, "staged installation").await?;

    let staged = staging.join(LOGICAL_PREFIX.trim_start_matches('/'));
    ensure!(staged.is_dir(), "CPython produced no staged logical prefix");
    let short = format!("{}.{}", parts[0], parts[1]);
    for name in ["python", "python3"] {
        let path = staged.join("bin").join(name);
        if !path.exists() {
            std::os::unix::fs::symlink(format!("python{short}"), path)?;
        }
    }
    let mut bindings = frozen
        .input_bindings
        .iter()
        .map(|(role, path)| (format!("input.{role}"), path.clone()))
        .collect::<BTreeMap<_, _>>();
    bindings.extend(
        frozen
            .programs
            .iter()
            .map(|(role, program)| (format!("program.{role}"), program.path.clone())),
    );
    let mut owner = match LanguageRepository::open_writer(context)?.reserve_install(&spec)? {
        LanguageReservation::Existing(ready) => return Ok(ready.key()),
        LanguageReservation::Build(owner) => owner,
    };
    let (_, layout, _) = super::output::import_staged(
        context,
        &staged,
        &mut owner,
        raw.root(),
        &build,
        &tools.bin,
        bindings,
    )?;
    let entrypoint = owner.final_path().join(format!("bin/python{short}"));
    ensure!(
        entrypoint.is_file(),
        "source CPython did not install its exact interpreter"
    );
    for name in ["python", "python3"] {
        let path = Path::new("bin").join(name);
        if !owner.final_path().join(&path).exists() {
            owner.create_symlink(&path, Path::new(&format!("python{short}")))?;
        }
    }
    let inventory = owner.capture_inventory()?;
    let digest = super::portable_output_digest(
        &inventory,
        owner.final_path(),
        &layout,
        |path| owner.read_file(path, 16 * 1024 * 1024),
    )?;
    let probe_env = BTreeMap::from([
        ("LANG".into(), "C".into()),
        ("LC_ALL".into(), "C".into()),
        ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
        ("HOME".into(), home.to_string_lossy().into_owned()),
        ("TMPDIR".into(), temporary.to_string_lossy().into_owned()),
    ]);
    let mut arguments = python_runtime::FLAGS
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>();
    arguments.push(python_runtime::SCRIPT.into());
    let output = run_cmd(
        context,
        &entrypoint,
        &arguments,
        &work,
        &probe_env,
        "installed runtime probe",
    )
    .await?;
    let handle = PythonRuntimeHandle::from_existing_executable(&entrypoint)?;
    let descriptor = python_runtime::decode(&handle, &output.stdout)?;
    spec.plan().validate_observed(&descriptor)?;
    let target = crate::packages::python_environment::runtime_target::freeze_observed_target(
        &descriptor,
        pakro_index::python_markers::PythonMarkerScope::Environment,
        pakro_index::python_markers::MarkerSemantics::Current2026,
        Default::default(),
    )?;
    let record = input.record(digest, *target.fingerprint())?;
    let receipt = SourcePythonBuildReceipt {
        key: spec.key(),
        inventory,
        descriptor,
        record,
        layout,
    };
    let verified = crate::libraries::language::publication::verify_source_python(owner, receipt)?;
    Ok(crate::libraries::language::publication::publish_language(verified)?.key())
}
