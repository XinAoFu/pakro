use super::*;
use crate::libraries::language::repository::tests::{archive, install_spec, operation_context};
use std::time::Duration;

#[tokio::test]
async fn r06_native_source_selection_keeps_the_frozen_settings() {
    use crate::config::settings::SettingsPartial;
    use confique::Layer;
    let _guard = crate::test::SettingsGuard::lock();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let context = operation_context(&root, true, Duration::from_secs(10));
    let mut changed = SettingsPartial::empty();
    changed.offline = Some(true);
    changed.python.precompiled_flavor = Some("freethreaded-install_only".into());
    Settings::reset(Some(changed));
    let backend = PythonPlugin::new();
    let mut version = crate::backend::static_helpers::test_tool_version(&backend, "3.15.0", &[]);
    let target = PlatformTarget::new(Platform::parse("macos-arm64").unwrap());
    let plan = install_spec(&archive("3.15.0"));
    version.lock_platforms.insert(
        target.to_key(),
        PlatformInfo {
            url: Some(plan.plan().url().to_string()),
            ..Default::default()
        },
    );
    let selected = backend
        .native_plan_in_context(&version, &target, &context)
        .await
        .unwrap();
    assert_eq!(
        selected.flavor(),
        native::RuntimeFlavor::InstallOnly,
        "a later global settings change must not alter this invocation's selected artifact"
    );
}
