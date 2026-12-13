use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, params};

use super::{decode, encode};
use crate::cleanup::IndexedFile;
use crate::storage::format_bytes;

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub(crate) const PAGE: u32 = 50;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Folder,
    Large,
    Unknown,
    Recommendations,
    Errors,
    History,
    System,
    Leftovers,
    Developer,
    Categories,
    Duplicates,
    CleanupHistory,
    Applications,
}

impl Mode {
    pub(crate) fn from_index(index: i32) -> Self {
        [
            Self::Folder,
            Self::Large,
            Self::Unknown,
            Self::Recommendations,
            Self::Errors,
            Self::History,
            Self::System,
            Self::Leftovers,
            Self::Developer,
            Self::Categories,
            Self::Duplicates,
            Self::CleanupHistory,
            Self::Applications,
        ]
        .get(index as usize)
        .copied()
        .unwrap_or_default()
    }
}

#[derive(Clone, Default)]
pub(crate) struct Query {
    pub(crate) session: Option<i64>,
    pub(crate) parent: Option<i64>,
    pub(crate) mode: Mode,
    pub(crate) filter: String,
    pub(crate) offset: u32,
    pub(crate) order: i32,
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) id: i64,
    pub(crate) parent: Option<i64>,
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) directory: bool,
    pub(crate) logical: u64,
    pub(crate) allocated: u64,
    pub(crate) files: u64,
    pub(crate) directories: u64,
    pub(crate) category: String,
    pub(crate) evidence: String,
    pub(crate) attributes: u32,
    pub(crate) modified: String,
    pub(crate) status: String,
}

pub(crate) struct View {
    pub(crate) fast: bool,
    pub(crate) session: Option<i64>,
    pub(crate) summary: String,
    pub(crate) parent: Option<Entry>,
    pub(crate) rows: Vec<Entry>,
    pub(crate) more: bool,
}

#[derive(Clone)]
pub(crate) struct Settings {
    pub(crate) retain: u32,
    pub(crate) large_mib: u32,
    pub(crate) dark: bool,
    pub(crate) exclusions: Vec<PathBuf>,
    pub(crate) default_roots: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            retain: 3,
            large_mib: 256,
            dark: false,
            exclusions: Vec::new(),
            default_roots: String::new(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Store(pub(crate) PathBuf);

impl Store {
    pub(crate) fn scan_lock(&self) -> Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        let lock = self.0.with_extension("lock");
        if let Some(parent) = lock.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(lock)
            .map_err(|error| format!("Could not reserve the inventory for writing: {error}").into())
    }

    pub(crate) fn local() -> Result<Self> {
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or("Windows did not provide a local application data directory.")?;
        let base = PathBuf::from(base).join("ByteBroom");
        if !base.is_absolute() {
            return Err("The local application data directory must be absolute.".into());
        }
        Ok(Self(base.join("storage-v1.sqlite3")))
    }

    pub(super) fn connect(&self) -> Result<Connection> {
        if let Some(parent) = self.0.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Connection::open(&self.0)?;
        db.busy_timeout(Duration::from_secs(4))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA cache_size=-24576; PRAGMA temp_store=FILE;
            PRAGMA max_page_count=2097152; PRAGMA journal_size_limit=67108864;",
        )?;
        let version = db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?;
        match version {
            0 => db.execute_batch(include_str!("schema.sql"))?,
            1..=5 => (),
            _ => {
                return Err(
                    "This inventory was created by an incompatible version of ByteBroom.".into(),
                );
            }
        }
        if version < 2 {
            db.execute_batch(include_str!("history.sql"))?;
        }
        if version < 3 {
            db.execute_batch(include_str!("applications.sql"))?;
        }
        if version < 4 {
            db.execute_batch(
                "BEGIN IMMEDIATE;
                CREATE TABLE IF NOT EXISTS directory_work(
                  scan INTEGER REFERENCES scans(id) ON DELETE CASCADE,
                  entry INTEGER, transient_bytes INTEGER, transient_files INTEGER,
                  PRIMARY KEY(scan,entry)
                ) WITHOUT ROWID;
                DROP TABLE IF EXISTS seen_files;
                PRAGMA user_version=4; COMMIT;",
            )?;
        }
        if version < 5 {
            db.execute_batch(
                "BEGIN IMMEDIATE;
                CREATE TABLE IF NOT EXISTS journal_checkpoint(
                    scan INTEGER PRIMARY KEY REFERENCES scans(id) ON DELETE CASCADE,
                    journal INTEGER NOT NULL, cursor INTEGER NOT NULL);
                PRAGMA user_version=5; COMMIT;",
            )?;
        }
        Ok(db)
    }

    pub(crate) fn settings(&self) -> Result<Settings> {
        let db = self.connect()?;
        let mut settings = db.query_row(
            "SELECT retain, large_mib, dark, default_roots FROM settings WHERE id=1",
            [],
            |r| {
                Ok(Settings {
                    retain: r.get(0)?,
                    large_mib: r.get(1)?,
                    dark: r.get(2)?,
                    default_roots: r.get(3)?,
                    exclusions: Vec::new(),
                })
            },
        )?;
        let mut stmt = db.prepare("SELECT path FROM exclusions ORDER BY path")?;
        settings.exclusions = stmt
            .query_map([], |r| decode(&r.get::<_, Vec<u8>>(0)?))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(settings)
    }

    pub(crate) fn save_settings(&self, settings: &Settings) -> Result<()> {
        self.connect()?.execute(
            "UPDATE settings SET retain=?1, large_mib=?2, dark=?3, default_roots=?4 WHERE id=1",
            params![
                settings.retain.clamp(1, 12),
                settings.large_mib.clamp(1, 16_777_216),
                settings.dark,
                settings.default_roots
            ],
        )?;
        Ok(())
    }

    pub(crate) fn exclude(&self, path: &Path) -> Result<()> {
        self.connect()?.execute(
            "INSERT OR IGNORE INTO exclusions VALUES (?1)",
            [encode(path)],
        )?;
        Ok(())
    }

    pub(crate) fn clear_exclusions(&self) -> Result<()> {
        self.connect()?.execute("DELETE FROM exclusions", [])?;
        Ok(())
    }

    pub(crate) fn clear_history(&self) -> Result<()> {
        let _lock = self.scan_lock()?;
        let db = self.connect()?;
        db.execute("DELETE FROM scans", [])?;
        db.execute_batch("PRAGMA incremental_vacuum; PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    pub(crate) fn record_cleanup(
        &self,
        report: &crate::cleanup::Report,
        duration: Duration,
    ) -> Result<()> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO cleanup_history(method,duration_ms,skipped,cancelled)
            VALUES ('Permanent removal',?1,?2,?3)",
            params![
                duration.as_millis().min(u128::from(u64::MAX)) as u64,
                report.skipped,
                report.cancelled
            ],
        )?;
        let run = tx.last_insert_rowid();
        for row in &report.rows {
            let outcome = &row.outcome;
            tx.execute("INSERT INTO cleanup_results(run,path,files,directories,logical,before_free,after_free,error)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8)", params![run, encode(&row.path),
                    outcome.removed.files, outcome.removed.directories, outcome.removed.bytes,
                    outcome.available.map(|(before, _)| before), outcome.available.map(|(_, after)| after),
                    outcome.error.map(|error| error.message())])?;
        }
        tx.execute(
            "DELETE FROM cleanup_history WHERE id NOT IN
            (SELECT id FROM cleanup_history ORDER BY id DESC LIMIT 200)",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn eligible_files(&self, selected: &[(i64, i64)]) -> Result<Vec<IndexedFile>> {
        let settings = self.settings()?;
        let db = self.connect()?;
        let mut query = db.prepare("SELECT path,volume,file_id,logical,created,modified FROM entries e
            WHERE scan=?1 AND id=?2 AND kind=0 AND status='' AND volume IS NOT NULL
            AND category NOT IN ('Protected system','Registered application data')
            AND EXISTS (SELECT 1 FROM scans s WHERE s.id=e.scan AND s.status IN ('Complete','Partial coverage')
                AND s.id=(SELECT max(id) FROM scans WHERE status<>'Scanning'))
            AND NOT EXISTS (SELECT 1 FROM applications a WHERE a.scan=e.scan AND a.path_key<>''
                AND substr(e.search,1,length(a.path_key)+1)=(a.path_key || char(92)))
            AND NOT EXISTS (SELECT 1 FROM duplicate_matches d JOIN entries matched ON d.entry=matched.id
                WHERE matched.path=e.path OR (matched.volume=e.volume AND matched.file_id=e.file_id))")?;
        selected.iter().map(|&(session, id)| {
            let file = query.query_row(params![session, id], |r| Ok(IndexedFile {
                path: decode(&r.get::<_, Vec<u8>>(0)?)?,
                volume_prefix: decode(&r.get::<_, Vec<u8>>(1)?)?,
                file_id: r.get::<_, i64>(2)? as u64, logical: r.get(3)?, created: r.get(4)?, written: r.get(5)?,
            })).optional()?.ok_or("A selected file is outside the latest eligible inventory or belongs to a verified duplicate group.")?;
            if settings.exclusions.iter().any(|root| file.path.starts_with(root)) {
                return Err(format!("{} is excluded in settings.", file.path.display()).into());
            }
            Ok(file)
        }).collect()
    }

    pub(crate) fn view(&self, query: &Query) -> Result<View> {
        let db = self.connect()?;
        if query.mode == Mode::History {
            return history(&db, query.offset);
        }
        if query.mode == Mode::CleanupHistory {
            return cleanup_history(&db, query.offset);
        }
        let session = match query.session {
            Some(id) => Some(id),
            None => db.query_row(
                "SELECT max(id) FROM scans WHERE status <> 'Scanning'",
                [],
                |r| r.get(0),
            )?,
        };
        let Some(id) = session else {
            return Ok(View {
                fast: false,
                session,
                summary: "No scan history. Select drives or a folder to begin.".into(),
                parent: None,
                rows: Vec::new(),
                more: false,
            });
        };
        let (fast,summary) = db.query_row(
            "SELECT started, status, logical, allocated, files, directories, errors, skipped, exclusions, uncertain, note FROM scans WHERE id=?1",
            [id], |r| {
                let status=r.get::<_,String>(1)?;
                Ok((matches!(status.as_str(),"Fast snapshot"|"Fast partial"),format!("#{} · {} UTC · {}  |  {} files · {} folders · {} logical · {} attributed allocation\n{} access/read errors · {} links or offline entries skipped · {} exclusions · {} files with unverified allocation identity{}",
                    id, r.get::<_, String>(0)?, status, r.get::<_, u64>(4)?, r.get::<_, u64>(5)?,
                    format_bytes(r.get(2)?), format_bytes(r.get(3)?), r.get::<_, u64>(6)?, r.get::<_, u64>(7)?,
                    r.get::<_, u64>(8)?, r.get::<_, u64>(9)?, r.get::<_, String>(10)?)))
            })?;
        let parent = query
            .parent
            .map(|parent| {
                db.query_row(
                    &format!("SELECT {COLUMNS} FROM entries e WHERE scan=?1 AND id=?2"),
                    params![id, parent],
                    read_entry,
                )
            })
            .transpose()?;
        if query.mode == Mode::Categories {
            return category_view(&db, id, fast, summary, query.offset);
        }
        if query.mode == Mode::Applications {
            return application_view(&db, id, fast, summary, query);
        }
        let minimum: u64 = db.query_row("SELECT large_mib FROM settings WHERE id=1", [], |r| {
            r.get(0)
        })?;
        let condition = match query.mode {
            Mode::Folder if !query.filter.is_empty() => "1",
            Mode::Folder => "parent IS ?2",
            Mode::Large => "kind=0 AND max(logical,allocated)>=?6",
            Mode::Unknown => {
                "category='Unknown' AND parent IS NOT NULL AND max(logical,allocated)>=?6"
            }
            Mode::Recommendations => {
                "category IN ('Developer artifact','Cache investigation','Logs','Temporary data','Potential leftover') AND max(logical,allocated)>=?6"
            }
            Mode::Errors => "status <> ''",
            Mode::System => "category='Protected system' AND kind=1 AND max(logical,allocated)>=?6",
            Mode::Leftovers => "category='Potential leftover'",
            Mode::Developer => "category='Developer artifact'",
            Mode::Duplicates => {
                "EXISTS (SELECT 1 FROM duplicate_matches d WHERE d.scan=?1 AND d.entry=e.id)"
            }
            Mode::History | Mode::Categories | Mode::CleanupHistory | Mode::Applications => {
                unreachable!()
            }
        };
        let order = match (query.mode, query.order) {
            (Mode::Duplicates, _) => {
                "(SELECT digest FROM duplicate_matches d WHERE d.scan=e.scan AND d.entry=e.id), id"
            }
            (_, 1) => "name COLLATE NOCASE, id",
            (_, 2) => "modified DESC, id",
            (_, 3) => "logical DESC, id",
            _ => "allocated DESC, logical DESC, id",
        };
        let mut stmt = db.prepare(&format!(
            "SELECT {COLUMNS} FROM entries e WHERE scan=?1 AND ({condition}) AND (?3='' OR instr(search,?3)>0) AND ?2 IS ?2 AND ?6>=0 ORDER BY {order} LIMIT ?4 OFFSET ?5"
        ))?;
        let mut rows = stmt
            .query_map(
                params![
                    id,
                    query.parent,
                    query.filter.to_lowercase(),
                    PAGE + 1,
                    query.offset,
                    minimum * 1_048_576
                ],
                read_entry,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = rows.len() > PAGE as usize;
        rows.truncate(PAGE as usize);
        Ok(View {
            fast,
            session,
            summary,
            parent,
            rows,
            more,
        })
    }
}

const COLUMNS: &str = "id, parent, path, name, kind, logical, allocated, files, directories,
 category, evidence || coalesce((SELECT char(10) || 'Verified BLAKE3 content group: ' || lower(hex(digest))
 FROM duplicate_matches d WHERE d.scan=e.scan AND d.entry=e.id), ''), attrs,
 coalesce(datetime(nullif(modified,0) / 10000000 - 11644473600, 'unixepoch'), ''), status";

fn read_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: row.get(0)?,
        parent: row.get(1)?,
        path: decode(&row.get::<_, Vec<u8>>(2)?)?,
        name: row.get(3)?,
        directory: row.get(4)?,
        logical: row.get(5)?,
        allocated: row.get(6)?,
        files: row.get(7)?,
        directories: row.get(8)?,
        category: row.get(9)?,
        evidence: row.get(10)?,
        attributes: row.get(11)?,
        modified: row.get(12)?,
        status: row.get(13)?,
    })
}

fn metric(
    id: i64,
    name: String,
    category: String,
    evidence: String,
    logical: u64,
    allocated: u64,
    files: u64,
) -> Entry {
    Entry {
        id,
        name,
        category,
        evidence,
        logical,
        allocated,
        files,
        parent: None,
        path: PathBuf::new(),
        directory: false,
        directories: 0,
        attributes: 0,
        modified: String::new(),
        status: String::new(),
    }
}

fn history(db: &Connection, offset: u32) -> Result<View> {
    let mut stmt = db.prepare(
        "SELECT s.id, s.started, s.status, s.logical, s.allocated, s.files, s.note,
        (SELECT p.allocated FROM scans p WHERE p.id<s.id AND p.status='Complete'
         AND s.status='Complete' AND p.scope=s.scope ORDER BY p.id DESC LIMIT 1)
        FROM scans s WHERE s.status<>'Scanning' ORDER BY s.id DESC LIMIT ?1 OFFSET ?2",
    )?;
    let mut rows = stmt.query_map(params![PAGE+1, offset], |r| {
        let allocated: u64 = r.get(4)?;
        let previous: Option<u64> = r.get(7)?;
        let comparison = previous.map_or_else(
            || "A comparison requires two complete scans of the same identified scope.".into(),
            |old| format!("Compared with the preceding complete scan of this scope: {} {} attributed allocation.",
                if allocated >= old { "+" } else { "−" }, format_bytes(allocated.abs_diff(old))),
        );
        Ok(metric(r.get(0)?, format!("#{} · {} UTC", r.get::<_, i64>(0)?, r.get::<_, String>(1)?),
            r.get(2)?, format!("{comparison}{}", r.get::<_, String>(6)?), r.get(3)?, allocated, r.get(5)?))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > PAGE as usize;
    rows.truncate(PAGE as usize);
    Ok(View { fast:false, session: None, summary: "Choose a scan and open its inventory. An exact fresh-install comparison requires a compatible reference profile.".into(),
        parent: None, rows, more })
}

fn category_view(
    db: &Connection,
    id: i64,
    fast: bool,
    summary: String,
    offset: u32,
) -> Result<View> {
    let mut stmt = db.prepare("SELECT category, sum(logical), sum(allocated), count(*) FROM entries
        WHERE scan=?1 AND kind=0 AND status='' GROUP BY category ORDER BY sum(allocated) DESC LIMIT ?2 OFFSET ?3")?;
    let mut rows = stmt.query_map(params![id, PAGE+1, offset], |r| {
        Ok(metric(0, r.get(0)?, "File allocation".into(),
            "Each accessible file is counted in one category. These totals describe storage use.".into(), r.get(1)?, r.get(2)?, r.get(3)?))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > PAGE as usize;
    rows.truncate(PAGE as usize);
    Ok(View {
        fast,
        session: Some(id),
        summary,
        parent: None,
        rows,
        more,
    })
}

fn cleanup_history(db: &Connection, offset: u32) -> Result<View> {
    let mut stmt = db.prepare("SELECT r.id,r.path,h.completed,h.method,h.duration_ms,h.skipped,h.cancelled,
        r.files,r.directories,r.logical,r.before_free,r.after_free,r.error
        FROM cleanup_results r JOIN cleanup_history h ON r.run=h.id ORDER BY r.id DESC LIMIT ?1 OFFSET ?2")?;
    let mut rows = stmt.query_map(params![PAGE+1, offset], |r| {
        let path = decode(&r.get::<_, Vec<u8>>(1)?)?;
        let before: Option<u64> = r.get(10)?;
        let after: Option<u64> = r.get(11)?;
        let error: Option<String> = r.get(12)?;
        let space = before.zip(after).map_or_else(|| "Free space samples unavailable.".into(),
            |(before, after)| format!("Volume free space went from {} to {} ({}{} observed). Other applications can affect this change.",
                format_bytes(before), format_bytes(after), if after >= before { "+" } else { "−" },
                format_bytes(after.abs_diff(before))));
        Ok(metric(r.get(0)?, path.display().to_string(), if error.is_some() { "Review result" } else { "Removed" }.into(),
            format!("{} UTC · {} · {} ms · {} folders removed · {} skipped in this run · {}. {} {}",
                r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, u64>(4)?, r.get::<_, u64>(8)?,
                r.get::<_, u64>(5)?, if r.get::<_, bool>(6)? { "Run cancelled" } else { "Run ended" }, space,
                error.unwrap_or_default()), r.get(9)?, 0, r.get(7)?))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > PAGE as usize;
    rows.truncate(PAGE as usize);
    Ok(View { fast:false, session: None, summary: "Permanent cleanup records. The logical column reports removed file lengths. Select a target to see free-space samples and failures.".into(),
        parent: None, rows, more })
}

fn application_view(
    db: &Connection,
    id: i64,
    fast: bool,
    summary: String,
    query: &Query,
) -> Result<View> {
    let mut stmt = db.prepare(
        "SELECT name,publisher,version,location,source FROM applications
        WHERE scan=?1 AND (?4='' OR instr(lower(name || ' ' || publisher || ' ' || path_key),?4)>0)
        ORDER BY name COLLATE NOCASE,id LIMIT ?2 OFFSET ?3",
    )?;
    let mut rows = stmt
        .query_map(
            params![id, PAGE + 1, query.offset, query.filter.to_lowercase()],
            |r| {
                let location = r
                    .get::<_, Option<Vec<u8>>>(3)?
                    .as_deref()
                    .map(decode)
                    .transpose()?;
                let recorded = location.map_or_else(
                    || "No recorded install location.".into(),
                    |path| format!("Registered install location: {}", path.display()),
                );
                Ok(metric(
                    0,
                    r.get(0)?,
                    "Registered application".into(),
                    format!(
                        "{} · Version {} · {}\n{recorded}",
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(4)?
                    ),
                    0,
                    0,
                    0,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = rows.len() > PAGE as usize;
    rows.truncate(PAGE as usize);
    Ok(View {
        fast,
        session: Some(id),
        summary,
        parent: None,
        rows,
        more,
    })
}
