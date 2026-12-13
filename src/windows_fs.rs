use std::{
    ffi::OsString, io, marker::PhantomData, os::windows::ffi::OsStringExt, path::PathBuf,
    ptr::null_mut, rc::Rc,
};
use windows_sys::{
    Win32::{
        Storage::FileSystem::QueryDosDeviceW,
        System::Com::CoTaskMemFree,
        UI::Shell::{KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath},
    },
    core::GUID,
};

pub(crate) fn native_volume(letter: u8) -> bool {
    let input = [u16::from(letter.to_ascii_uppercase()), u16::from(b':'), 0];
    let mut output = [0_u16; 1024];
    // SAFETY: the drive name is terminated and the output buffer has the supplied length.
    // This queries the local DOS device table before any path on that drive is opened.
    let length =
        unsafe { QueryDosDeviceW(input.as_ptr(), output.as_mut_ptr(), output.len() as u32) };
    if length == 0 {
        return false;
    }
    let name = output.split(|&value| value == 0).next().unwrap_or_default();
    // Admit ordinary native volume mappings. Redirectors and SUBST mappings can hide
    // network shares or reparse points before the scanner has validated any path.
    let native = |prefix: &str| {
        name.iter()
            .copied()
            .zip(prefix.encode_utf16())
            .all(|(left, right)| left == right)
            && name.len() > prefix.len()
            && name[prefix.len()..]
                .iter()
                .all(|&unit| (u16::from(b'0')..=u16::from(b'9')).contains(&unit))
    };
    native("\\Device\\HarddiskVolume") || native("\\Device\\Ramdisk") || native("\\Device\\CdRom")
}

use windows_sys::Win32::System::Diagnostics::Debug::{
    GetThreadErrorMode, SEM_FAILCRITICALERRORS, SetThreadErrorMode,
};

pub(crate) struct ErrorMode {
    previous: u32,
    // The mode must be restored on the same thread where it was set.
    thread_local: PhantomData<Rc<()>>,
}

impl ErrorMode {
    pub(crate) fn suppress_dialogs() -> io::Result<Self> {
        let mut previous = 0;
        // SAFETY: the mode applies only to this thread and previous is a writable output.
        let success = unsafe {
            SetThreadErrorMode(GetThreadErrorMode() | SEM_FAILCRITICALERRORS, &mut previous)
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            previous,
            thread_local: PhantomData,
        })
    }
}

impl Drop for ErrorMode {
    fn drop(&mut self) {
        // SAFETY: this guard cannot change threads, and the output is optional.
        unsafe { SetThreadErrorMode(self.previous, null_mut()) };
    }
}

pub(crate) fn known_folder(id: &GUID, fallback: Option<&str>) -> Option<PathBuf> {
    let mut path = null_mut();
    // SAFETY: id is a known-folder GUID. Windows allocates the output, released below.
    let status =
        unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut path) };
    let known = if status >= 0 && !path.is_null() {
        // SAFETY: SHGetKnownFolderPath returns a terminated UTF-16 string.
        let mut length = 0;
        while unsafe { *path.add(length) } != 0 {
            length += 1;
        }
        Some(PathBuf::from(OsString::from_wide(unsafe {
            std::slice::from_raw_parts(path, length)
        })))
    } else {
        None
    };
    // SAFETY: the API documents that its output uses the COM task allocator.
    unsafe { CoTaskMemFree(path.cast()) };
    known.or_else(|| std::env::var_os(fallback?).map(PathBuf::from))
}
