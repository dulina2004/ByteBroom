//! Permanent removal of bounded, fully previewed artifact trees on NTFS.
use std::{
    cmp::Reverse,
    collections::BTreeMap,
    ffi::OsStr,
    io,
    mem::{offset_of, size_of},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::{null, null_mut},
};

use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FILE_DISPOSITION_DELETE, FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK,
        FILE_DISPOSITION_POSIX_SEMANTICS, FILE_OPEN_NO_RECALL, FILE_OPEN_REPARSE_POINT,
        FILE_SYNCHRONOUS_IO_NONALERT, FileFsFullSizeInformation, NtOpenFile,
        NtQueryVolumeInformationFile,
    },
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_HANDLE_EOF, HANDLE, INVALID_HANDLE_VALUE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
        UNICODE_STRING,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_DISPOSITION_INFO,
        FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_STREAM_INFO, FILE_TRAVERSE,
        FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx, FileIdInfo, FileStandardInfo,
        FileStreamInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        GetVolumeInformationByHandleW, OPEN_EXISTING, SYNCHRONIZE, SetFileInformationByHandle,
    },
    System::IO::IO_STATUS_BLOCK,
};

use super::{
    Candidate, ExecutionError, RemovalOutcome, Removed, Report, Scope,
    execution::ResultRow,
    policy::{self, Rule},
};
use crate::scanner::{
    Cancellation, ScopeIdentity,
    windows::{Directory, Entry},
};

pub(super) const MAX_ENTRIES: u64 = 32_768;
pub(super) const MAX_PLAN_ENTRIES: u64 = 65_536;
const MAX_DEPTH: usize = 128;
const MAX_ANCESTORS: usize = 256;
const DELETE_ACCESS: u32 = 0x0001_0000;
const DIR_ACCESS: u32 = FILE_READ_ATTRIBUTES | FILE_TRAVERSE | FILE_LIST_DIRECTORY | SYNCHRONIZE;
const UNSAFE: u32 =
    FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Manifest {
    entries: Vec<EntryStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EntryStamp {
    depth: usize,
    parent: [u8; 16],
    name: Vec<u16>,
    id: [u8; 16],
    change: i64,
    created: i64,
    written: i64,
    links: u32,
    bytes: Option<u64>,
}

struct Pinned {
    parents: Vec<Directory>,
    target_name: Vec<u16>,
    entries: Vec<Option<OwnedHandle>>,
}

pub(super) fn snapshot(
    scope: &Scope,
    item: &Candidate,
    stop: &Cancellation,
) -> Result<Manifest, ExecutionError> {
    capture(scope, item, stop, false).map(|(manifest, _)| manifest)
}

/// Inventory metadata may only identify a candidate. A fresh, checked NTFS handle
/// and snapshot stamp are required before issuing a preview or changing the file.
pub(crate) struct IndexedFile {
    pub(crate) path: PathBuf,
    pub(crate) volume_prefix: PathBuf,
    pub(crate) file_id: u64,
    pub(crate) logical: u64,
    pub(crate) created: i64,
    pub(crate) written: i64,
}

pub(crate) struct ManualPlan {
    targets: Vec<(IndexedFile, EntryStamp, ScopeIdentity, u64)>,
}

pub(crate) struct ManualApproval(ManualPlan);

impl ManualPlan {
    pub(crate) fn preview(files: Vec<IndexedFile>) -> Result<Self, String> {
        if files.is_empty() || files.len() > 32 {
            return Err("Select between 1 and 32 eligible files.".into());
        }
        let mut targets = Vec::with_capacity(files.len());
        for file in files {
            let (_, _, stamp, parent, allocated) = pin_manual(&file, false)
                .map_err(|error| format!("{} · {}", file.path.display(), error.message()))?;
            if targets.iter().any(
                |(_, other, scope, _): &(IndexedFile, EntryStamp, ScopeIdentity, u64)| {
                    parent.0 == scope.0 && stamp.id == other.id
                },
            ) {
                return Err("Two selections resolve to the same file.".into());
            }
            targets.push((file, stamp, parent, allocated));
        }
        Ok(Self { targets })
    }

    pub(crate) fn targets(&self) -> impl Iterator<Item = (&Path, u64)> {
        self.targets
            .iter()
            .map(|(file, _, _, allocated)| (file.path.as_path(), *allocated))
    }

    pub(crate) fn authorize(self, acknowledged: bool) -> Option<ManualApproval> {
        acknowledged.then_some(ManualApproval(self))
    }
}

impl ManualApproval {
    pub(crate) fn execute(self, stop: &Cancellation) -> Report {
        let mut rows = Vec::with_capacity(self.0.targets.len());
        let mut skipped = 0;
        for (file, expected, parent_id, allocated) in self.0.targets {
            if stop.is_cancelled() {
                skipped += 1;
                rows.push(ResultRow {
                    path: file.path,
                    outcome: RemovalOutcome {
                        removed: Removed::default(),
                        error: Some(ExecutionError::Cancelled),
                        available: None,
                    },
                });
                continue;
            }
            let mut removed = Removed::default();
            let mut available = None;
            let result = (|| {
                let (route, handle, current, parent, current_allocation) = pin_manual(&file, true)?;
                if current != expected || parent != parent_id || current_allocation != allocated {
                    return Err(ExecutionError::Changed);
                }
                checkpoint(stop)?;
                let parent = route.last().ok_or(ExecutionError::Scope)?;
                let before = available_bytes(parent);
                dispose(handle.as_raw_handle())?;
                drop(handle);
                available = before.zip(available_bytes(parent));
                match relative(
                    parent,
                    &expected.name,
                    FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                    FILE_SHARE_READ,
                ) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        removed.files = 1;
                        removed.bytes = file.logical;
                        Ok(())
                    }
                    _ => Err(ExecutionError::Unverified),
                }
            })();
            rows.push(ResultRow {
                path: file.path,
                outcome: RemovalOutcome {
                    removed,
                    error: result.err(),
                    available,
                },
            });
        }
        Report {
            rows,
            skipped,
            cancelled: stop.is_cancelled(),
            scope: PathBuf::new(),
            global: false,
        }
    }
}

pub(crate) fn manual_file_name(path: &Path) -> bool {
    let allowed = path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "zip"
                    | "7z"
                    | "rar"
                    | "iso"
                    | "msi"
                    | "mp4"
                    | "mkv"
                    | "mov"
                    | "avi"
                    | "webm"
                    | "flac"
                    | "mp3"
                    | "wav"
                    | "jpg"
                    | "jpeg"
                    | "png"
                    | "webp"
                    | "tiff"
                    | "pdf"
            )
        });
    allowed && !policy::protected_target(path, false)
}

type ManualPin = (Vec<Directory>, OwnedHandle, EntryStamp, ScopeIdentity, u64);

fn pin_manual(file: &IndexedFile, delete: bool) -> Result<ManualPin, ExecutionError> {
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
        FOLDERID_Pictures, FOLDERID_Videos,
    };
    let _quiet = crate::windows_fs::ErrorMode::suppress_dialogs().map_err(ExecutionError::os)?;
    if !manual_file_name(&file.path) || file.file_id == 0 {
        return Err(ExecutionError::UnsafeEntry);
    }
    let path = file.path.parent().ok_or(ExecutionError::Scope)?;
    let root = [
        FOLDERID_Downloads,
        FOLDERID_Desktop,
        FOLDERID_Documents,
        FOLDERID_Pictures,
        FOLDERID_Videos,
        FOLDERID_Music,
    ]
    .iter()
    .filter_map(|id| crate::windows_fs::known_folder(id, None))
    .find(|root| root.components().count() >= 3 && policy::strict_child(&file.path, root))
    .ok_or(ExecutionError::Scope)?;
    let route = Directory::pin_path(path).map_err(ExecutionError::os)?;
    let parent = route.last().ok_or(ExecutionError::Scope)?;
    let (volume, id, canonical) = parent.identity().map_err(ExecutionError::os)?;
    check_ntfs(parent.raw_handle())?;
    let (_, _, rooted) = route
        .get(root.components().count() - 2)
        .ok_or(ExecutionError::Scope)?
        .identity()
        .map_err(ExecutionError::os)?;
    if canonical.components().next().map(|part| part.as_os_str())
        != Some(file.volume_prefix.as_os_str())
        || policy::protected_target(&canonical, false)
        || !canonical.starts_with(&rooted)
    {
        return Err(ExecutionError::Scope);
    }
    let name = component(file.path.file_name().ok_or(ExecutionError::Scope)?)?;
    let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE | if delete { DELETE_ACCESS } else { 0 };
    let handle = relative(parent, &name, access, FILE_SHARE_READ).map_err(ExecutionError::os)?;
    let stamp = entry_stamp(handle.as_raw_handle(), name, id, 0, volume, false)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is pinned and info is writable for this query.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return Err(ExecutionError::os(io::Error::last_os_error()));
    }
    let native_id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if stamp.links != 1
        || native_id != file.file_id
        || stamp.bytes != Some(file.logical)
        || stamp.created != file.created
        || stamp.written != file.written
    {
        return Err(ExecutionError::Changed);
    }
    let mut info = FILE_STANDARD_INFO::default();
    query(handle.as_raw_handle(), FileStandardInfo, &mut info)?;
    let allocated = u64::try_from(info.AllocationSize).map_err(|_| ExecutionError::UnsafeEntry)?;
    Ok((
        route,
        handle,
        stamp,
        ScopeIdentity(volume, id, canonical),
        allocated,
    ))
}

pub(super) fn execute(
    scope: &Scope,
    item: &Candidate,
    expected: &Manifest,
    stop: &Cancellation,
    mut progress: impl FnMut(u64),
) -> RemovalOutcome {
    let mut removed = Removed::default();
    let mut available = None;
    let result = (|| {
        let (manifest, pins) = capture(scope, item, stop, true)?;
        if manifest != *expected {
            return Err(ExecutionError::Changed);
        }
        let Pinned {
            parents,
            target_name,
            mut entries,
        } = pins;
        let parent = parents.last().ok_or(ExecutionError::Scope)?;
        let before = available_bytes(parent);
        let removal = (|| {
            let has_links = entries.iter().any(Option::is_none);
            let directories = manifest
                .entries
                .iter()
                .enumerate()
                .filter(|(_, stamp)| has_links && stamp.bytes.is_none())
                .map(|(index, stamp)| (stamp.id, index))
                .collect::<BTreeMap<_, _>>();
            let mut unlinked = BTreeMap::new();
            for (index, stamp) in manifest.entries.iter().enumerate() {
                checkpoint(stop)?;
                if let Some(handle) = entries[index].take() {
                    let mut basic = FILE_BASIC_INFO::default();
                    query(handle.as_raw_handle(), FileBasicInfo, &mut basic)?;
                    if basic.FileAttributes & (UNSAFE | FILE_ATTRIBUTE_READONLY) != 0
                        || (stamp.bytes.is_some() && basic.ChangeTime != stamp.change)
                    {
                        return Err(ExecutionError::Changed);
                    }
                    check_streams(handle.as_raw_handle())?;
                    dispose(handle.as_raw_handle())?;
                } else {
                    let parent_index = *directories
                        .get(&stamp.parent)
                        .ok_or(ExecutionError::Scope)?;
                    let directory = entries[parent_index]
                        .as_ref()
                        .ok_or(ExecutionError::Scope)?;
                    let volume = item.identity.as_ref().ok_or(ExecutionError::Scope)?.0;
                    let prior = unlinked.entry(stamp.id).or_insert(0);
                    unlink(directory.as_raw_handle(), stamp, volume, *prior)?;
                    *prior += 1;
                }
                if let Some(bytes) = stamp.bytes {
                    removed.files += 1;
                    removed.bytes += bytes;
                    if removed.files == 1 || removed.files.is_multiple_of(32) {
                        progress(removed.files);
                    }
                } else {
                    removed.directories += 1;
                }
            }
            match relative(
                parent,
                &target_name,
                FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
            ) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    removed.directory = true;
                    Ok(())
                }
                _ => Err(ExecutionError::Unverified),
            }
        })();
        available = before.zip(available_bytes(parent));
        removal
    })();
    RemovalOutcome {
        removed,
        error: result.err(),
        available,
    }
}

fn capture(
    scope: &Scope,
    item: &Candidate,
    stop: &Cancellation,
    deleting: bool,
) -> Result<(Manifest, Pinned), ExecutionError> {
    checkpoint(stop)?;
    let rule = item.rule.ok_or(ExecutionError::Unsupported)?;
    if item
        .measurement
        .files
        .saturating_add(item.measurement.directories)
        > MAX_ENTRIES
    {
        return Err(ExecutionError::Limit);
    }
    let _quiet = crate::windows_fs::ErrorMode::suppress_dialogs().map_err(ExecutionError::os)?;
    let root_id = scope.identity.as_ref().ok_or(ExecutionError::Scope)?;
    let owner_id =
        super::windows::owner_identity(scope, item, rule).ok_or(ExecutionError::Scope)?;
    let target_id = item.identity.as_ref().ok_or(ExecutionError::Scope)?;
    if root_id.0 != target_id.0
        || owner_id.0 != target_id.0
        || !policy::strict_child(&target_id.2, &root_id.2)
        || !owner_id.2.starts_with(&root_id.2)
        || !policy::strict_child(&target_id.2, &owner_id.2)
        || !policy::strict_child(&item.path, &item.project)
        || !item.project.starts_with(&scope.path)
        || policy::protected_target(&item.path, scope.global)
        || policy::protected_target(&target_id.2, scope.global)
        || policy::protected_target(&item.project, scope.global)
        || policy::protected_target(&owner_id.2, scope.global)
    {
        return Err(ExecutionError::Scope);
    }
    let parent_path = item.path.parent().ok_or(ExecutionError::Scope)?;
    let (mut parents, owner_index) =
        pin_chain(parent_path, scope, root_id, &item.project, owner_id, stop)?;
    super::windows::check_marker(&mut parents[owner_index], rule, stop)
        .map_err(ExecutionError::Validation)?;
    let parent = parents.last().ok_or(ExecutionError::Scope)?;
    let target_name = component(item.path.file_name().ok_or(ExecutionError::Scope)?)?;
    let delete = if deleting { DELETE_ACCESS } else { 0 };
    let target = as_directory(
        relative(parent, &target_name, DIR_ACCESS | delete, FILE_SHARE_READ)
            .map_err(ExecutionError::os)?,
    )?;
    check_identity(&target, target_id)?;
    check_ntfs(target.raw_handle())?;
    let volume = target_id.0;
    let root = entry_stamp(
        target.raw_handle(),
        target_name.clone(),
        [0; 16],
        0,
        volume,
        true,
    )?;
    let mut stack = vec![(target, root)];
    let mut cache_ancestors = Vec::new();
    let mut records = Vec::new();
    let (mut files, mut directories, mut bytes) = (0_u64, 1_u64, 0_u64);
    let mut cargo_evidence = false;
    while let Some((parent, parent_stamp)) = stack.last_mut() {
        checkpoint(stop)?;
        let (name, is_directory) = match parent.next_inspection().map_err(ExecutionError::os)? {
            Some(Entry::NamedFile(name, ..)) => (name, false),
            Some(Entry::Directory(name)) => (name, true),
            Some(_) => return Err(ExecutionError::UnsafeEntry),
            None => {
                let mut basic = FILE_BASIC_INFO::default();
                query(parent.raw_handle(), FileBasicInfo, &mut basic)?;
                if basic.ChangeTime != parent_stamp.change {
                    return Err(ExecutionError::Changed);
                }
                let (directory, stamp) = stack.pop().expect("active directory");
                cache_ancestors.pop();
                records.push((stamp, Some(directory.into_handle())));
                continue;
            }
        };
        let depth = parent_stamp.depth + 1;
        if files + directories == MAX_ENTRIES || depth > MAX_DEPTH {
            return Err(ExecutionError::Limit);
        }
        let label = String::from_utf16(&name)
            .map_err(|_| ExecutionError::UnsafeEntry)?
            .to_ascii_lowercase();
        if !rule.allows_entry(&cache_ancestors, &label, is_directory) {
            return Err(ExecutionError::UnsafeEntry);
        }
        let access = if is_directory {
            DIR_ACCESS
        } else {
            FILE_READ_ATTRIBUTES | SYNCHRONIZE
        };
        let share = if deleting && !is_directory {
            0
        } else {
            FILE_SHARE_READ
        };
        let handle = relative(parent, &name, access | delete, share).map_err(ExecutionError::os)?;
        let stamp = entry_stamp(
            handle.as_raw_handle(),
            name,
            parent_stamp.id,
            depth,
            volume,
            is_directory,
        )?;
        if let Some(size) = stamp.bytes {
            if stamp.links > 1 && !matches!(rule, Rule::Cargo | Rule::Node) {
                return Err(ExecutionError::UnsafeEntry);
            }
            cargo_evidence |=
                depth == 1 && matches!(label.as_str(), ".rustc_info.json" | "cachedir.tag");
            bytes = bytes.checked_add(size).ok_or(ExecutionError::Limit)?;
            files += 1;
            // Two names for the same file cannot both hold exclusive DELETE
            // handles. Reopen each approved name under its still-pinned parent.
            let handle = (stamp.links == 1).then_some(handle);
            records.push((stamp, handle));
        } else {
            directories += 1;
            if rule.global_cache() {
                cache_ancestors.push(label);
            }
            stack.push((as_directory(handle)?, stamp));
        }
    }
    if rule == Rule::Cargo && !cargo_evidence {
        return Err(ExecutionError::Validation(super::Rejection::Evidence));
    }
    let measured = &item.measurement;
    if (files, directories, bytes) != (measured.files, measured.directories, measured.logical_bytes)
    {
        return Err(ExecutionError::Changed);
    }
    records.sort_unstable_by(|(a, _), (b, _)| {
        (Reverse(a.depth), a.parent, &a.name).cmp(&(Reverse(b.depth), b.parent, &b.name))
    });
    let (entries, handles) = records.into_iter().unzip();
    Ok((
        Manifest { entries },
        Pinned {
            parents,
            target_name,
            entries: handles,
        },
    ))
}

fn pin_chain(
    path: &Path,
    scope: &Scope,
    scope_id: &ScopeIdentity,
    owner: &Path,
    owner_id: &ScopeIdentity,
    stop: &Cancellation,
) -> Result<(Vec<Directory>, usize), ExecutionError> {
    let mut parts = path.components();
    let letter = match parts.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => return Err(ExecutionError::Scope),
        },
        _ => return Err(ExecutionError::Scope),
    };
    if parts.next() != Some(Component::RootDir) || !crate::windows_fs::native_volume(letter) {
        return Err(ExecutionError::Scope);
    }
    let root = format!("\\\\?\\{}:\\\0", char::from(letter));
    let input: Vec<_> = root.encode_utf16().collect();
    // SAFETY: the drive name is terminated. OPEN_EXISTING and read/list rights
    // pin the anchor without requesting deletion or following its final reparse point.
    let handle = unsafe {
        CreateFileW(
            input.as_ptr(),
            DIR_ACCESS,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(ExecutionError::os(io::Error::last_os_error()));
    }
    // SAFETY: successful CreateFileW returned a new owned handle.
    let mut pins = vec![as_directory(unsafe {
        OwnedHandle::from_raw_handle(handle)
    })?];
    let depth = |path: &Path| path.components().count();
    let scope_depth = depth(&scope.path);
    let owner_depth = depth(owner);
    if !path.starts_with(owner) || !owner.starts_with(&scope.path) {
        return Err(ExecutionError::Scope);
    }
    for (index, part) in parts.enumerate() {
        checkpoint(stop)?;
        if index >= MAX_ANCESTORS {
            return Err(ExecutionError::Limit);
        }
        let Component::Normal(name) = part else {
            return Err(ExecutionError::Scope);
        };
        let name = component(name)?;
        let parent = pins.last().ok_or(ExecutionError::Scope)?;
        pins.push(as_directory(
            relative(
                parent,
                &name,
                DIR_ACCESS,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
            )
            .map_err(ExecutionError::os)?,
        )?);
    }
    let scope_pin = pins
        .get(scope_depth.checked_sub(2).ok_or(ExecutionError::Scope)?)
        .ok_or(ExecutionError::Scope)?;
    let owner_index = owner_depth.checked_sub(2).ok_or(ExecutionError::Scope)?;
    check_identity(scope_pin, scope_id)?;
    check_identity(
        pins.get(owner_index).ok_or(ExecutionError::Scope)?,
        owner_id,
    )?;
    Ok((pins, owner_index))
}

fn component(name: &OsStr) -> Result<Vec<u16>, ExecutionError> {
    let wide: Vec<_> = name.encode_wide().collect();
    valid_component(&wide)
        .then_some(wide)
        .ok_or(ExecutionError::Scope)
}

fn valid_component(name: &[u16]) -> bool {
    !name.is_empty()
        && name != [46]
        && name != [46, 46]
        && !name.iter().any(|unit| matches!(unit, 0 | 47 | 58 | 92))
}

fn relative(parent: &Directory, name: &[u16], access: u32, share: u32) -> io::Result<OwnedHandle> {
    relative_to(parent.raw_handle(), name, access, share)
}

fn relative_to(parent: HANDLE, name: &[u16], access: u32, share: u32) -> io::Result<OwnedHandle> {
    if !valid_component(name) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let len = u16::try_from(size_of_val(name)).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut name = UNICODE_STRING {
        Buffer: name.as_ptr().cast_mut(),
        Length: len,
        MaximumLength: len,
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent,
        ObjectName: &mut name,
        Attributes: OBJ_DONT_REPARSE,
        ..Default::default()
    };
    let mut handle = null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: this opens one literal UTF-16 component relative to a live
    // pinned parent. Both the returned handle and all parents stay owned.
    let code = unsafe {
        NtOpenFile(
            &mut handle,
            access,
            &attrs,
            &mut status,
            share,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_NO_RECALL | FILE_SYNCHRONOUS_IO_NONALERT,
        )
    };
    if code < 0 {
        // SAFETY: this converts a Windows NT status to its Win32 equivalent.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(code) } as i32,
        ));
    }
    // SAFETY: successful NtOpenFile returned ownership.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn as_directory(handle: OwnedHandle) -> Result<Directory, ExecutionError> {
    Directory::validated(handle)
        .map_err(ExecutionError::os)?
        .filter(Directory::inspectable)
        .ok_or(ExecutionError::UnsafeEntry)
}

fn check_identity(object: &Directory, expected: &ScopeIdentity) -> Result<(), ExecutionError> {
    let (volume, id, path) = object.identity().map_err(ExecutionError::os)?;
    if id == [0; 16] || ScopeIdentity(volume, id, path) != *expected {
        return Err(ExecutionError::Changed);
    }
    Ok(())
}

fn entry_stamp(
    handle: HANDLE,
    name: Vec<u16>,
    parent: [u8; 16],
    depth: usize,
    volume: u64,
    directory: bool,
) -> Result<EntryStamp, ExecutionError> {
    let mut basic = FILE_BASIC_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    let mut id = FILE_ID_INFO::default();
    query(handle, FileBasicInfo, &mut basic)?;
    query(handle, FileStandardInfo, &mut standard)?;
    query(handle, FileIdInfo, &mut id)?;
    if basic.FileAttributes & (UNSAFE | FILE_ATTRIBUTE_READONLY) != 0
        || (basic.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || standard.Directory != directory
        || standard.DeletePending
        || (!directory && standard.NumberOfLinks == 0)
        || id.VolumeSerialNumber != volume
        || id.FileId.Identifier == [0; 16]
    {
        return Err(ExecutionError::UnsafeEntry);
    }
    check_streams(handle)?;
    let bytes = if directory {
        None
    } else {
        Some(u64::try_from(standard.EndOfFile).map_err(|_| ExecutionError::UnsafeEntry)?)
    };
    Ok(EntryStamp {
        depth,
        parent,
        name,
        id: id.FileId.Identifier,
        change: basic.ChangeTime,
        created: basic.CreationTime,
        written: basic.LastWriteTime,
        links: if directory { 0 } else { standard.NumberOfLinks },
        bytes,
    })
}

fn query<T>(handle: HANDLE, class: i32, output: &mut T) -> Result<(), ExecutionError> {
    // SAFETY: callers pair the information class with its correctly sized
    // Windows output structure, and the handle stays live for the call.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            class,
            (output as *mut T).cast(),
            size_of::<T>() as u32,
        )
    };
    if ok == 0 {
        Err(ExecutionError::os(io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

fn check_ntfs(handle: HANDLE) -> Result<(), ExecutionError> {
    let mut name = [0_u16; 16];
    // SAFETY: the filesystem name buffer is writable; other outputs are optional.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            handle,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(ExecutionError::os(io::Error::last_os_error()));
    }
    if name[..5] != [78, 84, 70, 83, 0] {
        return Err(ExecutionError::Filesystem);
    }
    Ok(())
}

fn available_bytes(directory: &Directory) -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct FullSize {
        total: i64,
        caller_available: i64,
        volume_available: i64,
        sectors_per_unit: u32,
        bytes_per_sector: u32,
    }
    let mut info = FullSize::default();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the live directory identifies the same local volume for both
    // samples. The repr(C) output matches FILE_FS_FULL_SIZE_INFORMATION.
    let code = unsafe {
        NtQueryVolumeInformationFile(
            directory.raw_handle(),
            &mut status,
            (&mut info as *mut FullSize).cast(),
            size_of::<FullSize>() as u32,
            FileFsFullSizeInformation,
        )
    };
    if code != 0 || status.Information != size_of::<FullSize>() {
        return None;
    }
    u64::try_from(info.caller_available)
        .ok()?
        .checked_mul(u64::from(info.sectors_per_unit))?
        .checked_mul(u64::from(info.bytes_per_sector))
}

fn check_streams(handle: HANDLE) -> Result<(), ExecutionError> {
    let mut buffer = [0_u64; 512];
    // SAFETY: the aligned buffer is writable for the supplied byte length.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStreamInfo,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
            return Ok(());
        }
        return Err(ExecutionError::os(error));
    }
    // SAFETY: the returned initialized buffer is still live. Only the fixed
    // header and exact length of the unnamed stream are inspected.
    let bytes =
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size_of_val(&buffer)) };
    let start = offset_of!(FILE_STREAM_INFO, StreamName);
    let default = [58, 0, 58, 0, 36, 0, 68, 0, 65, 0, 84, 0, 65, 0];
    if bytes[..4] != [0; 4]
        || bytes[4..8] != [14, 0, 0, 0]
        || bytes[start..start + default.len()] != default
    {
        return Err(ExecutionError::UnsafeEntry);
    }
    Ok(())
}

fn dispose(handle: HANDLE) -> Result<(), ExecutionError> {
    let mut info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the sole caller supplies a pinned, validated handle with DELETE
    // access. The API targets that handle and uses the matching input structure.
    let ok = unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            (&mut info as *mut FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(ExecutionError::os(io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

fn unlink(
    parent: HANDLE,
    expected: &EntryStamp,
    volume: u64,
    prior: u32,
) -> Result<(), ExecutionError> {
    let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let handle = relative_to(parent, &expected.name, access | DELETE_ACCESS, 0)
        .map_err(ExecutionError::os)?;
    let current = entry_stamp(
        handle.as_raw_handle(),
        expected.name.clone(),
        expected.parent,
        expected.depth,
        volume,
        false,
    )?;
    let mut approved = expected.clone();
    approved.links = approved
        .links
        .checked_sub(prior)
        .ok_or(ExecutionError::Changed)?;
    // NTFS may update the link count and change time when we remove another
    // approved name for the same file. Identity and last-write time must match.
    if prior != 0 {
        approved.change = current.change;
    }
    if current != approved {
        return Err(ExecutionError::Changed);
    }
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_DELETE
            | FILE_DISPOSITION_POSIX_SEMANTICS
            | FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK,
    };
    // SAFETY: the validated DELETE handle was opened by the one approved
    // name. This disposition unlinks that name without touching other links.
    let ok = unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const info).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok == 0 {
        return Err(ExecutionError::os(io::Error::last_os_error()));
    }
    drop(handle);
    match relative_to(
        parent,
        &expected.name,
        access,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
    ) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(ExecutionError::Unverified),
    }
}

fn checkpoint(stop: &Cancellation) -> Result<(), ExecutionError> {
    if stop.is_cancelled() {
        Err(ExecutionError::Cancelled)
    } else {
        Ok(())
    }
}
