use std::{
    fs::OpenOptions,
    io,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Arc, atomic::Ordering, mpsc::SyncSender},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{
            DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
            STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty, VOLUME_DISK_EXTENTS,
        },
    },
};

use super::{Allocation, Control, Disk, is_excluded};
use crate::{
    scanner::windows::{Directory, InventoryEntry},
    windows_fs::ErrorMode,
};

pub(super) const BATCH_SIZE: usize = 128;

pub(super) struct Root {
    pub(super) path: PathBuf,
    pub(super) directory: Directory,
    pub(super) allocation: Allocation,
    pub(super) used: Option<u64>,
}

pub(super) enum Event {
    Begin {
        path: PathBuf,
        allocation: Allocation,
        used: Option<u64>,
    },
    Entry(InventoryEntry, Visit),
    End(Option<String>),
}

pub(super) enum Visit {
    File,
    Opened,
    Excluded,
    Skipped(&'static str),
    Failed(String),
}

pub(super) type Batch = (usize, Vec<Event>);

struct Output {
    worker: usize,
    queued: Arc<std::sync::atomic::AtomicUsize>,
    sender: SyncSender<Batch>,
    events: Vec<Event>,
    last_sent: Instant,
    #[cfg(test)]
    timing: [Duration; 3],
}

impl Output {
    fn push(&mut self, event: Event) -> io::Result<()> {
        self.events.push(event);
        if self.events.len() >= BATCH_SIZE || self.last_sent.elapsed() >= Duration::from_millis(100)
        {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.events.is_empty() {
            let batch = std::mem::replace(&mut self.events, Vec::with_capacity(BATCH_SIZE));
            #[cfg(test)]
            let tick = Instant::now();
            self.queued.fetch_add(1, Ordering::Relaxed);
            self.sender
                .send((self.worker, batch))
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            #[cfg(test)]
            {
                self.timing[0] += tick.elapsed();
            }
            self.last_sent = Instant::now();
        }
        Ok(())
    }
}

pub(super) fn run(
    worker: usize,
    roots: Vec<Root>,
    exclusions: Arc<[PathBuf]>,
    control: Control,
    sender: SyncSender<Batch>,
) -> io::Result<()> {
    let _quiet = ErrorMode::suppress_dialogs()?;
    let mut output = Output {
        worker,
        queued: control.queued.clone(),
        sender,
        events: Vec::with_capacity(BATCH_SIZE),
        last_sent: Instant::now(),
        #[cfg(test)]
        timing: [Duration::ZERO; 3],
    };
    for root in roots {
        wait_if_paused(&control, &mut output)?;
        if control.stop.is_cancelled() {
            break;
        }
        walk(root, &exclusions, &control, &mut output)?;
        output.flush()?;
    }
    #[cfg(test)]
    eprintln!("send, enum+metadata, dir opens {:?}", output.timing);
    Ok(())
}

fn wait_if_paused(control: &Control, output: &mut Output) -> io::Result<()> {
    if control.pause.load(Ordering::Relaxed) {
        output.flush()?;
        while control.pause.load(Ordering::Relaxed) && !control.stop.is_cancelled() {
            thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

fn walk(
    root: Root,
    exclusions: &[PathBuf],
    control: &Control,
    output: &mut Output,
) -> io::Result<()> {
    let mut path = (!exclusions.is_empty()).then(|| root.path.clone());
    output.push(Event::Begin {
        path: root.path,
        allocation: root.allocation,
        used: root.used,
    })?;
    output.flush()?;
    let mut stack = vec![root.directory];
    while let Some(directory) = stack.last_mut() {
        wait_if_paused(control, output)?;
        if !control.stop.is_cancelled() {
            #[cfg(test)]
            let tick = Instant::now();
            let entry = directory.next_inventory();
            #[cfg(test)]
            {
                output.timing[1] += tick.elapsed();
            }
            match entry {
                Ok(Some(entry)) => {
                    if let Some(path) = &mut path {
                        path.push(std::ffi::OsString::from_wide(&entry.name));
                    }
                    let visit = if entry.skipped() {
                        Visit::Skipped("Skipped reparse point or offline entry")
                    } else if path
                        .as_ref()
                        .is_some_and(|path| is_excluded(exclusions, path))
                    {
                        Visit::Excluded
                    } else if entry.directory() {
                        #[cfg(test)]
                        let tick = Instant::now();
                        let child = directory.open_child(&entry.name, true);
                        #[cfg(test)]
                        {
                            output.timing[2] += tick.elapsed();
                        }
                        match child {
                            Ok(Some(child)) if child.inspectable() => {
                                output.push(Event::Entry(entry, Visit::Opened))?;
                                stack.push(child);
                                continue;
                            }
                            Ok(_) => {
                                Visit::Skipped("Directory became a reparse point or offline entry")
                            }
                            Err(error) => Visit::Failed(error.to_string()),
                        }
                    } else {
                        Visit::File
                    };
                    if !control.stop.is_cancelled() {
                        output.push(Event::Entry(entry, visit))?;
                    }
                    if let Some(path) = &mut path {
                        path.pop();
                    }
                    continue;
                }
                Err(error) if !control.stop.is_cancelled() => {
                    output.push(Event::End(Some(error.to_string())))?;
                    stack.pop();
                    if let Some(path) = &mut path {
                        path.pop();
                    }
                    continue;
                }
                _ => (),
            }
        }
        output.push(Event::End(None))?;
        stack.pop();
        if let Some(path) = &mut path {
            path.pop();
        }
    }
    Ok(())
}

/// Query a volume GUID device with no read or write access. Multi-extent and
/// unidentifiable volumes use the conservative serial schedule.
pub(super) fn physical_disk(volume: &Path) -> Option<Disk> {
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(volume)
        .ok()?;
    let mut extents = VOLUME_DISK_EXTENTS::default();
    let mut written = 0;
    // SAFETY: the live volume handle is synchronous and the output structure
    // and byte count are writable for the supplied lengths.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            null(),
            0,
            (&mut extents as *mut VOLUME_DISK_EXTENTS).cast(),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            &mut written,
            null_mut(),
        )
    };
    if ok == 0
        || (written as usize) < size_of::<VOLUME_DISK_EXTENTS>()
        || extents.NumberOfDiskExtents != 1
    {
        return None;
    }
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut descriptor = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    // SAFETY: input, output and byte count are live for a synchronous query
    // and their sizes match the requested storage property.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const STORAGE_PROPERTY_QUERY).cast(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&mut descriptor as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast(),
            size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut written,
            null_mut(),
        )
    };
    Some(Disk {
        number: extents.Extents[0].DiskNumber,
        no_seek: ok != 0
            && written as usize >= size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()
            && !descriptor.IncursSeekPenalty,
    })
}
