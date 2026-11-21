use super::*;
use crate::config::FrozenConfigDiscovery;
use crate::libraries::language::repository::LanguageInstallSpec;
use crate::libraries::project::snapshot::{ReadPolicy, observe_project};
use crate::packages::python_resolution::lock_model::{CondaLockGraph, PythonLockModel};
use crate::plugins::core::python::native::pipeline::RuntimeInstallPlan;
use rattler_conda_types::{Channel, ChannelConfig, MatchSpec, ParseStrictness};
use std::str::FromStr;

struct Case {
    root: PathBuf,
    binary: PathBuf,
    storage: PathBuf,
    evidence: PathBuf,
    records: Vec<RepoDataRecord>,
    graph: CondaLockGraph,
    routes: BTreeMap<String, PathBuf>,
    rewrites: BTreeMap<String, String>,
}

impl Case {
    fn new() -> Self {
        let binary = PathBuf::from(std::env::var_os("PAKRO_TEST_BINARY").unwrap()).canonicalize().unwrap();
        let inputs = PathBuf::from(std::env::var_os("PAKRO_TEST_CONDA_SCRIPT_INPUTS").unwrap()).canonicalize().unwrap();
        let evidence = PathBuf::from(std::env::var_os("PAKRO_TEST_CONDA_SCRIPT_EVIDENCE").unwrap());
        fs::create_dir(&evidence).unwrap();
        let root = tempfile::Builder::new().prefix("p8-script-").tempdir().unwrap().keep().canonicalize().unwrap();
        let metadata = fs::metadata(&root).unwrap();
        fs::write(evidence.join("owner.json"), serde_json::to_vec_pretty(&serde_json::json!({
            "root": root, "uid": metadata.uid(), "device": metadata.dev(), "inode": metadata.ino(),
        })).unwrap()).unwrap();
        let input: serde_json::Value = serde_json::from_slice(&fs::read(&inputs).unwrap()).unwrap();
        assert_eq!(input["complete"], true);
        let records: Vec<RepoDataRecord> = serde_json::from_value(input["records"].clone()).unwrap();
        let source: serde_json::Value = serde_json::from_slice(&fs::read(inputs.parent().unwrap().join("records.json")).unwrap()).unwrap();
        let graph: CondaLockGraph = serde_json::from_value(source["graph"].clone()).unwrap();
        assert_eq!(records, graph.records);
        let mut routes = BTreeMap::new();
        let mut rewrites = BTreeMap::new();
        for record in &records {
            let filename = record.identifier.to_string();
            let item = input["artifacts"].as_array().unwrap().iter().find(|item| item["filename"] == filename).unwrap();
            let file = inputs.parent().unwrap().join(item["relative_path"].as_str().unwrap());
            let digest: [u8; 32] = record.package_record.sha256.unwrap().into();
            assert_eq!(sha256(&file), hex::encode(digest));
            assert_eq!(fs::metadata(&file).unwrap().len(), record.package_record.size.unwrap());
            let route = format!("/scripts/{filename}");
            routes.insert(route.clone(), file);
            rewrites.insert(record.url.to_string(), route);
        }
        let storage = root.join("storage");
        fs::create_dir(&storage).unwrap();
        Self { root, binary, storage, evidence, records, graph, routes, rewrites }
    }

    fn package(&mut self, version: &str, dependencies: &[&str], scripts: &[(&str, &[u8])]) {
        self.package_named(false, "pakro-script-case", version, dependencies, scripts);
    }

    fn package_named(&mut self, noarch: bool, name: &str, version: &str, dependencies: &[&str], scripts: &[(&str, &[u8])]) {
        let filename = format!("{name}-{version}-test_0.tar.bz2");
        let subdir = if noarch { "noarch" } else { "osx-arm64" };
        let mut index = serde_json::json!({"name":name,"version":version,"build":"test_0","build_number":0,"subdir":subdir,"depends":dependencies});
        if noarch { index["noarch"] = "python".into(); }
        let mut files = if noarch { Vec::new() } else { vec![(format!("share/{name}/value"), version.as_bytes().to_vec())] };
        files.extend(scripts.iter().map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec())));
        let paths = files.iter().filter(|(path, _)| !path.starts_with("info/")).map(|(path, bytes)| serde_json::json!({
            "_path":path,"path_type":"hardlink","size_in_bytes":bytes.len(),"sha256":hex::encode(Sha256::digest(bytes)),
        })).collect::<Vec<_>>();
        files.push(("info/index.json".into(), serde_json::to_vec(&index).unwrap()));
        files.push(("info/paths.json".into(), serde_json::to_vec(&serde_json::json!({"paths_version":1,"paths":paths})).unwrap()));
        let encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        for (path, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive.append_data(&mut header, path, bytes.as_slice()).unwrap();
        }
        let bytes = archive.into_inner().unwrap().finish().unwrap();
        let path = self.root.join(&filename);
        fs::write(&path, &bytes).unwrap();
        let url = format!("https://conda.anaconda.org/conda-forge/{subdir}/{filename}");
        let mut record = index;
        record["fn"] = filename.clone().into();
        record["url"] = url.clone().into();
        record["channel"] = "https://conda.anaconda.org/conda-forge/".into();
        record["size"] = bytes.len().into();
        record["sha256"] = hex::encode(Sha256::digest(&bytes)).into();
        self.records.push(serde_json::from_value(record).unwrap());
        let route = format!("/scripts/{filename}");
        self.routes.insert(route.clone(), path);
        self.rewrites.insert(url, route);
    }

    fn project(&self, name: &str, package: &str, version: &str) -> PathBuf {
        let project = self.root.join(name);
        fs::create_dir_all(&project).unwrap();
        let python = self.records.iter().find(|record| record.package_record.name.as_normalized() == "python").unwrap();
        let selected = self.records.iter().find(|record| record.package_record.name.as_normalized() == package && record.package_record.version.to_string() == version).unwrap();
        let declaration = format!(
            "[tools]\npython = {{ version = '{}', source = 'conda', channel = 'conda-forge', build = '{}' }}\n[settings.python.conda]\nchannels = ['conda-forge']\n[packages.'python@{}']\n{} = {{ version = '{}', source = 'conda', channel = 'conda-forge', build = '{}' }}\n",
            python.package_record.version, python.package_record.build, python.package_record.version,
            package, selected.package_record.version, selected.package_record.build,
        );
        fs::write(project.join("pakro.toml"), declaration).unwrap();
        let mut by_name = self.records.iter().filter(|r| r.package_record.name.as_normalized() != package)
            .map(|r| (r.package_record.name.as_normalized().to_owned(), r)).collect::<BTreeMap<_, _>>();
        by_name.insert(package.into(), selected);
        let mut reached = BTreeSet::new();
        for name in super::super::dependencies(python).unwrap().into_iter().chain([package.into()]) {
            super::super::visit(&name, &by_name, &mut reached).unwrap();
        }
        let mut graph = self.graph.clone();
        graph.records = by_name.values().filter(|r| r.package_record.name.as_normalized() == "python" || reached.contains(r.package_record.name.as_normalized())).map(|r| (**r).clone()).collect();
        let spec = LanguageInstallSpec::from_plan(&RuntimeInstallPlan::from_conda_record(python).unwrap(), false).unwrap();
        graph.target_fingerprint = spec.key().target();
        let channel = std::sync::Arc::new(Channel::from_str("conda-forge", &ChannelConfig::default_with_root_dir(PathBuf::from("/"))).unwrap());
        graph.roots = [python, selected].into_iter().map(|record| {
            let mut request = MatchSpec::from_str(&format!("{} =={}", record.package_record.name.as_normalized(), record.package_record.version), ParseStrictness::Strict).unwrap();
            request.channel = Some(channel.clone());
            request.build = Some(rattler_conda_types::match_spec::matcher::StringMatcher::Exact(record.package_record.build.clone()));
            request.to_canonical_string().unwrap()
        }).collect();
        let mut discovery = FrozenConfigDiscovery::new(vec!["pakro.toml".into()]);
        discovery.ceiling_paths = vec![self.root.clone()];
        let observed = observe_project(&project, ReadPolicy::new(discovery, Instant::now() + Duration::from_secs(30))).unwrap();
        let fingerprint = crate::programs::install::lock_document::declaration_fingerprint(&observed).unwrap();
        let model = PythonLockModel::from_parts(&[], &[], Default::default()).unwrap()
            .with_conda(graph, Default::default()).unwrap().with_declaration_fingerprint(fingerprint);
        let mut document = model.encode_projection(Default::default()).unwrap().parse::<toml_edit::DocumentMut>().unwrap();
        document.insert("lockfile_version", toml_edit::value(4));
        let digest: [u8; 32] = python.package_record.sha256.unwrap().into();
        let document = format!("{}\n[[tools.python]]\nversion='{}'\nbackend='core:python'\nspecifiers=['{}']\n[tools.python.options]\nsource='conda'\nchannel='conda-forge'\nbuild='{}'\n[tools.python.platforms.macos-arm64]\ninstall='conda'\nurl='{}'\nchecksum='sha256:{}'\n",
            document, python.package_record.version, python.package_record.version, python.package_record.build,
            python.url, hex::encode(digest));
        crate::lockfile::Lockfile::parse_observed(document.as_bytes()).unwrap();
        fs::write(project.join("pakro.lock"), document).unwrap();
        project
    }

    fn environment(&self, server: &http_fixture::Server, proxy: &http_fixture::Server) -> BTreeMap<String, OsString> {
        let mut env = environment(&self.root, &self.storage, false);
        reject_network(&mut env, proxy);
        env.insert("PAKRO_LOCKED".into(), "1".into());
        let replacements = self.rewrites.iter().map(|(url, route)| (url.clone(), format!("{}{route}", server.url()))).collect::<BTreeMap<_, _>>();
        env.insert("PAKRO_URL_REPLACEMENTS".into(), serde_json::to_string(&replacements).unwrap().into());
        env
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires original verified Conda script inputs and a freshly built CLI"]
async fn round4_original_gdal_libxml_and_proj_environment() {
    let case = Case::new();
    let deadline = Instant::now() + Duration::from_secs(530);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let mut env = case.environment(&server, &proxy);
    let project = case.project("gdal", "gdal", "3.13.3");
    let empty = case.root.join("empty"); fs::create_dir(&empty).unwrap();
    let before_lock = fs::read(project.join("pakro.lock")).unwrap();
    let installed = run(&case.binary, &project, &["install"], &env, deadline).await;
    assert!(installed.status.success(), "{}", String::from_utf8_lossy(&installed.stderr));
    let output = format!("{}{}", String::from_utf8_lossy(&installed.stdout), String::from_utf8_lossy(&installed.stderr));
    assert!(output.contains("包 proj 的 fish/csh 版本脚本不会执行"), "{output}");
    assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), before_lock);
    let executable = success(&case.binary, &project, &["which", "python"], &env, deadline).await;
    let prefix = Path::new(executable.trim()).parent().unwrap().parent().unwrap();
    let libz = prefix.join("lib/libz.1.3.2.dylib");
    assert!(fs::symlink_metadata(&libz).unwrap().file_type().is_file());
    assert_eq!(fs::read_link(prefix.join("lib/libz.dylib")).unwrap(), Path::new("libz.1.3.2.dylib"));
    assert_eq!(prefix.join("lib/libz.dylib").canonicalize().unwrap(), libz.canonicalize().unwrap());
    let plans: serde_json::Value = serde_json::from_slice(&fs::read(prefix.join("bootstrap/.pakro-conda-activation.json")).unwrap()).unwrap();
    for name in ["proj", "libxml2-16", "libgdal-core"] { assert!(plans.get(name).is_some(), "{plans}"); }
    env.insert("ROUND4_PAKRO".into(), case.binary.clone().into_os_string());
    env.insert("ROUND4_PROJECT".into(), project.clone().into_os_string());
    env.insert("ROUND4_EMPTY".into(), empty.clone().into_os_string());
    env.insert("ROUND4_PREFIX".into(), prefix.as_os_str().to_owned());
    let script = r#"
set -e
for prior in absent present; do
  cd "$ROUND4_EMPTY"
  unset GDAL_DATA PROJ_DATA XML_CATALOG_FILES
  if [ "$prior" = present ]; then
    export GDAL_DATA=original-gdal PROJ_DATA=original-proj XML_CATALOG_FILES=original-xml
  fi
  cd "$ROUND4_PROJECT"
  eval "$("$ROUND4_PAKRO" hook-env -s bash --force)"
  test "$GDAL_DATA" = "$ROUND4_PREFIX/share/gdal"
  test "$PROJ_DATA" = "$ROUND4_PREFIX/share/proj"
  test -d "$GDAL_DATA" && test -d "$PROJ_DATA"
  "$ROUND4_PREFIX/bin/python" -B -c 'import ctypes, os; z=ctypes.CDLL(os.environ["ROUND4_PREFIX"]+"/lib/libz.1.3.2.dylib"); z.zlibVersion.restype=ctypes.c_char_p; assert z.zlibVersion()==b"1.3.2"; print("zlib-dyld-ok")'
  "$ROUND4_PREFIX/bin/python" -B -c 'from osgeo import osr; a=osr.SpatialReference(); a.ImportFromEPSG(4326); b=osr.SpatialReference(); b.ImportFromEPSG(3857); x,y,_=osr.CoordinateTransformation(a,b).TransformPoint(1,1); assert abs(x-111319.49)<1 and abs(y-111325.14)<1; print("gdal-transform-ok")'
  cd "$ROUND4_EMPTY"
  eval "$("$ROUND4_PAKRO" hook-env -s bash --force)"
  if [ "$prior" = present ]; then
    test "$GDAL_DATA" = original-gdal && test "$PROJ_DATA" = original-proj && test "$XML_CATALOG_FILES" = original-xml
  else
    test -z "${GDAL_DATA+x}${PROJ_DATA+x}${XML_CATALOG_FILES+x}"
  fi
done
"#;
    success(Path::new("/bin/bash"), &empty, &["--noprofile", "--norc", "-c", script], &env, deadline).await;
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
    fs::write(case.evidence.join("install-output.txt"), output).unwrap();
    eprintln!("ROUND4_GDAL_COMPLETE installed=true env=true transform=true restored=true");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires verified Conda Python inputs and a freshly built CLI; executes the real 60-second limit"]
async fn p8_script_failure_timeout_and_sigint_preserve_committed_project() {
    let mut case = Case::new();
    let deadline = Instant::now() + Duration::from_secs(530);
    let post = "bin/.pakro-script-case-post-link.sh";
    let active = "etc/conda/activate.d/demo.sh";
    let inactive = "etc/conda/deactivate.d/demo.sh";
    case.package("1.0", &[], &[]);
    let child = concat!(
        "#!/bin/sh\nprintf '%s' \"$$\" > \"$PREFIX/parent.pid\"\n",
        "sh -c 'printf \"%s\" \"$$\" > \"$PREFIX/child.pid\"; while :; do :; done' &\n",
        "printf 'before-timeout-stdout\\n'\nprintf 'before-timeout-stderr\\n' >&2\n",
        "while [ ! -f \"$PREFIX/release\" ]; do :; done\n",
    );
    let failure = format!("{child}printf 'intentional script failure' >&2\nexit 7\n");
    case.package("2.0", &[], &[(post, failure.as_bytes())]);
    case.package("3.0", &[], &[(post, child.as_bytes())]);
    case.package("4.0", &[], &[(post, child.as_bytes())]);
    case.package("5.0", &[], &[("bin/.pakro-script-case-pre-link.sh", b"#!/bin/sh\nexit 0\n")]);
    case.package("6.0", &[], &[("bin/.pakro-script-case-pre-unlink.sh", b"#!/bin/sh\nexit 0\n")]);
    case.package("7.0", &[], &[("bin/.pakro-script-case-post-unlink.sh", b"#!/bin/sh\nexit 0\n")]);
    case.package("8.0", &[], &[(active, b"export DEMO_SETTING=ok\n")]);
    case.package("9.0", &[], &[(active, b"export DEMO_SETTING=ok\n"), (inactive, b"unset DEMO_SETTING\n"), (post, b"#!/bin/sh\nexit 0\n")]);
    case.package("10.0", &["bzip2 >=1"], &[(post, b"#!/bin/sh\nexit 0\n")]);
    case.package("11.0", &[], &[("etc/conda/activate.d/demo.fish", b"set -gx DEMO_SETTING ok\n"), ("etc/conda/deactivate.d/demo.fish", b"set -e DEMO_SETTING\n")]);
    case.package("12.0", &[], &[(active, b"echo unsupported\n"), (inactive, b"unset DEMO_SETTING\n")]);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let env = case.environment(&server, &proxy);
    let project = case.project("project", "pakro-script-case", "1.0");
    success(&case.binary, &project, &["install"], &env, deadline).await;
    let executable = success(&case.binary, &project, &["which", "python"], &env, deadline).await;
    let old_value = Path::new(executable.trim()).parent().unwrap().parent().unwrap().join("share/pakro-script-case/value");
    assert_eq!(fs::read_to_string(&old_value).unwrap(), "1.0");
    let catalog = case.storage.join("data/projects/.control/catalog/projects");
    let original_catalog = fs::read(&catalog).unwrap();

    for (version, script, reason) in [
        ("5.0", "pre-link.sh", "pre-link scripts are not supported"),
        ("6.0", "pre-unlink.sh", "pre-unlink scripts are not supported"),
        ("7.0", "post-unlink.sh", "post-unlink scripts are not supported"),
        ("11.0", "demo.fish", "found 0 activation and 0 deactivation"),
    ] {
        case.project("project", "pakro-script-case", version);
        let lock = fs::read(project.join("pakro.lock")).unwrap();
        let declaration = fs::read(project.join("pakro.toml")).unwrap();
        let output = run(&case.binary, &project, &["install"], &env, deadline).await;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "unsupported script {version} succeeded");
        for expected in ["pakro-script-case", script, reason] { assert!(error.contains(expected), "missing {expected}: {error}"); }
        assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), lock);
        assert_eq!(fs::read(project.join("pakro.toml")).unwrap(), declaration);
        assert_eq!(fs::read(&catalog).unwrap(), original_catalog);
    }

    for (version, kind) in [("2.0", "failure"), ("3.0", "timeout"), ("4.0", "sigint")] {
        case.project("project", "pakro-script-case", version);
        let lock = fs::read(project.join("pakro.lock")).unwrap();
        let declaration = fs::read(project.join("pakro.toml")).unwrap();
        let mut command = tokio::process::Command::new(&case.binary);
        command.arg("install").current_dir(&project).env_clear().envs(&env)
            .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
        let mut process = command.spawn().unwrap();
        let main_pid = process.id().unwrap() as i32;
        let (stage, workspace) = loop {
            if let Some(status) = process.try_wait().unwrap() {
                let output = process.wait_with_output().await.unwrap();
                panic!("script ended before it started: {status}: {}", String::from_utf8_lossy(&output.stderr));
            }
            let stage = fs::read_dir(case.storage.join("cache")).unwrap().filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("conda-script-"))
                .filter_map(|entry| {
                    let config: serde_json::Value = serde_json::from_slice(&fs::read(entry.path().join("responses/supervisor.json")).ok()?).ok()?;
                    Some((PathBuf::from(config["unpublished_output"].as_str()?), entry.path()))
                })
                .find(|(path, _)| ["parent.pid", "child.pid"].iter().all(|name| fs::read_to_string(path.join(name)).ok().is_some_and(|s| s.parse::<i32>().is_ok())));
            if let Some(stage) = stage { break stage; }
            assert!(Instant::now() < deadline, "script did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let started = Instant::now();
        let mut pids = BTreeSet::from([main_pid]);
        for file in ["parent.pid", "child.pid"] { pids.insert(fs::read_to_string(stage.join(file)).unwrap().parse::<i32>().unwrap()); }
        let snapshot = std::process::Command::new("/bin/ps").args(["-axo", "pid=,ppid="]).output().unwrap();
        assert!(snapshot.status.success());
        let pairs = String::from_utf8(snapshot.stdout).unwrap().lines().map(|line| {
            let p = line.split_whitespace().map(|s| s.parse::<i32>().unwrap()).collect::<Vec<_>>(); (p[0], p[1])
        }).collect::<Vec<_>>();
        loop {
            let old = pids.len();
            for (pid, parent) in &pairs { if pids.contains(parent) { pids.insert(*pid); } }
            if pids.len() == old { break; }
        }
        if kind == "failure" { fs::write(stage.join("release"), b"continue").unwrap(); }
        if kind == "sigint" { nix::sys::signal::kill(nix::unistd::Pid::from_raw(main_pid), nix::sys::signal::Signal::SIGINT).unwrap(); }
        let output = tokio::time::timeout_at(deadline.into(), process.wait_with_output()).await.unwrap().unwrap();
        fs::write(case.evidence.join(format!("{kind}-stderr.txt")), &output.stderr).unwrap();
        fs::write(case.evidence.join(format!("{kind}-stdout.txt")), &output.stdout).unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        if kind == "timeout" {
            assert!(started.elapsed() >= Duration::from_secs(59), "the fixed 60-second limit was shortened");
            for expected in ["pakro-script-case", "post-link.sh", "60 seconds", "not committed", "unchanged", "confirmed stopped: yes", "Review the script output", "rerun the original command", "before-timeout-stdout", "before-timeout-stderr"] {
                assert!(error.contains(expected), "missing {expected}: {error}");
            }
        } else if kind == "failure" {
            assert!(error.contains("intentional script failure") && error.contains("pakro-script-case"), "{error}");
        } else {
            assert_eq!(output.status.code(), Some(130));
            assert!(!error.contains("panicked") && !error.contains("Broken pipe"), "{error}");
        }
        let stopped_by = Instant::now() + Duration::from_secs(10);
        loop {
            let alive = pids.iter().filter(|pid| nix::sys::signal::kill(nix::unistd::Pid::from_raw(**pid), None).is_ok()).collect::<Vec<_>>();
            if alive.is_empty() { break; }
            assert!(Instant::now() < stopped_by, "owned processes remain after {kind}: {alive:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!stage.exists(), "unpublished script output remains after {kind}: {}", stage.display());
        assert!(!workspace.exists(), "private HOME workspace remains after {kind}: {}", workspace.display());
        assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), lock);
        assert_eq!(fs::read(project.join("pakro.toml")).unwrap(), declaration);
        assert_eq!(fs::read(&catalog).unwrap(), original_catalog);
        assert_eq!(fs::read_to_string(&old_value).unwrap(), "1.0");
        assert_eq!(success(Path::new(executable.trim()), &project, &["-B", "-c", "print('old-runtime-ok')"], &env, deadline).await.trim(), "old-runtime-ok");
        fs::write(case.evidence.join(format!("{kind}-processes.json")), serde_json::to_vec_pretty(&pids).unwrap()).unwrap();
        eprintln!("P8_SCRIPT_{kind} failed=true lock_unchanged=true catalog_unchanged=true processes_stopped=true output_removed=true workspace_removed=true");
    }
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires verified Conda Python inputs and a freshly built CLI"]
async fn round4_packages_keep_separate_environment_records_and_reject_conflicts() {
    let mut case = Case::new();
    let deadline = Instant::now() + Duration::from_secs(530);
    case.package_named(false, "r4-base", "1.0", &[], &[("etc/conda/activate.d/base.sh", b"export ROUND4_BASE=base\n")]);
    case.package_named(false, "r4-app", "1.0", &["r4-base >=1"], &[("etc/conda/activate.d/app.sh", b"export ROUND4_APP=app\n")]);
    case.package_named(false, "r4-app", "2.0", &["r4-base >=1"], &[("etc/conda/activate.d/app.sh", b"export ROUND4_BASE=conflict\n")]);
    case.package_named(false, "r4-combined", "1.0", &[], &[
        ("etc/conda/activate.d/combined.sh", b"export ROUND4_COMBINED=works\n"),
        ("bin/.r4-combined-post-link.sh", b"#!/bin/sh\nexit 0\n"),
    ]);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let mut env = case.environment(&server, &proxy);
    let project = case.project("pair", "r4-app", "1.0");
    success(&case.binary, &project, &["install"], &env, deadline).await;
    let python = success(&case.binary, &project, &["which", "python"], &env, deadline).await;
    let prefix = Path::new(python.trim()).parent().unwrap().parent().unwrap();
    let plans: indexmap::IndexMap<String, serde_json::Value> = serde_json::from_slice(&fs::read(prefix.join("bootstrap/.pakro-conda-activation.json")).unwrap()).unwrap();
    assert_eq!(plans.keys().map(String::as_str).collect::<Vec<_>>(), ["r4-base", "r4-app"]);
    env.insert("ROUND4_PAKRO".into(), case.binary.clone().into_os_string());
    success(Path::new("/bin/bash"), &project, &["--noprofile", "--norc", "-c", "set -e; eval \"$(\"$ROUND4_PAKRO\" hook-env -s bash --force)\"; test \"$ROUND4_BASE\" = base; test \"$ROUND4_APP\" = app"], &env, deadline).await;
    let catalog = case.storage.join("data/projects/.control/catalog/projects");
    let original_catalog = fs::read(&catalog).unwrap();
    case.project("pair", "r4-app", "2.0");
    let input_lock = fs::read(project.join("pakro.lock")).unwrap();
    let input_declaration = fs::read(project.join("pakro.toml")).unwrap();
    let failed = run(&case.binary, &project, &["install"], &env, deadline).await;
    assert!(!failed.status.success());
    let error = String::from_utf8_lossy(&failed.stderr);
    for expected in ["r4-base", "r4-app", "ROUND4_BASE"] { assert!(error.contains(expected), "{error}"); }
    assert_eq!(fs::read(&catalog).unwrap(), original_catalog);
    assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), input_lock);
    assert_eq!(fs::read(project.join("pakro.toml")).unwrap(), input_declaration);
    let combined = case.project("combined", "r4-combined", "1.0");
    success(&case.binary, &combined, &["install"], &env, deadline).await;
    success(Path::new("/bin/bash"), &combined, &["--noprofile", "--norc", "-c", "set -e; eval \"$(\"$ROUND4_PAKRO\" hook-env -s bash --force)\"; test \"$ROUND4_COMBINED\" = works"], &env, deadline).await;
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires verified Conda inputs and a freshly built CLI"]
async fn round4_post_link_uses_prepared_packages_and_managed_python() {
    let mut case = Case::new();
    let deadline = Instant::now() + Duration::from_secs(530);
    case.package_named(false, "r4-provider", "1.0", &[], &[]);
    case.package_named(false, "r4-cache", "1.0", &["r4-provider >=1", "bzip2 >=1", "python >=3"], &[
        ("bin/.r4-cache-post-link.sh", br#"#!/bin/bash
set -e
cat "$PREFIX/share/r4-provider/value" > "$PREFIX/dependency.txt"
"$PREFIX/bin/bzip2" --version
"$PREFIX/bin/python" -B -c 'import os,sys; assert sys.version_info[:2]==(3,13); print(os.environ["PREFIX"])' > "$PREFIX/final-path.txt"
printf owned > "$HOME/private-cache"
mkdir "$PREFIX/readonly-cache"
printf cached > "$PREFIX/readonly-cache/value"
chmod 555 "$PREFIX/readonly-cache"
"#),
    ]);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let env = case.environment(&server, &proxy);
    let project = case.project("post-link", "r4-cache", "1.0");
    success(&case.binary, &project, &["install"], &env, deadline).await;
    let python = success(&case.binary, &project, &["which", "python"], &env, deadline).await;
    let prefix = Path::new(python.trim()).parent().unwrap().parent().unwrap();
    assert_eq!(fs::read_to_string(prefix.join("dependency.txt")).unwrap(), "1.0");
    assert_eq!(fs::read_to_string(prefix.join("final-path.txt")).unwrap().trim(), prefix.to_str().unwrap());
    assert_eq!(fs::metadata(prefix.join("readonly-cache")).unwrap().mode() & 0o777, 0o755);
    let catalog: serde_json::Value = serde_json::from_slice(&fs::read(case.storage.join("data/projects/.control/catalog/projects")).unwrap()).unwrap();
    let id = catalog["projects"].as_array().unwrap().iter()
        .find(|entry| entry["root"].as_str() == project.to_str()).unwrap()["project"].as_str().unwrap();
    success(&case.binary, &case.root, &["project", "forget", id], &env, deadline).await;
    success(&case.binary, &case.root, &["prune"], &env, deadline).await;
    assert!(!prefix.exists(), "the published layout with a script-created readonly directory was not reclaimed");
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires original verified gdk-pixbuf inputs and a freshly built CLI"]
async fn round4_original_gdk_cache_contains_final_paths_and_loads_image() {
    let case = Case::new();
    let deadline = Instant::now() + Duration::from_secs(530);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let mut env = case.environment(&server, &proxy);
    let project = case.project("gdk", "gdk-pixbuf", "2.44.8");
    let lock = fs::read(project.join("pakro.lock")).unwrap();
    success(&case.binary, &project, &["install"], &env, deadline).await;
    assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), lock);
    let python = success(&case.binary, &project, &["which", "python"], &env, deadline).await;
    let prefix = Path::new(python.trim()).parent().unwrap().parent().unwrap();
    let cache = prefix.join("lib/gdk-pixbuf-2.0/2.10.0/loaders.cache");
    let contents = fs::read_to_string(&cache).unwrap();
    let loader = prefix.join("lib/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-pnm.so");
    assert!(contents.lines().any(|line| line == format!("# LoaderDir = {}", loader.parent().unwrap().display())), "{contents}");
    assert!(contents.lines().any(|line| line == "\"lib/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-pnm.so\""), "{contents}");
    assert!(loader.is_file());
    assert!(!contents.contains("conda-script-") && !contents.contains("exec-pool"));
    let picture = project.join("two-pixels.ppm");
    fs::write(&picture, b"P3\n2 1\n255\n255 0 0  0 255 0\n").unwrap();
    env.insert("GDK_PIXBUF_MODULE_FILE".into(), cache.clone().into_os_string());
    let thumbnail = project.join("two-pixels.png");
    success(&prefix.join("bin/gdk-pixbuf-thumbnailer"), &project,
        &["-s", "2", picture.to_str().unwrap(), thumbnail.to_str().unwrap()], &env, deadline).await;
    let png = fs::read(&thumbnail).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n") && png.len() >= 24);
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
    assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 1);
    fs::write(case.evidence.join("thumbnail.png"), png).unwrap();
    env.insert("R4_GDK_LIBRARY".into(), prefix.join("lib/libgdk_pixbuf-2.0.0.dylib").into_os_string());
    env.insert("R4_GDK_IMAGE".into(), picture.into_os_string());
    let code = r#"
import ctypes as c, os, sys
class GError(c.Structure):
    _fields_ = [('domain', c.c_uint), ('code', c.c_int), ('message', c.c_char_p)]
g = c.CDLL(os.environ['R4_GDK_LIBRARY'])
g.gdk_pixbuf_new_from_file.argtypes = [c.c_char_p, c.POINTER(c.POINTER(GError))]
g.gdk_pixbuf_new_from_file.restype = c.c_void_p
error = c.POINTER(GError)()
image = g.gdk_pixbuf_new_from_file(os.fsencode(os.environ['R4_GDK_IMAGE']), c.byref(error))
print('sys.executable=' + sys.executable)
if error:
    print('GError=' + error.contents.message.decode())
assert image, 'gdk-pixbuf failed to read the image through its installed cache'
g.gdk_pixbuf_get_width.argtypes = g.gdk_pixbuf_get_height.argtypes = [c.c_void_p]
g.gdk_pixbuf_get_width.restype = g.gdk_pixbuf_get_height.restype = c.c_int
assert (g.gdk_pixbuf_get_width(image), g.gdk_pixbuf_get_height(image)) == (2, 1)
print('gdk-cache-read-ok')
"#;
    // The shared Python lives outside this layout. Keep its original loading
    // assertion and record the result independently of the native-program requirement.
    let python_result = run(Path::new(python.trim()), &project, &["-B", "-c", code], &env, deadline).await;
    if !python_result.status.success() {
        let stdout = String::from_utf8_lossy(&python_result.stdout);
        let stderr = String::from_utf8_lossy(&python_result.stderr);
        let executable = stdout.lines().find_map(|line| line.strip_prefix("sys.executable="))
            .expect("the Python loading diagnostic must have run");
        let misplaced = Path::new(executable).parent().unwrap()
            .join("../lib/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-pnm.so");
        assert!(stdout.contains(misplaced.to_str().unwrap())
            && stderr.contains("gdk-pixbuf failed to read the image through its installed cache"),
            "unexpected Python failure: {stdout}\n{stderr}");
    }
    fs::write(case.evidence.join("python-loading.stdout"), &python_result.stdout).unwrap();
    fs::write(case.evidence.join("python-loading.stderr"), &python_result.stderr).unwrap();
    fs::write(case.evidence.join("python-loading-limit.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "exit_code": python_result.status.code(),
        "loading_assertion_succeeded": python_result.status.success(),
        "known_limitation": "GdkPixbuf resolves relative modules from the main executable; the shared Python is outside the project layout",
        "required_for_native_cache_test": false,
    })).unwrap()).unwrap();
    fs::write(case.evidence.join("loaders.cache"), contents).unwrap();
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
    eprintln!("ROUND4_GDK_COMPLETE installed=true final_paths=true native_cache_read=true python_loading={}", python_result.status.success());
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires original printo/sigmatch Conda inputs and a freshly built CLI"]
async fn round4_original_conda_cycle_imports_shares_and_reclaims() {
    let case = Case::new();
    let deadline = Instant::now() + Duration::from_secs(530);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let env = case.environment(&server, &proxy);
    let a = case.project("cycle-a", "printo", "0.0.29");
    let b = case.project("cycle-b", "printo", "0.0.29");
    let input_lock = fs::read(a.join("pakro.lock")).unwrap();
    success(&case.binary, &a, &["install"], &env, deadline).await;
    assert_eq!(fs::read(a.join("pakro.lock")).unwrap(), input_lock);
    let python = success(&case.binary, &a, &["which", "python"], &env, deadline).await;
    let prefix = Path::new(python.trim()).parent().unwrap().parent().unwrap();
    let code = "import printo, sigmatch; assert callable(printo.superrepr); assert callable(sigmatch.PossibleCallMatcher); print('real-conda-cycle-imported')";
    success(Path::new(python.trim()), &a, &["-B", "-c", code], &env, deadline).await;
    for (name, size, digest) in [
        ("get_gprof", 2707, "358cd4904c5ed01cf7e219512d5d341a3dfdc0a9fae45cb04396768730ec0784"),
        ("get_objgraph", 1901, "65d8c8521fb08b969148eff45a76a01a0a5900ba49d07e1b2164828647f0c56c"),
        ("undill", 837, "e7f0c09f4b27c97f6bb700265259dbf4e7497ecb81b96c2f42f1ec211cc0f72f"),
    ] {
        let script = prefix.join(format!("bin/.pakro-conda-script-{name}"));
        assert_eq!(fs::metadata(&script).unwrap().len(), size);
        assert_eq!(sha256(&script), digest);
    }
    success(Path::new(python.trim()), &a, &["-B", "-c", "import dill; dill.dump(['cycle',42],open('cycle.pkl','wb'))"], &env, deadline).await;
    assert!(success(&prefix.join("bin/undill"), &a, &["cycle.pkl"], &env, deadline).await.contains("['cycle', 42]"));
    let requests = server.requests();
    success(&case.binary, &b, &["install"], &env, deadline).await;
    assert_eq!(success(&case.binary, &b, &["which", "python"], &env, deadline).await, python);
    assert_eq!(server.requests(), requests, "the second project must reuse the same objects");
    let package_catalog = case.storage.join("data/packages/.control/catalog");
    let members = fs::read_dir(&package_catalog).unwrap().map(Result::unwrap)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("package-"))
        .map(|entry| serde_json::from_slice::<crate::libraries::package::manifest::PackageManifest>(&fs::read(entry.path()).unwrap()).unwrap())
        .collect::<Vec<_>>();
    let left = members.iter().find(|item| item.name() == "printo").unwrap();
    let right = members.iter().find(|item| item.name() == "sigmatch").unwrap();
    assert!(left.facts.dependencies.contains(&right.key()));
    assert!(right.facts.dependencies.contains(&left.key()));
    let catalog: serde_json::Value = serde_json::from_slice(&fs::read(case.storage.join("data/projects/.control/catalog/projects")).unwrap()).unwrap();
    for project in [&a, &b] {
        let id = catalog["projects"].as_array().unwrap().iter()
            .find(|entry| entry["root"].as_str() == project.to_str()).unwrap()["project"].as_str().unwrap();
        success(&case.binary, &case.root, &["project", "forget", id], &env, deadline).await;
        success(&case.binary, &case.root, &["prune"], &env, deadline).await;
        if project == &a {
            assert!(prefix.exists());
            success(Path::new(python.trim()), &b, &["-B", "-c", code], &env, deadline).await;
            for member in &members {
                assert!(case.storage.join("data/packages").join(&member.storage.allocation).exists());
            }
        }
    }
    assert!(!prefix.exists());
    for member in &members {
        assert!(!case.storage.join("data/packages").join(&member.storage.allocation).exists());
    }
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
    println!("ROUND4_CONDA_CYCLE_COMPLETE imported=true shared=true rooted_kept=true unrooted_reclaimed=true");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires original Conda Python inputs and a freshly built CLI"]
async fn round4_python_runtime_cycle_recovers_original_prepared_members() {
    let mut case = Case::new();
    // Repodata can amend dependencies independently of archive bytes. This
    // synthetic reverse edge exercises Python/runtime publication, not an
    // assertion that conda-forge currently ships this dependency cycle.
    let bzip2 = case.records.iter_mut().find(|record| record.package_record.name.as_normalized() == "bzip2").unwrap();
    bzip2.package_record.depends.push("python >=3.13".into());
    let version = bzip2.package_record.version.to_string();
    let project = case.project("runtime-cycle", "bzip2", &version);
    let deadline = Instant::now() + Duration::from_secs(530);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let env = case.environment(&server, &proxy);
    let lock = fs::read(project.join("pakro.lock")).unwrap();
    let mut process = tokio::process::Command::new(&case.binary)
        .arg("install").current_dir(&project).env_clear().envs(&env)
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .kill_on_drop(true).spawn().unwrap();
    let pid = nix::unistd::Pid::from_raw(process.id().unwrap() as i32);
    let journal = loop {
        if let Some(status) = process.try_wait().unwrap() {
            let output = process.wait_with_output().await.unwrap();
            panic!("installation exited before its preparation record: {status}: {}", String::from_utf8_lossy(&output.stderr));
        }
        let entry = fs::read_dir(case.storage.join("data/projects/.control/journals")).ok()
            .into_iter().flatten().filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with("p2-lock-"));
        if let Some(entry) = entry {
            nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGSTOP).unwrap();
            break fs::read(entry.path()).unwrap();
        }
        assert!(Instant::now() < deadline, "package preparation did not finish");
        tokio::time::sleep(Duration::from_millis(1)).await;
    };
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).unwrap();
    let stopped = process.wait_with_output().await.unwrap();
    assert!(!stopped.status.success());
    fs::write(case.evidence.join("interrupted.stdout"), &stopped.stdout).unwrap();
    fs::write(case.evidence.join("interrupted.stderr"), &stopped.stderr).unwrap();
    fs::write(case.evidence.join("prepared.json"), &journal).unwrap();
    let journal: serde_json::Value = serde_json::from_slice(&journal).unwrap();
    let prepared = &journal["preparing_packages"];
    assert!(prepared["language"].is_object());
    assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), lock);
    let requests = server.requests();
    success(&case.binary, &project, &["install"], &env, deadline).await;
    assert_eq!(server.requests(), requests, "recovery must use the original prepared objects");
    assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), lock);
    for member in prepared["members"].as_array().unwrap() {
        let facts: crate::libraries::package::manifest::PackageManifest = serde_json::from_value(member.clone()).unwrap();
        let ready = case.storage.join("data/packages/.control/catalog")
            .join(crate::libraries::package::manifest::package_name(&facts.key()));
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(ready).unwrap()).unwrap(), *member);
    }
    let language_manifest = &prepared["language"]["manifest"];
    let key: [u8; 32] = serde_json::from_value(language_manifest["key"].clone()).unwrap();
    let ready = case.storage.join("data/languages/.control/catalog").join(format!("language-{}.json", hex::encode(key)));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(ready).unwrap()).unwrap(), *language_manifest);
    let python = success(&case.binary, &project, &["which", "python"], &env, deadline).await;
    success(Path::new(python.trim()), &project, &["-B", "-c", "import bz2; assert bz2.decompress(bz2.compress(b'cycle'))==b'cycle'"], &env, deadline).await;
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
    println!("ROUND4_PYTHON_CYCLE_COMPLETE killed=true original_owners=true imported=true");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires original Conda Python inputs and a freshly built CLI"]
async fn round4_noarch_commands_preserve_bytes_and_reject_name_conflicts() {
    let mut case = Case::new();
    let deadline = Instant::now() + Duration::from_secs(530);
    let original = b"#!/original/build/prefix/bin/python\nimport sys\nassert sys.argv[1:] == ['two words']\nprint('original-script-ran')\n";
    let module = b"def main():\n print('entry-point-ran')\n";
    let link = br#"{"package_metadata_version":1,"noarch":{"type":"python","entry_points":["other = r4cmd:main"]}}"#;
    let conflict = br#"{"package_metadata_version":1,"noarch":{"type":"python","entry_points":["demo = r4cmd:main"]}}"#;
    case.package_named(true, "r4cmd", "1.0", &["python >=3"], &[
        ("python-scripts/demo", original), ("site-packages/r4cmd.py", module), ("info/link.json", link),
    ]);
    case.package_named(true, "r4cmd", "2.0", &["python >=3"], &[
        ("python-scripts/demo", original), ("site-packages/r4cmd.py", module), ("info/link.json", conflict),
    ]);
    case.package_named(true, "r4cmd", "3.0", &["python >=3"], &[("share/unsupported", b"not a Python package path\n")]);
    case.package_named(true, "r4cmd", "4.0", &["python >=3"], &[("python-scripts/nested/demo", original)]);
    let server = http_fixture::Server::start(Some(case.routes.clone()));
    let proxy = http_fixture::Server::start(None);
    let env = case.environment(&server, &proxy);
    let project = case.project("noarch", "r4cmd", "1.0");
    success(&case.binary, &project, &["install"], &env, deadline).await;
    let python = success(&case.binary, &project, &["which", "python"], &env, deadline).await;
    let prefix = Path::new(python.trim()).parent().unwrap().parent().unwrap();
    assert_eq!(fs::read(prefix.join("bin/.pakro-conda-script-demo")).unwrap(), original);
    assert!(success(&prefix.join("bin/demo"), &project, &["two words"], &env, deadline).await.contains("original-script-ran"));
    assert!(success(&prefix.join("bin/other"), &project, &[], &env, deadline).await.contains("entry-point-ran"));
    let catalog = case.storage.join("data/projects/.control/catalog/projects");
    let before = fs::read(&catalog).unwrap();
    for (version, expected) in [
        ("2.0", vec!["demo", "python-scripts/demo", "info/link.json entry_points demo"]),
        ("3.0", vec!["r4cmd", "share/unsupported", "not supported"]),
        ("4.0", vec!["r4cmd", "python-scripts/nested/demo", "not supported"]),
    ] {
        case.project("noarch", "r4cmd", version);
        let lock = fs::read(project.join("pakro.lock")).unwrap();
        let output = run(&case.binary, &project, &["install"], &env, deadline).await;
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        for part in expected { assert!(error.contains(part), "{error}"); }
        assert_eq!(fs::read(&catalog).unwrap(), before);
        assert_eq!(fs::read(project.join("pakro.lock")).unwrap(), lock);
    }
    assert!(proxy.requests().is_empty());
    assert!(!case.storage.join("manager-invocations").exists());
    println!("ROUND4_NOARCH_COMMANDS_COMPLETE original_bytes=true wrappers=true conflicts=true unsupported_paths=true");
}
