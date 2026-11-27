//! Discover installed native build tools and configure a clean build environment.

use crate::libraries::language::lease::LanguageLease;
pub(crate) use crate::packages::python_environment::model::{
    NativeProgramRecord, NativeToolchainRecord,
};
use crate::programs::OperationContext;
use eyre::{Context, ContextCompat, Result, bail, ensure};
use pakro_util::cmd::CmdLineRunner;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NativeToolRole {
    Cc,
    Cxx,
    Ar,
    Linker,
    Cmake,
    Ninja,
    Meson,
    Cargo,
    Rustc,
    PkgConfig,
    Make,
}

impl NativeToolRole {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Cc => "cc",
            Self::Cxx => "cxx",
            Self::Ar => "ar",
            Self::Linker => "linker",
            Self::Cmake => "cmake",
            Self::Ninja => "ninja",
            Self::Meson => "meson",
            Self::Cargo => "cargo",
            Self::Rustc => "rustc",
            Self::PkgConfig => "pkg_config",
            Self::Make => "make",
        }
    }
}

#[derive(Debug)]
pub(crate) struct FrozenNativeProgram {
    pub(crate) path: PathBuf,
    pub(crate) record: NativeProgramRecord,
    pub(crate) invocation_name: String,
    pub(crate) arguments: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct FrozenNativeToolchain {
    pub(crate) programs: BTreeMap<String, FrozenNativeProgram>,
    pub(crate) environment: BTreeMap<String, String>,
    pub(crate) compiler_arguments: Vec<String>,
    pub(crate) input_bindings: BTreeMap<String, PathBuf>,
    record: NativeToolchainRecord,
}

impl FrozenNativeToolchain {
    pub(crate) fn record(&self) -> &NativeToolchainRecord {
        &self.record
    }

    pub(crate) async fn discover(
        context: &OperationContext,
        language: &LanguageLease,
        required: &[NativeToolRole],
        _expected: Option<&NativeToolchainRecord>,
    ) -> Result<Self> {
        Self::discover_inner(context, Some(language), required).await
    }

    pub(crate) async fn discover_cpython(
        context: &OperationContext,
        required: &[NativeToolRole],
    ) -> Result<Self> {
        ensure!(
            [
                NativeToolRole::Cc,
                NativeToolRole::Cxx,
                NativeToolRole::Ar,
                NativeToolRole::Linker,
                NativeToolRole::Make,
            ]
            .iter()
            .all(|role| required.contains(role)),
            "CPython source builds require cc, cxx, ar, linker and make"
        );
        let mut required = required.to_vec();
        if context.settings().python.build.tools.pkg_config.is_some()
            && !required.contains(&NativeToolRole::PkgConfig)
        {
            required.push(NativeToolRole::PkgConfig);
        }
        Self::discover_inner(context, None, &required).await
    }

    async fn discover_inner(
        context: &OperationContext,
        language: Option<&LanguageLease>,
        required: &[NativeToolRole],
    ) -> Result<Self> {
        context.checkpoint()?;
        let settings = &context.settings().python.build;
        let search = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .collect::<Vec<_>>();
        let cwd = std::env::current_dir().context("native tool discovery needs a current directory")?;
        let mut probe_env = BTreeMap::from([
            (
                "PATH".into(),
                std::env::join_paths(&search)?.to_string_lossy().into_owned(),
            ),
            ("LANG".into(), "C".into()),
            ("LC_ALL".into(), "C".into()),
            ("RUSTUP_AUTO_INSTALL".into(), "0".into()),
        ]);
        for name in [
            "HOME",
            "RUSTUP_HOME",
            "CARGO_HOME",
            "RUSTUP_TOOLCHAIN",
            "DEVELOPER_DIR",
        ] {
            if let Some(value) = std::env::var_os(name) {
                probe_env.insert(name.into(), value.to_string_lossy().into_owned());
            }
        }

        let required = required.iter().copied().collect::<BTreeSet<_>>();
        let mut selected = BTreeMap::<String, (PathBuf, String)>::new();
        if let Some(language) = language {
            selected.insert(
                "python".into(),
                (language.entrypoint().canonicalize()?, "python".into()),
            );
        }

        let mut missing = Vec::new();
        for (role, explicit, names) in [
            (NativeToolRole::Cc, settings.tools.cc.as_ref(), &["cc", "clang", "gcc"][..]),
            (NativeToolRole::Cxx, settings.tools.cxx.as_ref(), &["c++", "clang++", "g++"][..]),
            (NativeToolRole::Ar, settings.tools.ar.as_ref(), &["ar"][..]),
            (NativeToolRole::Linker, settings.tools.linker.as_ref(), &["ld"][..]),
            (NativeToolRole::Cmake, settings.tools.cmake.as_ref(), &["cmake"][..]),
            (NativeToolRole::Ninja, settings.tools.ninja.as_ref(), &["ninja"][..]),
            (NativeToolRole::Meson, settings.tools.meson.as_ref(), &["meson"][..]),
            (NativeToolRole::Cargo, settings.tools.cargo.as_ref(), &["cargo"][..]),
            (NativeToolRole::Rustc, settings.tools.rustc.as_ref(), &["rustc"][..]),
            (NativeToolRole::PkgConfig, settings.tools.pkg_config.as_ref(), &["pkg-config"][..]),
            (NativeToolRole::Make, settings.tools.make.as_ref(), &["make", "gmake"][..]),
        ] {
            if !required.contains(&role) {
                continue;
            }
            let requested = explicit.cloned().or_else(|| {
                names
                    .iter()
                    .find(|name| executable(Path::new(name), &search, &cwd).is_some())
                    .map(|name| PathBuf::from(*name))
            });
            let Some(requested) = requested else {
                missing.push(role.name());
                continue;
            };
            let invocation = requested
                .file_name()
                .context("native tool has no basename")?
                .to_string_lossy()
                .into_owned();
            let Some(mut path) = executable(&requested, &search, &cwd) else {
                missing.push(role.name());
                continue;
            };
            if matches!(role, NativeToolRole::Cargo | NativeToolRole::Rustc) {
                let rustup = executable(Path::new("rustup"), &search, &cwd);
                let proxy = path.file_name().is_some_and(|name| name == "rustup")
                    || rustup.as_ref().is_some_and(|rustup| {
                        let a = std::fs::metadata(&path).ok();
                        let b = std::fs::metadata(rustup).ok();
                        matches!((a, b), (Some(a), Some(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
                    });
                if proxy {
                    let Some(rustup) = rustup else {
                        missing.push(role.name());
                        continue;
                    };
                    let result =
                        probe(context, &rustup, &["which".into(), role.name().into()], &probe_env)
                            .await?;
                    if !result.status.success() {
                        missing.push(role.name());
                        continue;
                    }
                    let resolved = std::str::from_utf8(&result.stdout)?.trim();
                    let Some(actual) = executable(Path::new(resolved), &search, &cwd) else {
                        missing.push(role.name());
                        continue;
                    };
                    path = actual;
                }
            }
            #[cfg(target_os = "macos")]
            if path.starts_with("/usr/bin")
                && matches!(
                    role,
                    NativeToolRole::Cc
                        | NativeToolRole::Cxx
                        | NativeToolRole::Ar
                        | NativeToolRole::Linker
                        | NativeToolRole::Make
                )
            {
                if let Some(xcrun) = executable(Path::new("/usr/bin/xcrun"), &search, &cwd) {
                    let name = match role {
                        NativeToolRole::Cxx => "clang++",
                        NativeToolRole::Cc => "clang",
                        NativeToolRole::Make => "gnumake",
                        NativeToolRole::Linker => "ld",
                        _ => role.name(),
                    };
                    let output =
                        probe(context, &xcrun, &["--find".into(), name.into()], &probe_env).await?;
                    if output.status.success()
                        && let Ok(resolved) = std::str::from_utf8(&output.stdout)
                        && let Some(actual) = executable(Path::new(resolved.trim()), &search, &cwd)
                    {
                        path = actual;
                    }
                }
            }
            selected.insert(role.name().into(), (path, invocation));
        }
        ensure!(
            missing.is_empty(),
            "missing installed native build tools: {}; install them or set settings.python.build.tools",
            missing.join(", ")
        );

        let mut compiler_arguments = Vec::new();
        let mut input_bindings = BTreeMap::new();
        let mut environment = BTreeMap::from([
            ("LANG".into(), "C".into()),
            ("LC_ALL".into(), "C".into()),
            ("TZ".into(), "UTC".into()),
            ("SOURCE_DATE_EPOCH".into(), "315532800".into()),
            ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
            ("CARGO_NET_OFFLINE".into(), "true".into()),
            ("OPENSSL_CONF".into(), "/dev/null".into()),
            ("CCACHE_DISABLE".into(), "1".into()),
        ]);
        #[cfg(target_os = "macos")]
        if required.contains(&NativeToolRole::Cargo) {
            environment.insert("CURL_SSL_BACKEND".into(), "Secure-Transport".into());
            environment.insert("CARGO_PROFILE_RELEASE_STRIP".into(), "none".into());
        }

        let native_c = required.contains(&NativeToolRole::Cc) || required.contains(&NativeToolRole::Cxx);
        let sdk = if !native_c {
            None
        } else if let Some(path) = &settings.sdk {
            Some(path.canonicalize().context("configured SDK is unavailable")?)
        } else {
            #[cfg(target_os = "macos")]
            {
                let xcrun = executable(Path::new("/usr/bin/xcrun"), &search, &cwd)
                    .context("native Apple builds need installed xcrun and SDK")?;
                let output = probe(context, &xcrun, &["--show-sdk-path".into()], &probe_env).await?;
                ensure!(output.status.success(), "no native Apple SDK is installed");
                Some(Path::new(std::str::from_utf8(&output.stdout)?.trim()).canonicalize()?)
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        };

        if let Some(sdk) = sdk {
            ensure!(sdk.is_dir(), "SDK is not a directory");
            environment.insert("SDKROOT".into(), sdk.to_string_lossy().into_owned());
            #[cfg(target_os = "macos")]
            compiler_arguments.extend(["-isysroot".into(), sdk.to_string_lossy().into_owned()]);
            #[cfg(target_os = "linux")]
            {
                let mut pkgconfig = vec![sdk.join("lib/pkgconfig"), sdk.join("share/pkgconfig")];
                for (directory, flag) in [("include", "-I"), ("lib", "-L")] {
                    if sdk.join(directory).is_dir() {
                        compiler_arguments.push(format!("{flag}{}", sdk.join(directory).display()));
                    }
                }
                let pkgconfig = pkgconfig.into_iter().filter(|p| p.is_dir()).collect::<Vec<_>>();
                if !pkgconfig.is_empty() {
                    environment.insert(
                        "PKG_CONFIG_PATH".into(),
                        std::env::join_paths(pkgconfig.iter())?
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
            input_bindings.insert("sdk".into(), sdk);
        }

        let native_platform = format!(
            "{}-{}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            if cfg!(target_os = "linux") {
                if cfg!(target_env = "musl") {
                    "musl"
                } else {
                    "gnu"
                }
            } else {
                "none"
            }
        );

        if native_c
            && let Some(path) = &settings.sysroot
        {
            let sysroot = path.canonicalize().context("configured sysroot is unavailable")?;
            ensure!(sysroot.is_dir(), "compiler sysroot is not a directory");
            environment.insert("SYSROOT".into(), sysroot.to_string_lossy().into_owned());
            compiler_arguments.push(format!("--sysroot={}", sysroot.display()));
            input_bindings.insert("sysroot".into(), sysroot);
        }

        let mut programs = BTreeMap::new();
        for (role, (path, invocation)) in selected {
            context.checkpoint()?;
            let version = if role == "python" {
                let language = language.context("Python discovery has no held language")?;
                format!(
                    "{} {}",
                    language.descriptor().markers.implementation_name,
                    language.descriptor().language_version.full_version()
                )
            } else {
                let args = if cfg!(target_os = "macos") && role == "linker" {
                    vec!["-v".into()]
                } else {
                    vec!["--version".into()]
                };
                probe(context, &path, &args, &probe_env)
                    .await
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| {
                        let text = if o.stdout.is_empty() { o.stderr } else { o.stdout };
                        String::from_utf8(text)
                            .ok()?
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .map(normalized_program_version)
                    })
                    .unwrap_or_else(|| "installed".into())
            };
            let sha256: [u8; 32] = Sha256::digest(format!("{role}:{version}").as_bytes()).into();
            let arguments = if role == "cxx"
                && invocation.ends_with("++")
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("clang"))
            {
                vec!["--driver-mode=g++".into()]
            } else {
                Vec::new()
            };
            let record = NativeProgramRecord {
                role: role.clone(),
                sha256,
                version,
            };
            programs.insert(
                role,
                FrozenNativeProgram {
                    path,
                    record,
                    invocation_name: invocation,
                    arguments,
                },
            );
        }

        for (role, key) in [
            ("python", "PYTHON"),
            ("cc", "CC"),
            ("cxx", "CXX"),
            ("ar", "AR"),
            ("linker", "LD"),
            ("cargo", "CARGO"),
            ("rustc", "RUSTC"),
            ("pkg_config", "PKG_CONFIG"),
            ("make", "MAKE"),
        ] {
            if let Some(program) = programs.get(role) {
                let mut value = program.path.to_string_lossy().into_owned();
                if matches!(role, "cc" | "cxx") {
                    value = std::iter::once(value.as_str())
                        .chain(
                            program
                                .arguments
                                .iter()
                                .chain(&compiler_arguments)
                                .map(String::as_str),
                        )
                        .map(|word| {
                            if word
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"/_-.+=:".contains(&b))
                            {
                                word.to_owned()
                            } else {
                                format!("'{}'", word.replace('\'', "'\\''"))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                }
                environment.insert(key.into(), value);
            }
        }

        let mut paths = Vec::new();
        let mut seen = BTreeSet::new();
        for role in [
            "python",
            "cc",
            "cxx",
            "ar",
            "linker",
            "cmake",
            "ninja",
            "meson",
            "cargo",
            "rustc",
            "pkg_config",
            "make",
        ]
        .into_iter()
        .chain(programs.keys().map(String::as_str))
        {
            if let Some(path) = programs.get(role).and_then(|p| p.path.parent())
                && seen.insert(path.to_owned())
            {
                paths.push(path.to_owned());
            }
        }
        for p in &search {
            if seen.insert(p.clone()) {
                paths.push(p.clone());
            }
        }
        environment.insert(
            "PATH".into(),
            std::env::join_paths(paths.iter())?
                .to_string_lossy()
                .into_owned(),
        );

        let record = NativeToolchainRecord {
            schema: 1,
            platform: native_platform,
            programs: programs.values().map(|p| p.record.clone()).collect(),
            sdk_roots: Vec::new(),
            configuration: BTreeMap::new(),
        };

        Ok(Self {
            programs,
            environment,
            compiler_arguments,
            input_bindings,
            record,
        })
    }
}

fn normalized_program_version(line: &str) -> String {
    line.split_whitespace()
        .map(|word| {
            let local_path = word.split(|ch| "\"'=,[]{}();".contains(ch)).any(|token| {
                let bytes = token.as_bytes();
                token.starts_with('/')
                    || ["-I", "-L", "-isystem", "-isysroot"]
                        .iter()
                        .any(|flag| token.strip_prefix(flag).is_some_and(|rest| rest.starts_with('/')))
                    || (bytes.len() >= 3
                        && bytes[0].is_ascii_alphabetic()
                        && bytes[1] == b':'
                        && matches!(bytes[2], b'/' | b'\\'))
            });
            if local_path { "@path" } else { word }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn executable(path: &Path, search: &[PathBuf], cwd: &Path) -> Option<PathBuf> {
    let candidates = if path.components().count() == 1 && !path.is_absolute() {
        search.iter().map(|root| root.join(path)).collect::<Vec<_>>()
    } else {
        vec![if path.is_absolute() {
            path.to_owned()
        } else {
            cwd.join(path)
        }]
    };
    candidates.into_iter().find_map(|path| {
        let path = path.canonicalize().ok()?;
        let metadata = path.metadata().ok()?;
        (metadata.is_file() && metadata.mode() & 0o111 != 0).then_some(path)
    })
}

async fn probe(
    context: &OperationContext,
    program: &Path,
    arguments: &[String],
    environment: &BTreeMap<String, String>,
) -> Result<std::process::Output> {
    let remaining = context
        .policy()
        .deadline
        .checked_duration_since(std::time::Instant::now())
        .context("native tool discovery deadline expired")?;
    let mut command = CmdLineRunner::new(program)
        .args(arguments)
        .env_clear()
        .with_timeout(remaining);
    for (name, value) in environment {
        command = command.env(name, value);
    }
    tokio::select! {
        _ = context.cancellation_token().cancelled_owned() => bail!("native tool discovery cancelled"),
        result = command.output_isolated(64 * 1024) => result.context("installed native tool discovery failed"),
    }
}
