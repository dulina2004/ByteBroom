use super::*;

#[cfg(windows)]
fn inventory(root: &Path) -> Registry {
    use crate::scanner::{self, ScanRequest};
    let mut scan = scanner::scan(
        ScanRequest {
            root: root.to_owned(),
        },
        &Cancellation::default(),
        |_| (),
    );
    Registry::from_scan(&mut scan)
}

#[cfg(windows)]
fn fixture() -> tempfile::TempDir {
    // Keep disposable projects outside protected profile and AppData locations.
    let workspace = std::env::current_dir().unwrap();
    let scratch = workspace.join("target").join("cleanup-test-fixtures");
    std::fs::create_dir_all(&scratch).unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("owned-")
        .tempdir_in(scratch)
        .unwrap();
    for (name, bytes) in [
        ("web-雪/package.json", 2),
        ("web-雪/package-lock.json", 3),
        ("web-雪/src/app.js", 17),
        ("web-雪/node_modules/pkg/package.json", 7),
        ("web-雪/node_modules/pkg/payload", 11),
        ("rust/Cargo.toml", 2),
        ("rust/target/.rustc_info.json", 2),
        ("rust/target/debug/executable.exe", 13),
        ("python/pyproject.toml", 2),
        ("python/__pycache__/module.pyc", 9),
        ("python/.venv/pyvenv.cfg", 2),
        ("unknown/target/important", 22),
    ] {
        let path = fixture.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![b'f'; bytes]).unwrap();
    }
    fixture
}

fn id(session: &Session, name: &str) -> usize {
    session
        .registry()
        .candidates
        .values()
        .find(|item| item.name == name)
        .unwrap()
        .id
}

#[cfg(windows)]
#[test]
fn production_removal_requires_confirmation_and_preserves_unapproved_fixture_paths() {
    let fixture = fixture();
    let root = fixture.path();
    let cache = root.join("python/__pycache__");
    let protected = [
        "web-雪/package.json",
        "web-雪/package-lock.json",
        "web-雪/src/app.js",
        "web-雪/node_modules/pkg/package.json",
        "web-雪/node_modules/pkg/payload",
        "rust/Cargo.toml",
        "rust/target/debug/executable.exe",
        "python/pyproject.toml",
        "python/.venv/pyvenv.cfg",
        "unknown/target/important",
    ]
    .map(|path| (path, std::fs::read(root.join(path)).unwrap()));
    let mut session = Session::default();
    session.replace(inventory(root));
    let selected = id(&session, "__pycache__");
    assert!(session.set_selected(selected, true));
    let stop = Cancellation::default();
    let plan = preview(session.request().unwrap(), &stop, |_, _| ());
    assert!(
        plan.can_execute(),
        "rejected: {:?}, blocks: {:?}",
        plan.rejected,
        plan.blocks
    );
    let key = plan.key();
    assert!(session.publish(plan));
    assert!(session.authorize_permanent(&key, true).is_none());
    assert!(session.begin_confirmation(&key));
    assert!(session.authorize_permanent(&key, false).is_none());
    session.close_confirmation();
    assert!(session.authorize_permanent(&key, true).is_none());
    assert_eq!(std::fs::read(cache.join("module.pyc")).unwrap(), [b'f'; 9]);
    assert!(session.begin_confirmation(&key));
    let approval = session.authorize_permanent(&key, true).unwrap();
    assert!(session.authorize_permanent(&key, true).is_none());
    assert!(cache.exists());
    // The only mutating operation receives a plan originating at this test's
    // exclusively owned TempDir. The set of approved targets comes from its scan.
    let report = execute(approval, &stop, |_, _, _, _| ());
    assert_eq!(report.rows.len(), 1);
    let result = &report.rows[0].outcome;
    assert_eq!(
        result.error,
        None,
        "{:?}",
        result.error.map(ExecutionError::message)
    );
    assert!(result.removed.directory);
    assert_eq!((result.removed.files, result.removed.bytes), (1, 9));
    assert!(!cache.exists());
    for (path, expected) in protected {
        assert_eq!(std::fs::read(root.join(path)).unwrap(), expected);
    }
}

#[cfg(windows)]
fn approved_cache(root: &Path) -> Approval {
    approve_targets(root, &["__pycache__"])
}

#[cfg(windows)]
fn approve_targets(root: &Path, names: &[&str]) -> Approval {
    let mut session = Session::default();
    session.replace(inventory(root));
    for name in names {
        assert!(session.set_selected(id(&session, name), true));
    }
    let plan = preview(
        session.request().unwrap(),
        &Cancellation::default(),
        |_, _| (),
    );
    assert!(
        plan.can_execute(),
        "rejected: {:?}, blocked: {:?}",
        plan.rejected,
        plan.blocks
    );
    let key = plan.key();
    assert!(session.publish(plan));
    assert!(session.begin_confirmation(&key));
    session.authorize_permanent(&key, true).unwrap()
}

#[cfg(windows)]
#[test]
fn production_removes_all_supported_artifact_types_from_one_plan() {
    let fixture = fixture();
    let root = fixture.path();
    for relative in [
        "rust/src/main.rs",
        "rust/Cargo.lock",
        "python/main.py",
        "python/.pytest_cache/v/cache/nodeids",
        "python/.mypy_cache/3.13/module.meta.json",
        "python/.ruff_cache/0.15/files",
        "personal/important-document.txt",
    ] {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, relative).unwrap();
    }
    let targets = [
        ("web-雪/node_modules", 2, 2, 18),
        ("rust/target", 2, 2, 15),
        ("python/__pycache__", 1, 1, 9),
        ("python/.pytest_cache", 1, 3, 36),
        ("python/.mypy_cache", 1, 2, 40),
        ("python/.ruff_cache", 1, 2, 29),
    ];
    let protected = [
        "web-雪/package.json",
        "web-雪/package-lock.json",
        "web-雪/src/app.js",
        "rust/Cargo.toml",
        "rust/Cargo.lock",
        "rust/src/main.rs",
        "python/pyproject.toml",
        "python/main.py",
        "python/.venv/pyvenv.cfg",
        "personal/important-document.txt",
        "unknown/target/important",
    ]
    .map(|path| (root.join(path), std::fs::read(root.join(path)).unwrap()));
    let approval = approve_targets(
        root,
        &[
            "node_modules",
            "target",
            "__pycache__",
            ".pytest_cache",
            ".mypy_cache",
            ".ruff_cache",
        ],
    );
    assert!(
        targets
            .iter()
            .all(|(path, _, _, _)| root.join(path).is_dir())
    );
    let report = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    assert_eq!(report.rows.len(), targets.len());
    for (path, files, directories, bytes) in targets {
        let path = root.join(path);
        let outcome = &report
            .rows
            .iter()
            .find(|row| row.path == path)
            .unwrap()
            .outcome;
        assert_eq!(
            outcome.error,
            None,
            "{:?}: {:?}",
            path.file_name(),
            outcome.error.map(ExecutionError::message)
        );
        assert!(outcome.removed.directory);
        assert!(!path.exists());
        assert_eq!(
            (
                outcome.removed.files,
                outcome.removed.directories,
                outcome.removed.bytes
            ),
            (files, directories, bytes)
        );
    }
    for (path, expected) in protected {
        assert_eq!(std::fs::read(path).unwrap(), expected);
    }
}

#[cfg(windows)]
#[test]
fn direct_cleanup_authorizes_only_one_current_candidate_and_keeps_bulk_selection_separate() {
    let fixture = fixture();
    let root = fixture.path();
    let preserved = [
        "web-雪/package.json",
        "web-雪/package-lock.json",
        "web-雪/src/app.js",
        "rust/Cargo.toml",
        "rust/target/debug/executable.exe",
        "unknown/target/important",
    ]
    .map(|name| {
        let path = root.join(name);
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    });
    let mut session = Session::default();
    session.replace(inventory(root));
    let node = id(&session, "node_modules");
    let cargo = id(&session, "target");
    assert!(session.set_selected(cargo, true));
    assert!(session.request_one(id(&session, ".venv")).is_none());
    assert!(session.request_one(usize::MAX).is_none());
    let stop = Cancellation::default();
    let request = session.request_one(node).unwrap();
    let stale = preview(request, &stop, |_, _| ());
    session.replace(inventory(root));
    assert!(!session.publish(stale));
    assert!(session.set_selected(cargo, true));
    let plan = preview(session.request_one(node).unwrap(), &stop, |_, _| ());
    assert_eq!(plan.ready().map(|item| item.id).collect::<Vec<_>>(), [node]);
    let key = plan.key();
    assert!(session.publish(plan));
    assert!(session.begin_confirmation(&key));
    session.close_confirmation();
    assert!(session.authorize_permanent(&key, true).is_none());
    assert!(root.join("web-雪/node_modules/pkg/payload").is_file());
    assert!(session.begin_confirmation(&key));
    assert!(session.selected(cargo));
    let approval = session.authorize_permanent(&key, true).unwrap();
    let report = execute(approval, &stop, |_, _, _, _| ());
    assert_eq!(report.rows.len(), 1);
    assert!(report.rows[0].outcome.removed.directory);
    assert!(!root.join("web-雪/node_modules").exists());
    for (path, bytes) in preserved {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

#[cfg(windows)]
#[test]
fn measured_default_npm_cache_requires_approval_and_preserves_its_siblings() {
    let fixture = fixture();
    let local = fixture.path().join("AppData/Local");
    let parent = local.join("npm-cache");
    let cache = parent.join("_cacache");
    let blob_directory = cache.join("content-v2/sha512/ab/cd");
    let index = cache.join("index-v5/12/ef");
    std::fs::create_dir_all(&blob_directory).unwrap();
    std::fs::create_dir_all(&index).unwrap();
    std::fs::create_dir_all(cache.join("tmp")).unwrap();
    let blob = blob_directory.join("a".repeat(124));
    std::fs::write(&blob, b"fixture cache").unwrap();
    std::fs::write(index.join("b".repeat(60)), b"fixture index").unwrap();
    let log = parent.join("install.log");
    std::fs::write(&log, b"keep").unwrap();
    let stop = Cancellation::default();
    let review = |session: &mut Session| {
        let found = crate::global_caches::measured_default_fixture(
            crate::global_caches::Tool::Npm,
            local.clone(),
        );
        let item = found.resources.first().unwrap();
        let request = session.request_cache(item).unwrap();
        preview(request, &stop, |_, _| ())
    };
    let mut session = Session::default();
    let custom = crate::global_caches::discover_fixture(
        crate::global_caches::Tool::Npm,
        &[crate::global_caches::CustomRoot {
            tool: crate::global_caches::Tool::Npm,
            path: parent.clone(),
        }],
    );
    assert!(session.request_cache(&custom.resources[0]).is_none());
    let unexpected = cache.join("personal.txt");
    std::fs::write(&unexpected, b"keep").unwrap();
    let blocked = review(&mut session);
    assert!(!blocked.can_execute());
    assert!(unexpected.is_file());
    std::fs::rename(&unexpected, parent.join("personal.txt")).unwrap();

    let plan = review(&mut session);
    assert!(plan.can_execute(), "{:?}", plan.blocks);
    let key = plan.key();
    assert!(session.publish(plan));
    assert!(session.authorize_permanent(&key, true).is_none());
    assert!(blob.is_file());
    assert!(session.begin_confirmation(&key));
    let approval = session.authorize_permanent(&key, true).unwrap();
    let report = execute(approval, &stop, |_, _, _, _| ());
    assert!(report.global);
    let outcome = &report.rows[0].outcome;
    assert!(outcome.removed.directory, "{:?}", outcome.error);
    assert!(!cache.exists());
    assert_eq!(std::fs::read(log).unwrap(), b"keep");
    assert_eq!(std::fs::read(parent.join("personal.txt")).unwrap(), b"keep");
}

#[cfg(windows)]
#[test]
fn cleans_only_verified_arduino_staging_after_confirmation() {
    use std::fs;

    use crate::global_caches::{Tool, measured_default_fixture};

    let fixture = fixture();
    let local = fixture.path().join("AppData/Local");
    let data = local.join("Arduino15");
    let cache = data.join("staging");
    let board_archive = cache.join("packages/esp32-tools.tar.xz");
    let library_archive = cache.join("libraries/Servo-1.3.0.zip");
    let installed = data.join("packages/esp32/hardware/esp32/3.0.0/platform.txt");
    let sketchbook = fixture.path().join("Arduino/libraries/Servo/src/Servo.h");
    for path in [&board_archive, &library_archive, &installed, &sketchbook] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"fixture").unwrap();
    }

    let stop = Cancellation::default();
    let review = |session: &mut Session| {
        let inventory = measured_default_fixture(Tool::Arduino, local.clone());
        assert_eq!(inventory.resources.len(), 1);
        let request = session.request_cache(&inventory.resources[0]).unwrap();
        preview(request, &stop, |_, _| ())
    };
    let mut session = Session::default();
    let missing_index = review(&mut session);
    assert!(matches!(
        missing_index.rejected(),
        [(_, Rejection::Evidence)]
    ));

    let index = data.join("package_index.json");
    fs::write(&index, b"{}").unwrap();
    let unexpected = cache.join("packages/download.zip.part");
    fs::write(&unexpected, b"in progress").unwrap();
    let blocked = review(&mut session);
    assert!(!blocked.can_execute());
    assert!(board_archive.is_file() && unexpected.is_file());
    fs::rename(unexpected, data.join("download.zip.part")).unwrap();

    let plan = review(&mut session);
    let key = plan.key();
    assert!(session.publish(plan) && session.begin_confirmation(&key));
    let approval = session.authorize_permanent(&key, true).unwrap();
    let moved_index = data.join("moved-index.json");
    fs::rename(&index, &moved_index).unwrap();
    let report = execute(approval, &stop, |_, _, _, _| ());
    assert_eq!(
        report.rows[0].outcome.error,
        Some(ExecutionError::Validation(Rejection::Evidence))
    );
    assert!(board_archive.is_file() && library_archive.is_file());
    fs::rename(moved_index, &index).unwrap();

    let plan = review(&mut session);
    assert!(plan.can_execute(), "{:?}", plan.blocks);
    let key = plan.key();
    assert!(session.publish(plan));
    assert!(session.authorize_permanent(&key, true).is_none());
    assert!(session.begin_confirmation(&key));
    assert!(session.authorize_permanent(&key, false).is_none());
    let approval = session.authorize_permanent(&key, true).unwrap();
    assert!(session.authorize_permanent(&key, true).is_none());
    let report = execute(approval, &stop, |_, _, _, _| ());
    assert!(report.global);
    let outcome = &report.rows[0].outcome;
    assert!(outcome.removed.directory, "{:?}", outcome.error);
    assert_eq!(outcome.removed.files, 2);
    assert!(!cache.exists());
    for path in [
        &installed,
        &sketchbook,
        &index,
        &data.join("download.zip.part"),
    ] {
        assert!(path.is_file(), "{} was removed", path.display());
    }
}

#[cfg(windows)]
#[test]
fn production_blocks_replaced_nested_entries_and_new_junctions() {
    let fixture = fixture();
    let root = fixture.path();
    let dependency = root.join("web-雪/node_modules/pkg");
    let replaced = dependency.join("payload");
    let approval = approve_targets(root, &["node_modules"]);
    std::fs::rename(&replaced, root.join("payload-original")).unwrap();
    std::fs::write(&replaced, [b'x'; 11]).unwrap();
    let result = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    assert_eq!(result.rows[0].outcome.error, Some(ExecutionError::Changed));
    assert_eq!(result.rows[0].outcome.removed.files, 0);
    assert_eq!(std::fs::read(&replaced).unwrap(), [b'x'; 11]);

    let approval = approve_targets(root, &["node_modules"]);
    let neighbor = root.join("web-雪/src");
    crate::scanner::tests::junction(&dependency.join("redirected"), &neighbor);
    let result = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    assert!(result.rows[0].outcome.error.is_some());
    assert_eq!(result.rows[0].outcome.removed.files, 0);
    assert_eq!(
        std::fs::read(dependency.join("package.json")).unwrap(),
        [b'f'; 7]
    );
    assert_eq!(std::fs::read(neighbor.join("app.js")).unwrap(), [b'f'; 17]);
}

#[cfg(windows)]
#[test]
fn new_child_during_execution_is_preserved_and_removal_is_partial() {
    let fixture = fixture();
    let root = fixture.path();
    let package = root.join("web-雪/node_modules/pkg");
    let new_file = package.join("new-build-output");
    let approval = approve_targets(root, &["node_modules"]);
    let report = execute(approval, &Cancellation::default(), |_, _, _, files| {
        if files == 1 {
            std::fs::write(&new_file, b"unapproved contents").unwrap();
        }
    });
    let outcome = &report.rows[0].outcome;
    assert_eq!(outcome.error, Some(ExecutionError::Windows(145)));
    assert_eq!(outcome.removed.files, 2);
    assert!(!outcome.removed.directory);
    assert_eq!(std::fs::read(new_file).unwrap(), b"unapproved contents");
}

#[cfg(windows)]
#[test]
fn unrelated_inaccessible_directory_does_not_block_a_measured_artifact() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
    };

    let fixture = fixture();
    let root = fixture.path();
    let unrelated = root.join("unrelated");
    std::fs::create_dir(&unrelated).unwrap();
    std::fs::write(unrelated.join("private"), b"preserved").unwrap();
    let locked = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&unrelated)
        .unwrap();
    let blocked_artifact = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root.join("web-雪/node_modules/pkg"))
        .unwrap();
    let mut session = Session::default();
    session.replace(inventory(root));
    let node = id(&session, "node_modules");
    assert_eq!(
        session.registry.candidates[&node].eligibility,
        Eligibility::Incomplete
    );
    assert!(!session.set_selected(node, true));
    drop(blocked_artifact);

    let approval = approve_targets(root, &["node_modules"]);
    let report = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    assert!(report.rows[0].outcome.removed.directory);
    assert!(!root.join("web-雪/node_modules").exists());
    drop(locked);
    assert_eq!(
        std::fs::read(unrelated.join("private")).unwrap(),
        b"preserved"
    );
}

#[cfg(windows)]
#[test]
fn mixed_selection_executes_only_the_previewed_ready_targets() {
    let fixture = fixture();
    let root = fixture.path();
    let blocked = root.join("web-雪/node_modules");
    let secret = blocked.join("pkg/.env");
    std::fs::write(&secret, b"preserved").unwrap();
    let stream = root.join("rust/target/debug/executable.exe:notes");
    std::fs::write(&stream, b"preserved").unwrap();
    let mut session = Session::default();
    session.replace(inventory(root));
    for name in ["node_modules", "target", "__pycache__"] {
        assert!(session.set_selected(id(&session, name), true));
    }
    let stop = Cancellation::default();
    let plan = preview(session.request().unwrap(), &stop, |_, _| ());
    assert_eq!(plan.rejected()[0].1, Rejection::Protected);
    assert_eq!(
        plan.execution_block(id(&session, "target")),
        Some(ExecutionError::UnsafeEntry)
    );
    assert_eq!(
        plan.ready()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>(),
        ["__pycache__"]
    );
    let key = plan.key();
    assert!(session.publish(plan));
    assert!(session.begin_confirmation(&key));
    let approval = session.authorize_permanent(&key, true).unwrap();
    let report = execute(approval, &stop, |_, _, _, _| ());
    assert_eq!(report.rows.len(), 1);
    assert_eq!(report.skipped, 2);
    assert!(report.rows[0].outcome.removed.directory);
    assert!(!root.join("python/__pycache__").exists());
    assert_eq!(std::fs::read(secret).unwrap(), b"preserved");
    assert_eq!(std::fs::read(stream).unwrap(), b"preserved");
    assert_eq!(
        std::fs::read(blocked.join("pkg/payload")).unwrap(),
        [b'f'; 11]
    );
}

#[cfg(windows)]
#[test]
fn removes_approved_cargo_hard_link_names_and_preserves_the_external_name() {
    let fixture = fixture();
    let root = fixture.path();
    let original = root.join("rust/target/debug/executable.exe");
    let deps = root.join("rust/target/debug/deps");
    std::fs::create_dir(&deps).unwrap();
    std::fs::hard_link(&original, deps.join("executable-12345.exe")).unwrap();
    let outside = root.join("retained-export.exe");
    std::fs::hard_link(&original, &outside).unwrap();
    let approval = approve_targets(root, &["target"]);
    let report = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    let result = &report.rows[0].outcome;
    assert_eq!(
        result.error,
        None,
        "{:?}",
        result.error.map(ExecutionError::message)
    );
    assert!(result.removed.directory);
    assert!(!root.join("rust/target").exists());
    assert_eq!(std::fs::read(outside).unwrap(), [b'f'; 13]);
}

#[cfg(windows)]
#[test]
fn production_rejects_same_size_replacement_and_locked_file_before_disposition() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = fixture();
    let root = fixture.path();
    let file = root.join("python/__pycache__/module.pyc");
    let approval = approved_cache(root);
    let saved = root.join("python/old-cache");
    std::fs::rename(&file, &saved).unwrap();
    std::fs::write(&file, [b'n'; 9]).unwrap();
    let result = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    assert_eq!(result.rows[0].outcome.error, Some(ExecutionError::Changed));
    assert_eq!(std::fs::read(&file).unwrap(), [b'n'; 9]);
    assert_eq!(std::fs::read(saved).unwrap(), [b'f'; 9]);

    let approval = approved_cache(root);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let result = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    assert_eq!(
        result.rows[0].outcome.error,
        Some(ExecutionError::Windows(32))
    );
    assert_eq!(result.rows[0].outcome.removed.files, 0);
    drop(lock);
    assert_eq!(std::fs::read(file).unwrap(), [b'n'; 9]);
}

#[cfg(windows)]
#[test]
fn production_rejects_junction_ancestor_and_honors_cancellation() {
    let fixture = fixture();
    let root = fixture.path();
    let approval = approved_cache(root);
    let stop = Cancellation::default();
    stop.cancel();
    let result = execute(approval, &stop, |_, _, _, _| ());
    assert!(result.cancelled);
    assert_eq!(
        result.rows[0].outcome.error,
        Some(ExecutionError::Cancelled)
    );
    assert!(root.join("python/__pycache__/module.pyc").is_file());

    let approval = approved_cache(root);
    let moved = root.join("moved-python");
    std::fs::rename(root.join("python"), &moved).unwrap();
    crate::scanner::tests::junction(&root.join("python"), &moved);
    let result = execute(approval, &Cancellation::default(), |_, _, _, _| ());
    assert!(result.rows[0].outcome.error.is_some());
    assert_eq!(result.rows[0].outcome.removed.files, 0);
    assert_eq!(
        std::fs::read(moved.join("__pycache__/module.pyc")).unwrap(),
        [b'f'; 9]
    );
}

#[cfg(windows)]
#[test]
fn preview_blocks_hard_link_and_named_stream_without_touching_fixture() {
    let fixture = fixture();
    let root = fixture.path();
    let file = root.join("python/__pycache__/module.pyc");
    let stream = root.join("python/__pycache__/module.pyc:notes");
    std::fs::write(&stream, b"private fixture data").unwrap();
    let candidate_block = || {
        let mut session = Session::default();
        session.replace(inventory(root));
        let id = id(&session, "__pycache__");
        session.set_selected(id, true);
        let plan = preview(
            session.request().unwrap(),
            &Cancellation::default(),
            |_, _| (),
        );
        assert!(!plan.can_execute());
        plan.execution_block(id)
    };
    assert_eq!(candidate_block(), Some(ExecutionError::UnsafeEntry));
    assert_eq!(std::fs::read(stream).unwrap(), b"private fixture data");
    // Use a separate file in this same owned fixture to isolate the link rule.
    std::fs::rename(&file, root.join("python/file-with-stream")).unwrap();
    let neighbor = root.join("python/unapproved");
    std::fs::write(&neighbor, b"protected fixture").unwrap();
    std::fs::hard_link(&neighbor, &file).unwrap();
    assert_eq!(candidate_block(), Some(ExecutionError::UnsafeEntry));
    assert_eq!(std::fs::read(neighbor).unwrap(), b"protected fixture");
}

#[cfg(windows)]
#[test]
fn production_cancellation_between_file_dispositions_reports_partial_removal() {
    let fixture = fixture();
    let cache = fixture.path().join("python/__pycache__");
    std::fs::write(cache.join("other.pyc"), b"second fixture file").unwrap();
    let approval = approved_cache(fixture.path());
    let stop = Cancellation::default();
    let result = execute(approval, &stop, |_, _, _, files| {
        if files == 1 {
            stop.cancel();
        }
    });
    assert!(result.cancelled);
    let outcome = &result.rows[0].outcome;
    assert_eq!(outcome.error, Some(ExecutionError::Cancelled));
    assert_eq!(outcome.removed.files, 1);
    assert!(!outcome.removed.directory);
    assert!(!cache.join("module.pyc").exists());
    assert_eq!(
        std::fs::read(cache.join("other.pyc")).unwrap(),
        b"second fixture file"
    );
}

#[cfg(windows)]
#[test]
fn preview_checks_exact_measured_targets_without_changing_fixture() {
    let fixture = fixture();
    let root = fixture.path();
    let mut session = Session::default();
    session.replace(inventory(root));
    assert_eq!(session.selection().count(), 0);
    assert!(session.request().is_none());
    let node = id(&session, "node_modules");
    let cargo = id(&session, "target");
    let python = id(&session, "__pycache__");
    let protected = id(&session, ".venv");
    assert_eq!(
        session.registry().candidates[&node].eligibility,
        Eligibility::Review
    );
    assert_eq!(
        session.registry().candidates[&cargo].eligibility,
        Eligibility::Review
    );
    assert_eq!(
        session.registry().candidates[&python].eligibility,
        Eligibility::Eligible
    );
    assert_eq!(
        session.registry().candidates[&protected].eligibility,
        Eligibility::Protected
    );
    assert!(!session.set_selected(protected, true));
    assert!(!session.set_selected(99_999, true));
    session.select_visible(&[cargo, node, python]);
    assert_eq!(
        session.selection().map(|item| item.id).collect::<Vec<_>>(),
        [python]
    );
    assert!(session.set_selected(node, true));
    assert!(session.set_selected(cargo, true));
    assert_eq!(session.selected_bytes(), 42);
    let before = [
        "web-雪/package.json",
        "web-雪/package-lock.json",
        "web-雪/src/app.js",
        "web-雪/node_modules/pkg/payload",
        "unknown/target/important",
    ]
    .map(|name| (name, std::fs::read(root.join(name)).unwrap()));
    let plan = preview(
        session.request().unwrap(),
        &Cancellation::default(),
        |_, _| (),
    );
    assert!(plan.rejected.is_empty(), "{:?}", plan.rejected);
    assert_eq!(plan.validated.len(), 3);
    assert!(session.publish(plan));
    for (path, contents) in before {
        assert_eq!(std::fs::read(root.join(path)).unwrap(), contents);
    }
    session.exclude(cargo);
    assert!(session.plan().is_none());
    assert!(!session.set_selected(cargo, true));
    assert!(!session.selected(cargo));
}

#[cfg(windows)]
#[test]
fn rejects_replacements_missing_evidence_and_protected_content() {
    let fixture = fixture();
    let root = fixture.path();
    std::fs::write(root.join("web-雪/node_modules/.env"), b"fixture").unwrap();
    let mut session = Session::default();
    session.replace(inventory(root));
    let node = id(&session, "node_modules");
    let cargo = id(&session, "target");
    let py = id(&session, "__pycache__");
    for id in [node, cargo, py] {
        assert!(session.set_selected(id, true));
    }
    let request = session.request().unwrap();
    std::fs::rename(root.join("rust/target"), root.join("rust/saved")).unwrap();
    std::fs::create_dir(root.join("rust/target")).unwrap();
    std::fs::rename(
        root.join("python/pyproject.toml"),
        root.join("python/old-marker"),
    )
    .unwrap();
    let plan = preview(request, &Cancellation::default(), |_, _| ());
    assert!(plan.validated.is_empty());
    assert_eq!(
        plan.rejected
            .iter()
            .map(|(item, cause)| (item.id, *cause))
            .collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            (node, Rejection::Protected),
            (cargo, Rejection::Changed),
            (py, Rejection::Evidence)
        ])
    );
    assert!(root.join("rust/saved/debug/executable.exe").exists());
}

#[cfg(windows)]
#[test]
fn rejects_reparse_inserted_after_scan_and_report_from_previous_selection() {
    let fixture = fixture();
    let root = fixture.path();
    let outside = root.join("untouched");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("data"), b"important fixture").unwrap();
    let mut session = Session::default();
    session.replace(inventory(root));
    let node = id(&session, "node_modules");
    session.set_selected(node, true);
    let request = session.request().unwrap();
    crate::scanner::tests::junction(&root.join("web-雪/node_modules/new-link"), &outside);
    let result = preview(request, &Cancellation::default(), |_, _| ());
    assert_eq!(result.rejected[0].1, Rejection::Reparse);
    session.set_selected(node, false);
    assert!(!session.publish(result));
    assert_eq!(
        std::fs::read(outside.join("data")).unwrap(),
        b"important fixture"
    );
}

#[cfg(windows)]
#[test]
fn scope_and_protected_paths_fail_closed() {
    assert!(policy::protected_path(Path::new(r"C:\Windows\foo\target")));
    assert!(policy::protected_path(Path::new(
        r"C:\Users\name\AppData\foo\target"
    )));
    assert!(policy::protected_path(Path::new(
        r"C:\Users\name\work\target:stream"
    )));
    assert!(policy::protected_path(Path::new(r"C:\")));
    assert!(!policy::strict_child(
        Path::new(r"C:\ProjectBackups\target"),
        Path::new(r"C:\Project")
    ));
    assert!(!policy::strict_child(
        Path::new(r"C:\Project"),
        Path::new(r"C:\Project")
    ));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Recycle,
    Permanent,
}

#[derive(Debug, PartialEq, Eq)]
enum MockError {
    Unauthorized,
    Stale,
    Unsupported,
    NotAcknowledged,
}

/// Only this test module can supply a recording backend. An approval owns the
/// exact immutable plan and is consumed on the sole call to execute.
struct RecordingApproval {
    plan: Plan,
    method: Method,
    policy: u32,
}

fn approve(
    session: &mut Session,
    id: PlanId,
    requested: Method,
    supported: Option<Method>,
    acknowledged: bool,
    policy: u32,
) -> Result<RecordingApproval, MockError> {
    let plan = session.plan().ok_or(MockError::Unauthorized)?;
    if plan.id != id || policy != POLICY_VERSION {
        return Err(MockError::Stale);
    }
    if !acknowledged || plan.cancelled || plan.validated.is_empty() {
        return Err(MockError::NotAcknowledged);
    }
    if supported != Some(requested) {
        return Err(MockError::Unsupported);
    }
    Ok(RecordingApproval {
        plan: session.plan.take().unwrap(),
        method: requested,
        policy,
    })
}

fn record(
    session: &Session,
    approval: RecordingApproval,
    requested: Method,
    stop: &Cancellation,
    mut revalidate: impl FnMut(&Candidate) -> bool,
    mut operation: impl FnMut(Method, &Candidate) -> bool,
) -> Result<Vec<(usize, bool)>, MockError> {
    if (
        session.id,
        session.scan,
        session.revision,
        POLICY_VERSION,
        requested,
    ) != (
        approval.plan.id.session,
        approval.plan.id.scan,
        approval.plan.id.revision,
        approval.policy,
        approval.method,
    ) {
        return Err(MockError::Stale);
    }
    let mut result = Vec::new();
    for candidate in approval.plan.validated {
        if stop.is_cancelled() {
            break;
        }
        if !revalidate(&candidate) {
            break;
        }
        result.push((candidate.id, operation(approval.method, &candidate)));
    }
    Ok(result)
}

#[cfg(windows)]
#[test]
fn aliases_nested_targets_and_excluded_descendants_do_not_expand_plan() {
    let fixture = fixture();
    let mut registry = inventory(fixture.path());
    let root = registry
        .candidates
        .values()
        .find(|item| item.name == "node_modules")
        .unwrap();
    let root_id = root.id;
    let mut alias = root.as_ref().clone();
    alias.id = 50;
    alias.path = alias.path.with_file_name("NODE_MODULES");
    let mut nested = root.as_ref().clone();
    nested.id = 51;
    nested.path.push("nested");
    let identity = nested.identity.as_mut().unwrap();
    identity.1[0] ^= 0xFF;
    identity.2.push("nested");
    registry.candidates.insert(alias.id, Arc::new(alias));
    registry.candidates.insert(nested.id, Arc::new(nested));
    let mut session = Session::default();
    session.replace(registry);
    for id in [root_id, 50, 51] {
        assert!(session.set_selected(id, true));
    }
    assert_eq!(session.selected_bytes(), 18);
    let stop = Cancellation::default();
    let completed = build(
        session.request().unwrap(),
        &stop,
        |_, _| (),
        |_, _, _| Ok(()),
    );
    assert_eq!(completed.validated[0].id, root_id);
    assert_eq!(
        completed
            .rejected
            .iter()
            .map(|(_, reason)| *reason)
            .collect::<Vec<_>>(),
        [Rejection::Overlap, Rejection::Overlap]
    );

    session.exclude(51);
    let completed = build(
        session.request().unwrap(),
        &stop,
        |_, _| (),
        |_, _, _| panic!("overlapping paths reached validator"),
    );
    assert_eq!(completed.validated.len(), 0);
    assert_eq!(
        completed
            .rejected
            .iter()
            .map(|(_, reason)| *reason)
            .collect::<Vec<_>>(),
        [Rejection::Excluded, Rejection::Excluded]
    );
}

#[cfg(windows)]
#[test]
fn cancelling_preview_keeps_completed_validation_and_skips_later_targets() {
    let fixture = fixture();
    let mut session = Session::default();
    session.replace(inventory(fixture.path()));
    session.set_selected(id(&session, "target"), true);
    session.set_selected(id(&session, "__pycache__"), true);
    let stop = Cancellation::default();
    let result = preview(session.request().unwrap(), &stop, |done, _| {
        if done == 1 {
            stop.cancel();
        }
    });
    assert!(result.cancelled);
    assert_eq!(result.validated.len(), 1);
    assert_eq!(result.rejected[0].1, Rejection::Cancelled);
}

#[cfg(windows)]
#[test]
fn recording_backend_stops_when_target_changes_after_approval() {
    let fixture = fixture();
    let root = fixture.path();
    let mut session = Session::default();
    session.replace(inventory(root));
    session.set_selected(id(&session, "target"), true);
    let stop = Cancellation::default();
    let plan = preview(session.request().unwrap(), &stop, |_, _| ());
    let key = plan.id;
    assert_eq!(plan.validated.len(), 1);
    session.publish(plan);
    let approved = approve(
        &mut session,
        key,
        Method::Permanent,
        Some(Method::Permanent),
        true,
        POLICY_VERSION,
    )
    .unwrap();
    std::fs::rename(root.join("rust/target"), root.join("rust/saved")).unwrap();
    std::fs::create_dir(root.join("rust/target")).unwrap();
    let scope = session.registry.scope.as_ref().unwrap();
    let result = record(
        &session,
        approved,
        Method::Permanent,
        &stop,
        |candidate| validate(scope, candidate, &stop).is_ok(),
        |_, _| panic!("the replacement reached the recording backend"),
    )
    .unwrap();
    assert!(result.is_empty());
    assert!(root.join("rust/saved/debug/executable.exe").exists());
}

#[cfg(windows)]
#[test]
fn plan_scopes_single_use_mock_authorization_and_disallows_method_fallback() {
    let fixture = fixture();
    let mut session = Session::default();
    session.replace(inventory(fixture.path()));
    let node = id(&session, "node_modules");
    let py = id(&session, "__pycache__");
    session.set_selected(node, true);
    session.set_selected(py, true);
    let stop = Cancellation::default();
    let plan = build(
        session.request().unwrap(),
        &stop,
        |_, _| (),
        |_, _, _| Ok(()),
    );
    let id = plan.id;
    assert!(session.publish(plan));
    assert_eq!(
        approve(
            &mut session,
            id,
            Method::Recycle,
            None,
            true,
            POLICY_VERSION
        )
        .err(),
        Some(MockError::Unsupported)
    );
    assert_eq!(
        approve(
            &mut session,
            id,
            Method::Permanent,
            Some(Method::Permanent),
            false,
            POLICY_VERSION
        )
        .err(),
        Some(MockError::NotAcknowledged)
    );
    assert_eq!(
        approve(
            &mut session,
            id,
            Method::Recycle,
            Some(Method::Recycle),
            true,
            POLICY_VERSION + 1
        )
        .err(),
        Some(MockError::Stale)
    );
    let approved = approve(
        &mut session,
        id,
        Method::Recycle,
        Some(Method::Recycle),
        true,
        POLICY_VERSION,
    )
    .unwrap();
    assert_eq!(
        approve(
            &mut session,
            id,
            Method::Recycle,
            Some(Method::Recycle),
            true,
            POLICY_VERSION
        )
        .err(),
        Some(MockError::Unauthorized)
    );
    let mut recorded = Vec::new();
    let result = record(
        &session,
        approved,
        Method::Recycle,
        &stop,
        |_| true,
        |method, candidate| {
            recorded.push((method, candidate.id));
            if recorded.len() == 1 {
                stop.cancel();
            }
            false
        },
    )
    .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, Method::Recycle);
    assert_eq!(result, [(recorded[0].1, false)]);
    assert!(
        fixture
            .path()
            .join("web-雪/node_modules/pkg/payload")
            .exists()
    );
}

#[cfg(windows)]
#[test]
fn replanning_and_rescanning_invalidate_mock_capabilities() {
    let fixture = fixture();
    let mut session = Session::default();
    session.replace(inventory(fixture.path()));
    let node = id(&session, "node_modules");
    session.set_selected(node, true);
    let stop = Cancellation::default();
    let preview = |session: &mut Session| {
        build(
            session.request().unwrap(),
            &stop,
            |_, _| (),
            |_, _, _| Ok(()),
        )
    };
    let plan = preview(&mut session);
    let id = plan.id;
    session.publish(plan);
    let approved = approve(
        &mut session,
        id,
        Method::Permanent,
        Some(Method::Permanent),
        true,
        POLICY_VERSION,
    )
    .unwrap();
    let source = session.source_key();
    session.replace(inventory(fixture.path()));
    assert_ne!(session.source_key(), source);
    assert_eq!(session.selection().count(), 0);
    assert_eq!(
        record(
            &session,
            approved,
            Method::Permanent,
            &stop,
            |_| true,
            |_, _| panic!("stale approval called backend")
        ),
        Err(MockError::Stale)
    );
}
