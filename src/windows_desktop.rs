use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_ELEVATION_REQUIRED, GlobalFree, HANDLE, HGLOBAL,
    },
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::{
        Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
            CoUninitialize,
        },
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Threading::{GetCurrentProcess, OpenProcessToken, WaitForInputIdle},
    },
    UI::{
        Shell::{
            Common::ITEMIDLIST, SEE_MASK_FLAG_NO_UI, SEE_MASK_IDLIST, SEE_MASK_NOASYNC,
            SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems,
            SHParseDisplayName, ShellExecuteExW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

use crate::scanner::windows::Directory;

pub(crate) struct Apartment;

impl Apartment {
    pub(crate) fn enter() -> io::Result<Self> {
        // SAFETY: called on a dedicated STA worker. Drop balances successful calls.
        hresult(unsafe {
            CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        })?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the guard stays on the worker that called enter.
        unsafe { CoUninitialize() };
    }
}

struct ShellItem(*mut ITEMIDLIST);

impl ShellItem {
    fn parse(path: &Path) -> io::Result<Self> {
        let name = wide(path.as_os_str())?;
        let mut id = null_mut();
        // SAFETY: the input is terminated and id is a writable out pointer.
        hresult(unsafe { SHParseDisplayName(name.as_ptr(), null_mut(), &mut id, 0, null_mut()) })?;
        if id.is_null() {
            return Err(io::Error::other("Windows did not resolve this location."));
        }
        Ok(Self(id))
    }
}

impl Drop for ShellItem {
    fn drop(&mut self) {
        // SAFETY: Shell allocated the PIDL returned by SHParseDisplayName.
        unsafe { CoTaskMemFree(self.0.cast()) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExplorerAction {
    Open,
    Reveal,
}

pub(crate) fn storage_settings(owner: isize) -> io::Result<()> {
    let _apartment = Apartment::enter()?;
    let uri = wide(OsStr::new("ms-settings:storagesense"))?;
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        hwnd: owner as _,
        lpFile: uri.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: the URI is a fixed, terminated Windows Settings target. No arguments are passed.
    if unsafe { ShellExecuteExW(&mut request) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn explorer(
    owner: isize,
    path: &Path,
    action: ExplorerAction,
) -> io::Result<&'static str> {
    let _quiet = crate::windows_fs::ErrorMode::suppress_dialogs()?;
    let _apartment = Apartment::enter()?;
    let directory = match action {
        ExplorerAction::Open => path,
        ExplorerAction::Reveal => path.parent().unwrap_or(path),
    };
    let _folder = verified_directory(directory)?;
    if action == ExplorerAction::Open || path.parent().is_none() {
        open_folder(owner, directory)?;
        return Ok("File Explorer accepted the folder request.");
    }
    local_path(path)?;
    let _item = pin_item(path, false)?;
    let revealed = ShellItem::parse(path).and_then(|item| {
        // SAFETY: a single absolute PIDL and a zero count ask Explorer to open the
        // containing folder and select the item. COM is initialized on this thread.
        hresult(unsafe { SHOpenFolderAndSelectItems(item.0, 0, null(), 0) })
    });
    if revealed.is_ok() {
        return Ok("File Explorer accepted the reveal request.");
    }
    open_folder(owner, directory)?;
    Ok("Opened the containing folder. Windows could not highlight the item.")
}

fn open_folder(owner: isize, path: &Path) -> io::Result<()> {
    let folder = ShellItem::parse(path)?;
    let verb = wide(OsStr::new("explore"))?;
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_IDLIST | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: owner as _,
        lpVerb: verb.as_ptr(),
        lpIDList: folder.0.cast(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: the explicit directory verb uses a validated folder's PIDL. All
    // arguments are live through the call, with no file verb or command text.
    match unsafe { ShellExecuteExW(&mut request) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn local_path(path: &Path) -> io::Result<()> {
    let mut parts = path.components();
    if matches!(parts.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)
            if crate::windows_fs::native_volume(letter)))
        && parts.next() == Some(Component::RootDir)
        && parts.all(|part| {
            matches!(part, Component::Normal(name)
            if !matches!(name.encode_wide().last(), Some(32 | 46))
                && !name.encode_wide().any(|unit| matches!(unit, 0 | 34 | 58)))
        })
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a folder on a direct local Windows drive.",
        ))
    }
}

fn verified_directory(path: &Path) -> io::Result<Vec<Directory>> {
    local_path(path)?;
    Directory::pin_path(path)
}

fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut text = text.encode_wide().collect::<Vec<_>>();
    if text.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The path contains a null character.",
        ));
    }
    text.push(0);
    Ok(text)
}

pub(crate) fn copy_path(owner: isize, path: &Path) -> io::Result<()> {
    let text = wide(path.as_os_str())?;
    // SAFETY: allocate a moveable clipboard block large enough for the terminated UTF-16 text.
    let mut data = GlobalBlock(unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of_val(text.as_slice())) });
    // SAFETY: data owns the allocation and the pointer is used only while locked.
    unsafe {
        if data.0.is_null() {
            return Err(io::Error::last_os_error());
        }
        let buffer = GlobalLock(data.0).cast::<u16>();
        if buffer.is_null() {
            return Err(io::Error::last_os_error());
        }
        buffer.copy_from_nonoverlapping(text.as_ptr(), text.len());
        GlobalUnlock(data.0);
        if OpenClipboard(owner as _) == 0 {
            return Err(io::Error::last_os_error());
        }
        let _clipboard = Clipboard;
        // CF_UNICODETEXT. Ownership transfers to Windows only on success.
        if EmptyClipboard() == 0 || SetClipboardData(13, data.0).is_null() {
            return Err(io::Error::last_os_error());
        }
        data.0 = null_mut();
    }
    Ok(())
}

struct GlobalBlock(HGLOBAL);

impl Drop for GlobalBlock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: ownership was not transferred to the clipboard.
            unsafe { GlobalFree(self.0) };
        }
    }
}

struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened on this thread.
        unsafe { CloseClipboard() };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Privilege {
    Standard,
    Elevated,
    Unknown,
}

impl Privilege {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard permissions",
            Self::Elevated => "Administrator mode active",
            Self::Unknown => "Windows privilege status unavailable",
        }
    }
}

pub(crate) fn privilege() -> Privilege {
    // SAFETY: this returns the current process pseudohandle.
    token_privilege(unsafe { GetCurrentProcess() }).unwrap_or(Privilege::Unknown)
}

fn token_privilege(process: HANDLE) -> io::Result<Privilege> {
    let mut token = null_mut();
    let mut info = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: the process handle and output storage remain live for both calls.
    unsafe {
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut info).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(if info.TokenIsElevated != 0 {
        Privilege::Elevated
    } else {
        Privilege::Standard
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Elevation {
    Verified,
    Cancelled,
    Unverified,
}

pub(crate) fn elevate(owner: isize) -> io::Result<Elevation> {
    if privilege() != Privilege::Standard {
        return Err(io::Error::other(
            "The current process is already elevated or its token could not be verified.",
        ));
    }
    let _apartment = Apartment::enter()?;
    let executable = std::env::current_exe()?;
    let directory = executable.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let _folder = verified_directory(directory)?;
    local_path(&executable)?;
    let _image = pin_item(&executable, true)?;
    let target = wide(executable.as_os_str())?;
    let working = wide(directory.as_os_str())?;
    let verb = wide(OsStr::new("runas"))?;
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: owner as _,
        lpFile: target.as_ptr(),
        lpVerb: verb.as_ptr(),
        lpDirectory: working.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: the only executable is this process's absolute image path. No
    // paths, cleanup approvals, commands or other arguments are sent to it.
    if unsafe { ShellExecuteExW(&mut request) } == 0 {
        return elevation_failure(io::Error::last_os_error());
    }
    if request.hProcess.is_null() {
        return Ok(Elevation::Unverified);
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS transfers ownership of the returned process handle.
    let process = unsafe { OwnedHandle::from_raw_handle(request.hProcess) };
    let handle = process.as_raw_handle();
    // SAFETY: wait on the live child process for a bounded GUI initialization interval.
    if matches!(token_privilege(handle), Ok(Privilege::Elevated))
        && unsafe { WaitForInputIdle(handle, 10_000) } == 0
    {
        Ok(Elevation::Verified)
    } else {
        Ok(Elevation::Unverified)
    }
}

fn elevation_failure(error: io::Error) -> io::Result<Elevation> {
    if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
        Ok(Elevation::Cancelled)
    } else {
        Err(error)
    }
}

fn pin_item(path: &Path, executable: bool) -> io::Result<std::fs::File> {
    let image = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(if executable {
            FILE_SHARE_READ
        } else {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = image.metadata()?;
    let unsupported = FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if executable && !metadata.is_file() || metadata.file_attributes() & unsupported != 0 {
        return Err(io::Error::other(
            "This location is a filesystem link, offline, or unavailable.",
        ));
    }
    Ok(image)
}

pub(crate) fn error_message(error: io::Error) -> String {
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_ACCESS_DENIED | ERROR_ELEVATION_REQUIRED) => {
            "Windows denied access to this request.".into()
        }
        _ => match error.kind() {
            io::ErrorKind::NotFound => {
                "This location is missing or its drive is disconnected.".into()
            }
            io::ErrorKind::NotADirectory => "This location is not a folder.".into(),
            _ => error.to_string(),
        },
    }
}

fn hresult(status: i32) -> io::Result<()> {
    if status >= 0 {
        Ok(())
    } else if (status as u32 >> 16) & 0x1fff == 7 {
        Err(io::Error::from_raw_os_error(status & 0xffff))
    } else {
        Err(io::Error::other(format!(
            "Windows Shell error 0x{status:08X}."
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    #[test]
    fn pins_local_unicode_and_long_paths_without_opening_files_as_folders() {
        let fixture = tempfile::tempdir().unwrap();
        let mut path = fixture.path().canonicalize().unwrap();
        for _ in 0..8 {
            path.push("ByteBroom test Unicode 雪 with spaces");
        }
        std::fs::create_dir_all(&path).unwrap();
        assert!(path.as_os_str().len() > 260);
        assert!(verified_directory(&path).is_ok());
        let file = path.join("artifact.txt");
        std::fs::write(&file, b"fixture").unwrap();
        assert_eq!(
            verified_directory(&file).err().unwrap().kind(),
            io::ErrorKind::NotADirectory
        );
        assert!(pin_item(&file, false).is_ok());
        assert_eq!(
            verified_directory(&path.join("absent"))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn rejects_namespace_and_remote_paths_before_shell_calls() {
        for path in [
            r"\\server\share\folder",
            r"\\?\UNC\server\share",
            r"\\.\C:\thing",
            r"relative\folder",
            r"C:\folder\..\elsewhere",
            r"C:\folder:stream",
        ] {
            assert_eq!(
                local_path(Path::new(path)).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn clipboard_encoding_preserves_the_entire_native_path() {
        let text = format!("D:\\Projects with spaces\\雪\\{}", "long-name\\".repeat(30));
        let path = Path::new(&text);
        let mut output = wide(path.as_os_str()).unwrap();
        assert_eq!(output.pop(), Some(0));
        assert_eq!(std::ffi::OsString::from_wide(&output), path.as_os_str());
        let invalid = std::ffi::OsString::from_wide(&[65, 0, 66]);
        assert_eq!(
            copy_path(0, Path::new(&invalid)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn token_and_uac_errors_remain_distinct() {
        assert_ne!(privilege(), Privilege::Unknown);
        assert!(token_privilege(null_mut()).is_err());
        assert_eq!(
            elevation_failure(io::Error::from_raw_os_error(ERROR_CANCELLED as i32)).unwrap(),
            Elevation::Cancelled
        );
        assert_eq!(
            elevation_failure(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
