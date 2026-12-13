use std::{
    io,
    path::{Component, Path, PathBuf, Prefix},
};

use windows_sys::Win32::{
    Storage::FileSystem::GetLogicalDrives,
    UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_RoamingAppData,
    },
};

use super::{
    model::Identity,
    providers::{Environment, VARIABLES},
};
use crate::{
    scanner::{Cancellation, windows::Directory},
    windows_fs::{known_folder, native_volume},
};

pub(super) fn environment() -> Environment {
    Environment {
        home: known_folder(&FOLDERID_Profile, Some("USERPROFILE")),
        local: known_folder(&FOLDERID_LocalAppData, Some("LOCALAPPDATA")),
        roaming: known_folder(&FOLDERID_RoamingAppData, Some("APPDATA")),
        program_data: known_folder(&FOLDERID_ProgramData, Some("PROGRAMDATA")),
        temp: std::env::var_os("TEMP").map(PathBuf::from),
        drives: local_drives(),
        variables: VARIABLES
            .iter()
            .filter_map(|&name| std::env::var_os(name).map(|value| (name, value)))
            .collect(),
    }
}

fn local_drives() -> Vec<char> {
    // SAFETY: GetLogicalDrives has no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (b'A'..=b'Z')
        .filter(|&letter| mask & (1 << (letter - b'A')) != 0 && native_volume(letter))
        .map(char::from)
        .collect()
}

pub(crate) fn drive(path: &Path) -> Option<char> {
    if !path.is_absolute() {
        return None;
    }
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return None,
    };
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let mut has_child = false;
    for component in components {
        let Component::Normal(name) = component else {
            return None;
        };
        let bytes = name.as_encoded_bytes();
        if bytes.iter().any(|&byte| {
            matches!(
                byte,
                0 | b':' | b'/' | b'\\' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'
            )
        }) || bytes.last().is_some_and(|byte| matches!(byte, b'.' | b' '))
            || !has_child
                && [
                    b"Windows".as_slice(),
                    b"Program Files",
                    b"Program Files (x86)",
                ]
                .into_iter()
                .any(|system| bytes.eq_ignore_ascii_case(system))
            || [
                b".ssh".as_slice(),
                b".gnupg",
                b".aws",
                b"System Volume Information",
                b"$Recycle.Bin",
            ]
            .into_iter()
            .any(|sensitive| bytes.eq_ignore_ascii_case(sensitive))
        {
            return None;
        }
        has_child = true;
    }
    has_child.then(|| char::from(letter.to_ascii_uppercase()))
}

pub(super) fn open(
    path: &Path,
    cancellation: &Cancellation,
) -> io::Result<Option<(Directory, Identity)>> {
    if drive(path).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Only direct local-volume directories can be measured.",
        ));
    }
    let Some(directory) = Directory::open_root(path, cancellation)? else {
        return Ok(None);
    };
    let (volume, file, canonical) = directory.identity()?;
    Ok(Some((
        directory,
        Identity {
            volume,
            file,
            canonical,
        },
    )))
}
