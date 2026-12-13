mod journal;
mod traversal;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use rusqlite::{Connection, params};
use windows_sys::Win32::System::{
    IO::CancelSynchronousIo, SystemServices::FILE_SUPPORTS_HARD_LINKS,
};

use self::traversal::{Event, Root, Visit};
use super::{
    Settings, Store,
    applications::{self, Evidence, Ownership},
    database::Result,
    encode,
};
use crate::{
    scanner::{
        Cancellation,
        windows::{Directory, InventoryEntry},
    },
    storage::format_bytes,
    windows_fs::ErrorMode,
};

const MAX_WORKERS: usize = 4;
const QUEUED_BATCHES: usize = MAX_WORKERS * 2;

#[derive(Clone, Default)]
pub(crate) struct Control {
    pub(crate) fast: bool,
    queued: Arc<AtomicUsize>,
    pub(crate) stop: Arc<Cancellation>,
    pub(crate) pause: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub(crate) struct Progress {
    pub(crate) session: i64,
    pub(crate) path: PathBuf,
    pub(crate) logical: u64,
    pub(crate) allocated: u64,
    pub(crate) files: u64,
    pub(crate) directories: u64,
    pub(crate) errors: u64,
    pub(crate) skipped: u64,
    pub(crate) excluded: u64,
    pub(crate) uncertain: u64,
    pub(crate) workers: usize,
    pub(crate) stage: &'static str,
    pub(crate) queued: usize,
    pub(crate) backlog: u64,
    pub(crate) elapsed: Duration,
}

#[derive(Default)]
struct Totals {
    logical: u64,
    allocated: u64,
    files: u64,
    directories: u64,
    transient_bytes: u64,
    transient_files: u64,
}

struct Frame {
    id: i64,
    totals: Totals,
    protected: bool,
    markers: u16,
    // Match direct children by row ID even when the manifest arrives last.
    artifacts: Vec<(i64, u16, &'static str)>,
}

enum Allocation {
    Ntfs(Vec<u8>),
    NoHardLinks,
    Unverified,
}

#[derive(Default)]
struct Stream {
    path: PathBuf,
    stack: Vec<Frame>,
    allocation: Option<Allocation>,
    used: Option<u64>,
}

#[derive(Clone, Copy)]
pub(super) struct Disk {
    pub(super) number: u32,
    pub(super) no_seek: bool,
}

struct RootGroup {
    roots: Vec<Root>,
    no_seek: bool,
}

struct Writer<'a> {
    db: Connection,
    progress: Progress,
    control: &'a Control,
    settings: Settings,
    volumes: BTreeMap<Vec<u8>, usize>,
    report: &'a mut dyn FnMut(Progress),
    started: Instant,
    published: Instant,
    pending: u32,
    #[cfg(test)]
    timing: [Duration; 6],
    batch_limit: u32,
}

impl Writer<'_> {
    fn notify(&mut self) {
        self.progress.elapsed = self.started.elapsed();
        self.progress.queued = self.control.queued.load(Ordering::Relaxed);
        (self.report)(self.progress.clone());
        self.published = Instant::now();
    }

    fn publish(&mut self, force: bool) -> Result<()> {
        let due = self.published.elapsed() >= Duration::from_millis(200);
        if force || self.pending >= self.batch_limit || (due && self.pending > 0) {
            #[cfg(test)]
            let tick = Instant::now();
            self.persist("Scanning", None, "")?;
            self.db.execute_batch("COMMIT; BEGIN IMMEDIATE;")?;
            #[cfg(test)]
            {
                self.timing[0] += tick.elapsed();
            }
            self.pending = 0;
        }
        if due || force {
            self.notify();
        }
        Ok(())
    }

    fn persist(&self, status: &str, scope: Option<&[u8]>, note: &str) -> Result<()> {
        let p = &self.progress;
        self.db
            .prepare_cached(
                "UPDATE scans SET status=?2, scope=?3, logical=?4, allocated=?5,
            files=?6, directories=?7, errors=?8, skipped=?9, exclusions=?10, uncertain=?11,
            note=?12 WHERE id=?1",
            )?
            .execute(params![
                p.session,
                status,
                scope,
                p.logical,
                p.allocated,
                p.files,
                p.directories,
                p.errors,
                p.skipped,
                p.excluded,
                p.uncertain,
                note
            ])?;
        Ok(())
    }

    fn attribution(&mut self, entry: &InventoryEntry, accounting: &Allocation) -> Result<u64> {
        let volume = match accounting {
            Allocation::Ntfs(volume) if entry.file_id != 0 => volume,
            Allocation::NoHardLinks => return Ok(entry.allocated),
            _ => {
                self.progress.uncertain += 1;
                return Ok(0);
            }
        };
        #[cfg(test)]
        let tick = Instant::now();
        let key = if let Some(key) = self.volumes.get(volume) {
            *key
        } else {
            let key = self.volumes.len();
            self.volumes.insert(volume.clone(), key);
            key
        };
        let inserted = self
            .db
            .prepare_cached("INSERT OR IGNORE INTO temp.identities VALUES (?1,?2)")?
            .execute(params![key, entry.file_id])?;
        #[cfg(test)]
        {
            self.timing[1] += tick.elapsed();
        }
        Ok(if inserted == 1 { entry.allocated } else { 0 })
    }

    fn insert(&mut self, row: Row<'_>) -> Result<i64> {
        #[cfg(test)]
        let tick = Instant::now();
        let display = row.path.to_string_lossy();
        let name = row
            .path
            .file_name()
            .map_or_else(|| display.clone(), |name| name.to_string_lossy());
        let (attrs, created, modified, accessed, file_id) =
            row.entry.map_or((0, 0, 0, 0, 0), |e| {
                (e.attributes, e.created, e.modified, e.accessed, e.file_id)
            });
        self.db.prepare_cached("INSERT INTO entries(scan,parent,path,search,name,kind,logical,allocated,
            files,directories,category,evidence,attrs,created,modified,accessed,status,volume,file_id)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,0,?10,?11,?12,?13,?14,?15,?16,?17,?18)")?.execute(params![
            self.progress.session, row.parent, encode(row.path), display.to_lowercase(), name.as_ref(),
            row.directory, row.logical, row.allocated, u64::from(!row.directory && row.status.is_empty()),
            row.class.0, row.class.1, attrs, created, modified, accessed, row.status, row.volume,
            file_id
        ])?;
        #[cfg(test)]
        {
            self.timing[2] += tick.elapsed();
        }
        self.pending += 1;
        Ok(self.db.last_insert_rowid())
    }

    fn close_frame(&mut self, frame: &Frame) -> Result<()> {
        let total = &frame.totals;
        self.db
            .prepare_cached(
                "UPDATE entries SET logical=?2,allocated=?3,files=?4,directories=?5 WHERE id=?1",
            )?
            .execute(params![
                frame.id,
                total.logical,
                total.allocated,
                total.files,
                total.directories
            ])?;
        if !frame.protected {
            for &(id, marker, evidence) in &frame.artifacts {
                if frame.markers & marker != 0 {
                    self.db.prepare_cached("UPDATE entries SET category='Developer artifact',evidence=?2 WHERE id=?1 AND status=''")?
                    .execute(params![id,evidence])?;
                }
            }
            self.db
                .prepare_cached("INSERT INTO directory_work VALUES(?1,?2,?3,?4)")?
                .execute(params![
                    self.progress.session,
                    frame.id,
                    total.transient_bytes,
                    total.transient_files
                ])?;
            self.progress.backlog += 1;
        }
        Ok(())
    }

    fn enrich(&self, ownership: &Ownership, id: i64, path: &Path, total: &Totals) -> Result<()> {
        match ownership.match_path(path) {
            Some(Evidence::Installed(owners)) => {
                self.db.prepare_cached("UPDATE entries SET
                        category=CASE WHEN category IN ('Unknown','Scan location') THEN 'Registered application data' ELSE category END,
                        evidence=evidence || char(10) || ?2 WHERE id=?1")?
                        .execute(params![id, format!("Registered installation path points here or to an ancestor: {owners}.")])?;
            }
            Some(Evidence::PreviouslyRegistered(owner)) if total.logical >= 1 << 20 => {
                self.db.prepare_cached("UPDATE entries SET category='Potential leftover',
                        evidence=?2 WHERE id=?1 AND category<>'Developer artifact'")?.execute(params![id, format!(
                            "A previous inventory registered {owner} at this exact location. The current uninstall registry inventory has no owning installation path. Portable, relocated or shared software can still use these files. Review required.")])?;
            }
            _ => (),
        }
        if unknown_cache(path, total) {
            self.db.prepare_cached("UPDATE entries SET category='Cache investigation',
                    evidence=evidence || char(10) || ?2 WHERE id=?1 AND category IN
                    ('Unknown','Registered application data','Scan location')")?
                    .execute(params![id, format!("Cache-shaped directory name and {} files with temporary, cache or log extensions account for {} of measured logical storage. Ownership and regenerability require review.",
                        total.transient_files, format_bytes(total.transient_bytes))])?;
        }
        Ok(())
    }

    fn issue(&self, id: i64, message: &str) -> Result<()> {
        self.db
            .prepare_cached("UPDATE entries SET status=?2 WHERE id=?1")?
            .execute(params![id, message])?;
        Ok(())
    }

    fn consume(&mut self, stream: &mut Stream, event: Event, notes: &mut String) -> Result<()> {
        match event {
            Event::Begin {
                path,
                allocation,
                used,
            } => {
                let id = self.insert(root_row(&path, ""))?;
                stream.stack.push(Frame {
                    id,
                    protected: protected(&path),
                    totals: Totals::default(),
                    markers: 0,
                    artifacts: Vec::new(),
                });
                self.progress.path.clone_from(&path);
                self.progress.directories += 1;
                stream.path = path;
                stream.allocation = Some(allocation);
                stream.used = used;
                self.publish(true)?;
            }
            Event::Entry(entry, visit) => self.record_entry(stream, &entry, visit)?,
            Event::End(error) => {
                let frame = stream
                    .stack
                    .pop()
                    .expect("directory stream starts before it ends");
                if let Some(error) = error {
                    self.progress.errors += 1;
                    self.issue(frame.id, &error)?;
                }
                #[cfg(test)]
                let tick = Instant::now();
                self.close_frame(&frame)?;
                #[cfg(test)]
                {
                    self.timing[3] += tick.elapsed();
                }
                if let Some(parent) = stream.stack.last_mut() {
                    parent.totals.logical += frame.totals.logical;
                    parent.totals.allocated += frame.totals.allocated;
                    parent.totals.files += frame.totals.files;
                    parent.totals.directories += frame.totals.directories + 1;
                    parent.totals.transient_bytes += frame.totals.transient_bytes;
                    parent.totals.transient_files += frame.totals.transient_files;
                    stream.path.pop();
                } else if let Some(used) = stream.used.take() {
                    let attributed = frame.totals.allocated;
                    let explanation = if used >= attributed {
                        format!(
                            "{} outside attributed allocation",
                            format_bytes(used - attributed)
                        )
                    } else {
                        format!(
                            "attributed allocation exceeds the snapshot by {}",
                            format_bytes(attributed - used)
                        )
                    };
                    notes.push_str(&format!("\n{} used {} · {}. Metadata, snapshots, unavailable data and concurrent changes can affect this comparison.",
                        stream.path.display(), format_bytes(used), explanation));
                }
            }
        }
        Ok(())
    }

    fn record_entry(
        &mut self,
        stream: &mut Stream,
        entry: &InventoryEntry,
        visit: Visit,
    ) -> Result<()> {
        let frame = stream
            .stack
            .last_mut()
            .expect("entry belongs to an open directory");
        let allocation = stream
            .allocation
            .as_ref()
            .expect("root supplies allocation policy");
        let name = OsString::from_wide(&entry.name);
        stream.path.push(&name);
        let directory = entry.directory();
        let protected = frame.protected || protected_component(&name.to_string_lossy());
        #[cfg(test)]
        let tick = Instant::now();
        let class = classify(&stream.path, directory, protected);
        #[cfg(test)]
        {
            self.timing[4] += tick.elapsed();
        }
        let (logical, allocated, status) = match &visit {
            Visit::File => (entry.logical, self.attribution(entry, allocation)?, ""),
            Visit::Opened => (0, 0, ""),
            Visit::Excluded => {
                self.progress.excluded += 1;
                (0, 0, "Excluded by scan settings")
            }
            Visit::Skipped(reason) => {
                self.progress.skipped += 1;
                (0, 0, *reason)
            }
            Visit::Failed(error) => {
                self.progress.errors += 1;
                (0, 0, error.as_str())
            }
        };
        let id = self.insert(Row {
            path: &stream.path,
            parent: Some(frame.id),
            directory,
            logical,
            allocated,
            entry: Some(entry),
            class,
            status,
            volume: match allocation {
                Allocation::Ntfs(volume) => Some(volume),
                _ => None,
            },
        })?;
        if matches!(visit, Visit::File) {
            self.progress.files += 1;
            self.progress.logical += logical;
            self.progress.allocated += allocated;
            frame.totals.files += 1;
            frame.totals.logical += logical;
            frame.totals.allocated += allocated;
            if matches!(class.0, "Logs" | "Temporary data") {
                frame.totals.transient_bytes += logical;
                frame.totals.transient_files += 1;
            }
            frame.markers |= marker(&name.to_string_lossy());
        }
        if matches!(visit, Visit::Opened) {
            if !protected {
                let name = name.to_string_lossy();
                for &(marker, child, evidence) in GENERATED {
                    if name.eq_ignore_ascii_case(child) {
                        frame.artifacts.push((id, marker, evidence));
                    }
                }
            }
            self.progress.directories += 1;
            self.progress.path.clone_from(&stream.path);
            stream.stack.push(Frame {
                id,
                protected,
                totals: Totals::default(),
                markers: 0,
                artifacts: Vec::new(),
            });
        } else {
            stream.path.pop();
        }
        Ok(())
    }
}

struct Row<'a> {
    path: &'a Path,
    parent: Option<i64>,
    directory: bool,
    logical: u64,
    allocated: u64,
    entry: Option<&'a InventoryEntry>,
    class: (&'static str, &'static str),
    status: &'a str,
    volume: Option<&'a [u8]>,
}

pub(crate) fn scan(
    store: &Store,
    roots: Vec<PathBuf>,
    control: &Control,
    report: impl FnMut(Progress),
) -> Result<i64> {
    let mut disks_by_volume = BTreeMap::new();
    scan_with_disks(store, roots, control, report, |_, volume| {
        let volume = volume?;
        *disks_by_volume
            .entry(volume.to_path_buf())
            .or_insert_with(|| traversal::physical_disk(volume))
    })
}

pub(super) fn scan_with_disks(
    store: &Store,
    mut roots: Vec<PathBuf>,
    control: &Control,
    mut report: impl FnMut(Progress),
    disk_for: impl FnMut(&Path, Option<&Path>) -> Option<Disk>,
) -> Result<i64> {
    let _quiet = ErrorMode::suppress_dialogs()?;
    control.queued.store(0, Ordering::Relaxed);
    let mut settings = store.settings()?;
    let _lock = store.scan_lock()?;
    let db = store.connect()?;
    if !control.fast
        && settings.exclusions.is_empty()
        && let [root] = roots.as_slice()
        && let Some(session) = journal::reusable(&db, root, control, &mut report)?
    {
        finish_snapshot(
            db,
            settings,
            session,
            control,
            report,
            "\nUSN check found no indexed changes since Fast Scan. Original measurement time retained.",
        )?;
        return Ok(session);
    }
    // Small session-local keys avoid journalling and deleting millions of temporary IDs.
    // WAL NORMAL batches sync at checkpoints. Restore FULL before publishing
    // the finished snapshot so a power loss can at most lose in-flight progress.
    db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint=8192;
        CREATE TEMP TABLE identities(volume INTEGER,file INTEGER,PRIMARY KEY(volume,file)) WITHOUT ROWID;
        UPDATE scans SET status='Interrupted' WHERE status='Scanning';")?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = store.0.clone().into_os_string();
        file.push(suffix);
        settings.exclusions.push(file.into());
    }
    settings.exclusions.push(store.0.with_extension("lock"));
    db.execute("INSERT INTO scans DEFAULT VALUES", [])?;
    let session = db.last_insert_rowid();
    #[cfg(test)]
    let batch_limit = std::env::var("BYTEBROOM_BATCH")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8192);
    #[cfg(not(test))]
    let batch_limit = 8192;
    let now = Instant::now();
    let mut writer = Writer {
        db,
        settings,
        volumes: BTreeMap::new(),
        batch_limit,
        control,
        report: &mut report,
        started: now,
        published: now,
        progress: Progress {
            session,
            stage: "Enumerating · indexing · aggregating",
            ..Progress::default()
        },
        pending: 0,
        #[cfg(test)]
        timing: [Duration::ZERO; 6],
    };
    roots.sort_by_key(|root| (root.components().count(), root.clone()));
    writer.db.execute_batch("BEGIN IMMEDIATE")?;
    let result = scan_roots(&mut writer, roots, disk_for);
    if let Err(error) = result {
        let _ = writer.db.execute_batch("ROLLBACK");
        let _ = writer.db.execute(
            "UPDATE scans SET status='Failed', note=?2 WHERE id=?1",
            params![session, format!("\n{}", error)],
        );
        return Err(error);
    }
    result?;
    writer.db.execute_batch("COMMIT")?;
    writer.progress.stage = "Finalizing · snapshot retention";
    writer.notify();
    writer.db.execute(
        "DELETE FROM scans WHERE id NOT IN (SELECT id FROM scans ORDER BY id DESC LIMIT ?1)",
        [writer.settings.retain.clamp(1, 12)],
    )?;
    writer
        .db
        .execute_batch("PRAGMA incremental_vacuum(4096);")?;
    #[cfg(test)]
    eprintln!(
        "commit, identity, inserts, aggregation, rules+ownership, recv {:?}",
        writer.timing
    );
    Ok(session)
}

fn is_excluded(exclusions: &[PathBuf], path: &Path) -> bool {
    exclusions.iter().any(|excluded| path.starts_with(excluded))
}

fn scan_roots(
    writer: &mut Writer<'_>,
    roots: Vec<PathBuf>,
    mut disk_for: impl FnMut(&Path, Option<&Path>) -> Option<Disk>,
) -> Result<()> {
    let checkpoint = writer.control.fast && roots.len() == 1;
    let mut visited: Vec<PathBuf> = Vec::new();
    let mut scope = Vec::new();
    let mut comparable = true;
    let mut notes = String::new();
    let storage = crate::storage::discover().unwrap_or_default();
    let mut groups = BTreeMap::<Option<u32>, RootGroup>::new();
    for root in roots {
        if writer.control.stop.is_cancelled() {
            break;
        }
        if is_excluded(&writer.settings.exclusions, &root) {
            writer.progress.excluded += 1;
            continue;
        }
        let drive = storage.drives.iter().find(|drive| {
            matches!(root.components().next(), Some(std::path::Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::Disk(letter) | std::path::Prefix::VerbatimDisk(letter)
                    if char::from(letter.to_ascii_uppercase()) == drive.letter))
        });
        let directory = match Directory::open_inspection(&root, &writer.control.stop) {
            Ok(Some(directory)) => directory,
            Ok(None) => break,
            Err(error) => {
                if !writer.control.stop.is_cancelled() {
                    writer.progress.errors += 1;
                    writer.insert(root_row(&root, &error.to_string()))?;
                }
                continue;
            }
        };
        let mut volume = None;
        if let Ok((serial, file, canonical)) = directory.identity() {
            if visited.iter().any(|other| canonical.starts_with(other)) {
                continue;
            }
            volume = canonical
                .components()
                .next()
                .map(|prefix| PathBuf::from(prefix.as_os_str()));
            scope.extend(serial.to_le_bytes());
            scope.extend(file);
            let path = encode(&canonical);
            scope.extend((path.len() as u64).to_le_bytes());
            scope.extend(path);
            visited.push(canonical);
        } else {
            comparable = false;
        }
        let disk = disk_for(&root, volume.as_deref());
        let allocation = match (volume.as_deref(), drive) {
            (Some(volume), Some(drive)) if drive.filesystem == "NTFS" => {
                if checkpoint {
                    journal::save(&writer.db, writer.progress.session, volume)?;
                }
                Allocation::Ntfs(encode(volume))
            }
            (_, Some(drive))
                if drive
                    .flags
                    .is_some_and(|flags| flags & FILE_SUPPORTS_HARD_LINKS == 0) =>
            {
                Allocation::NoHardLinks
            }
            _ => Allocation::Unverified,
        };
        let used = drive
            .filter(|_| root.parent().is_none())
            .map(|drive| drive.capacity.used_bytes());
        let no_seek = disk.is_some_and(|disk| disk.no_seek);
        let group = groups
            .entry(disk.map(|disk| disk.number))
            .or_insert_with(|| RootGroup {
                roots: Vec::new(),
                no_seek,
            });
        group.no_seek &= no_seek;
        group.roots.push(Root {
            path: root,
            directory,
            allocation,
            used,
        });
    }

    let exclusions: Arc<[PathBuf]> = writer
        .settings
        .exclusions
        .iter()
        .filter(|path| {
            groups
                .values()
                .flat_map(|g| &g.roots)
                .any(|root| path.starts_with(&root.path))
        })
        .cloned()
        .collect();
    let serial = groups.remove(&None);
    let mut known = groups.into_values().flat_map(|mut group| {
        let second = (group.no_seek && group.roots.len() > 1).then(|| {
            let split = group.roots.len().div_ceil(2);
            group.roots.split_off(split)
        });
        std::iter::once(group.roots).chain(second)
    });
    loop {
        let wave: Vec<_> = known.by_ref().take(MAX_WORKERS).collect();
        if wave.is_empty() || writer.control.stop.is_cancelled() {
            break;
        }
        run_workers(writer, wave, &exclusions, &mut notes)?;
    }
    if let Some(group) = serial
        && !writer.control.stop.is_cancelled()
    {
        run_workers(writer, vec![group.roots], &exclusions, &mut notes)?;
    }

    writer.progress.stage = "Committing inventory";
    writer.progress.workers = 0;
    if !writer.control.stop.is_cancelled() {
        writer.publish(true)?;
        if writer.control.fast {
            notes.push_str("\nFast snapshot · run Analyze snapshot for ownership and cache evidence before cleanup.");
        } else {
            analyze(writer, &mut notes)?;
        }
    }
    writer.progress.stage = "Finalizing inventory";
    writer.notify();
    writer
        .db
        .execute_batch("COMMIT; PRAGMA synchronous=FULL; BEGIN IMMEDIATE;")?;
    let p = &writer.progress;
    let status = if writer.control.stop.is_cancelled() {
        "Cancelled"
    } else if writer.control.fast {
        if p.errors + p.skipped + p.excluded > 0 || visited.is_empty() {
            "Fast partial"
        } else {
            "Fast snapshot"
        }
    } else if p.errors + p.skipped + p.excluded > 0 || visited.is_empty() {
        "Partial coverage"
    } else {
        "Complete"
    };
    writer.persist(
        status,
        (comparable && !scope.is_empty()).then_some(scope.as_slice()),
        &notes,
    )
}

// Consume only indexed directory metadata. A saved Fast snapshot can be
// enriched without reopening any of its paths or changing its measurement date.
fn analyze(writer: &mut Writer<'_>, notes: &mut String) -> Result<()> {
    writer.progress.stage = "Reading application registry";
    writer.notify();
    #[cfg(test)]
    let tick = Instant::now();
    let session = writer.progress.session;
    let ownership = applications::read(&writer.db, session)?;
    notes.push_str(&format!(
        "\n{} application registry records across {} readable views{}.",
        ownership.registered,
        ownership.available,
        if ownership.incomplete {
            " (some entries unavailable)"
        } else {
            ""
        }
    ));
    #[cfg(test)]
    eprintln!("registry {:?}", tick.elapsed());
    writer.progress.stage = "Classifying indexed directories";
    let mut cursor = 0;
    while !writer.control.stop.is_cancelled() {
        if writer.control.pause.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        let batch = writer
            .db
            .prepare_cached(
                "SELECT w.entry,e.path,e.logical,w.transient_bytes,w.transient_files
            FROM directory_work w CROSS JOIN entries e ON e.id=w.entry AND e.scan=w.scan
            WHERE w.scan=?1 AND w.entry>?2 ORDER BY w.entry LIMIT 512",
            )?
            .query_map(params![session, cursor], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    super::decode(&row.get::<_, Vec<u8>>(1)?)?,
                    Totals {
                        logical: row.get(2)?,
                        transient_bytes: row.get(3)?,
                        transient_files: row.get(4)?,
                        ..Default::default()
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if batch.is_empty() {
            break;
        }
        for (id, path, total) in batch {
            writer.enrich(&ownership, id, &path, &total)?;
            cursor = id;
            writer.progress.backlog -= 1;
            writer.progress.path = path;
        }
        if writer.published.elapsed() >= Duration::from_millis(200) {
            writer.notify();
        }
    }
    if !writer.control.stop.is_cancelled() {
        writer
            .db
            .execute("DELETE FROM directory_work WHERE scan=?1", [session])?;
    }
    #[cfg(test)]
    {
        writer.timing[4] += tick.elapsed();
    }
    Ok(())
}

pub(crate) fn analyze_snapshot(
    store: &Store,
    session: i64,
    control: &Control,
    report: impl FnMut(Progress),
) -> Result<()> {
    let _lock = store.scan_lock()?;
    let settings = store.settings()?;
    let db = store.connect()?;
    finish_snapshot(db, settings, session, control, report, "")
}

fn finish_snapshot(
    db: Connection,
    settings: Settings,
    session: i64,
    control: &Control,
    mut report: impl FnMut(Progress),
    verification: &str,
) -> Result<()> {
    db.execute_batch("BEGIN IMMEDIATE")?;
    let progress = db.query_row(
        "SELECT files,directories,logical,allocated,errors,
        (SELECT count(*) FROM directory_work WHERE scan=?1) FROM scans WHERE id=?1
        AND status IN ('Fast snapshot','Fast partial')",
        [session],
        |r| {
            Ok(Progress {
                session,
                files: r.get(0)?,
                directories: r.get(1)?,
                logical: r.get(2)?,
                allocated: r.get(3)?,
                errors: r.get(4)?,
                backlog: r.get(5)?,
                ..Default::default()
            })
        },
    )?;
    let now = Instant::now();
    let mut writer = Writer {
        db,
        progress,
        control,
        settings,
        volumes: BTreeMap::new(),
        report: &mut report,
        started: now,
        published: now,
        pending: 0,
        #[cfg(test)]
        timing: [Duration::ZERO; 6],
        batch_limit: 8192,
    };
    let mut notes = verification.to_owned();
    analyze(&mut writer, &mut notes)?;
    if control.stop.is_cancelled() {
        writer.db.execute_batch("ROLLBACK")?;
        return Ok(());
    }
    writer.db.execute("UPDATE scans SET status=CASE status WHEN 'Fast partial' THEN 'Partial coverage' ELSE 'Complete' END,
        note=substr(note,1,instr(note,char(10)||'Fast snapshot')-1)||?2 WHERE id=?1",params![session,notes])?;
    writer.db.execute_batch("COMMIT")?;
    Ok(())
}

fn run_workers(
    writer: &mut Writer<'_>,
    groups: Vec<Vec<Root>>,
    exclusions: &Arc<[PathBuf]>,
    notes: &mut String,
) -> Result<()> {
    let (sender, receiver) = mpsc::sync_channel(QUEUED_BATCHES);
    let mut streams: Vec<_> = (0..groups.len()).map(|_| Stream::default()).collect();
    let mut workers = Vec::with_capacity(groups.len());
    writer.progress.workers = groups.len();
    let mut result = (|| -> Result<()> {
        for (index, roots) in groups.into_iter().enumerate() {
            let sender = sender.clone();
            let exclusions = Arc::clone(exclusions);
            let control = writer.control.clone();
            workers.push(
                thread::Builder::new()
                    .name("inventory-reader".into())
                    .spawn(move || traversal::run(index, roots, exclusions, control, sender))?,
            );
        }
        drop(sender);
        loop {
            #[cfg(test)]
            let tick = Instant::now();
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok((index, events)) => {
                    #[cfg(test)]
                    {
                        writer.timing[5] += tick.elapsed();
                    }
                    writer.control.queued.fetch_sub(1, Ordering::Relaxed);
                    for event in events {
                        writer.consume(&mut streams[index], event, notes)?;
                    }
                    writer.publish(false)?;
                }
                Err(RecvTimeoutError::Timeout) => writer.publish(false)?,
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if writer.control.stop.is_cancelled() {
                interrupt_readers(&workers);
            }
        }
        Ok(())
    })();
    drop(receiver);
    if result.is_err() {
        writer.control.stop.cancel();
        interrupt_readers(&workers);
    }
    for worker in workers {
        let exit = worker
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("Inventory reader stopped unexpectedly.")));
        if result.is_ok() {
            result = exit.map_err(Into::into);
        }
    }
    result
}

fn interrupt_readers(workers: &[thread::JoinHandle<io::Result<()>>]) {
    for worker in workers {
        if !worker.is_finished() {
            // SAFETY: the join handle keeps this reader's Windows thread handle live.
            unsafe { CancelSynchronousIo(worker.as_raw_handle()) };
        }
    }
}

fn root_row<'a>(path: &'a Path, status: &'a str) -> Row<'a> {
    Row {
        path,
        status,
        parent: None,
        directory: true,
        logical: 0,
        allocated: 0,
        entry: None,
        class: ("Scan location", "Measured from the selected directory"),
        volume: None,
    }
}

fn protected(path: &Path) -> bool {
    path.components()
        .any(|part| protected_component(&part.as_os_str().to_string_lossy()))
}

fn protected_component(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "windows"
            | "windows.old"
            | "windowsapps"
            | "wpsystem"
            | "system volume information"
            | "$recycle.bin"
            | "recovery"
            | "boot"
            | "efi"
            | "winsxs"
            | "driverstore"
    )
}

fn unknown_cache(path: &Path, total: &Totals) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    (matches!(
        name.as_str(),
        "cache" | "caches" | "logs" | "temp" | "staging"
    ) || name.ends_with("-cache")
        || name.ends_with("_cache"))
        && total.logical >= 32 << 20
        && total.transient_files >= 4
        && total.transient_bytes >= total.logical - total.logical / 4
}

fn classify(path: &Path, directory: bool, protected: bool) -> (&'static str, &'static str) {
    if protected {
        return (
            "Protected system",
            "System-managed path. Review Windows Storage settings for supported cleanup options.",
        );
    }
    if directory {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        let parent = path
            .parent()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        return match (name.as_str(), parent.as_str()) {
            (
                "cache" | "code cache" | "gpucache",
                "default" | "discord" | "slack" | "code" | "teams",
            ) => (
                "Cache investigation",
                "Cache-named child under a recognized application or profile layout. Review required. Cache contents may need to regenerate.",
            ),
            ("d3dscache" | "crashdumps", _) => (
                "Cache investigation",
                "Directory name matches a Windows cache or crash-report pattern. Check contents and origin before removal.",
            ),
            ("temp", "local") => (
                "Temporary data",
                "Temp under a Local directory. Check ownership, contents and active use.",
            ),
            _ => (
                "Unknown",
                "No contextual classification matched this directory. Its measured contents remain browsable.",
            ),
        };
    }
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    match extension.as_str() {
        "iso" | "dmg" | "msi" | "msix" | "appx" => (
            "Installers and images",
            "Extension matches an installer bundle or disk image. Review the source and purpose.",
        ),
        "zip" | "rar" | "7z" | "tar" | "gz" => (
            "Archives",
            "Archive format. It can contain the only copy of important files.",
        ),
        "bak" | "backup" | "sql" | "dump" => (
            "Backups and exports",
            "Extension matches a backup or database export. Verify before removing.",
        ),
        "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" => (
            "Virtual disks",
            "Virtual disk. Use its virtualization or subsystem management tools.",
        ),
        "log" | "etl" | "dmp" => (
            "Logs",
            "Extension matches diagnostic data. Review the generating application and retention needs.",
        ),
        "tmp" | "crdownload" | "part" | "cache" => (
            "Temporary data",
            "Extension matches transient data. The associated process may still be using it.",
        ),
        "mkv" | "mov" | "mp4" | "avi" | "webm" | "wmv" => {
            ("Video", "Video format. Review ownership and backups.")
        }
        "mp3" | "flac" | "wav" | "m4a" | "ogg" => {
            ("Audio", "Audio format. Review ownership and backups.")
        }
        "jpg" | "jpeg" | "png" | "webp" | "heic" | "tiff" | "raw" => {
            ("Images", "Image format. Review ownership and backups.")
        }
        "pdf" | "docx" | "xlsx" | "pptx" | "odt" | "txt" => (
            "Documents",
            "Document format. Review ownership and backups.",
        ),
        "exe" | "dll" => (
            "Application binaries",
            "Executable format. Use the software's supported management tools.",
        ),
        _ => (
            "Unknown",
            "No recognizable type or ownership evidence was available.",
        ),
    }
}

const GENERATED: &[(u16, &str, &str)] = &[
    (
        1,
        "node_modules",
        "Adjacent package.json identifies a JavaScript project. Dependencies typically require installation again. Locally modified modules can be lost.",
    ),
    (
        1,
        ".next",
        "Adjacent package.json identifies a JavaScript project. Inspect framework output and rebuild requirements.",
    ),
    (
        2,
        "target",
        "Adjacent Cargo.toml identifies a Rust project. Inspect the directory and rebuild with Cargo if it is generated output.",
    ),
    (
        4,
        ".venv",
        "Adjacent Python dependency manifest. Inspect for local changes and recreate the environment if required.",
    ),
    (
        8,
        "build",
        "Adjacent Gradle build manifest. Inspect local modifications and generated output before rebuilding.",
    ),
    (
        16,
        "target",
        "Adjacent pom.xml identifies a Maven project. Inspect contents before using Maven cleanup.",
    ),
    (
        32,
        ".dart_tool",
        "Adjacent pubspec.yaml identifies a Dart project. Tool state generally regenerates.",
    ),
];

fn marker(name: &str) -> u16 {
    match name.to_ascii_lowercase().as_str() {
        "package.json" => 1,
        "cargo.toml" => 2,
        "pyproject.toml" | "requirements.txt" => 4,
        "build.gradle" | "build.gradle.kts" => 8,
        "pom.xml" => 16,
        "pubspec.yaml" => 32,
        _ => 0,
    }
}
