use super::*;
use crate::libraries::language::repository::tests::{
    archive, install_spec, operation_context, prepare,
};
use crate::libraries::package::layouts::{prepare_layout, tests::wheel};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const RACE_CHILD: &str = "libraries::reclaim::tests::p4_reclaim_competing_child";
fn context(stage: &Path) -> OperationContext {
    operation_context(stage, true, Duration::from_secs(30))
}
async fn fixture(stage: &Path) -> (OperationContext, Vec<Vec<ReclaimId>>, PathBuf) {
    std::fs::write(
        stage.join(".reclaim-test-owner"),
        b"pakro-owned-reclaim-fixture-v1",
    )
    .unwrap();
    let context = context(stage);
    let bytes = archive("3.15.0");
    let language = prepare(&install_spec(&bytes), &context, &bytes)
        .await
        .unwrap();
    let language_id = ReclaimId::Language(language.key().fingerprint());
    let source = wheel(
        &context,
        &language,
        "demo",
        [171; 32],
        vec![],
        vec![("demo.py", b"VALUE=1\n")],
        None,
    );
    let layout = prepare_layout(&context, &language, [172; 32], vec![source]).unwrap();
    let path = layout.packages()[0].root().to_owned();
    let groups = vec![
        vec![
            ReclaimId::Layout(layout.key()),
            ReclaimId::Package([171; 32]),
        ],
        vec![language_id],
    ];
    drop(layout);
    drop(language);
    (context, groups, path)
}

#[tokio::test(flavor = "current_thread")]
async fn p6_reclaim_parent_index_is_local_and_keeps_actual_directory_checks() {
    let owner = tempfile::tempdir().unwrap();
    let stage = owner.path().canonicalize().unwrap();
    let (context, groups, package_path) = fixture(&stage).await;
    let result = execute(&context, ReclaimMode::Prune, &groups, false).unwrap();
    assert!(result.complete, "{result:?}");
    assert!(!package_path.exists());
}

#[test]
#[ignore = "invoked only by the owning two-process maintenance parent"]
fn p4_reclaim_competing_child() {
    let stage =
        PathBuf::from(std::env::var_os("PAKRO_RECLAIM_TEST_ROOT").expect("owned fixture root"));
    assert_eq!(stage.canonicalize().unwrap(), stage);
    assert_eq!(
        std::fs::read(stage.join(".reclaim-test-owner")).unwrap(),
        b"pakro-owned-reclaim-fixture-v1"
    );
    let groups: Vec<Vec<ReclaimId>> =
        serde_json::from_str(&std::env::var("PAKRO_RECLAIM_TEST_GROUPS").unwrap()).unwrap();
    let result = execute(&context(&stage), ReclaimMode::Prune, &groups, false).unwrap();
    if std::env::var("PAKRO_RECLAIM_TEST_ROLE").unwrap() == "first" {
        assert!(result.complete, "{result:?}");
        assert!(
            result
                .entries
                .iter()
                .all(|row| row.status == ReclaimStatus::Removed)
        );
    } else {
        assert!(
            !result.complete,
            "{result:?}"
        );
        assert!(
            result
                .entries
                .iter()
                .all(|row| row.status == ReclaimStatus::Busy),
            "{result:?}"
        );
        assert!(
            pending(&context(&stage)).unwrap().is_empty(),
            "the competing request must not create deletion markers"
        );
    }
}

#[tokio::test]
async fn p4_two_independent_reclaims_do_not_create_mutually_protecting_operations() {
    let owner = tempfile::tempdir().unwrap();
    let stage = owner.path().canonicalize().unwrap();
    let (context, groups, path) = fixture(&stage).await;
    drop(
        crate::libraries::project::repository::ProjectRepository::open_reclaim_journal_writer(
            &context,
        )
        .unwrap(),
    );
    let command = |role: &str| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", RACE_CHILD, "--ignored", "--nocapture"])
            .env("PAKRO_RECLAIM_TEST_ROOT", &stage)
            .env(
                "PAKRO_RECLAIM_TEST_GROUPS",
                serde_json::to_string(&groups).unwrap(),
            )
            .env("PAKRO_RECLAIM_TEST_ROLE", role);
        command
    };
    let mut first = command("first")
        .env("PAKRO_TEST_RECLAIM_HOLD_GATE", &stage)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !stage.join("coordinator-held").exists() {
        if let Some(status) = first.try_wait().unwrap() {
            panic!("first collector exited before coordination: {status}")
        }
        if std::time::Instant::now() >= deadline {
            first.kill().unwrap();
            first.wait().unwrap();
            panic!("first collector did not reach its owned coordination barrier")
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let second = command("second").output().unwrap();
    std::fs::write(
        stage.join("coordinator-release"),
        b"continue original collector",
    )
    .unwrap();
    let first = first.wait_with_output().unwrap();
    assert!(
        second.status.success(),
        "second:\n{}\n{}",
        String::from_utf8_lossy(&second.stdout),
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(
        first.status.success(),
        "first:\n{}\n{}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(!path.exists());
    assert!(pending(&context).unwrap().is_empty());
}

#[tokio::test]
async fn p4_readonly_store_upgrade_preserves_the_original_physical_library() {
    for replacement in 0..3 {
        let owner = tempfile::tempdir().unwrap();
        let stage = owner.path().canonicalize().unwrap();
        let (context, _, _) = fixture(&stage).await;
        let id = ReclaimId::Package([171; 32]);
        let mut stores = super::object::Stores::new();
        let original = super::object::store(&context, &mut stores, id, false).unwrap();
        assert!(original.writer().is_err());
        let root_identity = super::object::pair(&original.root).unwrap();
        let build_identity = super::object::pair(&original.build).unwrap();
        if replacement == 0 {
            let upgraded = super::object::store(&context, &mut stores, id, true).unwrap();
            assert!(!upgraded.writer().unwrap().initialized_here());
            assert_eq!(super::object::pair(&upgraded.root).unwrap(), root_identity);
            assert_eq!(
                super::object::pair(&upgraded.build).unwrap(),
                build_identity
            );
            original.check().unwrap();
            upgraded.check().unwrap();
            assert!(std::sync::Arc::ptr_eq(
                &upgraded,
                &super::object::store(&context, &mut stores, id, false).unwrap()
            ));
            continue;
        }
        let root = context.requested_data_root().join("packages");
        std::fs::rename(&root, stage.join("original-packages")).unwrap();
        if replacement == 1 {
            let error = match super::object::store(&context, &mut stores, id, true) {
                Ok(_) => panic!("a missing original library cannot acquire a writer"),
                Err(error) => error,
            };
            assert_eq!(
                super::object::failure_status(&error),
                ReclaimStatus::Unknown
            );
            assert!(!root.exists());
        } else {
            let foreign = pakro_store::control::StoreWriter::open_writer(
                &root,
                super::object::uid(),
                Default::default(),
                context.policy().deadline,
            )
            .unwrap();
            std::fs::write(
                root.join("foreign-sentinel"),
                b"keep this separate physical library",
            )
            .unwrap();
            let marker = std::fs::read(root.join(".control/.identity")).unwrap();
            let foreign_identity = super::object::pair(foreign.root_handle()).unwrap();
            let error = match super::object::store(&context, &mut stores, id, true) {
                Ok(_) => {
                    panic!("a replacement library cannot upgrade the original read capability")
                }
                Err(error) => error,
            };
            assert_eq!(
                super::object::failure_status(&error),
                ReclaimStatus::Unknown
            );
            assert_eq!(
                super::object::pair(foreign.root_handle()).unwrap(),
                foreign_identity
            );
            assert_eq!(
                std::fs::read(root.join(".control/.identity")).unwrap(),
                marker
            );
            assert_eq!(
                std::fs::read(root.join("foreign-sentinel")).unwrap(),
                b"keep this separate physical library"
            );
            assert_eq!(
                std::fs::read_dir(root.join(".leases/build"))
                    .unwrap()
                    .count(),
                0
            );
        }
        assert!(std::sync::Arc::ptr_eq(
            &original,
            stores.get("packages").unwrap()
        ));
        assert!(original.writer().is_err());
    }
}

pub(super) fn mark_event(
    context: &OperationContext,
    owner: &super::object::OwnedObject,
    phase: &str,
) -> eyre::Result<()> {
    use std::io::Write;
    let Ok(mode) = std::env::var("PAKRO_TEST_RECLAIM_MARK_PHASES") else { return Ok(()) };
    let stage = context.requested_data_root().parent().unwrap();
    eyre::ensure!(std::fs::read(stage.join(".reclaim-test-owner"))? == b"pakro-owned-reclaim-fixture-v1", "mark observation requires an owned test root");
    eyre::ensure!(matches!(mode.as_str(), "pause-before-sync" | "observe"), "unknown mark observation mode");
    let first = owner.record.inventory.entries().first().expect("nonempty test object");
    let present = std::fs::symlink_metadata(owner.record.root_path(&owner.store).join(&first.relative)).is_ok();
    let mut output = std::fs::OpenOptions::new().append(true).create(true).open(stage.join("mark-events.jsonl"))?;
    writeln!(output, "{}", serde_json::json!({"object":owner.record.object.label(),"phase":phase,"first_member_present":present}))?;
    if phase == "renamed" && mode == "pause-before-sync" {
        std::fs::write(stage.join("mark-paused"), owner.record.object.label())?;
        loop {
            context.checkpoint()?;
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}

#[test]
#[ignore = "invoked only by the owning rename-before-sync interruption test"]
fn p4_mark_sync_child() {
    let stage = PathBuf::from(std::env::var_os("PAKRO_RECLAIM_TEST_ROOT").unwrap());
    assert_eq!(std::fs::read(stage.join(".reclaim-test-owner")).unwrap(), b"pakro-owned-reclaim-fixture-v1");
    let report = crate::programs::uninstall::prune::run(&context(&stage), false).unwrap();
    assert!(report.complete, "{report:?}");
}

#[tokio::test]
async fn p4_interruption_after_mark_rename_syncs_existing_mark_before_deleting() {
    use std::os::unix::process::ExitStatusExt;
    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }
    let owner = tempfile::tempdir().unwrap();
    let stage = owner.path().canonicalize().unwrap();
    let (context, groups, package) = fixture(&stage).await;
    let command = |mode: &str| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "libraries::reclaim::tests::p4_mark_sync_child", "--ignored", "--nocapture"])
            .env("PAKRO_RECLAIM_TEST_ROOT", &stage).env("PAKRO_TEST_RECLAIM_MARK_PHASES", mode)
            .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        command
    };
    let mut child = ChildGuard(command("pause-before-sync").spawn().unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !stage.join("mark-paused").exists() {
        assert!(child.0.try_wait().unwrap().is_none(), "mark child exited before rename");
        assert!(std::time::Instant::now() < deadline, "mark child did not reach rename");
        std::thread::sleep(Duration::from_millis(5));
    }
    child.0.kill().unwrap();
    assert_eq!(child.0.wait().unwrap().signal(), Some(9));
    let marked = std::fs::read_to_string(stage.join("mark-paused")).unwrap();
    assert_eq!(marked, groups[0][0].label());
    let interrupted = pending(&context).unwrap();
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0].objects, vec![groups[0][0]]);
    assert!(package.join("site-packages/demo.py").is_file());
    let before = std::fs::read_to_string(stage.join("mark-events.jsonl")).unwrap();
    let first: serde_json::Value = serde_json::from_str(before.trim()).unwrap();
    assert_eq!(first["phase"], "renamed");
    assert_eq!(first["first_member_present"], true);
    let output = command("observe").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let events = std::fs::read_to_string(stage.join("mark-events.jsonl")).unwrap();
    let events = events.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()).collect::<Vec<_>>();
    let synced = events.iter().filter(|event| event["object"] == marked && event["phase"] == "synced").collect::<Vec<_>>();
    assert_eq!(synced.len(), 1, "the existing mark must reach both directory syncs");
    assert_eq!(synced[0]["first_member_present"], true, "sync must complete before deleting the original members");
    assert!(pending(&context).unwrap().is_empty());
    assert!(!package.exists());
    eprintln!("P4_MARK_RENAME_INTERRUPTED existing_mark_synced_before_members=true events={events:?}");
}
