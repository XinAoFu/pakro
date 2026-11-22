use super::*;
use crate::libraries::package::conda::{prepare_conda_layout, prepare_conda_package};
use crate::packages::conda_artifact;
use crate::programs::install::mixed::resolve_wheels;

/// Both versions contain executable Python and complete package metadata. The
/// conflict is only dep 2.0 fixed by Conda versus consumer 1.0 requiring dep<2.
#[tokio::test]
#[ignore = "requires the verified PAKRO_TEST_PYTHON_ARCHIVE"]
async fn mixed_conflict_uses_installable_packages_and_reports_requirements() {
    let consumer = wheel("consumer", "1.0", &["dep>=1,<2"], "");
    let compatible = wheel("compatible", "1.0", &["dep>=2,<3"], "");
    let dep = wheel("dep", "1.0", &[], "");
    let cyclea = wheel("cyclea", "1.0", &["cycleb==1.0", "dep>=2,<3"], "");
    let cycleb = wheel("cycleb", "1.0", &["cyclea==1.0"], "");
    let peer = Peer::new(move |target| match target {
        "/simple/consumer/" => Reply::page("consumer", vec![wire_file("consumer-1.0-py3-none-any.whl")]),
        "/simple/compatible/" => Reply::page("compatible", vec![wire_file("compatible-1.0-py3-none-any.whl")]),
        "/simple/dep/" => Reply::page("dep", vec![wire_file(DEP)]),
        "/simple/cyclea/" => Reply::page("cyclea", vec![wire_file("cyclea-1.0-py3-none-any.whl")]),
        "/simple/cycleb/" => Reply::page("cycleb", vec![wire_file("cycleb-1.0-py3-none-any.whl")]),
        "/files/consumer-1.0-py3-none-any.whl" => Reply::file(&consumer),
        "/files/compatible-1.0-py3-none-any.whl" => Reply::file(&compatible),
        "/files/dep-1.0-py3-none-any.whl" => Reply::file(&dep),
        "/files/cyclea-1.0-py3-none-any.whl" => Reply::file(&cyclea),
        "/files/cycleb-1.0-py3-none-any.whl" => Reply::file(&cycleb),
        _ => Reply::missing(),
    });
    let fixture = Fixture::new(&peer);
    let context = crate::libraries::language::repository::tests::operation_context(
        &fixture.root.path().canonicalize().unwrap(), true, Duration::from_secs(180),
    );
    let language = crate::libraries::package::layouts::tests::real_language(&context).await;
    let filename = "dep-2.0-test_0.tar.bz2";
    let index = serde_json::json!({
        "name": "dep", "version": "2.0", "build": "test_0", "build_number": 0,
        "subdir": "noarch", "noarch": "python", "depends": [],
    });
    let mut files = vec![
        ("site-packages/dep/__init__.py", b"VALUE=84\n".to_vec()),
        ("site-packages/dep-2.0.dist-info/METADATA", b"Metadata-Version: 2.4\nName: dep\nVersion: 2.0\n".to_vec()),
    ];
    let paths = files.iter().map(|(path, bytes)| serde_json::json!({
        "_path": path, "path_type": "hardlink", "size_in_bytes": bytes.len(),
        "sha256": hex::encode(Sha256::digest(bytes)),
    })).collect::<Vec<_>>();
    files.push(("info/index.json", serde_json::to_vec(&index).unwrap()));
    files.push(("info/paths.json", serde_json::to_vec(&serde_json::json!({
        "paths_version": 1, "paths": paths,
    })).unwrap()));
    let encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    for (path, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, path, bytes.as_slice()).unwrap();
    }
    let bytes = tar.into_inner().unwrap().finish().unwrap();
    let mut record = index;
    record["fn"] = filename.into();
    record["url"] = format!("https://example.invalid/noarch/{filename}").into();
    record["channel"] = "https://example.invalid/".into();
    record["size"] = bytes.len().into();
    record["sha256"] = hex::encode(Sha256::digest(&bytes)).into();
    let record: rattler_conda_types::RepoDataRecord = serde_json::from_value(record).unwrap();
    let mut artifact = crate::artifact_snapshot::spool_verified_reader(
        Cursor::new(&bytes), filename, Digest::from_sha256_bytes(&bytes),
        1024 * 1024, context.requested_cache_root(),
    ).unwrap();
    let tree = conda_artifact::extract_project(&context, &mut artifact, &record).unwrap();
    let prepared = prepare_conda_package(
        &context, &mut artifact, &tree, std::slice::from_ref(&record), language.spec(),
    ).unwrap();
    let key = prepared.manifest.key();
    drop(prepared.publish().unwrap());
    let package = crate::libraries::package::lease::acquire_package(&context, key).unwrap().unwrap();
    let root = BoundPythonLock::acquire(
        &fixture.root.path().join("pakro.lock"), Default::default(), context.policy().deadline,
    ).unwrap();
    let endpoints = [fixture.endpoint()];
    let policy = policy();

    // Positive controls exercise real publication, layout construction and imports.
    for (declaration, fixed, code) in [
        ("consumer==1.0", false, "import consumer, dep; assert consumer.VALUE == 42 and dep.VALUE == 42"),
        ("compatible==1.0", true, "import compatible, dep; assert compatible.VALUE == 42 and dep.VALUE == 84"),
        ("cyclea==1.0", true, "import cyclea, cycleb, dep; assert cyclea.VALUE == cycleb.VALUE == 42 and dep.VALUE == 84"),
        ("dep==2.0", true, "import dep; assert dep.VALUE == 84"),
    ] {
        let owners = if fixed {
            conda_metadata::inspect_conda_distributions(&context, &package, &tree).unwrap()
        } else { Vec::new() };
        let result = resolve_wheels(
            &context, &language, &root, &[declaration.into()],
            fixture.context(&endpoints, &policy), owners,
        ).await.unwrap();
        if declaration == "cyclea==1.0" {
            let a = result.wheels.iter().find(|package| package.manifest().name() == "cyclea").unwrap().manifest();
            let b = result.wheels.iter().find(|package| package.manifest().name() == "cycleb").unwrap().manifest();
            assert!(a.facts.dependencies.contains(&b.key()) && b.facts.dependencies.contains(&a.key()));
            assert!(a.facts.dependencies.contains(&package.manifest().key()));
        }
        let mut packages = result.wheels.clone();
        let projected = if fixed {
            packages.push(package.clone());
            vec![(&package, &tree)]
        } else { Vec::new() };
        let layout = prepare_conda_layout(
            &context, &language, result.graph.fingerprint().unwrap(), &packages, &projected,
        ).await.unwrap();
        let output = std::process::Command::new(layout.bin().join("python"))
            .args(["-B", "-c", code]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    let before = peer.requests().len();
    let fixed = conda_metadata::inspect_conda_distributions(&context, &package, &tree).unwrap();
    let error = match resolve_wheels(
        &context, &language, &root, &["consumer==1.0".into()],
        fixture.context(&endpoints, &policy), fixed,
    ).await {
        Ok(_) => panic!("incompatible fixed Conda version must fail"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("project requires consumer==1.0"), "{error}");
    assert!(error.contains("Conda package dep 2.0 build test_0 provides fixed dep==2.0"), "{error}");
    assert!(error.contains("consumer==1.0 requires dep>=1,<2"), "{error}");
    assert!(error.contains("cannot be replaced by PyPI"), "{error}");
    assert!(!error.contains("example.invalid") && !error.contains(&peer.url), "{error}");
    assert!(!peer.requests()[before..].iter().any(|path| path == "/simple/dep/"));
    assert!(!fixture.root.path().join("pakro.lock").exists());
    eprintln!("MIXED_CONFLICT_DIAGNOSTIC: {error}");
}

fn sdist_tar_gz(dir: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    for (rel, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, format!("{dir}/{rel}"), *bytes)
            .unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn inline_sdist(
    name: &str,
    dist_dir: &str,
    version: &str,
    build_requires: &[&str],
    runtime_requires: &[&str],
    module_code: &str,
) -> Vec<u8> {
    let build_reqs = build_requires
        .iter()
        .map(|req| format!("{req:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let pyproject = format!(
        "[build-system]\nrequires = [{build_reqs}]\nbuild-backend = 'inline_backend'\nbackend-path = ['backend']\n"
    );
    let mut metadata = format!("Metadata-Version: 2.1\nName: {name}\nVersion: {version}\n");
    for req in runtime_requires {
        metadata.push_str(&format!("Requires-Dist: {req}\n"));
    }
    let wheel_name = format!("{dist_dir}-{version}-py3-none-any.whl");
    let backend = [
        "import base64, hashlib, os, zipfile".to_owned(),
        "def get_requires_for_build_wheel(config_settings=None):".to_owned(),
        "    return []".to_owned(),
        "def build_wheel(wheel_directory, config_settings=None, metadata_directory=None):".to_owned(),
        format!("    name = {wheel_name:?}"),
        "    path = os.path.join(wheel_directory, name)".to_owned(),
        "    entries = [".to_owned(),
        format!("        ('{dist_dir}/__init__.py', {module_code:?}.encode()),"),
        format!("        ('{dist_dir}-{version}.dist-info/METADATA', {metadata:?}.encode()),"),
        format!("        ('{dist_dir}-{version}.dist-info/WHEEL', b'Wheel-Version: 1.0\\nGenerator: inline\\nRoot-Is-Purelib: true\\nTag: py3-none-any\\n'),"),
        "    ]".to_owned(),
        "    lines = []".to_owned(),
        "    with zipfile.ZipFile(path, 'w') as zf:".to_owned(),
        "        for rel, data in entries:".to_owned(),
        "            zf.writestr(zipfile.ZipInfo(rel, (2026, 1, 1, 0, 0, 0)), data)".to_owned(),
        "            digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b'=').decode()".to_owned(),
        "            lines.append(f'{rel},sha256={digest},{len(data)}\\n')".to_owned(),
        format!("        lines.append('{dist_dir}-{version}.dist-info/RECORD,,\\n')"),
        format!("        zf.writestr(zipfile.ZipInfo('{dist_dir}-{version}.dist-info/RECORD', (2026, 1, 1, 0, 0, 0)), ''.join(lines))"),
        "    return name".to_owned(),
    ]
    .join("\n")
        + "\n";
    sdist_tar_gz(
        &format!("{dist_dir}-{version}"),
        &[
            ("pyproject.toml", pyproject.as_bytes()),
            ("backend/inline_backend.py", backend.as_bytes()),
        ],
    )
}

/// Offline integration test covering Step 5 (Conda + PyPI source builds):
/// 1) Fresh build of a PyPI sdist depending on Conda `dep>=2` + PyPI wheel `helper==1.0`;
/// 2) Unified schema-7 split lock (`conda` + `groups` + `builds` + `locators`);
/// 3) Strict cold locked replay with Simple index blocked (`replay_mixed_registry`);
/// 4) Sdist conflicting with fixed Conda version is rejected;
/// 5) Conda packages cannot satisfy `[build-system].requires` (build-dep isolation).
#[tokio::test]
#[ignore = "requires the verified PAKRO_TEST_PYTHON_ARCHIVE"]
async fn mixed_source_build_reuses_locked_graph_and_isolates_build_deps() {
    use crate::packages::python_resolution::lock_model::CondaLockGraph;
    use crate::programs::install::mixed::validate_held_metadata;
    use std::sync::atomic::{AtomicBool, Ordering};

    let helper_whl = wheel("helper", "1.0", &[], "");
    let sdist_ok = inline_sdist(
        "sdist-pkg",
        "sdist_pkg",
        "1.0",
        &[],
        &["dep>=2,<3", "helper==1.0"],
        "import dep, helper\nRESULT = dep.VALUE + helper.VALUE\n",
    );
    let sdist_conflict = inline_sdist(
        "sdist-conflict",
        "sdist_conflict",
        "1.0",
        &[],
        &["dep>=1,<2"],
        "VALUE = 1\n",
    );
    let sdist_builddep = inline_sdist(
        "sdist-builddep",
        "sdist_builddep",
        "1.0",
        &["dep>=2"],
        &[],
        "VALUE = 2\n",
    );

    let block_simple = Arc::new(AtomicBool::new(false));
    let block_flag = Arc::clone(&block_simple);
    let helper_bytes = helper_whl.clone();
    let sdist_ok_bytes = sdist_ok.clone();
    let sdist_conflict_bytes = sdist_conflict.clone();
    let sdist_builddep_bytes = sdist_builddep.clone();
    let peer = Peer::new(move |target| {
        if target.starts_with("/simple/") && block_flag.load(Ordering::SeqCst) {
            return Reply::missing();
        }
        match target {
            "/simple/helper/" => {
                Reply::page("helper", vec![wire_file("helper-1.0-py3-none-any.whl")])
            }
            "/simple/sdist-pkg/" => {
                Reply::page("sdist-pkg", vec![wire_file("sdist_pkg-1.0.tar.gz")])
            }
            "/simple/sdist-conflict/" => Reply::page(
                "sdist-conflict",
                vec![wire_file("sdist_conflict-1.0.tar.gz")],
            ),
            "/simple/sdist-builddep/" => Reply::page(
                "sdist-builddep",
                vec![wire_file("sdist_builddep-1.0.tar.gz")],
            ),
            "/files/helper-1.0-py3-none-any.whl" => Reply::file(&helper_bytes),
            "/files/sdist_pkg-1.0.tar.gz" => Reply::file(&sdist_ok_bytes),
            "/files/sdist_conflict-1.0.tar.gz" => Reply::file(&sdist_conflict_bytes),
            "/files/sdist_builddep-1.0.tar.gz" => Reply::file(&sdist_builddep_bytes),
            _ => Reply::missing(),
        }
    });

    let fixture = Fixture::new(&peer);
    let stage = fixture.root.path().canonicalize().unwrap();
    let context = crate::libraries::language::repository::tests::operation_context(
        &stage,
        true,
        Duration::from_secs(180),
    );
    let language = crate::libraries::package::layouts::tests::real_language(&context).await;

    // Prepare real Conda `dep==2.0` package (not advertised on PyPI!).
    let filename = "dep-2.0-test_0.tar.bz2";
    let index = serde_json::json!({
        "name": "dep", "version": "2.0", "build": "test_0", "build_number": 0,
        "subdir": "noarch", "noarch": "python", "depends": [],
    });
    let mut files = vec![
        ("site-packages/dep/__init__.py", b"VALUE=84\n".to_vec()),
        (
            "site-packages/dep-2.0.dist-info/METADATA",
            b"Metadata-Version: 2.4\nName: dep\nVersion: 2.0\n".to_vec(),
        ),
    ];
    let paths = files
        .iter()
        .map(|(path, bytes)| {
            serde_json::json!({
                "_path": path, "path_type": "hardlink", "size_in_bytes": bytes.len(),
                "sha256": hex::encode(Sha256::digest(bytes)),
            })
        })
        .collect::<Vec<_>>();
    files.push(("info/index.json", serde_json::to_vec(&index).unwrap()));
    files.push((
        "info/paths.json",
        serde_json::to_vec(&serde_json::json!({"paths_version": 1, "paths": paths})).unwrap(),
    ));
    let encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    for (path, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, path, bytes.as_slice()).unwrap();
    }
    let bytes = tar.into_inner().unwrap().finish().unwrap();
    let mut record = index;
    record["fn"] = filename.into();
    record["url"] = format!("https://example.invalid/noarch/{filename}").into();
    record["channel"] = "https://example.invalid/".into();
    record["size"] = bytes.len().into();
    record["sha256"] = hex::encode(Sha256::digest(&bytes)).into();
    let record: rattler_conda_types::RepoDataRecord = serde_json::from_value(record).unwrap();
    let mut artifact = crate::artifact_snapshot::spool_verified_reader(
        Cursor::new(&bytes),
        filename,
        Digest::from_sha256_bytes(&bytes),
        1024 * 1024,
        context.requested_cache_root(),
    )
    .unwrap();
    let tree = conda_artifact::extract_project(&context, &mut artifact, &record).unwrap();
    let prepared = prepare_conda_package(
        &context,
        &mut artifact,
        &tree,
        std::slice::from_ref(&record),
        language.spec(),
    )
    .unwrap();
    let dep_key = prepared.manifest.key();
    drop(prepared.publish().unwrap());
    let dep_pkg = crate::libraries::package::lease::acquire_package(&context, dep_key)
        .unwrap()
        .unwrap();

    let lock_path = stage.join("pakro.lock");
    let root = BoundPythonLock::acquire(&lock_path, Default::default(), context.policy().deadline)
        .unwrap();
    let endpoints = [fixture.endpoint()];
    let policy = policy();

    let mut reg_ctx = || {
        let mut ctx = fixture.context(&endpoints, &policy);
        ctx.deadline = context.policy().deadline;
        ctx
    };

    // 1. Fresh solve + sdist build depending on Conda `dep>=2,<3` and PyPI wheel `helper==1.0`.
    let fixed = conda_metadata::inspect_conda_distributions(&context, &dep_pkg, &tree).unwrap();
    let declarations = vec!["sdist-pkg==1.0".to_owned()];
    let result = resolve_wheels(
        &context,
        &language,
        &root,
        &declarations,
        reg_ctx(),
        fixed,
    )
    .await
    .unwrap();
    assert_eq!(result.wheels.len(), 2);

    // Build split schema-7 lock model (`conda` + ordinary PyPI `LockedGraph` + `builds` + `locators`).
    let conda_graph = CondaLockGraph {
        config_scope: String::new(),
        group: "default".into(),
        target: "osx-arm64".into(),
        target_fingerprint: language.key().target(),
        channels: vec!["https://example.invalid/".into()],
        roots: vec!["dep ==2.0".into()],
        virtual_packages: vec![],
        records: vec![record.clone()],
    };
    let model = result
        .build_lock_model(
            &root,
            &language,
            conda_graph,
            &declarations,
            Default::default(),
        )
        .unwrap();
    let encoded = model.encode_projection(Default::default()).unwrap();
    assert!(encoded.contains("schema = 7"), "{encoded}");
    assert!(!encoded.contains("mixed ="), "{encoded}");
    assert_eq!(model.conda().len(), 1);
    assert_eq!(model.graphs().len(), 1);
    assert_eq!(model.builds().len(), 1);
    assert_eq!(model.graphs()[0].nodes().len(), 2);
    assert_eq!(model.graphs()[0].edges().len(), 1);
    assert_eq!(model.graphs()[0].edges()[0].from(), "sdist-pkg");
    assert_eq!(model.graphs()[0].edges()[0].to(), "helper");

    // Verify execution & validate_held_metadata on the published layout.
    let mut packages = result.wheels.clone();
    packages.push(dep_pkg.clone());
    let layout = prepare_conda_layout(
        &context,
        &language,
        result.graph.fingerprint().unwrap(),
        &packages,
        &[(&dep_pkg, &tree)],
    )
    .await
    .unwrap();
    validate_held_metadata(&context, &model, &language, &layout, Some(&result.graph)).unwrap();
    let output = std::process::Command::new(layout.bin().join("python"))
        .args([
            "-B",
            "-c",
            "import sdist_pkg, dep, helper; assert dep.VALUE == 84 and helper.VALUE == 42 and sdist_pkg.RESULT == 126",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(result);
    drop(root);

    // 2. Strict cold locked replay with Simple index blocked!
    let cold_dir = stage.join("cold-project");
    std::fs::create_dir(&cold_dir).unwrap();
    let cold_lock = cold_dir.join("pakro.lock");
    std::fs::write(&cold_lock, format!("lockfile_version = 4\n{encoded}")).unwrap();
    let cold_cache = stage.join("cold-cache");
    std::fs::create_dir(&cold_cache).unwrap();
    let cold_root =
        BoundPythonLock::acquire_conda(&cold_lock, Default::default(), context.policy().deadline)
            .unwrap();
    block_simple.store(true, Ordering::SeqCst);
    let mut replay_ctx = reg_ctx();
    let cold_scratch = cold_cache.join("scratch");
    replay_ctx.cache_root = &cold_cache;
    replay_ctx.scratch_root = &cold_scratch;
    let fixed_replay =
        conda_metadata::inspect_conda_distributions(&context, &dep_pkg, &tree).unwrap();
    let mut budget = crate::programs::install::build::BuildBudget::new();
    let replayed = crate::programs::install::build::replay_mixed_registry(
        &context,
        &language,
        &cold_root,
        declarations.clone(),
        replay_ctx,
        fixed_replay,
        &mut budget,
        0,
    )
    .await
    .unwrap();
    let closed = super::super::closed::close_mixed_registry_plan(replayed, Default::default()).unwrap();
    assert_eq!(closed.plan().selected.len(), 3); // sdist-pkg + helper + Conda dep
    drop(closed);
    drop(cold_root);
    block_simple.store(false, Ordering::SeqCst);

    // 3. Conflict: sdist requiring `dep>=1,<2` must fail against fixed Conda `dep==2.0`.
    let root2 =
        BoundPythonLock::acquire(&lock_path, Default::default(), context.policy().deadline)
            .unwrap();
    let fixed2 = conda_metadata::inspect_conda_distributions(&context, &dep_pkg, &tree).unwrap();
    let err = resolve_wheels(
        &context,
        &language,
        &root2,
        &["sdist-conflict==1.0".into()],
        reg_ctx(),
        fixed2,
    )
    .await
    .err()
    .expect("sdist conflicting with Conda dep must fail");
    assert!(
        err.to_string().contains("dep==2.0") && err.to_string().contains("dep>=1,<2"),
        "{err:#}"
    );

    // 4. Boundary 2: Conda MUST NOT provide `[build-system].requires` dependencies.
    let fixed3 = conda_metadata::inspect_conda_distributions(&context, &dep_pkg, &tree).unwrap();
    let err = resolve_wheels(
        &context,
        &language,
        &root2,
        &["sdist-builddep==1.0".into()],
        reg_ctx(),
        fixed3,
    )
    .await
    .err()
    .expect("Conda package must not satisfy PyPI build-system.requires");
    assert!(
        format!("{err:#}").contains("building source package sdist-builddep==1.0"),
        "{err:#}"
    );
    eprintln!("MIXED_SDIST_UNIT_COMPLETE split_lock=true cold_replay=true conflict=true build_dep_isolated=true");
}
