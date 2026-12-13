use std::{
    collections::HashMap,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Component, Path, PathBuf},
    ptr::{null, null_mut},
};

use rusqlite::{Connection, params};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    },
};

use super::{database::Result, encode};

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, name: &[u16], access: u32) -> std::result::Result<Self, u32> {
        let mut handle = null_mut();
        // SAFETY: callers provide a terminated subkey name. The result is owned on success.
        match unsafe { RegOpenKeyExW(parent, name.as_ptr(), 0, access, &mut handle) } {
            ERROR_SUCCESS => Ok(Self(handle)),
            error => Err(error),
        }
    }

    fn text(&self, name: &str) -> Option<OsString> {
        let name = terminated(name);
        let mut buffer = vec![0_u16; 4096];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: this is a live read-only registry key and a bounded writable UTF-16 buffer.
        let status = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        (status == ERROR_SUCCESS)
            .then(|| {
                let used = (bytes / 2) as usize;
                let text = buffer
                    .get(..used)
                    .unwrap_or_default()
                    .split(|&char| char == 0)
                    .next()
                    .unwrap_or_default();
                OsString::from_wide(text)
            })
            .filter(|value| !value.is_empty())
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the guard owns an opened key (never a pseudo-handle).
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn terminated(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct Application {
    name: String,
    publisher: String,
    version: String,
    path: Option<PathBuf>,
    source: &'static str,
}

impl Application {
    fn read(key: &Key, source: &'static str) -> Option<Self> {
        let name = key.text("DisplayName")?.to_string_lossy().trim().to_owned();
        let text = |value| {
            key.text(value)
                .map_or_else(String::new, |s| s.to_string_lossy().trim().to_owned())
        };
        let path = key
            .text("InstallLocation")
            .map(PathBuf::from)
            .filter(|path| {
                matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
                    && path.has_root()
                    && path.components().count() > 2
                    && path
                        .components()
                        .all(|part| !matches!(part, Component::ParentDir))
            });
        (!name.is_empty()).then(|| Self {
            name,
            publisher: text("Publisher"),
            version: text("DisplayVersion"),
            path,
            source,
        })
    }
}

pub(super) struct Ownership {
    current: HashMap<String, Vec<String>>,
    previous: HashMap<String, String>,
    pub(super) available: usize,
    pub(super) registered: usize,
    pub(super) incomplete: bool,
}

pub(super) enum Evidence {
    Installed(String),
    PreviouslyRegistered(String),
}

pub(super) fn read(db: &Connection, scan: i64) -> Result<Ownership> {
    let roots = [
        (
            HKEY_LOCAL_MACHINE,
            KEY_WOW64_64KEY,
            "Machine registry (64-bit view)",
        ),
        (
            HKEY_LOCAL_MACHINE,
            KEY_WOW64_32KEY,
            "Machine registry (32-bit view)",
        ),
        (
            HKEY_CURRENT_USER,
            KEY_WOW64_64KEY,
            "Current-user registry (64-bit view)",
        ),
        (
            HKEY_CURRENT_USER,
            KEY_WOW64_32KEY,
            "Current-user registry (32-bit view)",
        ),
    ];
    let mut inventory = Ownership {
        current: HashMap::new(),
        previous: HashMap::new(),
        available: 0,
        registered: 0,
        incomplete: false,
    };
    let mut write = db.prepare_cached(
        "INSERT OR IGNORE INTO applications(scan,name,publisher,version,location,path_key,source)
        VALUES (?1,?2,?3,?4,?5,?6,?7)",
    )?;
    for (hive, view, source) in roots {
        let access = KEY_READ | view;
        let key = match Key::open(hive, &terminated(UNINSTALL), access) {
            Ok(key) => key,
            Err(ERROR_FILE_NOT_FOUND) => continue,
            Err(_) => {
                inventory.incomplete = true;
                continue;
            }
        };
        inventory.available += 1;
        let mut index = 0;
        loop {
            if index == 32768 {
                inventory.incomplete = true;
                break;
            }
            let mut name = [0_u16; 256];
            let mut length = name.len() as u32;
            // SAFETY: all outputs except the terminated child name and its length are optional.
            let status = unsafe {
                RegEnumKeyExW(
                    key.0,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            index += 1;
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status != ERROR_SUCCESS {
                inventory.incomplete = true;
                break;
            }
            let Ok(child) = Key::open(key.0, &name, access) else {
                inventory.incomplete = true;
                continue;
            };
            if let Some(app) = Application::read(&child, source) {
                let path_key = app.path.as_deref().map_or_else(String::new, key_text);
                inventory.registered += write.execute(params![
                    scan,
                    app.name,
                    app.publisher,
                    app.version,
                    app.path.as_deref().map(encode),
                    path_key,
                    app.source
                ])?;
                if !path_key.is_empty() {
                    let owners = inventory.current.entry(path_key).or_default();
                    let label = if app.publisher.is_empty() {
                        app.name
                    } else {
                        format!("{} ({})", app.name, app.publisher)
                    };
                    if !owners.contains(&label) {
                        owners.push(label);
                    }
                }
            }
        }
    }
    if !inventory.incomplete && inventory.available > 0 {
        let mut query = db.prepare("SELECT path_key,name FROM applications WHERE scan=(
            SELECT max(s.id) FROM scans s WHERE s.id<?1 AND s.status IN ('Complete','Partial coverage')
                AND EXISTS (SELECT 1 FROM applications a WHERE a.scan=s.id))
            AND path_key<>'' ORDER BY name")?;
        for row in query.query_map([scan], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (location, name) = row?;
            inventory.previous.entry(location).or_insert(name);
        }
    }
    Ok(inventory)
}

impl Ownership {
    pub(super) fn match_path(&self, path: &Path) -> Option<Evidence> {
        let key = key_text(path);
        let mut ancestor = key.as_str();
        loop {
            if let Some(owners) = self.current.get(ancestor) {
                return Some(Evidence::Installed(owners.join(", ")));
            }
            let Some((parent, _)) = ancestor.rsplit_once('\\') else {
                break;
            };
            ancestor = parent;
        }
        self.previous
            .get(&key)
            .cloned()
            .map(Evidence::PreviouslyRegistered)
    }
}

fn key_text(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .trim_end_matches('\\')
        .to_lowercase()
}
