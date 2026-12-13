use std::{
    collections::HashSet,
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use windows_sys::Win32::UI::Shell::{FOLDERID_Downloads, FOLDERID_LocalAppData};

use crate::{
    global_caches::path_drive,
    scanner::{
        Cancellation,
        windows::{Directory, Entry},
    },
    windows_fs::{ErrorMode, known_folder},
};

const MIN_AGE_DAYS: u64 = 30;
const MAX_ENTRIES_PER_LOCATION: usize = 10_000;
const MAX_RESULTS: usize = 256;
const FILETIME_UNIX_EPOCH_SECONDS: u64 = 11_644_473_600;
const TICKS_PER_SECOND: u64 = 10_000_000;
const SECONDS_PER_DAY: u64 = 86_400;

#[derive(Clone, Copy)]
enum Source {
    Toolbox,
    Code,
    Downloads,
}

impl Source {
    fn evidence(self, name: &str) -> Option<&'static str> {
        let (stem, extension) = name.rsplit_once('.')?;
        match self {
            Self::Toolbox
                if matches!(extension, "exe" | "msi" | "msp" | "zip" | "gz" | "7z")
                    || extension == "jar" && stem.contains("-patch-") =>
            {
                Some("Package in the JetBrains Toolbox download cache")
            }
            Self::Code if extension == "exe" && stem.starts_with("codesetup-") => {
                Some("Installer in a Visual Studio Code update cache")
            }
            Self::Downloads if matches!(extension, "msi" | "msp") => {
                Some("Windows Installer package in Downloads")
            }
            Self::Downloads if extension == "exe" && setup_name(stem) => {
                Some("Installer filename in Downloads")
            }
            _ => None,
        }
    }
}

fn setup_name(stem: &str) -> bool {
    ["ideaiu-", "ideaic-", "idea-", "jetbrains-toolbox-"]
        .iter()
        .any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|version| version.starts_with(|ch: char| ch.is_ascii_digit()))
        })
        || stem
            .split([' ', '-', '_', '.'])
            .any(|word| matches!(word, "setup" | "installer" | "updater"))
        || [
            "vscodeusersetup-",
            "vscodesetup-",
            "vscodeinsidersusersetup-",
        ]
        .iter()
        .any(|prefix| stem.starts_with(prefix))
}

pub(crate) struct Package {
    pub(crate) path: PathBuf,
    pub(crate) bytes: u64,
    pub(crate) age_days: u64,
    pub(crate) evidence: &'static str,
}

#[derive(Default)]
pub(crate) struct Inventory {
    pub(crate) packages: Vec<Package>,
    pub(crate) matched: usize,
    pub(crate) inspected: usize,
    pub(crate) incomplete: Vec<String>,
    pub(crate) cancelled: bool,
}

/// Inspect only download locations for the current Windows account using file metadata.
pub(crate) fn discover(stop: &Cancellation) -> io::Result<Inventory> {
    let mut locations = Vec::new();
    let mut unresolved = Vec::new();
    let local = known_folder(&FOLDERID_LocalAppData, Some("LOCALAPPDATA"));
    if let Some(local) = &local {
        let toolbox = local.join(r"JetBrains\Toolbox");
        locations.push((toolbox.join(r"cache\download"), Source::Toolbox));
        locations.push((toolbox.join("download"), Source::Toolbox));
    } else {
        unresolved.push("Windows could not resolve Local AppData.".into());
    }
    // Match the Windows temp-folder precedence used by VS Code's Node runtime.
    let temp = ["TEMP", "TMP"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| local.map(|path| path.join("Temp")));
    if let Some(temp) = temp {
        for architecture in ["x64", "arm64", "ia32"] {
            for channel in ["stable", "insider", "update"] {
                for target in ["user", "system", "undefined"] {
                    locations.push((
                        temp.join(format!("vscode-{channel}-{target}-{architecture}")),
                        Source::Code,
                    ));
                }
            }
        }
    } else {
        unresolved.push("Windows could not resolve the temporary folder.".into());
    }
    if let Some(downloads) = known_folder(&FOLDERID_Downloads, None) {
        locations.push((downloads, Source::Downloads));
    } else {
        unresolved.push("Windows could not resolve Downloads.".into());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let mut result = inspect(
        &locations,
        now.as_secs() + FILETIME_UNIX_EPOCH_SECONDS,
        stop,
    )?;
    result.incomplete.splice(..0, unresolved);
    Ok(result)
}

fn inspect(
    locations: &[(PathBuf, Source)],
    now: u64,
    stop: &Cancellation,
) -> io::Result<Inventory> {
    let _quiet = ErrorMode::suppress_dialogs()?;
    let mut inventory = Inventory::default();
    let mut seen = HashSet::new();
    for (path, source) in locations {
        if stop.is_cancelled() {
            break;
        }
        let outcome = inspect_location(path, *source, now, stop, &mut seen, &mut inventory);
        if let Err(error) = outcome
            && !stop.is_cancelled()
            && error.kind() != io::ErrorKind::NotFound
        {
            inventory
                .incomplete
                .push(format!("{} · {error}", path.display()));
        }
    }
    inventory.keep_largest();
    inventory.cancelled = stop.is_cancelled();
    Ok(inventory)
}

fn inspect_location(
    path: &Path,
    source: Source,
    now: u64,
    stop: &Cancellation,
    seen: &mut HashSet<(u64, [u8; 16])>,
    inventory: &mut Inventory,
) -> io::Result<()> {
    if path_drive(path).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a local download folder.",
        ));
    }
    let Some(mut directory) = Directory::open_inspection(path, stop)? else {
        return Ok(());
    };
    let (volume, identity, _) = directory.identity()?;
    if !seen.insert((volume, identity)) {
        return Ok(());
    }
    inventory.inspected += 1;
    for index in 0..=MAX_ENTRIES_PER_LOCATION {
        if stop.is_cancelled() {
            return Ok(());
        }
        let Some(entry) = directory.next_inspection()? else {
            return Ok(());
        };
        if index == MAX_ENTRIES_PER_LOCATION {
            return Err(io::Error::other("Reached the 10,000-entry scan limit."));
        }
        if let Entry::NamedFile(name, bytes, modified) = entry
            && bytes > 0
            && let Some(age_days) = old_age_days(now, modified)
        {
            let name = OsString::from_wide(&name);
            if let Some(evidence) = source.evidence(&name.to_string_lossy().to_ascii_lowercase()) {
                inventory.matched += 1;
                inventory.packages.push(Package {
                    path: path.join(name),
                    bytes,
                    age_days,
                    evidence,
                });
                if inventory.packages.len() == 2 * MAX_RESULTS {
                    inventory.keep_largest();
                }
            }
        }
    }
    Ok(())
}

fn old_age_days(now: u64, modified: i64) -> Option<u64> {
    let ticks = u64::try_from(modified).ok()?;
    let age_days = now.checked_sub(ticks.div_ceil(TICKS_PER_SECOND))? / SECONDS_PER_DAY;
    (ticks != 0 && age_days >= MIN_AGE_DAYS).then_some(age_days)
}

impl Inventory {
    fn keep_largest(&mut self) {
        self.packages.sort_unstable_by(|left, right| {
            right
                .bytes
                .cmp(&left.bytes)
                .then_with(|| left.path.cmp(&right.path))
        });
        self.packages.truncate(MAX_RESULTS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Duration};

    #[test]
    fn checks_age_boundaries_and_invalid_timestamps() {
        let now = FILETIME_UNIX_EPOCH_SECONDS + 365 * SECONDS_PER_DAY;
        let cutoff = ((now - MIN_AGE_DAYS * SECONDS_PER_DAY) * TICKS_PER_SECOND) as i64;
        assert_eq!(old_age_days(now, cutoff), Some(MIN_AGE_DAYS));
        for time in [cutoff + 1, 0, -1, ((now + 1) * TICKS_PER_SECOND) as i64] {
            assert_eq!(old_age_days(now, time), None);
        }
    }

    #[test]
    fn lists_old_packages_from_known_locations_without_opening_contents() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let now = SystemTime::now();
        let old = now - Duration::from_secs(31 * SECONDS_PER_DAY + 60);
        let mut locations = Vec::new();
        for (folder, source, package) in [
            (
                "download",
                Source::Toolbox,
                "ec6d21a5-IU-253.1-253.2-patch-jbr11-win.jar",
            ),
            ("vscode", Source::Code, "CodeSetup-stable-abc.exe"),
            ("Downloads", Source::Downloads, "ideaIU-2025.2.exe"),
        ] {
            let path = root.join(folder);
            fs::create_dir_all(path.join("nested")).unwrap();
            for (name, timestamp, bytes) in [
                (package, old, b"fixture".as_slice()),
                ("nested/setup.exe", old, b"nested"),
                ("installer.exe", now, b"recent"),
                ("game.exe", old, b"portable"),
                ("setup.msi", old, b""),
                ("installer.exe.part", old, b"partial"),
            ] {
                let file = fs::File::create(path.join(name)).unwrap();
                io::Write::write_all(&mut &file, bytes).unwrap();
                file.set_modified(timestamp).unwrap();
            }
            locations.push((path, source));
        }
        // The Toolbox rule also accepts old .exe packages in its dedicated cache.
        locations.push(locations[0].clone());
        let now = FILETIME_UNIX_EPOCH_SECONDS + now.duration_since(UNIX_EPOCH).unwrap().as_secs();
        let stop = Cancellation::default();
        let inventory = inspect(&locations, now, &stop).unwrap();
        assert_eq!(inventory.inspected, 3);
        assert_eq!(inventory.matched, 4);
        assert!(inventory.incomplete.is_empty());
        assert_eq!(inventory.packages[0].bytes, 8);
        assert!(
            inventory
                .packages
                .iter()
                .all(|row| row.path.is_file() && row.age_days == 31)
        );
        stop.cancel();
        let cancelled = inspect(&locations, now, &stop).unwrap();
        assert!(cancelled.cancelled && cancelled.packages.is_empty());
    }
}
