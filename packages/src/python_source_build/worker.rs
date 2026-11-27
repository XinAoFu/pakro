//! Direct PEP 517 Python build hook runner (no OS sandbox, no 25ms polling loop).

use super::*;
use eyre::{Context, ContextCompat, ensure};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WireReply {
    pub(super) ok: bool,
    #[serde(default)]
    pub(super) missing: bool,
    #[serde(default)]
    pub(super) value: serde_json::Value,
    #[serde(default)]
    pub(super) error: Option<String>,
}

pub(super) struct HookReply {
    pub missing: bool,
    pub value: serde_json::Value,
    pub directory: PathBuf,
}

#[derive(Serialize)]
struct Request<'a> {
    protocol: u32,
    backend: &'a str,
    backend_paths: &'a [PathBuf],
    dependency_sites: [&'a Path; 1],
    hook: &'a str,
    directory: &'a Path,
    metadata_directory: Option<&'a Path>,
    max_file_bytes: u64,
}

pub(super) async fn run(
    language: &LanguageLease,
    source: &ExtractedSource,
    environment: &BuildEnvironment,
    hook: &str,
    metadata: Option<&Path>,
    deadline: Instant,
    limits: SourceBuildLimits,
) -> Result<HookReply> {
    use pakro_util::cmd::CmdLineRunner;
    ensure!(
        matches!(
            hook,
            "get_requires_for_build_wheel" | "prepare_metadata_for_build_wheel" | "build_wheel"
        ),
        "source build hook is unknown"
    );
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|value| !value.is_zero())
        .context("source build deadline expired")?;
    let workspace = source.workspace.path();
    let driver = workspace.join("hook.py");
    if !driver.exists() {
        fs::write(&driver, include_bytes!("hook.py"))?;
    }
    let private = workspace.join(format!("hook-{}", uuid::Uuid::now_v7().simple()));
    fs::create_dir(&private)?;
    let output_directory = private.join("output");
    let temporary = private.join("tmp");
    let home = private.join("home");
    let responses = private.join("response");
    for directory in [&output_directory, &temporary, &home, &responses] {
        fs::create_dir(directory)?;
    }
    let request = private.join("request.json");
    let response = responses.join("result.json");
    fs::write(
        &request,
        serde_json::to_vec(&Request {
            protocol: 1,
            backend: &source.backend,
            backend_paths: &source.backend_paths,
            dependency_sites: [environment.site.as_path()],
            hook,
            directory: &output_directory,
            metadata_directory: metadata,
            max_file_bytes: limits.max_file_bytes.min(limits.max_generated_wheel_bytes),
        })?,
    )?;
    let executable = language
        .entrypoint()
        .canonicalize()
        .context("fixed source build interpreter is unavailable")?;
    let output = CmdLineRunner::new(&executable)
        .args(["-I", "-S", "-B"])
        .arg(&driver)
        .arg(&request)
        .arg(&response)
        .current_dir(&source.root)
        .env_clear()
        .env("PATH", environment.prefix.final_path().join("bin"))
        .env("HOME", &home)
        .env("TMPDIR", &temporary)
        .env("TMP", &temporary)
        .env("TEMP", &temporary)
        .env("LANG", "C.UTF-8")
        .env("LC_ALL", "C.UTF-8")
        .env("SOURCE_DATE_EPOCH", "315532800")
        .with_timeout(remaining)
        .output_isolated(limits.max_hook_output_bytes)
        .await
        .context("source build backend failed")?;
    let reply: WireReply = serde_json::from_slice(
        &fs::read(&response).context("source backend returned no hook response")?,
    )
    .context("source backend response protocol is invalid")?;
    if !output.status.success() || !reply.ok {
        let kind = reply.error.as_deref().unwrap_or("BackendFailure");
        eyre::bail!(
            "source {hook} hook failed ({kind}):\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(HookReply {
        missing: reply.missing,
        value: reply.value,
        directory: output_directory,
    })
}
