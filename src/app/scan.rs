use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode, VecModel};

use crate::{
    scanner::{self, Cancellation, ScanOutcome, ScanProgress, ScanRequest, ScanResult},
    storage::format_bytes,
};

use super::analyzer::Analyzer;
use super::artifacts::{Browser, Catalog};
use super::cleanup::CleanupView;
use super::{AppWindow, DirectoryDisplay, ScanDisplay, ScanPhase};
#[cfg(windows)]
use {
    super::{
        FileAction, FileOrigin, StoragePhase,
        development::{StorageView, Task},
        updates::UpdateView,
    },
    crate::{
        global_caches::{Inventory, Progress},
        updates,
        windows_desktop::{self, Elevation, ExplorerAction, Privilege},
    },
};

const UI_INTERVAL: Duration = Duration::from_millis(160);

#[derive(Default)]
pub(super) struct ScanController {
    job: RefCell<Option<Job>>,
    timer: Timer,
    closing: Cell<bool>,
    artifacts: Rc<Browser>,
    analyzer: Rc<Analyzer>,
    cleanup: Rc<CleanupView>,
    #[cfg(windows)]
    storage: Rc<StorageView>,
    #[cfg(windows)]
    updates: Rc<RefCell<UpdateView>>,
}

enum Job {
    #[cfg(windows)]
    Elevation(JoinHandle<std::io::Result<Elevation>>),
    #[cfg(windows)]
    Updates {
        worker: JoinHandle<std::io::Result<updates::Inventory>>,
        cancellation: Arc<Cancellation>,
    },
    Picking(JoinHandle<Result<Option<PathBuf>, String>>),
    Scanning {
        worker: JoinHandle<ScanOutput>,
        cancellation: Arc<Cancellation>,
        progress: Arc<Mutex<ScanProgress>>,
        started: Instant,
    },
    Preview {
        worker: JoinHandle<crate::cleanup::Plan>,
        cancellation: Arc<Cancellation>,
        progress: Arc<Mutex<(usize, usize)>>,
    },
    Removal {
        worker: JoinHandle<RemovalOutput>,
        cancellation: Arc<Cancellation>,
        progress: Arc<Mutex<RemovalProgress>>,
        started: Instant,
    },
    #[cfg(windows)]
    Development {
        worker: JoinHandle<(Inventory, [crate::analysis::Dataset; 6])>,
        cancellation: Arc<Cancellation>,
        progress: Arc<Mutex<Progress>>,
        generation: u64,
        discovery: bool,
        started: Instant,
    },
}

#[derive(Default)]
struct RemovalProgress {
    done: usize,
    total: usize,
    path: String,
    files: u64,
}

struct RemovalOutput {
    report: crate::cleanup::Report,
    #[cfg(windows)]
    history_error: Option<String>,
}

struct ScanOutput {
    result: ScanResult,
    catalog: Catalog,
    analysis: Option<crate::analysis::Catalog>,
    cleanup: crate::cleanup::Registry,
}

impl ScanController {
    pub(super) fn attach(window: &AppWindow) -> Rc<Self> {
        let cleanup = CleanupView::attach(window);
        let controller = Rc::new(Self {
            artifacts: Browser::attach(window, Rc::clone(&cleanup)),
            analyzer: Analyzer::attach(window, Rc::clone(&cleanup)),
            cleanup,
            #[cfg(windows)]
            storage: StorageView::attach(window),
            #[cfg(windows)]
            updates: UpdateView::attach(window),
            ..Self::default()
        });
        #[cfg(windows)]
        {
            controller.attach_storage(window);
            controller.attach_desktop(window);
            controller.attach_updates(window);
        }

        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_scan_drive(move |letter| {
            if let (Some(window), [drive @ b'A'..=b'Z', b':']) =
                (ui.upgrade(), letter.as_str().as_bytes())
            {
                scan.start(&window, PathBuf::from(format!("{}:\\", char::from(*drive))));
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_pick_scan_folder(move || {
            if let Some(window) = ui.upgrade() {
                scan.pick(&window);
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_cancel_scan(move || {
            if let Some(window) = ui.upgrade() {
                scan.cancel(&window);
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_cleanup_preview(move || {
            if let Some(window) = ui.upgrade() {
                scan.start_preview(&window, None);
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_cleanup_execute(move |key, acknowledged| {
            if let Some(window) = ui.upgrade() {
                scan.start_removal(&window, key.as_str(), acknowledged);
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_cleanup_rescan(move || {
            if let (Some(window), Some(path)) = (ui.upgrade(), scan.cleanup.rescan_path()) {
                scan.start(&window, path);
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_cleanup_cancel(move || {
            if let Some(window) = ui.upgrade()
                && matches!(
                    scan.job.borrow().as_ref(),
                    Some(Job::Preview { .. } | Job::Removal { .. })
                )
            {
                scan.cancel(&window);
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_analysis_rescan(move || {
            if let (Some(window), Some(path)) = (ui.upgrade(), scan.analyzer.scan_path()) {
                scan.start(&window, path);
            }
        });
        let (scan, ui) = (Rc::clone(&controller), window.as_weak());
        window.window().on_close_requested(move || {
            if scan.job.borrow().is_none() {
                #[cfg(windows)]
                if let Some(window) = ui.upgrade() {
                    let deep = window.global::<super::Deep>();
                    if deep.get_working() {
                        deep.invoke_action(super::InventoryAction::Cancel, 0);
                    }
                    if deep.get_busy() {
                        deep.set_close_pending(true);
                        return CloseRequestResponse::KeepWindowShown;
                    }
                }
                return CloseRequestResponse::HideWindow;
            }
            if let Some(window) = ui.upgrade() {
                match scan.job.borrow().as_ref() {
                    Some(Job::Scanning { .. } | Job::Preview { .. } | Job::Removal { .. }) => {
                        scan.closing.set(true)
                    }
                    #[cfg(windows)]
                    Some(Job::Development { .. } | Job::Updates { .. }) => scan.closing.set(true),
                    _ => return CloseRequestResponse::KeepWindowShown,
                }
                scan.cancel(&window);
            }
            CloseRequestResponse::KeepWindowShown
        });
        controller
    }

    fn start_removal(self: &Rc<Self>, window: &AppWindow, key: &str, acknowledged: bool) {
        if self.job.borrow().is_some() {
            return;
        }
        let Some(approval) = self.cleanup.authorize(window, key, acknowledged) else {
            return;
        };
        let cancellation = Arc::new(Cancellation::default());
        let progress = Arc::new(Mutex::new(RemovalProgress::default()));
        let (stop, latest) = (Arc::clone(&cancellation), Arc::clone(&progress));
        let worker = thread::Builder::new()
            .name("cleanup-removal".into())
            .spawn(move || {
                #[cfg(windows)]
                let began = Instant::now();
                let report =
                    crate::cleanup::execute(approval, &stop, |done, total, item, files| {
                        if let Ok(mut snapshot) = latest.lock() {
                            if files == 0 {
                                snapshot.path = item.path.to_string_lossy().into_owned();
                            }
                            snapshot.done = done;
                            snapshot.total = total;
                            snapshot.files = files;
                        }
                    });
                #[cfg(windows)]
                let history_error = crate::inventory::Store::local()
                    .and_then(|store| store.record_cleanup(&report, began.elapsed()))
                    .err()
                    .map(|error| error.to_string());
                RemovalOutput {
                    report,
                    #[cfg(windows)]
                    history_error,
                }
            });
        match worker {
            Ok(worker) => {
                window.set_cleanup_busy(true);
                window.set_cleanup_removing(true);
                window.set_cleanup_cancelling(false);
                *self.job.borrow_mut() = Some(Job::Removal {
                    worker,
                    cancellation,
                    progress,
                    started: Instant::now(),
                });
                self.start_timer(window);
            }
            Err(error) => self
                .cleanup
                .finish_execution(window, Err(format!("Could not start cleanup. {error}"))),
        }
    }

    fn start_preview(self: &Rc<Self>, window: &AppWindow, direct: Option<usize>) {
        if self.job.borrow().is_some() {
            return;
        }
        let Some(request) = self.cleanup.request(window, direct) else {
            return;
        };
        self.start_preview_request(window, request, direct.is_some());
    }

    fn start_preview_request(
        self: &Rc<Self>,
        window: &AppWindow,
        request: crate::cleanup::Request,
        direct: bool,
    ) {
        let cancellation = Arc::new(Cancellation::default());
        let progress = Arc::new(Mutex::new((0, 0)));
        let (stop, latest) = (Arc::clone(&cancellation), Arc::clone(&progress));
        let worker = thread::Builder::new()
            .name("cleanup-preview".into())
            .spawn(move || {
                crate::cleanup::preview(request, &stop, |done, total| {
                    if let Ok(mut snapshot) = latest.lock() {
                        *snapshot = (done, total);
                    }
                })
            });
        match worker {
            Ok(worker) => {
                if direct {
                    window.invoke_show_cleanup();
                }
                window.set_cleanup_busy(true);
                window.set_cleanup_cancelling(false);
                *self.job.borrow_mut() = Some(Job::Preview {
                    worker,
                    cancellation,
                    progress,
                });
                self.start_timer(window);
            }
            Err(error) => self.cleanup.finish(
                window,
                Err(format!("Could not start preview validation. {error}")),
            ),
        }
    }

    #[cfg(windows)]
    fn attach_desktop(self: &Rc<Self>, window: &AppWindow) {
        let privilege = windows_desktop::privilege();
        window.set_windows_desktop_available(true);
        window.set_privilege_status(privilege.label().into());
        window.set_can_elevate(privilege == Privilege::Standard);
        let (scan, ui) = (Rc::clone(self), window.as_weak());
        window.on_file_action(move |origin, id, action| {
            if let (Some(window), Ok(id)) = (ui.upgrade(), usize::try_from(id)) {
                scan.file_action(&window, origin, id, action);
            }
        });
        let (scan, ui) = (Rc::clone(self), window.as_weak());
        window.on_elevate(move || {
            if let Some(window) = ui.upgrade() {
                scan.restart_elevated(&window);
            }
        });
    }

    #[cfg(windows)]
    fn file_action(
        self: &Rc<Self>,
        window: &AppWindow,
        origin: FileOrigin,
        id: usize,
        action: FileAction,
    ) {
        use slint::Model;

        if self.job.borrow().is_some() || window.get_file_action_busy() {
            return;
        }
        let deleting = action == FileAction::Delete;
        if deleting && origin == FileOrigin::Storage {
            let Some(cache) = self.storage.cache(id) else {
                window.set_desktop_notice("Discover and measure this cache again.".into());
                return;
            };
            if let Some(reason) = crate::cleanup::cache_cleanup_reason(&cache) {
                window.set_desktop_notice(reason.into());
                return;
            }
            if let Some(request) = self.cleanup.request_cache(window, &cache) {
                window.set_desktop_notice("".into());
                self.start_preview_request(window, request, true);
            }
            return;
        }
        let path = match (origin, deleting) {
            (FileOrigin::Analysis, _) => self.analyzer.file_path(id, deleting),
            (FileOrigin::Artifact, _) => self.artifacts.path(id, false),
            (FileOrigin::Cleanup, _) => self.cleanup.path(id, false),
            (_, true) => None,
            (FileOrigin::Project, false) => self.artifacts.path(id, true),
            (FileOrigin::Storage, false) => self.storage.path(id),
            (FileOrigin::Updates, false) => self.updates.borrow().path(id),
            (FileOrigin::CleanupResult, false) => self.cleanup.path(id, true),
            (FileOrigin::Drive, false) => window.get_drives().row_data(id).and_then(|drive| {
                let [letter @ b'A'..=b'Z', b':'] = drive.letter.as_str().as_bytes() else {
                    return None;
                };
                Some(PathBuf::from(format!("{}:\\", char::from(*letter))))
            }),
        };
        let Some(path) = path else {
            window.set_desktop_notice("Select a current resource and try again.".into());
            return;
        };
        if deleting {
            let (candidate, reason) = self.cleanup.delete_option(&path);
            if candidate.is_some() {
                window.set_desktop_notice("".into());
                self.start_preview(window, candidate);
            } else {
                window.set_desktop_notice(reason.into());
            }
            return;
        }
        let owner = match super::folder_picker::owner(window) {
            Ok(owner) => owner,
            Err(error) => {
                window.set_desktop_notice(error.into());
                return;
            }
        };
        if action == FileAction::Copy {
            let message = match windows_desktop::copy_path(owner, &path) {
                Ok(()) => "Path copied to clipboard.".into(),
                Err(error) => format!(
                    "Could not copy the path. {}",
                    windows_desktop::error_message(error)
                ),
            };
            window.set_desktop_notice(message.into());
            return;
        }
        let explorer_action = if action == FileAction::Open {
            ExplorerAction::Open
        } else {
            ExplorerAction::Reveal
        };
        window.set_file_action_busy(true);
        window.set_desktop_notice("".into());
        let ui = window.as_weak();
        let worker = thread::Builder::new()
            .name("file-explorer".into())
            .spawn(move || {
                let result = windows_desktop::explorer(owner, &path, explorer_action);
                let _ = ui.upgrade_in_event_loop(move |window| {
                    window.set_file_action_busy(false);
                    let message = match result {
                        Ok(status) => status.into(),
                        Err(error) => format!(
                            "File Explorer could not open this location. {}",
                            windows_desktop::error_message(error)
                        ),
                    };
                    window.set_desktop_notice(message.into());
                });
            });
        if let Err(error) = worker {
            window.set_file_action_busy(false);
            window.set_desktop_notice(
                format!("Could not start the Explorer request. {error}").into(),
            );
        }
    }

    #[cfg(windows)]
    fn restart_elevated(self: &Rc<Self>, window: &AppWindow) {
        if self.job.borrow().is_some() || window.get_file_action_busy() || !window.get_can_elevate()
        {
            return;
        }
        let worker = super::folder_picker::owner(window).and_then(|owner| {
            thread::Builder::new()
                .name("windows-elevation".into())
                .spawn(move || windows_desktop::elevate(owner))
                .map_err(|error| error.to_string())
        });
        match worker {
            Ok(worker) => {
                window
                    .set_desktop_notice("Waiting for Windows administrator authorization…".into());
                window.set_elevation_pending(true);
                *self.job.borrow_mut() = Some(Job::Elevation(worker));
                self.start_timer(window);
            }
            Err(error) => window.set_desktop_notice(
                format!("Could not request administrator permissions. {error}").into(),
            ),
        }
    }

    #[cfg(windows)]
    fn attach_updates(self: &Rc<Self>, window: &AppWindow) {
        let (scan, ui) = (Rc::clone(self), window.as_weak());
        window.on_update_scan(move || {
            if let Some(window) = ui.upgrade() {
                scan.start_updates(&window);
            }
        });
        let (scan, ui) = (Rc::clone(self), window.as_weak());
        window.on_update_cancel(move || {
            if let Some(window) = ui.upgrade()
                && matches!(scan.job.borrow().as_ref(), Some(Job::Updates { .. }))
            {
                scan.cancel(&window);
            }
        });
    }

    #[cfg(windows)]
    fn start_updates(self: &Rc<Self>, window: &AppWindow) {
        if self.job.borrow().is_some() || window.get_file_action_busy() || self.closing.get() {
            return;
        }
        self.updates.borrow_mut().begin(window);
        let cancellation = Arc::new(Cancellation::default());
        let stop = Arc::clone(&cancellation);
        match thread::Builder::new()
            .name("update-leftovers".into())
            .spawn(move || updates::discover(&stop))
        {
            Ok(worker) => {
                *self.job.borrow_mut() = Some(Job::Updates {
                    worker,
                    cancellation,
                });
                self.start_timer(window);
            }
            Err(error) => self.updates.borrow_mut().finish(
                window,
                Err(format!(
                    "Could not start the update leftovers scan. {error}"
                )),
            ),
        }
    }

    #[cfg(windows)]
    fn attach_storage(self: &Rc<Self>, window: &AppWindow) {
        let (scan, ui) = (Rc::clone(self), window.as_weak());
        window.on_cache_discover(move |provider| {
            if let Some(window) = ui.upgrade() {
                scan.start_storage(&window, scan.storage.discovery_task(provider));
            }
        });
        let (scan, ui) = (Rc::clone(self), window.as_weak());
        window.on_cache_measure(move || {
            if let Some(window) = ui.upgrade()
                && let Some(task) = scan.storage.measurement_task()
            {
                scan.start_storage(&window, task);
            }
        });
        let (scan, ui) = (Rc::clone(self), window.as_weak());
        window.on_cache_cancel(move || {
            if let Some(window) = ui.upgrade() {
                scan.cancel(&window);
            }
        });
    }

    #[cfg(windows)]
    fn start_storage(self: &Rc<Self>, window: &AppWindow, task: Task) {
        if self.job.borrow().is_some() {
            return;
        }
        let discovery = task.discover();
        self.cleanup.invalidate(window);
        let generation = self.storage.begin(window, discovery);
        let cancellation = Arc::new(Cancellation::default());
        let progress = Arc::new(Mutex::new(Progress::default()));
        let (worker_cancellation, worker_progress) =
            (Arc::clone(&cancellation), Arc::clone(&progress));
        let started = Instant::now();
        let worker = thread::Builder::new()
            .name("development-storage".into())
            .spawn(move || {
                let inventory = task.run(&worker_cancellation, |snapshot| {
                    if let Ok(mut latest) = worker_progress.lock() {
                        *latest = snapshot;
                    }
                });
                let analysis = crate::analysis::global_data(&inventory);
                (inventory, analysis)
            });
        match worker {
            Ok(worker) => {
                *self.job.borrow_mut() = Some(Job::Development {
                    worker,
                    cancellation,
                    progress,
                    generation,
                    discovery,
                    started,
                });
                self.start_timer(window);
            }
            Err(error) => self.storage.finish(
                window,
                generation,
                discovery,
                Err(format!(
                    "Could not start the development storage worker. {error}"
                )),
            ),
        }
    }

    pub(super) fn start(self: &Rc<Self>, window: &AppWindow, root: PathBuf) {
        if self.job.borrow().is_some() {
            return;
        }
        window.set_scan_root(root.to_string_lossy().as_ref().into());
        clear_stats(window);
        self.cleanup
            .replace(window, crate::cleanup::Registry::default());
        self.artifacts.replace(window, Catalog::default());
        window.set_scan_error("".into());
        let cancellation = Arc::new(Cancellation::default());
        let progress = Arc::new(Mutex::new(ScanProgress::default()));
        let (worker_cancellation, worker_progress) =
            (Arc::clone(&cancellation), Arc::clone(&progress));
        let started = Instant::now();
        let worker = thread::Builder::new()
            .name("filesystem-scan".into())
            .spawn(move || {
                let mut result =
                    scanner::scan(ScanRequest { root }, &worker_cancellation, |snapshot| {
                        if let Ok(mut latest) = worker_progress.lock() {
                            *latest = snapshot;
                        }
                    });
                let cleanup = crate::cleanup::Registry::from_scan(&mut result);
                let analysis = crate::analysis::Catalog::from_scan(&mut result);
                let catalog = Catalog::new(std::mem::take(&mut result.developer));
                ScanOutput {
                    result,
                    catalog,
                    analysis,
                    cleanup,
                }
            });
        match worker {
            Ok(worker) => {
                window.set_scan_phase(ScanPhase::Scanning);
                *self.job.borrow_mut() = Some(Job::Scanning {
                    worker,
                    cancellation,
                    progress,
                    started,
                });
                self.start_timer(window);
            }
            Err(error) => show_error(window, format!("Could not start the scan worker. {error}")),
        }
    }

    fn pick(self: &Rc<Self>, window: &AppWindow) {
        if self.job.borrow().is_some() {
            return;
        }
        #[cfg(windows)]
        let owner = super::folder_picker::owner(window);
        #[cfg(not(windows))]
        let owner: Result<isize, String> =
            Err("The folder picker is currently available on Windows only.".into());
        let worker = owner.and_then(|owner| {
            thread::Builder::new()
                .name("folder-picker".into())
                .spawn(move || {
                    #[cfg(windows)]
                    return super::folder_picker::choose(owner);
                    #[cfg(not(windows))]
                    {
                        let _ = owner;
                        Ok(None)
                    }
                })
                .map_err(|error| error.to_string())
        });
        match worker {
            Ok(worker) => {
                window.set_picking_scan_folder(true);
                *self.job.borrow_mut() = Some(Job::Picking(worker));
                self.start_timer(window);
            }
            Err(error) => {
                self.artifacts.replace(window, Catalog::default());
                picker_error(window, format!("Could not open the folder picker. {error}"))
            }
        }
    }

    fn start_timer(self: &Rc<Self>, window: &AppWindow) {
        let (scan, ui) = (Rc::downgrade(self), window.as_weak());
        self.timer.start(TimerMode::Repeated, UI_INTERVAL, move || {
            if let (Some(scan), Some(window)) = (scan.upgrade(), ui.upgrade()) {
                scan.poll(&window);
            }
        });
    }

    fn cancel(&self, window: &AppWindow) {
        match self.job.borrow().as_ref() {
            Some(Job::Removal { cancellation, .. }) => {
                // Stop at the next checkpoint. Avoid interrupting the disposition call
                // mid-result, where Windows may already have accepted the change.
                cancellation.cancel();
                window.set_cleanup_cancelling(true);
                window.set_cleanup_progress("Cancelling remaining removal…".into());
            }
            Some(Job::Preview {
                cancellation,
                worker,
                ..
            }) => {
                cancel_worker(cancellation, worker);
                window.set_cleanup_cancelling(true);
                window.set_cleanup_progress("Cancelling metadata validation…".into());
            }
            Some(Job::Scanning {
                cancellation,
                worker,
                ..
            }) => {
                cancel_worker(cancellation, worker);
                window.set_scan_phase(ScanPhase::Cancelling);
            }
            #[cfg(windows)]
            Some(Job::Updates {
                cancellation,
                worker,
            }) => {
                cancel_worker(cancellation, worker);
                window.set_update_cancelling(true);
                window.set_update_summary("Cancelling scan…".into());
            }
            #[cfg(windows)]
            Some(Job::Development {
                cancellation,
                worker,
                ..
            }) => {
                cancel_worker(cancellation, worker);
                window.set_cache_phase(StoragePhase::Cancelling);
            }
            _ => {}
        }
    }

    fn poll(self: &Rc<Self>, window: &AppWindow) {
        let mut job = self.job.borrow_mut();
        let finished = match job.as_ref() {
            Some(Job::Picking(worker)) => worker.is_finished(),
            #[cfg(windows)]
            Some(Job::Elevation(worker)) => worker.is_finished(),
            #[cfg(windows)]
            Some(Job::Updates {
                worker,
                cancellation,
            }) => {
                let finished = worker.is_finished();
                if !finished && cancellation.is_cancelled() {
                    cancel_worker(cancellation, worker);
                }
                finished
            }
            Some(Job::Removal {
                worker,
                cancellation,
                progress,
                started,
            }) => {
                let finished = worker.is_finished();
                if !finished
                    && !cancellation.is_cancelled()
                    && let Ok(snapshot) = progress.try_lock()
                    && snapshot.total != 0
                {
                    window.set_cleanup_progress(
                        format!(
                            "{} of {} targets processed · {} file operations accepted for this target · {:.1} s · {}",
                            snapshot.done,
                            snapshot.total,
                            snapshot.files,
                            started.elapsed().as_secs_f32(),
                            snapshot.path
                        )
                        .into(),
                    );
                }
                finished
            }
            Some(Job::Preview {
                worker,
                cancellation,
                progress,
            }) => {
                let finished = worker.is_finished();
                if !finished && cancellation.is_cancelled() {
                    cancel_worker(cancellation, worker);
                } else if !finished && let Ok(snapshot) = progress.try_lock() {
                    let (done, total) = *snapshot;
                    if total > 0 {
                        window.set_cleanup_progress(
                            format!("{done} of {total} candidates checked").into(),
                        );
                    }
                }
                finished
            }
            Some(Job::Scanning {
                worker,
                cancellation,
                progress,
                started,
                ..
            }) => {
                let finished = worker.is_finished();
                if !finished && cancellation.is_cancelled() {
                    cancel_worker(cancellation, worker);
                }
                if !finished && let Ok(snapshot) = progress.try_lock() {
                    let progress = ScanProgress {
                        elapsed: started.elapsed(),
                        ..*snapshot
                    };
                    drop(snapshot);
                    window.set_scan_progress(display(progress));
                }
                finished
            }
            #[cfg(windows)]
            Some(Job::Development {
                worker,
                cancellation,
                progress,
                generation,
                discovery,
                started,
            }) => {
                let finished = worker.is_finished();
                if !finished && cancellation.is_cancelled() {
                    cancel_worker(cancellation, worker);
                }
                if !finished && let Ok(snapshot) = progress.try_lock() {
                    let progress = Progress {
                        elapsed: started.elapsed(),
                        ..*snapshot
                    };
                    drop(snapshot);
                    self.storage
                        .progress(window, *generation, *discovery, progress);
                }
                finished
            }
            None => return,
        };
        if !finished {
            return;
        }
        let work = job.take().expect("a finished job exists");
        drop(job);
        self.timer.stop();
        // Join only after is_finished(), so the Slint event loop never waits on I/O.
        match work {
            #[cfg(windows)]
            Job::Elevation(worker) => {
                window.set_elevation_pending(false);
                match worker.join() {
                    Ok(Ok(Elevation::Verified)) => {
                        self.cleanup.invalidate(window);
                        let _ = window.hide();
                    }
                    Ok(Ok(Elevation::Cancelled)) => window.set_desktop_notice(
                        "Windows administrator authorization was cancelled. Your current session is still open.".into()),
                    Ok(Ok(Elevation::Unverified)) => {
                        window.set_can_elevate(false);
                        window.set_desktop_notice("Windows accepted the launch, but ByteBroom could not verify the new window. Check Windows permissions in the new window. This session is still open.".into());
                    }
                    Ok(Err(error)) => window.set_desktop_notice(
                        format!("Could not restart as administrator. {}", windows_desktop::error_message(error)).into()),
                    Err(_) => window.set_desktop_notice("The Windows administrator request stopped unexpectedly.".into()),
                }
            }
            Job::Removal { worker, .. } => {
                window.set_cleanup_busy(false);
                window.set_cleanup_removing(false);
                window.set_cleanup_cancelling(false);
                self.analyzer.invalidate_project_scans(window);
                self.artifacts.replace(window, Catalog::default());
                window.set_scan_phase(ScanPhase::Idle);
                window.set_scan_root("".into());
                clear_stats(window);
                let report = worker.join().map(|output| {
                    #[cfg(windows)]
                    if let Some(error) = output.history_error {
                        window.set_desktop_notice(format!("Cleanup history could not be saved. {error}").into());
                    }
                    output.report
                }).map_err(|_| "Cleanup stopped unexpectedly. Rescan before attempting any further removal.".into());
                #[cfg(windows)]
                if report.as_ref().map_or(true, |report| report.global) {
                    self.storage.invalidate_after_cleanup(window);
                    self.analyzer.invalidate_global(window);
                }
                self.cleanup.finish_execution(window, report);
                if self.closing.get() {
                    let _ = window.hide();
                } else {
                    super::refresh_drives(window);
                }
            }
            Job::Preview { worker, .. } => {
                window.set_cleanup_busy(false);
                window.set_cleanup_cancelling(false);
                self.cleanup.finish(
                    window,
                    worker
                        .join()
                        .map_err(|_| "The preview worker stopped unexpectedly.".into()),
                );
                if self.closing.get() {
                    let _ = window.hide();
                }
            }
            Job::Picking(worker) => {
                window.set_picking_scan_folder(false);
                match worker.join() {
                    Ok(Ok(Some(root))) => self.start(window, root),
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => {
                        self.artifacts.replace(window, Catalog::default());
                        picker_error(window, format!("Could not choose a folder. {error}"))
                    }
                    Err(_) => {
                        self.artifacts.replace(window, Catalog::default());
                        picker_error(window, "The folder picker closed unexpectedly.".into());
                    }
                }
            }
            Job::Scanning { worker, .. } => {
                match worker.join() {
                    Ok(ScanOutput {
                        result,
                        catalog,
                        analysis,
                        cleanup,
                    }) => {
                        self.cleanup.replace(window, cleanup);
                        if let Some(analysis) = analysis {
                            self.analyzer.scan(window, analysis);
                        }
                        self.artifacts.replace(window, catalog);
                        show_result(window, result);
                    }
                    Err(_) => show_error(window, "The scan worker stopped unexpectedly.".into()),
                }
                if self.closing.get() {
                    let _ = window.hide();
                }
            }
            #[cfg(windows)]
            Job::Updates { worker, .. } => {
                let result = match worker.join() {
                    Ok(result) => result.map_err(|error| error.to_string()),
                    Err(_) => Err("The update leftovers worker stopped unexpectedly.".into()),
                };
                self.updates.borrow_mut().finish(window, result);
                if self.closing.get() {
                    let _ = window.hide();
                }
            }
            #[cfg(windows)]
            Job::Development {
                worker,
                generation,
                discovery,
                ..
            } => {
                let result = worker.join().map(|(inventory, analysis)| {
                    self.analyzer.global(window, analysis);
                    inventory
                });
                self.storage.finish(
                    window,
                    generation,
                    discovery,
                    result
                        .map_err(|_| "The development storage worker stopped unexpectedly.".into()),
                );
                if self.closing.get() {
                    let _ = window.hide();
                }
            }
        }
    }

    pub(super) fn shutdown(&self) {
        self.timer.stop();
        if let Some(job) = self.job.borrow_mut().take() {
            match job {
                #[cfg(windows)]
                Job::Elevation(_) => {
                    // An unexpected shutdown cannot approve a pending Windows prompt.
                }
                Job::Removal {
                    worker,
                    cancellation,
                    ..
                } => {
                    cancellation.cancel();
                    let _ = worker.join();
                }
                Job::Preview {
                    worker,
                    cancellation,
                    ..
                } => {
                    cancel_worker(&cancellation, &worker);
                    let _ = worker.join();
                }
                Job::Scanning {
                    cancellation,
                    worker,
                    ..
                } => {
                    cancel_worker(&cancellation, &worker);
                    let _ = worker.join();
                }
                #[cfg(windows)]
                Job::Updates {
                    worker,
                    cancellation,
                } => {
                    cancel_worker(&cancellation, &worker);
                    let _ = worker.join();
                }
                #[cfg(windows)]
                Job::Development {
                    cancellation,
                    worker,
                    ..
                } => {
                    cancel_worker(&cancellation, &worker);
                    let _ = worker.join();
                }
                Job::Picking(_) => {
                    // An unexpected event-loop shutdown exits the process. No scan is running.
                }
            }
        }
    }

    #[cfg(windows)]
    pub(super) fn busy(&self) -> bool {
        self.job.borrow().is_some() || self.closing.get()
    }
}

pub(super) fn cancel_worker<T>(cancellation: &Cancellation, worker: &JoinHandle<T>) {
    cancellation.cancel();
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::IO::CancelSynchronousIo;

        // SAFETY: the live JoinHandle owns the thread handle. Windows requests cancellation
        // without waiting for the filesystem to complete the currently pending operation.
        unsafe { CancelSynchronousIo(worker.as_raw_handle()) };
    }
    #[cfg(not(windows))]
    let _ = worker;
}

fn clear_stats(window: &AppWindow) {
    window.set_scan_progress(display(ScanProgress::default()));
    window.set_scan_directories(Default::default());
}

fn picker_error(window: &AppWindow, message: String) {
    window.set_scan_root("".into());
    clear_stats(window);
    show_error(window, message);
}

fn show_error(window: &AppWindow, message: String) {
    window.set_scan_error(message.into());
    window.set_scan_phase(ScanPhase::Failed);
}

fn show_result(window: &AppWindow, result: ScanResult) {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut parts = result.root.components();
        if let (Some(Component::Prefix(prefix)), Some(Component::RootDir), None) =
            (parts.next(), parts.next(), parts.next())
            && let Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) = prefix.kind()
        {
            window.set_last_analyzed_drive(
                format!("{}:", char::from(letter.to_ascii_uppercase())).into(),
            );
            window.set_last_drive_analysis(
                match result.outcome {
                    ScanOutcome::Completed if result.progress.inaccessible == 0 => {
                        "Analysis completed"
                    }
                    ScanOutcome::Completed => "Partial analysis",
                    ScanOutcome::Cancelled => "Analysis cancelled",
                    ScanOutcome::Failed(_) => "Analysis unavailable",
                }
                .into(),
            );
        }
    }
    window.set_scan_root(result.root.to_string_lossy().as_ref().into());
    window.set_scan_progress(display(result.progress));
    let directories = result
        .top_directories
        .iter()
        .map(|row| DirectoryDisplay {
            name: row.name.to_string_lossy().as_ref().into(),
            logical_size: format_bytes(row.logical_bytes).into(),
        })
        .collect::<Vec<_>>();
    window.set_scan_directories(Rc::new(VecModel::from(directories)).into());
    match result.outcome {
        ScanOutcome::Completed => window.set_scan_phase(ScanPhase::Completed),
        ScanOutcome::Cancelled => window.set_scan_phase(ScanPhase::Cancelled),
        ScanOutcome::Failed(error) => {
            show_error(window, format!("The scan could not finish. {error}"))
        }
    }
}

fn display(progress: ScanProgress) -> ScanDisplay {
    let seconds = progress.elapsed.as_secs();
    ScanDisplay {
        logical_size: format_bytes(progress.logical_bytes).into(),
        files: progress.files.to_string().into(),
        directories: progress.directories.to_string().into(),
        inaccessible: progress.inaccessible.to_string().into(),
        skipped_links: progress.skipped_links.to_string().into(),
        projects: progress.projects.to_string().into(),
        artifact_candidates: progress.artifact_candidates.to_string().into(),
        elapsed: format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        )
        .into(),
    }
}
