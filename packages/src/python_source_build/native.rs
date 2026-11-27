//! Direct native PEP 517 build driver (without DYLD_INSERT_LIBRARIES, sandbox-exec, or supervisor).

use super::toolchain::{FrozenNativeToolchain, NativeToolRole};
use super::*;
use crate::packages::python_environment::model::NativeToolchainRecord;
use crate::packages::python_environment::prefix::verify::TreeInventoryKind;
use crate::programs::OperationContext;
use pakro_util::cmd::CmdLineRunner;
use std::collections::BTreeSet;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub(crate) struct NativeTools {
    pub(crate) bin: PathBuf,
    pub(crate) environment: BTreeMap<String, String>,
    pub(crate) record: NativeToolchainRecord,
}

fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_tool(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

pub(crate) fn prepare_tools(
    root: &Path,
    toolchain: &FrozenNativeToolchain,
    _context: &OperationContext,
) -> Result<NativeTools> {
    prepare_tools_inner(root, toolchain)
}

pub(crate) fn prepare_cpython_tools(
    root: &Path,
    toolchain: &FrozenNativeToolchain,
    _context: &OperationContext,
) -> Result<NativeTools> {
    prepare_tools_inner(root, toolchain)
}

fn prepare_tools_inner(root: &Path, toolchain: &FrozenNativeToolchain) -> Result<NativeTools> {
    fs::create_dir(root)?;
    let bin = root.join("bin");
    fs::create_dir(&bin)?;

    for program in toolchain.programs.values() {
        let name = &program.invocation_name;
        if name.is_empty() || name.contains(['/', '\\']) {
            continue;
        }
        let alias = bin.join(name);
        if alias.symlink_metadata().is_ok() {
            fs::remove_file(&alias)?;
        }
        std::os::unix::fs::symlink(&program.path, alias)?;
    }

    let mut environment = toolchain.environment.clone();
    let workspace = root.parent().context("native tools have no workspace")?;
    for (role, name, variable) in [("cc", "cc", "CC"), ("cxx", "c++", "CXX"), ("rustc", "rustc", "RUSTC")] {
        let Some(program) = toolchain.programs.get(role) else {
            continue;
        };
        let wrapper = bin.join(name);
        if wrapper.symlink_metadata().is_ok() {
            fs::remove_file(&wrapper)?;
        }
        let mut arguments = program.arguments.clone();
        if role != "rustc" {
            arguments.extend(toolchain.compiler_arguments.clone());
            arguments.extend([
                format!("-ffile-prefix-map={}=/pakro/build", workspace.display()),
                format!("-fdebug-prefix-map={}=/pakro/build", workspace.display()),
            ]);
        } else {
            arguments.push(format!("--remap-path-prefix={}=/pakro/build", workspace.display()));
        }
        let extra = arguments
            .iter()
            .map(|a| quoted(a))
            .collect::<Vec<_>>()
            .join(" ");
        let script = format!(
            "#!/bin/sh\nexec {} {} \"$@\"\n",
            quoted(&program.path.to_string_lossy()),
            extra
        );
        write_tool(&wrapper, script.as_bytes(), 0o755)?;
        environment.insert(
            variable.into(),
            if role == "rustc" {
                wrapper.to_string_lossy().into_owned()
            } else {
                quoted(&wrapper.to_string_lossy())
            },
        );
    }

    if let Some(cargo) = toolchain.programs.get("cargo") {
        let path = bin.join("cargo");
        if path.symlink_metadata().is_ok() {
            fs::remove_file(&path)?;
        }
        let script = format!(
            "#!/bin/sh\nexec {} --offline --frozen --config \"$PAKRO_NATIVE_CARGO_CONFIG\" \"$@\"\n",
            quoted(&cargo.path.to_string_lossy())
        );
        write_tool(&path, script.as_bytes(), 0o755)?;
        environment.insert("CARGO".into(), path.to_string_lossy().into_owned());
    }

    let mut paths = vec![bin.clone()];
    if let Some(path) = toolchain.environment.get("PATH") {
        paths.extend(std::env::split_paths(path));
    }
    environment.insert(
        "PATH".into(),
        std::env::join_paths(paths)?.to_string_lossy().into_owned(),
    );

    Ok(NativeTools {
        bin,
        environment,
        record: toolchain.record().clone(),
    })
}

pub(super) struct NativeSourceContext {
    context: OperationContext,
    tools: NativeTools,
    cargo: Option<cargo::CargoBuildInputs>,
    cargo_prepared: bool,
    workspace: PathBuf,
    work: PathBuf,
    responses: PathBuf,
    driver: PathBuf,
    known_environments: BTreeSet<PathBuf>,
    registered_scripts: BTreeMap<String, String>,
}

pub(super) struct NativeSourceInputs {
    pub native: bool,
    pub cxx: bool,
}

pub(super) fn inspect_source(
    source: &ExtractedSource,
    context: &OperationContext,
    limits: SourceBuildLimits,
) -> Result<NativeSourceInputs> {
    let mut facts = NativeSourceInputs {
        native: false,
        cxx: false,
    };
    for requirement in &source.initial_requirements {
        let name = requirement
            .trim_start()
            .split(|value: char| !value.is_ascii_alphanumeric() && !matches!(value, '-' | '_' | '.'))
            .next()
            .unwrap_or_default();
        let name = name
            .split(['-', '_', '.'])
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_ascii_lowercase();
        if matches!(name.as_str(), "setuptools-rust" | "cython" | "cffi") {
            facts.native = true;
        }
    }
    let project = source.root.join("pyproject.toml");
    if project.is_file() {
        let raw = archive::read_bounded(&source.reader, &project, limits.max_metadata_bytes)?;
        let value: toml::Value = toml::from_str(std::str::from_utf8(&raw)?)?;
        if let Some(tool) = value.get("tool") {
            for backend in ["setuptools", "setuptools-rust"] {
                if tool
                    .get(backend)
                    .and_then(|value| value.get("ext-modules"))
                    .and_then(toml::Value::as_array)
                    .is_some_and(|modules| !modules.is_empty())
                {
                    facts.native = true;
                }
            }
        }
    }
    for entry in walkdir::WalkDir::new(&source.root).follow_links(false) {
        context.checkpoint()?;
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        match entry.path().extension().and_then(|value| value.to_str()) {
            Some("cpp" | "cxx" | "cc" | "C" | "c++" | "mm") => {
                facts.native = true;
                facts.cxx = true;
            }
            Some("c" | "m" | "rs" | "pyx") => facts.native = true,
            _ => {}
        }
    }
    Ok(facts)
}

impl NativeSourceContext {
    pub(super) async fn prepare(
        context: &OperationContext,
        language: &LanguageLease,
        source: &ExtractedSource,
        limits: SourceBuildLimits,
        expected: Option<&SourceBuildRecord>,
        source_inputs: NativeSourceInputs,
    ) -> Result<Self> {
        use NativeToolRole::*;
        context.checkpoint()?;
        let cargo = cargo::CargoBuildInputs::parse(&source.root, limits)?;
        let mut required = vec![Cc, Ar, Linker];
        if cargo.is_some() {
            required.extend([Cargo, Rustc]);
        }
        let backend = source.backend.split(':').next().unwrap_or_default();
        let settings = &context.settings().python.build.tools;
        let search = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .collect::<Vec<_>>();
        let needs_cxx = backend == "scikit_build_core.build" || source_inputs.cxx;
        let installed_cxx = search.iter().any(|root| {
            ["c++", "clang++", "g++"].iter().any(|name| {
                fs::metadata(root.join(name))
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
        });
        if needs_cxx || settings.cxx.is_some() || installed_cxx {
            required.push(Cxx);
        }
        for (role, name, configured, relevant) in [
            (Cmake, "cmake", settings.cmake.as_ref(), backend == "scikit_build_core.build"),
            (
                Ninja,
                "ninja",
                settings.ninja.as_ref(),
                matches!(backend, "scikit_build_core.build" | "mesonpy"),
            ),
            (Meson, "meson", settings.meson.as_ref(), backend == "mesonpy"),
            (PkgConfig, "pkg-config", settings.pkg_config.as_ref(), true),
        ] {
            if relevant
                && (configured.is_some() || search.iter().any(|root| root.join(name).is_file()))
            {
                required.push(role);
            }
        }
        ensure!(
            source.backend.split(':').next() != Some("maturin") || cargo.is_some(),
            "maturin needs an archive-contained Cargo manifest and lock"
        );
        let toolchain = FrozenNativeToolchain::discover(
            context,
            language,
            &required,
            expected.and_then(|record| record.native.as_ref()),
        )
        .await?;
        let workspace = source.workspace.path().canonicalize()?;
        let mut tools = prepare_tools(&workspace.join("native-tools"), &toolchain, context)?;
        if language.spec().plan().conda_record().is_some() {
            let shared_flags = if cfg!(target_os = "macos") {
                "-bundle -undefined dynamic_lookup"
            } else {
                "-shared"
            };
            if let Some(cc) = tools.environment.get("CC").cloned() {
                tools.environment.insert("LDSHARED".into(), format!("{cc} {shared_flags}"));
            }
            if let Some(cxx) = tools.environment.get("CXX").cloned() {
                tools.environment.insert("LDCXXSHARED".into(), format!("{cxx} {shared_flags}"));
            }
        }
        let work = workspace.join("native-work");
        fs::create_dir(&work)?;
        let responses = workspace.join("native-responses");
        fs::create_dir(&responses)?;
        let driver = workspace.join("native-tools/hook_native.py");
        write_tool(&driver, include_bytes!("hook_native.py"), 0o644)?;
        if cargo.is_some() {
            for name in ["build", "target"] {
                fs::create_dir_all(source.root.join(name))?;
            }
            fs::create_dir(work.join("metadata"))?;
        }
        tools.environment.insert(
            "PYO3_PYTHON".into(),
            language.entrypoint().to_string_lossy().into_owned(),
        );
        tools.environment.insert(
            "PYTHON_SYS_EXECUTABLE".into(),
            language.entrypoint().to_string_lossy().into_owned(),
        );
        Ok(Self {
            context: context.clone(),
            tools,
            cargo,
            cargo_prepared: false,
            workspace,
            work,
            responses,
            driver,
            known_environments: BTreeSet::new(),
            registered_scripts: BTreeMap::new(),
        })
    }

    pub(super) fn record(&self) -> &NativeToolchainRecord {
        &self.tools.record
    }

    pub(super) async fn close(&mut self) -> Result<()> {
        Ok(())
    }

    pub(super) async fn run(
        &mut self,
        language: &LanguageLease,
        source: &ExtractedSource,
        environment: &BuildEnvironment,
        hook: &str,
        metadata: Option<&Path>,
        deadline: Instant,
        limits: SourceBuildLimits,
    ) -> Result<worker::HookReply> {
        self.context.checkpoint()?;
        ensure!(
            matches!(
                hook,
                "get_requires_for_build_wheel"
                    | "prepare_metadata_for_build_wheel"
                    | "build_wheel"
            ),
            "unsupported native hook"
        );
        if !self.cargo_prepared
            && let Some(cargo) = &mut self.cargo
        {
            use crate::config::SettingsExt;
            let transport = pakro_index::artifact::ArtifactTransport::new(
                reqwest::Client::builder()
                    .connect_timeout(self.context.settings().http_timeout())
                    .read_timeout(self.context.settings().http_timeout())
                    .timeout(self.context.settings().http_download_timeout()),
            )?;
            let home = self.workspace.join("native-cargo-inputs");
            cargo
                .prepare(
                    &self.context,
                    &transport,
                    &self.workspace.join("native-vendor"),
                    &home,
                    &self.work.join("cargo-scratch"),
                )
                .await?;
            let state = self.work.join("cargo-state");
            fs::create_dir(&state)?;
            self.tools
                .environment
                .insert("CARGO_HOME".into(), state.to_string_lossy().into_owned());
            self.tools.environment.insert(
                "PAKRO_NATIVE_CARGO_CONFIG".into(),
                home.join("config.toml").to_string_lossy().into_owned(),
            );
            self.tools.environment.insert(
                "CARGO_TARGET_DIR".into(),
                source.root.join("target").to_string_lossy().into_owned(),
            );
            if self.tools.environment.contains_key("CC") {
                self.tools.environment.insert(
                    "CARGO_ENCODED_RUSTFLAGS".into(),
                    format!("-C\u{1f}linker={}", self.tools.bin.join("cc").display()),
                );
            }
            self.cargo_prepared = true;
        }

        let prefix = environment.prefix.final_path();
        if self.known_environments.insert(prefix.to_owned()) {
            for entry in environment.inventory.entries() {
                if matches!(entry.kind, TreeInventoryKind::File { .. })
                    && entry.mode & 0o111 != 0
                    && entry.relative.starts_with("bin")
                {
                    let path = prefix.join(&entry.relative);
                    let mut file = fs::File::open(&path)?;
                    let mut head = vec![0u8; 4096];
                    let size = file.read(&mut head)?;
                    let text = String::from_utf8_lossy(&head[..size]);
                    if head[..size].starts_with(b"#!")
                        && (text.lines().next().is_some_and(|line| line.contains("python"))
                            || (text.contains("'''exec'") && text.contains("python")))
                    {
                        self.registered_scripts.insert(
                            path.to_string_lossy().into_owned(),
                            environment.site.to_string_lossy().into_owned(),
                        );
                    }
                }
            }
        }

        let private = self
            .work
            .join(format!("hook-{}", uuid::Uuid::now_v7().simple()));
        fs::create_dir(&private)?;
        for name in ["output", "home", "tmp", "response"] {
            fs::create_dir(private.join(name))?;
        }
        let output = private.join("output");
        let response = private.join("response/result.json");
        let request = self
            .responses
            .join(format!("hook-{}.json", uuid::Uuid::now_v7().simple()));
        let settings = if source.backend.split(':').next() == Some("mesonpy") {
            serde_json::json!({"build-dir": source.root.join("build")})
        } else if self.cargo.is_some()
            && source.backend.split(':').next() == Some("setuptools.build_meta")
        {
            serde_json::json!({"--global-option": ["egg_info", "--egg-base", self.work.join("metadata")]})
        } else {
            serde_json::Value::Null
        };
        fs::write(
            &request,
            serde_json::to_vec(&serde_json::json!({
                "protocol": 2,
                "backend": source.backend,
                "backend_paths": source.backend_paths,
                "dependency_sites": [environment.site],
                "hook": hook,
                "directory": output,
                "metadata_directory": metadata,
                "max_file_bytes": limits.max_file_bytes.min(limits.max_generated_wheel_bytes),
                "console_scripts": self.registered_scripts,
                "native_driver": self.driver,
                "config_settings": settings,
            }))?,
        )?;

        let mut env = self.tools.environment.clone();
        let mut path = vec![self.tools.bin.clone(), prefix.join("bin")];
        if let Some(value) = env.get("PATH") {
            path.extend(std::env::split_paths(value));
        }
        env.insert(
            "PATH".into(),
            std::env::join_paths(path)?.to_string_lossy().into_owned(),
        );
        for (key, value) in [
            ("HOME", private.join("home")),
            ("TMPDIR", private.join("tmp")),
            ("TMP", private.join("tmp")),
            ("TEMP", private.join("tmp")),
        ] {
            env.insert(key.into(), value.to_string_lossy().into_owned());
        }
        env.insert("PYTHONNOUSERSITE".into(), "1".into());
        env.insert(
            "PAKRO_NATIVE_HOOK_REQUEST".into(),
            request.to_string_lossy().into_owned(),
        );

        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|v| !v.is_zero())
            .context("source build deadline expired")?;
        let mut cmd = CmdLineRunner::new(language.entrypoint())
            .args(["-I", "-S", "-B"])
            .arg(&self.driver)
            .arg(&request)
            .arg(&response)
            .current_dir(&source.root)
            .env_clear()
            .with_timeout(remaining);
        for (k, v) in &env {
            cmd = cmd.env(k, v);
        }
        let result = tokio::select! {
            _ = self.context.cancellation_token().cancelled_owned() => eyre::bail!("native source {hook} hook cancelled"),
            res = cmd.output_isolated(limits.max_hook_output_bytes) => res?,
        };
        let reply: worker::WireReply = serde_json::from_slice(&fs::read(&response)?)?;
        if !result.status.success() || !reply.ok {
            let error = reply.error.as_deref().unwrap_or("BackendFailure");
            eyre::bail!(
                "native source {hook} hook failed ({error})\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        Ok(worker::HookReply {
            missing: reply.missing,
            value: reply.value,
            directory: output,
        })
    }
}
