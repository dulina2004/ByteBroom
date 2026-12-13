//! Reuse only complete Fast snapshots with no relevant journal changes.
//! Any uncertainty falls back to the normal handle-relative walker.
use super::{Control, Directory, Progress, Result, encode};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    os::windows::io::AsRawHandle,
    path::Path,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    IO::DeviceIoControl,
    Ioctl::{
        FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0,
        USN_JOURNAL_DATA_V0,
    },
};

fn query(volume: &Path) -> Option<(File, USN_JOURNAL_DATA_V0)> {
    let file = OpenOptions::new().read(true).open(volume).ok()?;
    let mut data = USN_JOURNAL_DATA_V0::default();
    let mut written = 0;
    // SAFETY: synchronous read-only volume control with a sized output buffer.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_QUERY_USN_JOURNAL,
            null(),
            0,
            (&mut data as *mut USN_JOURNAL_DATA_V0).cast(),
            size_of_val(&data) as u32,
            &mut written,
            null_mut(),
        )
    };
    (ok != 0 && written as usize == size_of_val(&data)).then_some((file, data))
}

pub(super) fn save(db: &Connection, session: i64, volume: &Path) -> Result<()> {
    if let Some((_, data)) = query(volume) {
        db.execute(
            "INSERT INTO journal_checkpoint VALUES(?,?,?)",
            params![session, data.UsnJournalID as i64, data.NextUsn],
        )?;
    }
    Ok(())
}

fn records(mut bytes: &[u8], changed: &mut HashSet<i64>) -> Option<()> {
    while !bytes.is_empty() {
        let length = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        if length < 60 || !length.is_multiple_of(8) || bytes.get(4..6)? != [2, 0] {
            return None;
        }
        let (record, rest) = bytes.split_at_checked(length)?;
        // Both sides matter for moved, new, deleted and hard-linked files.
        for at in [8, 16] {
            let id = i64::from_le_bytes(record[at..at + 8].try_into().ok()?);
            if id == 0 {
                return None;
            }
            changed.insert(id);
        }
        if changed.len() > 16384 {
            return None;
        }
        bytes = rest;
    }
    Some(())
}

fn changes(volume: &Path, journal: i64, start: i64, control: &Control) -> Option<HashSet<i64>> {
    let (file, state) = query(volume)?;
    if state.UsnJournalID as i64 != journal
        || start < state.FirstUsn.max(state.LowestValidUsn)
        || start > state.NextUsn
        || state.NextUsn.checked_sub(start)? > 8 << 20
    {
        return None;
    }
    let mut input = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: start,
        ReasonMask: u32::MAX,
        UsnJournalID: state.UsnJournalID,
        ..Default::default()
    };
    let mut buffer = vec![0u8; 65536];
    let mut changed = HashSet::new();
    while input.StartUsn < state.NextUsn {
        if control.stop.is_cancelled() {
            return None;
        }
        let mut written = 0;
        // SAFETY: initialized V0 request and owned byte buffer live through this synchronous read.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_READ_USN_JOURNAL,
                (&input as *const READ_USN_JOURNAL_DATA_V0).cast(),
                size_of_val(&input) as u32,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut written,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let bytes = buffer.get(..written as usize)?;
        let next = i64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
        if next <= input.StartUsn {
            return None;
        }
        records(&bytes[8..], &mut changed)?;
        input.StartUsn = next;
    }
    Some(changed)
}

pub(super) fn reusable(
    db: &Connection,
    root: &Path,
    control: &Control,
    report: &mut impl FnMut(Progress),
) -> Result<Option<i64>> {
    let saved=db.query_row("SELECT s.id,s.scope,j.journal,j.cursor FROM scans s JOIN journal_checkpoint j ON j.scan=s.id
        WHERE s.id=(SELECT max(id) FROM scans) AND s.status='Fast snapshot' AND s.uncertain=0 AND s.scope IS NOT NULL
        AND EXISTS(SELECT 1 FROM entries e WHERE e.scan=s.id AND parent IS NULL AND path=?1)",[encode(root)],
        |r|Ok((r.get::<_,i64>(0)?,r.get::<_,Vec<u8>>(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let Some((session, scope, journal, start)) = saved else {
        return Ok(None);
    };
    let Ok(Some(dir)) = Directory::open_inspection(root, &control.stop) else {
        return Ok(None);
    };
    let Ok((serial, id, canonical)) = dir.identity() else {
        return Ok(None);
    };
    let Some(volume) = canonical.components().next() else {
        return Ok(None);
    };
    let path = encode(&canonical);
    let mut expected = serial.to_le_bytes().to_vec();
    expected.extend(id);
    expected.extend((path.len() as u64).to_le_bytes());
    expected.extend(path);
    if scope != expected {
        return Ok(None);
    }
    let now = Instant::now();
    let mut progress = Progress {
        session,
        stage: "Checking NTFS USN journal",
        path: root.into(),
        ..Default::default()
    };
    report(progress.clone());
    let Some(changed) = changes(Path::new(volume.as_os_str()), journal, start, control) else {
        return Ok(None);
    };
    if changed.contains(&i64::from_le_bytes(id[..8].try_into().unwrap())) {
        return Ok(None);
    }
    // A single sequential pass over this session avoids a permanent index
    // and avoids a file open or a database query per change.
    let mut stmt =
        db.prepare("SELECT file_id FROM entries WHERE scan=? AND parent IS NOT NULL ORDER BY id")?;
    for (index, row) in stmt
        .query_map([session], |r| r.get::<_, i64>(0))?
        .enumerate()
    {
        let file = row?;
        if file == 0 || changed.contains(&file) || control.stop.is_cancelled() {
            return Ok(None);
        }
        if index % 4096 == 0 && now.elapsed() - progress.elapsed >= Duration::from_millis(200) {
            progress.elapsed = now.elapsed();
            report(progress.clone());
        }
    }
    Ok(Some(session))
}

#[test]
fn journal_parser_requires_known_complete_records() {
    let mut ids = HashSet::new();
    let mut record = [0u8; 64];
    record[0] = 64;
    record[4] = 2;
    record[8] = 12;
    record[16] = 6;
    assert!(records(&record, &mut ids).is_some());
    assert_eq!(ids, HashSet::from([12, 6]));
    assert!(records(&record[..63], &mut ids).is_none());
    record[4] = 3;
    assert!(records(&record, &mut ids).is_none());
}
