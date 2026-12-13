//! Persistent, read-only discovery of local Windows storage.
mod applications;
mod database;
mod duplicates;
mod scan;
#[cfg(test)]
mod tests;

pub(crate) use database::{Entry, Mode, PAGE, Query, Settings, Store, View};
pub(crate) use duplicates::find as find_duplicates;
pub(crate) use scan::{Control, Progress, analyze_snapshot, scan};

use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

fn encode(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn decode(bytes: &[u8]) -> rusqlite::Result<PathBuf> {
    if !bytes.len().is_multiple_of(2) || bytes.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let units: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    if units.contains(&0) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(OsString::from_wide(&units).into())
}
