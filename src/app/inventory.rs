use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::{
    analysis,
    cleanup::{ManualPlan, manual_file_name},
    inventory::{self, Control, Entry, Mode, PAGE, Progress, Query, Settings, Store, View},
    storage::format_bytes,
    windows_desktop::{self, ExplorerAction},
};

use super::{
    AnalysisTile, AppWindow, Deep, InventoryAction, InventoryDrive, InventoryRow, Theme,
    folder_picker, scan::ScanController,
};

struct FirstLoad {
    settings: Settings,
    view: View,
}

enum Reply {
    Initial(Result<FirstLoad, String>),
    View(Result<View, String>),
    Folder(Result<Option<PathBuf>, String>),
    Done(Result<String, String>),
    Settings(Result<Settings, String>, &'static str),
    ManualPlan(Result<ManualPlan, String>),
}

pub(super) struct Controller {
    store: Store,
    legacy: Rc<ScanController>,
    sender: Sender<Reply>,
    replies: Receiver<Reply>,
    state: RefCell<State>,
    timer: Timer,
}

#[derive(Default)]
struct State {
    letters: BTreeSet<String>,
    custom: Option<PathBuf>,
    settings: Settings,
    query: Query,
    parent: Option<Entry>,
    rows: Vec<Entry>,
    selected: Option<usize>,
    loaded: Option<i64>,
    querying: bool,
    refresh_pending: bool,
    scan: Option<ScanJob>,
    cart: Vec<((i64, i64), PathBuf)>,
    plan: Option<ManualPlan>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Scan,
    Duplicates(i64),
    Removal,
}

struct ScanJob {
    handle: JoinHandle<Result<String, String>>,
    progress: Arc<Mutex<Progress>>,
    control: Arc<Control>,
    kind: Work,
    last_activity: std::cell::Cell<(u64, u64, &'static str, Instant)>,
}

impl ScanJob {
    fn cancel(&self) {
        if matches!(self.kind, Work::Duplicates(_)) {
            super::scan::cancel_worker(&self.control.stop, &self.handle);
        } else {
            // The scan coordinator interrupts its readers. Let SQLite finish
            // the current write so it can commit a consistent cancelled scan.
            self.control.stop.cancel();
        }
    }
}

impl Controller {
    pub(super) fn attach(window: &AppWindow, legacy: Rc<ScanController>) -> Option<Rc<Self>> {
        let deep = window.global::<Deep>();
        deep.set_available(true);
        let store = match Store::local() {
            Ok(store) => store,
            Err(error) => {
                deep.set_notice(error.to_string().into());
                return None;
            }
        };
        let (sender, replies) = mpsc::channel();
        let controller = Rc::new(Self {
            store,
            legacy,
            sender,
            replies,
            state: RefCell::default(),
            timer: Timer::default(),
        });

        let (this, ui) = (Rc::clone(&controller), window.as_weak());
        deep.on_action(move |action, index| {
            if let Some(window) = ui.upgrade() {
                this.action(&window, action, index);
            }
        });
        let (this, ui) = (Rc::clone(&controller), window.as_weak());
        deep.on_set_drive(move |index, checked| {
            if let Some(window) = ui.upgrade()
                && let Some(drive) = window.get_drives().row_data(index as usize)
            {
                let mut state = this.state.borrow_mut();
                if checked {
                    state.letters.insert(drive.letter.to_string());
                } else {
                    state.letters.remove(drive.letter.as_str());
                }
            }
        });
        let (this, ui) = (Rc::clone(&controller), window.as_weak());
        deep.on_query(move |mode, sort, text| {
            if let Some(window) = ui.upgrade() {
                let mut state = this.state.borrow_mut();
                state.query.mode = Mode::from_index(mode);
                state.query.order = sort;
                state.query.filter = text.into();
                state.query.offset = 0;
                deep_mode(&window, mode, sort);
                drop(state);
                this.request(&window);
            }
        });
        let (this, ui) = (Rc::clone(&controller), window.as_weak());
        window.on_inventory_drives_refreshed(move || {
            if let Some(window) = ui.upgrade() {
                this.render_drives(&window);
            }
        });
        let (this, ui) = (Rc::downgrade(&controller), window.as_weak());
        controller
            .timer
            .start(TimerMode::Repeated, Duration::from_millis(150), move || {
                if let (Some(this), Some(window)) = (this.upgrade(), ui.upgrade()) {
                    this.poll(&window);
                }
            });
        deep.set_busy(true);
        deep.set_loading(true);
        controller.spawn(window, |store| {
            Reply::Initial(
                (|| {
                    let settings = store.settings()?;
                    let view = store.view(&Query::default())?;
                    Ok(FirstLoad { settings, view })
                })()
                .map_err(error_message),
            )
        });
        Some(controller)
    }

    fn spawn(&self, window: &AppWindow, work: impl FnOnce(Store) -> Reply + Send + 'static) {
        let (store, send) = (self.store.clone(), self.sender.clone());
        if let Err(error) = thread::Builder::new()
            .name("storage-inventory-io".into())
            .spawn(move || {
                let _ = send.send(work(store));
            })
        {
            let deep = window.global::<Deep>();
            deep.set_notice(error.to_string().into());
            deep.set_busy(self.state.borrow().scan.is_some());
            deep.set_loading(false);
            self.state.borrow_mut().querying = false;
        }
    }

    fn render_drives(&self, window: &AppWindow) {
        let state = self.state.borrow();
        window.global::<Deep>().set_drives(model(
            window
                .get_drives()
                .iter()
                .map(|d| InventoryDrive {
                    label: if d.scan_supported {
                        format!(
                            "{} {} · {} · {} free",
                            d.letter, d.name, d.filesystem, d.free
                        )
                        .into()
                    } else {
                        format!("{} {} · local scan unavailable", d.letter, d.name).into()
                    },
                    checked: d.scan_supported && state.letters.contains(d.letter.as_str()),
                    supported: d.scan_supported,
                })
                .collect(),
        ));
    }

    fn request(&self, window: &AppWindow) {
        let mut state = self.state.borrow_mut();
        state.selected = None;
        if state.querying {
            state.refresh_pending = true;
            return;
        }
        state.querying = true;
        let query = state.query.clone();
        drop(state);
        let deep = window.global::<Deep>();
        deep.set_loading(true);
        self.render_selection(window);
        self.spawn(window, move |store| {
            Reply::View(store.view(&query).map_err(error_message))
        });
    }

    fn render_view(&self, window: &AppWindow, view: View) {
        let deep = window.global::<Deep>();
        let mut state = self.state.borrow_mut();
        state.parent = view.parent;
        state.loaded = view.session;
        state.selected = None;
        if state.query.mode == Mode::Folder
            && state.query.session.is_none()
            && state.query.parent.is_none()
        {
            deep.set_last_scan(
                view.summary
                    .lines()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into(),
            );
        }
        deep.set_fast_snapshot(view.fast);
        deep.set_summary(view.summary.into());
        deep.set_location(state.parent.as_ref().map_or_else(
            || "Scan locations".into(),
            |entry| entry.path.to_string_lossy().as_ref().into(),
        ));
        deep.set_can_up(state.parent.is_some());
        deep.set_more(view.more);
        deep.set_previous(state.query.offset != 0);
        deep.set_page(format!("Page {}", state.query.offset / PAGE + 1).into());
        state.rows = view.rows;
        deep.set_rows(model(
            state
                .rows
                .iter()
                .map(|entry| InventoryRow {
                    name: entry.name.as_str().into(),
                    category: entry.category.as_str().into(),
                    allocated: format_bytes(entry.allocated).into(),
                    logical: format_bytes(entry.logical).into(),
                    folder: entry.directory,
                })
                .collect(),
        ));
        let tiles = analysis::layout(
            state.rows.iter().enumerate().map(|(i, e)| (i, e.allocated)),
            usize::MAX,
            720.0,
            160.0,
        );
        deep.set_tiles(model(
            tiles
                .into_iter()
                .filter_map(|t| {
                    let row = state.rows.get(t.id)?;
                    Some(AnalysisTile {
                        id: t.id as i32,
                        name: row.name.as_str().into(),
                        size: format_bytes(row.allocated).into(),
                        tone: (t.id % 4) as i32,
                        left: t.x as f32,
                        top: t.y as f32,
                        wide: t.width as f32,
                        tall: t.height as f32,
                        label: t.label,
                    })
                })
                .collect(),
        ));
        drop(state);
        self.render_selection(window);
    }

    fn render_selection(&self, window: &AppWindow) {
        let state = self.state.borrow();
        let deep = window.global::<Deep>();
        let entry = state.selected.and_then(|index| state.rows.get(index));
        let snapshot = state.query.mode == Mode::History;
        let is_path = entry.is_some_and(|e| !e.path.as_os_str().is_empty());
        deep.set_selected(state.selected.map_or(-1, |index| index as i32));
        deep.set_is_path(is_path);
        deep.set_can_enter(entry.is_some_and(|e| snapshot || e.directory));
        deep.set_can_rescan(is_path);
        deep.set_can_project(entry.is_some_and(|e| e.category == "Developer artifact"));
        deep.set_can_add(
            !deep.get_fast_snapshot()
                && entry.is_some_and(|e| {
                    state.loaded.is_some()
                        && !e.directory
                        && e.status.is_empty()
                        && manual_file_name(&e.path)
                })
                && state.query.mode != Mode::Duplicates,
        );
        deep.set_details(entry.map_or_else(Default::default, |entry| {
            describe(entry, state.parent.as_ref()).into()
        }));
    }

    fn render_cart(&self, window: &AppWindow) {
        let state = self.state.borrow();
        let deep = window.global::<Deep>();
        deep.set_cart(model(
            state
                .cart
                .iter()
                .map(|(_, path)| path.to_string_lossy().as_ref().into())
                .collect(),
        ));
        deep.set_acknowledged(false);
        deep.set_plan_ready(state.plan.is_some());
        deep.set_plan_summary(state.plan.as_ref().map_or_else(Default::default, |plan| {
            plan.targets()
                .map(|(path, bytes)| {
                    format!("{} · {} allocated", path.display(), format_bytes(bytes))
                })
                .collect::<Vec<_>>()
                .join("\n")
                .into()
        }));
    }

    fn poll(&self, window: &AppWindow) {
        let deep = window.global::<Deep>();
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                Reply::Initial(result) => {
                    deep.set_busy(false);
                    deep.set_loading(false);
                    match result {
                        Ok(first) => {
                            self.render_settings(window, first.settings);
                            self.render_view(window, first.view);
                        }
                        Err(error) => deep.set_notice(error.into()),
                    }
                }
                Reply::View(result) => {
                    let mut state = self.state.borrow_mut();
                    state.querying = false;
                    let pending = std::mem::take(&mut state.refresh_pending);
                    drop(state);
                    if pending {
                        self.request(window);
                    } else {
                        deep.set_loading(false);
                        match result {
                            Ok(view) => self.render_view(window, view),
                            Err(error) => deep.set_notice(error.into()),
                        }
                    }
                }
                Reply::Folder(result) => {
                    deep.set_busy(false);
                    match result {
                        Ok(Some(path)) => {
                            deep.set_scope(
                                format!("Custom scan location · {}", path.display()).into(),
                            );
                            self.state.borrow_mut().custom = Some(path);
                        }
                        Ok(None) => (),
                        Err(error) => deep.set_notice(error.into()),
                    }
                }
                Reply::Settings(result, notice) => {
                    deep.set_busy(false);
                    match result {
                        Ok(settings) => {
                            self.render_settings(window, settings);
                            deep.set_notice(notice.into());
                            self.request(window);
                        }
                        Err(error) => deep.set_notice(error.into()),
                    }
                }
                Reply::Done(result) => {
                    deep.set_busy(false);
                    match result {
                        Ok(message) => deep.set_notice(message.into()),
                        Err(error) => deep.set_notice(error.into()),
                    }
                    self.request(window);
                }
                Reply::ManualPlan(result) => {
                    deep.set_busy(false);
                    match result {
                        Ok(plan) => self.state.borrow_mut().plan = Some(plan),
                        Err(error) => deep.set_notice(error.into()),
                    }
                    self.render_cart(window);
                }
            }
        }
        if deep.get_close_pending() && !deep.get_busy() {
            let _ = window.hide();
            return;
        }
        let mut state = self.state.borrow_mut();
        let Some(job) = state.scan.as_ref() else {
            return;
        };
        if job.handle.is_finished() {
            let job = state.scan.take().unwrap();
            let outcome = job
                .handle
                .join()
                .unwrap_or_else(|_| Err("The inventory worker stopped unexpectedly.".into()));
            let mode = match job.kind {
                Work::Scan => {
                    state.query = Query::default();
                    state.plan = None;
                    0
                }
                Work::Duplicates(session) => {
                    state.query = Query {
                        session: Some(session),
                        mode: Mode::Duplicates,
                        ..Query::default()
                    };
                    10
                }
                Work::Removal => {
                    state.query = Query {
                        mode: Mode::CleanupHistory,
                        ..Query::default()
                    };
                    if outcome.is_ok() {
                        state.cart.clear();
                    }
                    super::refresh_drives(window);
                    11
                }
            };
            drop(state);
            deep.set_busy(false);
            deep.set_working(false);
            deep.set_paused(false);
            deep.set_hashing(false);
            deep.set_progress("".into());
            deep_mode(window, mode, 0);
            deep.set_filter("".into());
            deep.set_notice(match outcome {
                Ok(message) => message.into(),
                Err(error) => error.into(),
            });
            if deep.get_close_pending() {
                let _ = window.hide();
                return;
            }
            self.render_cart(window);
            self.request(window);
        } else if let Ok(progress) = job.progress.lock()
            && progress.session != 0
        {
            if matches!(job.kind, Work::Duplicates(_)) {
                deep.set_progress(
                    format!(
                        "Duplicate search · {} successful checks · {} skipped or failed · {}s\n{}",
                        progress.files,
                        progress.errors,
                        progress.elapsed.as_secs(),
                        progress.path.display()
                    )
                    .into(),
                );
            } else {
                let (count, backlog, stage, time) = job.last_activity.get();
                let processed = progress.files + progress.directories;
                let paused = deep.get_paused();
                let cancelling = job.control.stop.is_cancelled();
                let mut hint = "";
                if processed != count
                    || progress.backlog != backlog
                    || progress.stage != stage
                    || paused
                {
                    job.last_activity.set((
                        processed,
                        progress.backlog,
                        progress.stage,
                        Instant::now(),
                    ));
                } else if time.elapsed().as_secs() >= 8 && !cancelling {
                    hint = "\nNo recent progress. Check disk activity or cancel and retry a smaller folder.";
                }
                let activity = if paused {
                    "Paused"
                } else if cancelling {
                    "Cancelling"
                } else {
                    progress.stage
                };
                let backend = if progress.workers > 0 {
                    let rate = progress.files as f64 / progress.elapsed.as_secs_f64().max(0.01);
                    format!(
                        "NtQueryDirectoryFile · {} readers · {} pending batches · {rate:.0} files/s",
                        progress.workers, progress.queued
                    )
                } else if progress.stage.contains("USN") {
                    "NTFS".into()
                } else {
                    "SQLite".into()
                };
                let message = format!(
                    "{activity} · {backend}\n{} files · {} folders · {} logical · {} attributed · {} errors · {} directories pending analysis · {}s\n{}{hint}",
                    progress.files,
                    progress.directories,
                    format_bytes(progress.logical),
                    format_bytes(progress.allocated),
                    progress.errors,
                    progress.backlog,
                    progress.elapsed.as_secs(),
                    progress.path.display()
                );
                drop(progress);
                if deep.get_progress().as_str() != message {
                    deep.set_progress(message.into());
                }
            }
        }
    }

    fn render_settings(&self, window: &AppWindow, settings: Settings) {
        let deep = window.global::<Deep>();
        deep.set_retain(settings.retain.to_string().into());
        deep.set_large(settings.large_mib.to_string().into());
        deep.set_dark(settings.dark);
        window.global::<Theme>().set_dark(settings.dark);
        deep.set_exclusions(
            settings
                .exclusions
                .iter()
                .map(|e| e.to_string_lossy())
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
        );
        self.state.borrow_mut().letters = settings
            .default_roots
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.state.borrow_mut().settings = settings;
        self.render_drives(window);
    }

    fn begin(&self, window: &AppWindow, roots: Vec<PathBuf>, fast: bool) {
        if self.legacy.busy() || window.get_file_action_busy() || window.global::<Deep>().get_busy()
        {
            return;
        }
        let deep = window.global::<Deep>();
        if roots.is_empty() {
            deep.set_notice("Select at least one local drive or choose a folder.".into());
            return;
        }
        self.start_work(window, Work::Scan, move |store, control, report| {
            let mut options=control.clone(); options.fast=fast;
            inventory::scan(store, roots, &options, report)
                .map(|_| if control.stop.is_cancelled() {"Scan cancelled. Partial results saved.".into()} else {"Scan saved. Open Scan coverage to inspect access failures, reparse points and exclusions.".into()})
                .map_err(error_message)
        });
    }

    fn start_work(
        &self,
        window: &AppWindow,
        kind: Work,
        work: impl FnOnce(&Store, &Control, &mut dyn FnMut(Progress)) -> Result<String, String>
        + Send
        + 'static,
    ) {
        let deep = window.global::<Deep>();
        let control = Arc::new(Control::default());
        let progress = Arc::new(Mutex::new(Progress::default()));
        let (worker_control, worker_progress, store) = (
            Arc::clone(&control),
            Arc::clone(&progress),
            self.store.clone(),
        );
        match thread::Builder::new()
            .name("deep-scan".into())
            .spawn(move || {
                work(&store, &worker_control, &mut |latest| {
                    if let Ok(mut progress) = worker_progress.lock() {
                        *progress = latest;
                    }
                })
            }) {
            Ok(handle) => {
                self.state.borrow_mut().scan = Some(ScanJob {
                    handle,
                    progress,
                    control,
                    kind,
                    last_activity: std::cell::Cell::new((0, 0, "", Instant::now())),
                });
                deep.set_notice("".into());
                deep.set_busy(true);
                deep.set_working(true);
                deep.set_hashing(kind != Work::Scan);
                deep.set_progress(
                    match kind {
                        Work::Scan => "Opening selected locations…",
                        Work::Duplicates(_) => "Finding same-size files…",
                        Work::Removal => "Applying the approved cleanup plan…",
                    }
                    .into(),
                );
            }
            Err(error) => deep.set_notice(error.to_string().into()),
        }
    }

    fn action(&self, window: &AppWindow, action: InventoryAction, index: i32) {
        use InventoryAction::*;
        let deep = window.global::<Deep>();
        let mut state = self.state.borrow_mut();
        match action {
            Refresh | Up | Roots | Previous | Next | Enter => {
                match action {
                    Refresh
                        if let Some(job) = state.scan.as_ref()
                            && job.kind == Work::Scan =>
                    {
                        let live = job
                            .progress
                            .lock()
                            .ok()
                            .map(|p| p.session)
                            .filter(|id| *id > 0);
                        if live != state.query.session {
                            state.query = Query {
                                session: live,
                                ..Query::default()
                            };
                            deep_mode(window, 0, 0);
                            deep.set_filter("".into());
                        }
                    }
                    Up => {
                        state.query.parent = state.parent.as_ref().and_then(|e| e.parent);
                        state.query.offset = 0;
                    }
                    Roots => {
                        state.query = Query {
                            session: state.scan.as_ref().and_then(|_| state.loaded),
                            ..Default::default()
                        };
                        deep_mode(window, 0, 0);
                        deep.set_filter("".into());
                    }
                    Previous => state.query.offset = state.query.offset.saturating_sub(PAGE),
                    Next => state.query.offset = state.query.offset.saturating_add(PAGE),
                    Enter => {
                        let Some(entry) = state.selected.and_then(|i| state.rows.get(i)).cloned()
                        else {
                            return;
                        };
                        state.query = if state.query.mode == Mode::History {
                            Query {
                                session: Some(entry.id),
                                ..Query::default()
                            }
                        } else if entry.directory {
                            Query {
                                session: state.loaded,
                                parent: Some(entry.id),
                                ..Query::default()
                            }
                        } else {
                            return;
                        };
                        deep_mode(window, 0, 0);
                        deep.set_filter("".into());
                    }
                    _ => (),
                }
                drop(state);
                self.request(window);
            }
            Select => {
                if state.querying {
                    return;
                }
                state.selected = usize::try_from(index)
                    .ok()
                    .filter(|&i| i < state.rows.len());
                drop(state);
                self.render_selection(window);
            }
            Pause | Cancel => {
                if let Some(job) = &state.scan {
                    if action == Cancel {
                        job.cancel();
                    } else if job.kind == Work::Scan {
                        let paused = !job
                            .control
                            .pause
                            .fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                        deep.set_paused(paused);
                    }
                }
            }
            _ if deep.get_busy() => (),
            All => {
                let letters: BTreeSet<_> = window
                    .get_drives()
                    .iter()
                    .filter(|d| d.scan_supported)
                    .map(|d| d.letter.to_string())
                    .collect();
                state.letters = letters;
                drop(state);
                self.render_drives(window);
            }
            Choose => {
                if self.legacy.busy() {
                    return;
                }
                if let Ok(owner) = folder_picker::owner(window) {
                    deep.set_busy(true);
                    drop(state);
                    self.spawn(window, move |_| Reply::Folder(folder_picker::choose(owner)));
                }
            }
            SystemSettings => {
                let Ok(owner) = folder_picker::owner(window) else {
                    return;
                };
                deep.set_busy(true);
                drop(state);
                self.spawn(window, move |_| {
                    Reply::Done(
                        windows_desktop::storage_settings(owner)
                            .map(|()| "Opened Windows Storage settings.".into())
                            .map_err(windows_desktop::error_message),
                    )
                });
            }
            Analyze => {
                if deep.get_busy() || self.legacy.busy() || window.get_file_action_busy() {
                    return;
                }
                let Some(session) = state.loaded else {
                    return;
                };
                drop(state);
                self.start_work(window, Work::Scan, move |store, control, report| {
                    inventory::analyze_snapshot(store, session, control, report)
                        .map(|()| {
                            if control.stop.is_cancelled() {
                                "Analysis cancelled. Fast snapshot retained.".into()
                            } else {
                                "Snapshot analyzed. Filesystem measurement date unchanged.".into()
                            }
                        })
                        .map_err(error_message)
                });
            }
            Start => {
                let mut roots: Vec<_> = window
                    .get_drives()
                    .iter()
                    .filter(|drive| {
                        drive.scan_supported && state.letters.contains(drive.letter.as_str())
                    })
                    .map(|drive| PathBuf::from(format!("{}\\", drive.letter)))
                    .collect();
                roots.extend(state.custom.take());
                deep.set_scope("".into());
                drop(state);
                self.begin(window, roots, index == 1);
            }
            Open | Copy | Exclude | Rescan | Project | Duplicates => {
                let Some(entry) = state
                    .selected
                    .and_then(|i| state.rows.get(i))
                    .filter(|e| !e.path.as_os_str().is_empty())
                    .cloned()
                else {
                    return;
                };
                let loaded = state.loaded;
                drop(state);
                match action {
                    Rescan => self.begin(
                        window,
                        if entry.directory {
                            vec![entry.path]
                        } else {
                            entry.path.parent().map(PathBuf::from).into_iter().collect()
                        },
                        false,
                    ),
                    Project => {
                        if entry.category == "Developer artifact"
                            && let Some(project) = entry.path.parent()
                        {
                            window.invoke_show_project_scan();
                            self.legacy.start(window, project.to_path_buf());
                        }
                    }
                    Duplicates => {
                        if entry.directory
                            && !self.legacy.busy()
                            && let Some(session) = loaded
                        {
                            self.start_work(
                                window,
                                Work::Duplicates(session),
                                move |store, control, report| {
                                    inventory::find_duplicates(
                                        store, session, entry, control, report,
                                    )
                                    .map_err(error_message)
                                },
                            );
                        }
                    }
                    Exclude => {
                        deep.set_busy(true);
                        self.spawn(window, move |store| {
                            Reply::Settings(
                                store
                                    .exclude(&entry.path)
                                    .and_then(|()| store.settings())
                                    .map_err(error_message),
                                "Exclusion saved for future deep scans.",
                            )
                        });
                    }
                    Open | Copy => {
                        let Ok(owner) = folder_picker::owner(window) else {
                            return;
                        };
                        deep.set_busy(true);
                        self.spawn(window, move |_| {
                            Reply::Done(
                                if action == Open {
                                    windows_desktop::explorer(
                                        owner,
                                        &entry.path,
                                        if entry.directory {
                                            ExplorerAction::Open
                                        } else {
                                            ExplorerAction::Reveal
                                        },
                                    )
                                    .map(str::to_owned)
                                } else {
                                    windows_desktop::copy_path(owner, &entry.path)
                                        .map(|()| "Path copied.".into())
                                }
                                .map_err(windows_desktop::error_message),
                            )
                        });
                    }
                    _ => (),
                }
            }
            AddToCart | RemoveFromCart | DiscardPlan => {
                match action {
                    AddToCart => {
                        let Some(session) = state.loaded else {
                            return;
                        };
                        let Some(e) = state.selected.and_then(|i| state.rows.get(i)).filter(|e| {
                            !e.directory && e.status.is_empty() && manual_file_name(&e.path)
                        }) else {
                            return;
                        };
                        let item = ((session, e.id), e.path.clone());
                        if state.cart.len() >= 32 {
                            deep.set_notice(
                                "The file cart holds up to 32 targets per plan.".into(),
                            );
                            return;
                        }
                        if state.cart.iter().any(|(_, path)| *path == item.1) {
                            return;
                        }
                        state.cart.push(item);
                    }
                    RemoveFromCart if (0..state.cart.len() as i32).contains(&index) => {
                        state.cart.remove(index as usize);
                    }
                    _ => (),
                }
                state.plan = None;
                drop(state);
                self.render_cart(window);
            }
            PrepareCart | ExecuteCart => {
                if self.legacy.busy() || window.get_file_action_busy() || state.cart.is_empty() {
                    return;
                }
                let ids: Vec<_> = state.cart.iter().map(|(key, _)| *key).collect();
                if action == PrepareCart {
                    state.plan = None;
                    drop(state);
                    self.render_cart(window);
                    deep.set_busy(true);
                    self.spawn(window, move |store| {
                        Reply::ManualPlan(
                            store
                                .eligible_files(&ids)
                                .map_err(error_message)
                                .and_then(ManualPlan::preview),
                        )
                    });
                } else if deep.get_acknowledged()
                    && let Some(approval) = state.plan.take().and_then(|plan| plan.authorize(true))
                {
                    drop(state);
                    self.render_cart(window);
                    self.start_work(window, Work::Removal, move |store, control, _| {
                        let _reservation = store.scan_lock().map_err(error_message)?;
                        store.eligible_files(&ids).map_err(error_message)?;
                        let started = Instant::now();
                        let report = approval.execute(&control.stop);
                        let saved = store.record_cleanup(&report, started.elapsed());
                        let removed: u64 = report.rows.iter().map(|row| row.outcome.removed.files).sum();
                        let issues = report.rows.iter().filter(|row| row.outcome.error.is_some()).count();
                        let mut summary = format!("{removed} files verified removed · {issues} failed or skipped. Rescan affected locations for current inventory.");
                        if let Err(error) = saved {
                            summary.push_str(&format!(" Cleanup history could not be saved: {error}"));
                        }
                        Ok(summary)
                    });
                }
            }
            Save | ClearExclusions | ClearHistory => {
                let (Ok(retain), Ok(large_mib)) = (
                    deep.get_retain().parse::<u32>(),
                    deep.get_large().parse::<u32>(),
                ) else {
                    deep.set_notice(
                        "Enter whole numbers for retention and the size threshold.".into(),
                    );
                    return;
                };
                let settings = Settings {
                    retain,
                    large_mib,
                    dark: deep.get_dark(),
                    default_roots: state.letters.iter().cloned().collect::<Vec<_>>().join(" "),
                    ..state.settings.clone()
                };
                if action == ClearHistory {
                    state.query = Query::default();
                    deep_mode(window, 0, 0);
                }
                drop(state);
                deep.set_busy(true);
                self.spawn(window, move |store| match action {
                    Save => Reply::Settings(
                        store
                            .save_settings(&settings)
                            .and_then(|()| store.settings())
                            .map_err(error_message),
                        "Inventory settings saved.",
                    ),
                    ClearExclusions => Reply::Settings(
                        store
                            .clear_exclusions()
                            .and_then(|()| store.settings())
                            .map_err(error_message),
                        "Inventory exclusions cleared.",
                    ),
                    _ => Reply::Done(
                        store
                            .clear_history()
                            .map(|()| "Scan history cleared.".into())
                            .map_err(error_message),
                    ),
                });
            }
        }
    }

    pub(super) fn shutdown(&self) {
        self.timer.stop();
        if let Some(job) = self.state.borrow_mut().scan.take() {
            job.cancel();
            let _ = job.handle.join();
        }
    }
}

fn deep_mode(window: &AppWindow, mode: i32, sort: i32) {
    let deep = window.global::<Deep>();
    deep.set_mode(mode);
    deep.set_order(sort);
}

fn describe(entry: &Entry, parent: Option<&Entry>) -> String {
    let mut detail = format!(
        "{} · {} logical · {} attributed allocation",
        entry.category,
        format_bytes(entry.logical),
        format_bytes(entry.allocated)
    );
    if let Some(parent) = parent.filter(|p| p.allocated > 0 && Some(p.id) == entry.parent) {
        detail.push_str(&format!(
            " · {:.1}% of parent allocation",
            100.0 * entry.allocated as f64 / parent.allocated as f64
        ));
    }
    if entry.directory {
        detail.push_str(&format!(
            " · {} files · {} subdirectories",
            entry.files, entry.directories
        ));
    } else if entry.path.as_os_str().is_empty() && entry.files > 0 {
        detail.push_str(&format!(" · {} files", entry.files));
    }
    if !entry.path.as_os_str().is_empty() {
        detail.push_str(&format!("\n{}", entry.path.display()));
    }
    if !entry.modified.is_empty() {
        detail.push_str(&format!("\nModified {} UTC", entry.modified));
    }
    if entry.attributes & 2 != 0 {
        detail.push_str(" · Hidden");
    }
    if entry.attributes & 4 != 0 {
        detail.push_str(" · System");
    }
    if !entry.evidence.is_empty() {
        detail.push_str(&format!("\n{}", entry.evidence));
    }
    let review = match entry.category.as_str() {
        "Cache investigation" | "Temporary data" | "Logs" => {
            "Contextual evidence · Review required"
        }
        "Potential leftover" => "Historical ownership evidence · Review required",
        "Developer artifact" => "Project marker evidence · Inspect before rebuilding",
        "Protected system" => "Protected · Use supported Windows cleanup",
        "Unknown" => "Insufficient classification evidence",
        _ => "",
    };
    if !review.is_empty() {
        detail.push_str(&format!("\n{review}"));
    }
    if !entry.status.is_empty() {
        detail.push_str(&format!("\nCoverage: {}", entry.status));
    }
    detail
}

fn error_message(error: Box<dyn std::error::Error + Send + Sync>) -> String {
    error.to_string()
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(rows)).into()
}
