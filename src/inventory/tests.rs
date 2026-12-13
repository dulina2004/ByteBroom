use std::{
    fs,
    io::{Seek, SeekFrom, Write},
};

use super::{Control, Mode, Query, Settings, Store, find_duplicates, scan};

#[test]
fn parallel_readers_keep_root_totals_and_share_hard_link_accounting() {
    let fixture = tempfile::tempdir().unwrap();
    let first = fixture.path().join("first");
    let second = fixture.path().join("second");
    fs::create_dir_all(first.join("nested")).unwrap();
    fs::create_dir_all(second.join("nested")).unwrap();
    let shared = first.join("nested/shared.bin");
    fs::write(&shared, vec![0x31; 2 << 20]).unwrap();
    fs::hard_link(&shared, second.join("nested/alias.bin")).unwrap();
    let store = Store(fixture.path().join("scan.sqlite3"));
    let mut max_readers = 0;
    super::scan::scan_with_disks(
        &store,
        vec![first.clone(), second.clone()],
        &Control::default(),
        |p| max_readers = max_readers.max(p.workers),
        |_, _| {
            Some(super::scan::Disk {
                number: 0,
                no_seek: true,
            })
        },
    )
    .unwrap();
    let view = store.view(&Query::default()).unwrap();
    assert_eq!(max_readers, 2);
    assert_eq!(view.rows.len(), 2);
    assert_eq!(
        view.rows.iter().map(|row| row.allocated).sum::<u64>(),
        2 << 20
    );
    for root in view.rows {
        assert_eq!(
            (root.files, root.directories, root.logical),
            (1, 1, 2 << 20)
        );
        let children = store
            .view(&Query {
                parent: Some(root.id),
                ..Query::default()
            })
            .unwrap();
        assert_eq!(children.rows[0].path, root.path.join("nested"));
        assert_eq!(children.rows[0].allocated, root.allocated);
    }
}

#[test]
fn same_disk_roots_share_one_reader_and_cancellation_releases_paused_reader() {
    let fixture = tempfile::tempdir().unwrap();
    let first = fixture.path().join("first");
    let second = fixture.path().join("second");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    fs::write(first.join("entry"), b"a").unwrap();
    fs::write(second.join("entry"), b"b").unwrap();
    let store = Store(fixture.path().join("scan.sqlite3"));
    let control = Control::default();
    let mut max_readers = 0;
    super::scan::scan_with_disks(
        &store,
        vec![first, second],
        &control,
        |p| {
            max_readers = max_readers.max(p.workers);
            control
                .pause
                .store(true, std::sync::atomic::Ordering::Relaxed);
            control.stop.cancel();
        },
        |_, _| {
            Some(super::scan::Disk {
                number: 1,
                no_seek: false,
            })
        },
    )
    .unwrap();
    assert_eq!(max_readers, 1);
    assert!(
        store
            .view(&Query::default())
            .unwrap()
            .summary
            .contains("Cancelled")
    );
}

#[test]
fn persists_unfamiliar_data_hard_links_and_contextual_artifacts() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("fixture");
    let waste = root
        .join("Unrecognized Publisher")
        .join("deep")
        .join("积累");
    let project = root.join("example-project");
    let excluded = root.join("exclude");
    for directory in [&waste, &project.join("target"), &excluded] {
        fs::create_dir_all(directory).unwrap();
    }
    fs::write(waste.join("payload.data"), vec![21; 2 << 20]).unwrap();
    fs::hard_link(waste.join("payload.data"), waste.join("alias.data")).unwrap();
    fs::write(project.join("Cargo.toml"), b"[package]").unwrap();
    fs::write(project.join("target").join("output"), b"compiled").unwrap();
    fs::write(excluded.join("ignored.data"), vec![22; 4 << 20]).unwrap();
    let store = Store(fixture.path().join("state").join("inventory.sqlite3"));
    store.exclude(&excluded).unwrap();
    store
        .save_settings(&Settings {
            large_mib: 1,
            dark: true,
            retain: 2,
            ..Settings::default()
        })
        .unwrap();
    let id = scan(
        &store,
        vec![root.clone(), waste.clone()],
        &Control::default(),
        |_| {},
    )
    .unwrap();
    let reopened = Store(store.0.clone());
    let settings = reopened.settings().unwrap();
    assert!(settings.dark);
    assert_eq!(settings.exclusions, vec![excluded]);
    let view = reopened.view(&Query::default()).unwrap();
    assert_eq!(view.session, Some(id));
    assert_eq!(view.rows.len(), 1);
    let root_entry = &view.rows[0];
    assert_eq!(root_entry.files, 4);
    assert_eq!(root_entry.logical, (4 << 20) + 17);
    assert!(
        (2 << 20..4 << 20).contains(&root_entry.allocated),
        "{}",
        root_entry.allocated
    );
    let unknown = reopened
        .view(&Query {
            mode: Mode::Unknown,
            ..Query::default()
        })
        .unwrap();
    assert!(unknown.rows.iter().any(|entry| entry.path == waste));
    let generated = reopened
        .view(&Query {
            mode: Mode::Developer,
            ..Query::default()
        })
        .unwrap();
    assert_eq!(generated.rows[0].path, project.join("target"));
    assert!(generated.rows[0].evidence.contains("Cargo.toml"));
    let errors = reopened
        .view(&Query {
            mode: Mode::Errors,
            ..Query::default()
        })
        .unwrap();
    assert_eq!(errors.rows[0].status, "Excluded by scan settings");
}

#[test]
fn duplicate_search_hashes_full_content_after_sampling() {
    let fixture = tempfile::tempdir_in(std::env::current_dir().unwrap().join("target")).unwrap();
    let root = fixture.path().join("data");
    fs::create_dir(&root).unwrap();
    let bytes = vec![25; 2 << 20];
    for name in ["one.zip", "two.zip", "different.zip", "linked.zip"] {
        fs::write(root.join(name), &bytes).unwrap();
    }
    fs::hard_link(root.join("linked.zip"), root.join("alias.zip")).unwrap();
    let mut different = fs::OpenOptions::new()
        .write(true)
        .open(root.join("different.zip"))
        .unwrap();
    different.seek(SeekFrom::Start(1 << 20)).unwrap();
    different.write_all(b"differs in the middle").unwrap();
    drop(different);
    let store = Store(fixture.path().join("index.sqlite3"));
    let control = Control::default();
    let id = scan(&store, vec![root], &control, |_| {}).unwrap();
    let scope = store.view(&Query::default()).unwrap().rows.remove(0);
    let summary = find_duplicates(&store, id, scope, &control, |_| {}).unwrap();
    let result = store
        .view(&Query {
            mode: Mode::Duplicates,
            ..Query::default()
        })
        .unwrap();
    assert_eq!(result.rows.len(), 2, "{summary}");
    assert!(result.rows.iter().any(|entry| entry.name == "one.zip"));
    assert!(result.rows.iter().any(|entry| entry.name == "two.zip"));
}

#[test]
fn cancelled_scan_is_persisted_without_reporting_complete_coverage() {
    let fixture = tempfile::tempdir().unwrap();
    let store = Store(fixture.path().join("index.sqlite3"));
    let control = Control::default();
    control.stop.cancel();
    scan(&store, vec![fixture.path().to_path_buf()], &control, |_| {}).unwrap();
    assert!(
        store
            .view(&Query::default())
            .unwrap()
            .summary
            .contains("Cancelled")
    );
}

#[test]
fn indexed_file_cleanup_checks_approval_identity_and_history() {
    use crate::{cleanup::ManualPlan, scanner::Cancellation};
    use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_Downloads};

    let Some(parent) = [FOLDERID_Downloads, FOLDERID_Documents]
        .iter()
        .filter_map(|id| crate::windows_fs::known_folder(id, None))
        .find(|path| path.is_dir() && crate::cleanup::manual_file_name(&path.join("fixture.zip")))
    else {
        eprintln!("Skipping personal-folder cleanup fixture: no eligible local known folder.");
        return;
    };
    let fixture = tempfile::Builder::new()
        .prefix("bytebroom-test-")
        .tempdir_in(parent)
        .unwrap();
    let state = tempfile::tempdir().unwrap();
    let root = fixture.path().to_path_buf();
    let target = root.join("approved.zip");
    let retained = root.join("retain.pdf");
    fs::write(&target, vec![0x28; 8192]).unwrap();
    fs::write(&retained, b"retain sibling").unwrap();
    let store = Store(state.path().join("history.sqlite3"));

    let preview = || {
        let session = scan(&store, vec![root.clone()], &Control::default(), |_| {}).unwrap();
        let location = store.view(&Query::default()).unwrap().rows[0].id;
        let view = store
            .view(&Query {
                session: Some(session),
                parent: Some(location),
                ..Query::default()
            })
            .unwrap();
        let target_id = view.rows.iter().find(|row| row.path == target).unwrap().id;
        ManualPlan::preview(store.eligible_files(&[(session, target_id)]).unwrap()).unwrap()
    };

    assert!(preview().authorize(false).is_none());
    assert!(target.exists());
    let stale = preview().authorize(true).unwrap();
    fs::rename(&target, root.join("old.zip")).unwrap();
    fs::write(&target, vec![0x28; 8192]).unwrap();
    let result = stale.execute(&Cancellation::default());
    assert_eq!(result.rows[0].outcome.removed.files, 0);
    assert!(result.rows[0].outcome.error.is_some());
    assert!(target.exists());

    let result = preview()
        .authorize(true)
        .unwrap()
        .execute(&Cancellation::default());
    assert_eq!(
        result.rows[0].outcome.removed.files, 1,
        "{:?}",
        result.rows[0].outcome.error
    );
    assert!(!target.exists());
    assert!(retained.exists());
    store
        .record_cleanup(&result, std::time::Duration::from_millis(5))
        .unwrap();
    let history = store
        .view(&Query {
            mode: Mode::CleanupHistory,
            ..Query::default()
        })
        .unwrap();
    assert_eq!(history.rows[0].category, "Removed");
    assert_eq!(history.rows[0].logical, 8192);
}

#[test]
#[ignore = "release benchmark, opt into real data with BYTEBROOM_LOCAL=1"]
fn benchmark_inventory() {
    use std::time::Instant;
    let fixture = tempfile::tempdir().unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    let real = std::env::var("BYTEBROOM_LOCAL").as_deref() == Ok("1");
    let mut blocked = None;
    let n: u64 = std::env::var("BYTEBROOM_FILES")
        .unwrap_or("40000".into())
        .parse()
        .unwrap();
    let data = if real {
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
    } else {
        let data = fixture.path().join("fixture");
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let data = &data;
                scope.spawn(move || {
                    for directory in (worker..n.div_ceil(32)).step_by(8) {
                        let path = data.join(format!(
                            "apps/vendor-{}/cache/data/directory-{directory:06}",
                            directory / 100
                        ));
                        fs::create_dir_all(&path).unwrap();
                        for file in 0..32.min(n - directory * 32) {
                            let entry = path.join(format!("entry-{file:03}.tmp"));
                            if file == 1 && directory % 20 == 0 {
                                fs::hard_link(path.join("entry-000.tmp"), entry).unwrap();
                            } else {
                                fs::write(entry, [42_u8; 8]).unwrap();
                            }
                        }
                    }
                });
            }
        });
        let restricted = data.join("locked");
        fs::create_dir_all(&restricted).unwrap();
        blocked = Some(
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(&restricted)
                .unwrap(),
        );
        let mut deep = data.clone();
        for _ in 0..24 {
            deep.push("nested");
        }
        fs::create_dir_all(&deep).unwrap();
        // Windows PowerShell may reject a junction target longer than MAX_PATH.
        crate::scanner::tests::junction(&data.join("link"), &data.join("nested"));
        fs::File::create(data.join("large.bin"))
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        data
    };
    let store = Store(fixture.path().join("benchmark.sqlite3"));
    if !real && std::env::var_os("BYTEBROOM_RAW").is_some() {
        let start = Instant::now();
        let raw = crate::scanner::scan(
            crate::scanner::ScanRequest { root: data.clone() },
            &crate::scanner::Cancellation::default(),
            |_| {},
        );
        eprintln!(
            "Separate scanner traversal {:?} {:?}",
            start.elapsed(),
            raw.outcome
        );
    }
    let start = Instant::now();
    let control = Control::default();
    let mut reports = 0;
    let mut last = Instant::now();
    let mut cancelled = None;
    let mut peak_queue = 0;
    let id = scan(&store, vec![data], &control, |p| {
        reports += 1;
        peak_queue = peak_queue.max(p.queued);
        if last.elapsed().as_secs() >= 5 {
            eprintln!(
                "elapsed {:?} files {} dirs {} errors {}",
                start.elapsed(),
                p.files,
                p.directories,
                p.errors
            );
            last = Instant::now();
        }
        if real && p.files >= n && cancelled.is_none() {
            cancelled = Some(Instant::now());
            control.stop.cancel();
        }
    })
    .unwrap();
    let elapsed = start.elapsed();
    let (files, dirs): (u64, u64) = store
        .connect()
        .unwrap()
        .query_row(
            "SELECT files,directories FROM scans WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    if !real {
        assert_eq!(files, n + 1);
        assert!(
            store
                .view(&Query::default())
                .unwrap()
                .summary
                .contains("Partial coverage")
        );
    }
    drop(blocked);
    eprintln!(
        "peak backlog {peak_queue} batches · {files} files {dirs} dirs in {elapsed:?} ({:.0} files/s, {:.0} dirs/s) {reports} reports, cancel {:?}, {} bytes in database",
        files as f64 / elapsed.as_secs_f64(),
        dirs as f64 / elapsed.as_secs_f64(),
        cancelled.map(|t| t.elapsed()),
        fs::metadata(&store.0).unwrap().len()
    );
}

#[test]
fn fast_snapshot_enriches_saved_metadata_without_a_second_walk() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("source");
    let cache = root.join("strange-cache");
    fs::create_dir_all(&cache).unwrap();
    for n in 0..4 {
        fs::File::create(cache.join(format!("{n}.tmp")))
            .unwrap()
            .set_len(8 << 20)
            .unwrap();
    }
    fs::create_dir_all(root.join("node_modules")).unwrap();
    fs::write(root.join("package.json"), b"{}").unwrap();
    let store = Store(fixture.path().join("snapshot.sqlite3"));
    let mut fast = Control::default();
    fast.fast = true;
    let session = scan(&store, vec![root.clone()], &fast, |_| {}).unwrap();
    let query = Query {
        parent: Some(store.view(&Query::default()).unwrap().rows[0].id),
        ..Default::default()
    };
    let before = store.view(&query).unwrap();
    assert!(before.summary.contains("Fast snapshot"));
    assert!(
        before
            .rows
            .iter()
            .any(|r| r.category == "Developer artifact")
    );
    assert!(
        !before
            .rows
            .iter()
            .any(|r| r.category == "Cache investigation")
    );
    fs::rename(root, fixture.path().join("moved")).unwrap();
    let stop = Control::default();
    super::analyze_snapshot(&store, session, &stop, |_| stop.stop.cancel()).unwrap();
    assert!(
        store
            .view(&query)
            .unwrap()
            .summary
            .contains("Fast snapshot")
    );
    super::analyze_snapshot(&store, session, &Control::default(), |_| {}).unwrap();
    let after = store.view(&query).unwrap();
    assert_eq!(after.session, Some(session));
    assert!(after.summary.contains("Complete"));
    assert!(
        after
            .rows
            .iter()
            .any(|r| r.path == cache && r.category == "Cache investigation" && r.files == 4)
    );
    assert!(super::analyze_snapshot(&store, session, &Control::default(), |_| {}).is_err());
}

#[test]
fn inventory_skips_own_files_and_journal_falls_back_after_changes() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("source");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("original"), b"one").unwrap();
    let store = Store(fixture.path().join("data.sqlite3"));
    let mut fast = Control::default();
    fast.fast = true;
    let id = scan(&store, vec![root.clone()], &fast, |_| {}).unwrap();
    fs::rename(root.join("original"), root.join("moved")).unwrap();
    fs::write(root.join("new"), b"two").unwrap();
    let next = scan(&store, vec![root.clone()], &Control::default(), |_| {}).unwrap();
    assert_ne!(id, next);
    assert_eq!(store.view(&Query::default()).unwrap().rows[0].files, 2);
    scan(
        &store,
        vec![fixture.path().to_owned()],
        &Control::default(),
        |_| {},
    )
    .unwrap();
    let view = store.view(&Query::default()).unwrap();
    assert_eq!(view.rows[0].files, 2);
    assert!(view.summary.contains("Partial coverage"));
}

#[test]
fn unchanged_fast_snapshot_checks_journal_when_available() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("data");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("payload"), b"one").unwrap();
    let store = Store(fixture.path().join("test.sqlite3"));
    let mut fast = Control::default();
    fast.fast = true;
    let first = scan(&store, vec![root.clone()], &fast, |_| {}).unwrap();
    let second = scan(&store, vec![root], &Control::default(), |_| {}).unwrap();
    let view = store.view(&Query::default()).unwrap();
    assert_eq!(view.rows[0].files, 1);
    assert_eq!(first == second, view.summary.contains("USN check"));
    eprintln!("USN reuse observed: {}", first == second);
}
