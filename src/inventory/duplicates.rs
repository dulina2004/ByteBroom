//! Explicit, scoped duplicate investigation using read-only pinned-file opens.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    time::Instant,
};

use rusqlite::{Connection, params};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use super::{Control, Entry, Progress, Store, database::Result, decode, encode};
use crate::scanner::{Cancellation, windows::Directory};

const CHUNK: usize = 64 * 1024;
const MINIMUM: u64 = 1 << 20;

struct Candidate {
    id: i64,
    path: PathBuf,
    volume: Vec<u8>,
    file_id: u64,
    logical: u64,
    created: u64,
    modified: u64,
}

pub(crate) fn find(
    store: &Store,
    session: i64,
    scope: Entry,
    control: &Control,
    mut report: impl FnMut(Progress),
) -> Result<String> {
    if protected_read(&scope.path) || !scope.status.is_empty() {
        return Err(
            "Choose an indexed, accessible folder outside application and system-managed storage."
                .into(),
        );
    }
    let _lock = store.scan_lock()?;
    let mut db = store.connect()?;
    let started = Instant::now();
    let mut progress = Progress {
        session,
        path: scope.path.clone(),
        ..Progress::default()
    };
    db.execute_batch("CREATE TEMP TABLE candidates(id INTEGER PRIMARY KEY, logical INTEGER NOT NULL);
        CREATE INDEX temp.candidate_sizes ON candidates(logical);
        CREATE TEMP TABLE samples(id INTEGER PRIMARY KEY, digest BLOB NOT NULL, logical INTEGER NOT NULL);
        CREATE INDEX temp.sample_keys ON samples(logical,digest);
        CREATE TEMP TABLE hashes(id INTEGER PRIMARY KEY, digest BLOB NOT NULL);")?;
    // Resolve descendants by row ID so case-sensitive directories remain distinct.
    // Formats eligible for content reads are limited to the listed ordinary data types.
    db.execute(
        "INSERT INTO candidates
        WITH RECURSIVE subtree(id) AS (
            SELECT ?2 UNION ALL SELECT e.id FROM entries e JOIN subtree s ON e.parent=s.id
            WHERE e.scan=?1 AND e.kind=1 AND e.status=''
        )
        SELECT e.id, e.logical FROM entries e JOIN subtree s ON e.parent=s.id
        WHERE scan=?1 AND kind=0 AND status='' AND file_id<>0 AND volume IS NOT NULL AND logical>=?3
        AND category IN ('Archives','Installers and images','Video','Audio','Images','Documents')",
        params![session, scope.id, MINIMUM],
    )?;
    let mut buffer = vec![0; CHUNK];
    let mut published = Instant::now();
    for full in [false, true] {
        let mut cursor = 0;
        loop {
            if control.stop.is_cancelled() {
                return Ok(
                    "Duplicate search cancelled. Previously saved results are still available."
                        .into(),
                );
            }
            let batch = candidates(&db, full, cursor)?;
            if batch.is_empty() {
                break;
            }
            for item in batch {
                cursor = item.id;
                if control.stop.is_cancelled() {
                    return Ok(
                        "Duplicate search cancelled. Previously saved results are still available."
                            .into(),
                    );
                }
                progress.path.clone_from(&item.path);
                if let Ok(digest) = fingerprint(&item, full, &mut buffer, &control.stop) {
                    if full {
                        db.prepare_cached("INSERT INTO hashes VALUES (?1, ?2)")?
                            .execute(params![item.id, digest.as_bytes().as_slice()])?;
                    } else {
                        db.prepare_cached("INSERT INTO samples VALUES (?1, ?2, ?3)")?
                            .execute(params![
                                item.id,
                                digest.as_bytes().as_slice(),
                                item.logical
                            ])?;
                    }
                    progress.files += 1;
                } else {
                    progress.errors += 1;
                }
            }
            if published.elapsed() >= std::time::Duration::from_millis(200) {
                progress.elapsed = started.elapsed();
                report(progress.clone());
                published = Instant::now();
            }
        }
    }
    if control.stop.is_cancelled() {
        return Ok(
            "Duplicate search cancelled. Previously saved results are still available.".into(),
        );
    }
    let tx = db.transaction()?;
    tx.execute("DELETE FROM duplicate_matches WHERE scan=?1", [session])?;
    let matches = tx.execute(
        "INSERT INTO duplicate_matches
        SELECT ?1,id,digest FROM hashes
        WHERE digest IN (SELECT digest FROM hashes GROUP BY digest HAVING count(*)>1)",
        [session],
    )?;
    let (groups, extra): (u64, u64) = tx.query_row(
        "SELECT count(*), coalesce(sum(extra),0) FROM (
        SELECT d.digest, sum(e.allocated)-max(e.allocated) extra
        FROM duplicate_matches d JOIN entries e ON e.id=d.entry WHERE d.scan=?1 GROUP BY d.digest)",
        [session],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    tx.commit()?;
    Ok(format!(
        "{groups} content groups · {matches} matched files · {} estimated extra allocation with one copy retained per group · {} checks failed or skipped · {:.2}s elapsed. Results describe unnamed data streams at the time of reading.",
        crate::storage::format_bytes(extra),
        progress.errors,
        started.elapsed().as_secs_f64()
    ))
}

fn candidates(db: &Connection, full: bool, after: i64) -> Result<Vec<Candidate>> {
    let from = if full {
        "samples c JOIN entries e ON e.id=c.id WHERE c.id>?1 AND EXISTS
         (SELECT 1 FROM samples s WHERE s.logical=c.logical AND s.digest=c.digest AND s.id<>c.id)"
    } else {
        "candidates c JOIN entries e ON e.id=c.id WHERE c.id>?1 AND EXISTS
         (SELECT 1 FROM candidates s WHERE s.logical=c.logical AND s.id<>c.id)"
    };
    let mut stmt = db.prepare_cached(&format!(
        "SELECT e.id,e.path,e.volume,e.file_id,e.logical,e.created,e.modified FROM {from} ORDER BY c.id LIMIT 32"))?;
    Ok(stmt
        .query_map([after], |row| {
            Ok(Candidate {
                id: row.get(0)?,
                path: decode(&row.get::<_, Vec<u8>>(1)?)?,
                volume: row.get(2)?,
                file_id: row.get::<_, i64>(3)? as u64,
                logical: row.get(4)?,
                created: row.get(5)?,
                modified: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn fingerprint(
    item: &Candidate,
    full: bool,
    buffer: &mut [u8],
    stop: &Cancellation,
) -> io::Result<blake3::Hash> {
    let parent = item.path.parent().ok_or_else(changed)?;
    if protected_read(parent) {
        return Err(changed());
    }
    let route = Directory::pin_path(parent)?;
    let directory = route.last().ok_or_else(changed)?;
    let (_, _, canonical) = directory.identity()?;
    let prefix = canonical.components().next().ok_or_else(changed)?;
    if encode(Path::new(prefix.as_os_str())) != item.volume {
        return Err(changed());
    }
    let mut file = directory.read_file(item.path.file_name().ok_or_else(changed)?)?;
    verify(&file, item)?;
    let mut hash = blake3::Hasher::new();
    if full {
        loop {
            if stop.is_cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let size = file.read(buffer)?;
            if size == 0 {
                break;
            }
            hash.update(&buffer[..size]);
        }
    } else {
        file.read_exact(buffer)?;
        hash.update(buffer);
        file.seek(SeekFrom::End(-(buffer.len() as i64)))?;
        file.read_exact(buffer)?;
        hash.update(buffer);
    }
    verify(&file, item)?;
    Ok(hash.finalize())
}

pub(super) fn protected_read(path: &Path) -> bool {
    path.components().any(|part| {
        matches!(
            part.as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .as_str(),
            "appdata"
                | "program files"
                | "program files (x86)"
                | "programdata"
                | "windows"
                | "windows.old"
                | "windowsapps"
                | "wpsystem"
                | "system volume information"
                | "recovery"
                | "$recycle.bin"
                | ".git"
                | ".ssh"
                | ".aws"
                | "credentials"
                | "packages"
                | "node_modules"
                | "steamapps"
        )
    })
}

fn verify(file: &File, item: &Candidate) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns a live handle and info is writable for the duration of the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let join = |high, low| (u64::from(high) << 32) | u64::from(low);
    if info.nNumberOfLinks != 1
        || join(info.nFileIndexHigh, info.nFileIndexLow) != item.file_id
        || join(info.nFileSizeHigh, info.nFileSizeLow) != item.logical
        || join(
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime,
        ) != item.created
        || join(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ) != item.modified
    {
        return Err(changed());
    }
    Ok(())
}

fn changed() -> io::Error {
    io::Error::other("File identity, timestamps, or link count could not be verified.")
}
