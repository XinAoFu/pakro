use super::*;
use crate::packages::python_environment::model::PackageGraphRecord;
use crate::packages::python_resolution::lock_session::BoundPythonLock;
use crate::programs::shared::lock_transaction;
use std::path::{Path, PathBuf};

const INITIAL_LOCK: &[u8] =
    b"# previous native snapshot\nlockfile_version=4\n[future]\nnative='preserved'\n";

struct PackageFixture {
    context: OperationContext,
    project: PathBuf,
    observed: ObservedProjectInputs,
    language: LanguageKey,
    layout: [u8; 32],
    graph: PackageGraphRecord,
    document: Vec<u8>,
}

/// Real resolution, verified wheel/source output, actual package publication,
/// and the ordinary proposed-lock writer precede the high-level commit.
async fn package_fixture(root: &Path, source: bool) -> PackageFixture {
    let stage = root.join("stage");
    std::fs::create_dir(&stage).unwrap();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    let context = context_with_lock(&stage, true);
    let language = if source {
        crate::libraries::package::layouts::tests::real_language(&context).await
    } else {
        let archive = archive("3.15.0");
        let spec = install_spec(&archive);
        prepare(&spec, &context, &archive).await.unwrap()
    };
    let version = language.descriptor().language_version.full_version();
    std::fs::write(
        project.join("pakro.toml"),
        format!("[tools]\npython='{version}'\n[packages.\"python@{version}\"]\ndemo-pkg='1.0'\n"),
    )
    .unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname='owned-commit-fixture'\nversion='0.0.0'\ndependencies=[]\n",
    )
    .unwrap();
    std::fs::write(project.join("untouched.txt"), b"user content stays\n").unwrap();
    let path = project.join("pakro.lock");
    std::fs::write(&path, INITIAL_LOCK).unwrap();
    let observed = observe(&project);
    let bound =
        BoundPythonLock::acquire(&path, Default::default(), context.policy().deadline).unwrap();
    let fixture = if source {
        ProjectRegistryFixture::deterministic_source_dependency().0
    } else {
        ProjectRegistryFixture::wheels()
    };
    let endpoints = [fixture.endpoint()];
    let policy = PythonSourcePolicy::Explicit(PythonRegistryId::new("corp").unwrap());
    let mut registry = fixture.context(&endpoints, &policy);
    if source {
        registry.candidate_policy.sdists =
            crate::packages::python_resolution::candidate_policy::Sdists::Include;
    }
    registry.deadline = context.policy().deadline;
    let closed = resolve_exact_roots(
        &context,
        &language,
        &bound,
        &[("demo-pkg", "1.0")],
        registry,
    )
    .await
    .unwrap();
    let facts = closed.package_facts(&language).unwrap();
    let graph = closed
        .projection(&facts.iter().map(|fact| fact.key).collect::<Vec<_>>())
        .unwrap();
    let fingerprint = closed.fingerprint().unwrap();
    let model = crate::programs::install::lock::project_lock_model(
        &bound,
        &language,
        &graph,
        &[("demo-pkg".into(), "1.0".into())],
        closed.builds(),
    )
    .unwrap();
    let document = crate::programs::install::lock_document::prepare_document(
        &bound, &observed, &language, model,
    )
    .unwrap();
    let (archives, evidence) = closed.into_sources().unwrap();
    let sources = archives
        .into_iter()
        .map(|archive| {
            let fact = facts
                .iter()
                .find(|fact| fact.name == archive.manifest().name())
                .unwrap()
                .clone();
            (fact, archive)
        })
        .collect();
    let layout = crate::libraries::package::layouts::prepare_layout(
        &context,
        &language,
        fingerprint,
        sources,
    )
    .unwrap();
    let layout_key = layout.key();
    let language_key = language.key();
    evidence
        .recheck(tokio::time::Instant::from_std(context.policy().deadline))
        .unwrap();
    drop(layout);
    drop(evidence);
    drop(bound);
    drop(language);
    drop(fixture);
    PackageFixture {
        context,
        project,
        observed,
        language: language_key,
        layout: layout_key,
        graph,
        document,
    }
}

fn commit_fixture(fixture: &PackageFixture) -> Result<SelectionCommitReceipt> {
    commit_package_selection_with_lock(
        prepare_package_selection_commit(
            &fixture.context,
            &fixture.observed,
            fixture.language,
            fixture.layout,
            fixture.graph.clone(),
        )?,
        &fixture.project.join("pakro.lock"),
        &fixture.document,
    )
}

#[tokio::test]
async fn p2_package_lock_commit_reaches_catalog_with_canonical_wheel_source_pins() {
    use std::os::unix::fs::MetadataExt;
    let owner = tempfile::tempdir().unwrap();
    let root = owner.path().canonicalize().unwrap();
    let fixture = package_fixture(&root, false).await;
    assert_eq!(fixture.graph.nodes.len(), 2);
    for node in &fixture.graph.nodes {
        assert!(node.pin.build.is_none());
        let reference = language_digest(
            *crate::packages::python_resolution::lock_model::PinId::parse_hex(&node.source_pin)
                .unwrap()
                .as_bytes(),
        );
        assert!(reference.starts_with("sha256-"));
    }
    let receipt = commit_fixture(&fixture).unwrap();
    assert_eq!(receipt.revision(), 1);
    // The first commit replaced this snapshot's lock. Its descriptor-backed
    // namespace receipts are no longer inputs to any later operation.
    drop(fixture.observed);
    assert_eq!(
        std::fs::read(fixture.project.join("pakro.lock")).unwrap(),
        fixture.document
    );
    let observed = observe(&fixture.project);
    let identity = ProjectIdentity::from_observation(&observed).unwrap();
    lock_transaction::ensure_project_consistent(&fixture.context, &observed).unwrap();
    let repository = ProjectRepository::open_readonly(&fixture.context).unwrap();
    let selected = repository
        .read_views()
        .package_graph(&identity)
        .unwrap()
        .unwrap();
    assert_eq!(selected.fingerprint(), fixture.graph.fingerprint().unwrap());
    assert_eq!(selected.nodes().len(), 2);
    drop(repository);
    drop(observed);

    // The lower commit boundary also refuses a valid Ready layout when an
    // externally edited precise lock describes different complete edges.
    let mut changed = std::str::from_utf8(&fixture.document)
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let group = changed["python"]["groups"]
        .as_array_of_tables_mut()
        .unwrap()
        .get_mut(0)
        .unwrap();
    group["edges"]
        .as_array_of_tables_mut()
        .unwrap()
        .get_mut(0)
        .unwrap()["declaration"] = toml_edit::value("dep>=1.0");
    let changed = changed.to_string().into_bytes();
    crate::packages::python_resolution::lock_session::decode_root(&changed, Default::default())
        .unwrap();
    std::fs::write(fixture.project.join("pakro.lock"), &changed).unwrap();
    let changed_observed = observe(&fixture.project);
    let prepared = prepare_package_selection_commit(
        &fixture.context,
        &changed_observed,
        fixture.language,
        fixture.layout,
        fixture.graph.clone(),
    )
    .unwrap();
    assert!(commit_package_selection(prepared).is_err());
    assert_eq!(
        std::fs::read(fixture.project.join("pakro.lock")).unwrap(),
        changed
    );
    assert_eq!(
        ProjectRepository::open_readonly(&fixture.context)
            .unwrap()
            .read_views()
            .registered_projects()[0]
            .revision(),
        1
    );
    drop(changed_observed);

    std::fs::write(fixture.project.join("pakro.lock"), &fixture.document).unwrap();
    let observed = observe(&fixture.project);
    let query = open_query_context(&fixture.context, &observed).unwrap();
    let SelectionReport::Selected(candidate) = select_existing(&query).unwrap() else {
        panic!("language disappeared")
    };
    assert!(
        commit_selection(
            prepare_selection_commit(&fixture.context, &observed, &candidate).unwrap()
        )
        .is_err(),
        "a language-only commit cannot discard a locked package graph"
    );
    drop(query);
    let before = std::fs::metadata(fixture.project.join("pakro.lock"))
        .unwrap()
        .ino();
    let prepared = prepare_package_selection_commit(
        &fixture.context,
        &observed,
        fixture.language,
        fixture.layout,
        fixture.graph.clone(),
    )
    .unwrap();
    assert_eq!(commit_package_selection(prepared).unwrap().revision(), 2);
    assert_eq!(
        std::fs::read(fixture.project.join("pakro.lock")).unwrap(),
        fixture.document
    );
    assert_eq!(
        std::fs::metadata(fixture.project.join("pakro.lock"))
            .unwrap()
            .ino(),
        before
    );
}

#[ignore = "requires PAKRO_TEST_PYTHON_ARCHIVE (verified original Python 3.13.16 stripped archive)"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_package_lock_commit_reaches_catalog_with_recursive_source_build_inputs() {
    let owner = tempfile::tempdir().unwrap();
    let root = owner.path().canonicalize().unwrap();
    let fixture = package_fixture(&root, true).await;
    let build = fixture.graph.nodes[0].pin.build.as_ref().unwrap();
    assert!(build.inputs.iter().any(|input| input.source_is_sdist));
    assert!(build.inputs.iter().any(|input| !input.source_is_sdist));
    assert!(
        !build
            .observation
            .as_ref()
            .unwrap()
            .initial_inputs
            .is_empty()
    );
    assert_eq!(commit_fixture(&fixture).unwrap().revision(), 1);
    let observed = observe(&fixture.project);
    lock_transaction::ensure_project_consistent(&fixture.context, &observed).unwrap();
    let identity = ProjectIdentity::from_observation(&observed).unwrap();
    let repository = ProjectRepository::open_readonly(&fixture.context).unwrap();
    let selected = repository
        .read_views()
        .package_graph(&identity)
        .unwrap()
        .unwrap();
    assert_eq!(selected.fingerprint(), fixture.graph.fingerprint().unwrap());
    assert_eq!(selected.nodes()[0].pin.build.as_ref().unwrap(), build);
    assert_eq!(
        std::fs::read(fixture.project.join("pakro.lock")).unwrap(),
        fixture.document
    );
}
