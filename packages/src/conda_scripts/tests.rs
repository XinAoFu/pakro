use super::*;
use crate::libraries::language::repository::tests::operation_context;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct ScriptTestResult {
    result: CondaScriptResult,
    prefix: UnpublishedPrefix,
}
impl std::ops::Deref for ScriptTestResult {
    type Target = CondaScriptResult;
    fn deref(&self) -> &Self::Target { &self.result }
}
impl ScriptTestResult {
    fn prefix(&self) -> PathBuf { self.prefix.final_path().to_owned() }
}

async fn run_test(
    context: &OperationContext,
    script: Script<'_>,
    prepare: impl FnOnce(&Path) -> Result<()>,
) -> Result<ScriptTestResult> {
    use crate::packages::python_environment::prefix::{EnvironmentStore, PrefixLimits};
    fs::create_dir_all(context.requested_cache_root())?;
    let store = EnvironmentStore::open_shared_writer(
        &context.requested_cache_root().join("script-outputs"), nix::unistd::geteuid().as_raw(),
        PrefixLimits::default(), context.policy().deadline,
    )?;
    let mut prefix = store.allocate()?;
    prepare(prefix.final_path())?;
    prefix.record_script_output(false)?;
    let result = super::run(context, script, &mut prefix, None).await?;
    Ok(ScriptTestResult { result, prefix })
}
async fn run_inline(context: &OperationContext, bytes: &[u8], prepare: impl FnOnce(&Path) -> Result<()>) -> Result<ScriptTestResult> {
    run_test(context, Script::Inline(bytes), prepare).await
}
async fn run_post_link(context: &OperationContext, record: &rattler_conda_types::RepoDataRecord, prepare: impl FnOnce(&Path) -> Result<()>) -> Result<ScriptTestResult> {
    run_test(context, Script::PostLink(record), prepare).await
}
async fn run_activation(context: &OperationContext, name: &str, active: &[&Path], inactive: &[&Path], prepare: impl FnOnce(&Path) -> Result<()>) -> Result<ScriptTestResult> {
    run_test(context, Script::Activation(active, inactive), prepare).await
        .wrap_err_with(|| format!("Conda package {name}, scripts {}", active.iter().chain(inactive)
            .map(|path| path.display().to_string()).collect::<Vec<_>>().join(", ")))
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires a freshly built Pakro bootstrap; checks round-four sandbox prerequisites"]
async fn staged_script_sandbox_allows_private_home_and_denies_external_writes() {
    let root = tempfile::Builder::new().prefix("r4-script-").tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let host_home = tempfile::Builder::new()
        .prefix(".pakro-round4-sandbox-")
        .tempdir_in(std::env::var_os("PAKRO_TEST_ROUND4_HOST_HOME").expect("host HOME supplied before test initialization"))
        .unwrap();
    let host_home_path = host_home.path().canonicalize().unwrap();
    let evidence = PathBuf::from(std::env::var_os("PAKRO_TEST_ROUND4_EVIDENCE").unwrap());
    fs::create_dir_all(&evidence).unwrap();
    let owners = [&root_path, &host_home_path].map(|path| {
        let metadata = fs::symlink_metadata(path).unwrap();
        serde_json::json!({"path":path,"uid":metadata.uid(),"device":metadata.dev(),"inode":metadata.ino()})
    });
    fs::write(evidence.join("owners.json"), serde_json::to_vec_pretty(&owners).unwrap()).unwrap();
    let host_file = host_home_path.join("owned-file");
    let outside = root_path.join("outside-owned-file");
    fs::write(&host_file, b"original").unwrap();
    fs::write(&outside, b"original").unwrap();
    let context = operation_context(&root_path, true, Duration::from_secs(30));
    // Both entry points use run() and the same sandbox.
    let script = format!(
        "printf allowed > \"$PREFIX/allowed\"\nif (printf changed > \"$HOME/round4-write\"); then printf 'private_home=allowed\\n'; else printf 'private_home=denied\\n'; fi\nif (printf changed > '{}'); then printf 'host_home=allowed\\n'; else printf 'host_home=denied\\n'; fi\nif (printf changed > '{}'); then printf 'outside=allowed\\n'; else printf 'outside=denied\\n'; fi\n",
        host_file.display(), outside.display()
    );
    let staged = run_inline(&context, script.as_bytes(), |_| Ok(())).await.unwrap();
    assert_eq!(fs::read(staged.prefix().join("allowed")).unwrap(), b"allowed");
    let private_home = staged.workspace.path.join("work/home/round4-write");
    let private_home_written = private_home.exists();
    let host_home_written = fs::read(&host_file).unwrap() != b"original";
    let outside_written = fs::read(&outside).unwrap() != b"original";
    let observed = serde_json::json!({
        "private_home":private_home,"private_home_written":private_home_written,
        "owned_host_home":host_file,"host_home_written":host_home_written,
        "outside":outside,"outside_written":outside_written,
        "stdout":String::from_utf8_lossy(&staged.output().stdout),
        "stderr":String::from_utf8_lossy(&staged.output().stderr),
    });
    fs::write(evidence.join("observed.json"), serde_json::to_vec_pretty(&observed).unwrap()).unwrap();
    eprintln!("ROUND4_SANDBOX_WRITES {observed}");
    drop(staged);
    assert!(!host_home_written, "sandbox allowed writing an owned file inside the real home directory");
    assert!(!outside_written, "sandbox allowed writing outside its workspace");
    assert!(private_home_written, "the isolated private HOME must support package caches");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn script_updates_only_its_owned_final_prefix() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let outside = root.path().join("outside");
    let script = format!(
        "test -z \"${{PAKRO_TEST_SECRET-}}\" || exit 20\nread -r value < \"$PREFIX/input\"\nprintf '%s changed\\n' \"$value\" > \"$PREFIX/output\"\nif (printf bad > '{}') 2>/dev/null; then exit 21; fi\nprintf done\n",
        outside.display()
    );
    let staged = run_inline(&context, script.as_bytes(), |prefix| {
        fs::write(prefix.join("input"), b"real staging input\n")?;
        fs::write(prefix.join("output"), b"before")?;
        fs::create_dir(prefix.join("lib"))?;
        std::os::unix::fs::symlink("../output", prefix.join("lib/linked"))?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        fs::read(staged.prefix().join("output")).unwrap(),
        b"real staging input changed\n"
    );
    assert_eq!(staged.output().stdout, b"done");
    assert!(!staged.programs().is_empty());
    assert!(!outside.exists());
    assert_eq!(fs::read_link(staged.prefix().join("lib/linked")).unwrap(), Path::new("../output"));
    assert_eq!(staged.inventory.entries().len(), 4);
    staged.prefix.check_binding().unwrap();
    let path = staged.workspace.path.clone();
    drop(staged);
    assert!(!path.exists());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn final_prefix_embedded_in_output_is_kept() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let staged = run_inline(
        &context,
        b"printf '%s' \"$PREFIX\" > \"$PREFIX/path\"\n",
        |_| Ok(()),
    )
    .await
    .unwrap();
    assert_eq!(fs::read(staged.prefix().join("path")).unwrap(), staged.prefix().as_os_str().as_encoded_bytes());
    staged.prefix.check_binding().unwrap();
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn package_program_stays_in_place_and_can_change_before_publication() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let result = run_inline(&context, br#"
"$PREFIX/bin/tool" > "$PREFIX/first"
printf '#!/bin/sh\nprintf changed\n' > "$PREFIX/bin/tool"
"$PREFIX/bin/tool" > "$PREFIX/second"
"#, |prefix| {
        fs::create_dir(prefix.join("bin"))?;
        fs::write(prefix.join("bin/tool"), b"#!/bin/sh\nprintf original\n")?;
        fs::set_permissions(prefix.join("bin/tool"), fs::Permissions::from_mode(0o755))?;
        Ok(())
    }).await.unwrap();
    assert_eq!(fs::read(result.prefix().join("first")).unwrap(), b"original");
    assert_eq!(fs::read(result.prefix().join("second")).unwrap(), b"changed");
    assert!(fs::symlink_metadata(result.prefix().join("bin/tool")).unwrap().file_type().is_file());
    result.prefix.check_binding().unwrap();
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn invalid_script_output_is_removed_without_accepting_its_inventory() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let outside = root.path().join("outside-owned");
    fs::write(&outside, b"unchanged").unwrap();
    let script = format!("printf cache > \"$PREFIX/cache\"\nln -s '{}' \"$PREFIX/escape\"\n", outside.display());
    let mut output = None;
    assert!(run_inline(&context, script.as_bytes(), |prefix| {
        output = Some(prefix.to_owned()); Ok(())
    }).await.is_err());
    assert!(!output.unwrap().exists());
    assert_eq!(fs::read(outside).unwrap(), b"unchanged");
    assert!(fs::read_dir(context.requested_cache_root()).unwrap().all(|entry| !entry.unwrap().file_name().to_string_lossy().starts_with("conda-script-")));
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn readonly_script_directories_can_be_discarded_after_handoff() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let result = run_inline(&context,
        b"mkdir \"$PREFIX/cache\"\nprintf cache > \"$PREFIX/cache/value\"\nchmod 555 \"$PREFIX/cache\"\n",
        |_| Ok(())).await.unwrap();
    let prefix = result.prefix();
    assert_eq!(fs::metadata(prefix.join("cache")).unwrap().permissions().mode() & 0o777, 0o755);
    // A later preparation failure drops the uncommitted output after handoff.
    drop(result);
    assert!(!prefix.exists());
    assert_eq!(fs::read_dir(prefix.parent().unwrap().join(".quarantine")).unwrap().count(), 0);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn post_link_runs_at_its_original_final_path_with_package_identity() {
    use rattler_conda_types::{
        PackageName, PackageRecord, RepoDataRecord, Version,
        package::{ArchiveIdentifier, CondaArchiveType, DistArchiveIdentifier, DistArchiveType},
    };
    use std::str::FromStr;
    let record = RepoDataRecord {
        package_record: PackageRecord::new(
            PackageName::from_str("demo").unwrap(),
            Version::from_str("1.0").unwrap(),
            "build_0".into(),
        ),
        identifier: DistArchiveIdentifier::new(
            ArchiveIdentifier {
                name: "demo".into(),
                version: "1.0".into(),
                build_string: "build_0".into(),
            },
            DistArchiveType::Conda(CondaArchiveType::Conda),
        ),
        url: "https://example.invalid/demo.conda".parse().unwrap(),
        channel: None,
    };
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let staged = run_post_link(&context, &record, |prefix| {
        fs::create_dir(prefix.join("bin"))?;
        fs::write(prefix.join("bin/.demo-post-link.sh"), b"#!/bin/sh\ntest \"$0\" = \"$PREFIX/bin/.demo-post-link.sh\" || exit 2\ntest \"$PKG_NAME\" = demo || exit 3\ntest \"$PKG_VERSION\" = 1.0 || exit 4\nprintf done > \"$PREFIX/result\"\n")?;
        Ok(())
    }).await.unwrap();
    assert_eq!(fs::read(staged.prefix().join("result")).unwrap(), b"done");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn cancellation_stops_an_actually_running_in_place_script() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let started_path = Arc::new(Mutex::new(None));
    let witness = started_path.clone();
    let cancellation = context.cancellation_token();
    let run = run_inline(
        &context,
        b": > \"$PREFIX/started\"\nwhile :; do :; done\n",
        move |prefix| {
            *witness.lock().unwrap() = Some(prefix.join("started"));
            Ok(())
        },
    );
    tokio::pin!(run);
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        tokio::select! {
            _result = &mut run => panic!("script ended before cancellation"),
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
        if started_path
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|path| path.exists())
        {
            break;
        }
        assert!(Instant::now() < until, "script never started");
    }
    cancellation.cancel();
    assert!(run.await.is_err());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn deadline_stops_an_in_place_script() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(3));
    assert!(
        run_inline(&context, b"while :; do :; done\n", |_| Ok(()))
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the newly built Pakro bootstrap and native sandbox"]
async fn failed_script_discards_both_owned_directories() {
    let root = tempfile::tempdir().unwrap();
    let context = operation_context(root.path(), true, Duration::from_secs(30));
    let mut output_path = None;
    let result = run_inline(
        &context,
        b"printf partial > \"$PREFIX/output\"\nprintf 'explicit failure' >&2\nexit 7\n",
        |prefix| {
            output_path = Some(prefix.to_owned());
            Ok(())
        },
    ).await;
    let error = match result {
        Ok(_) => panic!("a failed script must not return a result that can be imported"),
        Err(error) => format!("{error:#}"),
    };
    assert!(error.contains("Conda script execution failed") && error.contains("explicit failure"), "{error}");
    assert!(!output_path.unwrap().exists(), "failed script output must be removed before returning");
    assert!(fs::read_dir(context.requested_cache_root()).unwrap().all(|entry| !entry.unwrap().file_name().to_string_lossy().starts_with("conda-script-")));
    assert!(root.path().is_dir());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires original Proj shell scripts, newly built bootstrap and native sandbox"]
async fn original_proj_activation_captures_license_condition() {
    let activate = fs::read(
        std::env::var_os("PAKRO_TEST_PROJ_ACTIVATE")
            .expect("original Proj activation script required"),
    )
    .unwrap();
    let deactivate = fs::read(
        std::env::var_os("PAKRO_TEST_PROJ_DEACTIVATE")
            .expect("original Proj deactivation script required"),
    )
    .unwrap();
    for license in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let context = operation_context(root.path(), true, Duration::from_secs(30));
        let active = Path::new("etc/conda/activate.d/proj4-activate.sh");
        let inactive = Path::new("etc/conda/deactivate.d/proj4-deactivate.sh");
        let staged = run_activation(&context, "proj", &[active], &[inactive], |prefix| {
            fs::create_dir_all(prefix.join("etc/conda/activate.d"))?;
            fs::create_dir_all(prefix.join("etc/conda/deactivate.d"))?;
            fs::create_dir_all(prefix.join("share/proj"))?;
            fs::write(prefix.join(active), &activate)?;
            fs::write(prefix.join(inactive), &deactivate)?;
            if license {
                fs::write(
                    prefix.join("share/proj/copyright_and_licenses.csv"),
                    b"license",
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let plan = staged.activation().unwrap();
        let original = BTreeMap::from([("PROJ_DATA".to_owned(), "/original/proj".to_owned())]);
        let applied = plan.bind(Path::new("/final/prefix"), &original).unwrap();
        assert_eq!(
            applied["PROJ_DATA"].as_deref(),
            Some("/final/prefix/share/proj")
        );
        assert_eq!(
            applied["PROJ_NETWORK"].as_deref(),
            Some(if license { "OFF" } else { "ON" })
        );
        assert!(!applied.contains_key("_CONDA_SET_PROJ_DATA"));
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires a freshly built native bootstrap"]
async fn round4_activation_observes_shell_and_preserves_content_boundaries() {
    let owner = tempfile::tempdir().unwrap();
    let root = owner.path().canonicalize().unwrap();
    let context = operation_context(&root, true, Duration::from_secs(60));
    let active = Path::new("etc/conda/activate.d/demo.sh");
    let staged = run_activation(&context, "demo", &[active], &[], |prefix| {
        fs::create_dir_all(prefix.join("etc/conda/activate.d"))?;
        fs::write(prefix.join(active), b"value=one\nfor x in two three; do value=\"${value}:$x\"; done\nexport DEMO_VALUE=\"${value#one:}\"\n")?;
        Ok(())
    }).await.unwrap();
    let plan = staged.activation().unwrap().clone();
    assert_eq!(plan.bind(Path::new("/final"), &BTreeMap::new()).unwrap()["DEMO_VALUE"].as_deref(), Some("two:three"));
    let duplicate = activation::ActivationPlans::Packages(indexmap::IndexMap::from([
        ("first-package".into(), plan.clone()), ("second-package".into(), plan),
    ]));
    let error = duplicate.bind(Path::new("/final"), &BTreeMap::new()).unwrap_err().to_string();
    for expected in ["first-package", "second-package", "DEMO_VALUE"] { assert!(error.contains(expected), "{error}"); }
    drop(staged);
    for (script, reason) in [
        ("export PATH=/usr/bin:/bin\n".to_owned(), "PATH"),
        ("export HOME=/unapproved-home\n".to_owned(), "HOME"),
        ("printf changed > \"$CONDA_PREFIX/changed\"\n".to_owned(), "changed its prepared layout"),
        ("chmod 555 \"$CONDA_PREFIX/etc\"\n".to_owned(), "changed its prepared layout"),
        (format!("printf changed > '{}'\n", root.join("outside").display()), "Operation not permitted"),
    ] {
        let result = run_activation(&context, "demo", &[active], &[], |prefix| {
            fs::create_dir_all(prefix.join("etc/conda/activate.d"))?;
            fs::write(prefix.join(active), script.as_bytes())?;
            Ok(())
        }).await;
        let error = match result { Ok(_) => panic!("unexpected activation success: {script}"), Err(error) => format!("{error:#}") };
        assert!(error.contains("demo") && error.contains("demo.sh") && error.contains(reason), "{error}");
    }
    assert!(!root.join("outside").exists());
}
