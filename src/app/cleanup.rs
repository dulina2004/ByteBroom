use std::{cell::RefCell, rc::Rc};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{
    cleanup::{
        Approval, Candidate, Eligibility, ExecutionError, Plan, Registry, Rejection, Report,
        Request, Session,
    },
    storage::format_bytes,
};

use super::{AppWindow, CleanupItem, CleanupSummary};

const PAGE: usize = 12;

#[derive(Default)]
pub(super) struct CleanupView(RefCell<View>);

#[derive(Default)]
struct View {
    session: Session,
    query: String,
    facet: i32,
    page: usize,
    detail: Option<usize>,
    rescan: Option<std::path::PathBuf>,
    direct: bool,
    result_paths: Vec<std::path::PathBuf>,
}

impl CleanupView {
    pub(super) fn attach(window: &AppWindow) -> Rc<Self> {
        let view = Rc::new(Self::default());
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_filter(move |query, facet| {
            if let Some(window) = weak.upgrade() {
                let mut view = state.0.borrow_mut();
                view.query = query.trim().to_lowercase();
                view.facet = facet;
                view.page = 0;
                window.set_cleanup_query(query);
                window.set_cleanup_facet_index(facet);
                view.render_rows(&window);
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_page(move |offset| {
            if let Some(window) = weak.upgrade() {
                let mut view = state.0.borrow_mut();
                view.page = view.page.saturating_add_signed(offset.signum() as isize);
                view.render_rows(&window);
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_inspect(move |index| {
            if let Some(window) = weak.upgrade() {
                let mut view = state.0.borrow_mut();
                view.detail = usize::try_from(index).ok();
                view.render_detail(&window);
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_select(move |source, id, checked| {
            if let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) {
                state.0.borrow_mut().change(&window, |view| {
                    if source.as_str() == view.session.source_key() && !view.session.set_selected(id, checked) {
                        window.set_cleanup_notice(format!("This candidate is unavailable, excluded, or the {}-item selection limit has been reached.", crate::cleanup::SELECTION_LIMIT).into());
                    }
                });
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_exclude(move |source, id| {
            if let (Some(window), Ok(id)) = (weak.upgrade(), usize::try_from(id)) {
                state.0.borrow_mut().change(&window, |state| {
                    if source.as_str() == state.session.source_key() {
                        state.session.exclude(id);
                    }
                });
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_clear(move || {
            if let Some(window) = weak.upgrade() {
                state
                    .0
                    .borrow_mut()
                    .change(&window, |state| state.session.clear());
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_select_page(move || {
            if let Some(window) = weak.upgrade() {
                state.0.borrow_mut().change(&window, |state| {
                    let ids = state
                        .matches()
                        .iter()
                        .skip(state.page * PAGE)
                        .take(PAGE)
                        .map(|item| item.id)
                        .collect::<Vec<_>>();
                    state.session.select_visible(&ids);
                });
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_select_project(move |source, index| {
            if let (Some(window), Ok(index)) = (weak.upgrade(), usize::try_from(index)) {
                state.0.borrow_mut().change(&window, |state| {
                    if source.as_str() != state.session.source_key() {
                        return;
                    }
                    let eligible = state.project_caches(index).collect::<Vec<_>>();
                    state.session.select_visible(&eligible);
                });
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_close_preview(move || {
            if let Some(window) = weak.upgrade() {
                state
                    .0
                    .borrow_mut()
                    .change(&window, |state| state.session.invalidate());
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_begin_confirmation(move |key| {
            if let Some(window) = weak.upgrade()
                && !window.get_cleanup_busy()
            {
                let armed = state
                    .0
                    .borrow_mut()
                    .session
                    .begin_confirmation(key.as_str());
                window.set_cleanup_confirming(armed);
                window.set_cleanup_acknowledged(false);
            }
        });
        let (state, weak) = (Rc::clone(&view), window.as_weak());
        window.on_cleanup_cancel_confirmation(move || {
            state.0.borrow_mut().session.close_confirmation();
            if let Some(window) = weak.upgrade() {
                window.set_cleanup_confirming(false);
                window.set_cleanup_acknowledged(false);
            }
        });
        view.0.borrow_mut().render(window);
        view
    }

    pub(super) fn replace(&self, window: &AppWindow, inventory: Registry) {
        let mut view = self.0.borrow_mut();
        view.session.replace(inventory);
        view.detail = None;
        view.page = 0;
        window.set_cleanup_notice("".into());
        window.set_cleanup_results(ModelRc::default());
        window.set_cleanup_result_title("".into());
        view.rescan = None;
        view.result_paths.clear();
        window.set_cleanup_permission_help(false);
        view.render(window);
    }

    pub(super) fn path(&self, id: usize, result: bool) -> Option<std::path::PathBuf> {
        let view = self.0.borrow();
        if result {
            view.result_paths.get(id).cloned()
        } else {
            view.session
                .registry()
                .candidates
                .get(&id)
                .map(|item| item.path.clone())
        }
    }

    pub(super) fn delete_option(&self, path: &std::path::Path) -> (Option<usize>, &'static str) {
        let view = self.0.borrow();
        let Some(item) = view
            .session
            .registry()
            .candidates
            .values()
            .find(|item| item.path == path)
        else {
            return (
                None,
                "Cleanup requires an eligible artifact from the current scan.",
            );
        };
        if view.session.excluded(item.id) {
            (None, "Excluded from cleanup for this session.")
        } else if item.eligibility.selectable() {
            (Some(item.id), "")
        } else {
            (None, item.eligibility.reason())
        }
    }

    pub(super) fn authorize(
        &self,
        window: &AppWindow,
        key: &str,
        acknowledged: bool,
    ) -> Option<Approval> {
        let mut view = self.0.borrow_mut();
        let approval = view.session.authorize_permanent(key, acknowledged)?;
        window.set_cleanup_progress("Revalidating the approved artifacts…".into());
        window.set_cleanup_results(ModelRc::default());
        window.set_cleanup_result_title("".into());
        view.render_plan(window);
        Some(approval)
    }

    pub(super) fn rescan_path(&self) -> Option<std::path::PathBuf> {
        self.0.borrow().rescan.clone()
    }

    pub(super) fn finish_execution(&self, window: &AppWindow, result: Result<Report, String>) {
        let mut view = self.0.borrow_mut();
        view.session.replace(Registry::default());
        view.detail = None;
        view.render(window);
        match result {
            Ok(report) => {
                view.result_paths = report.rows.iter().map(|row| row.path.clone()).collect();
                window.set_cleanup_permission_help(report.rows.iter().any(|row| {
                    row.outcome
                        .error
                        .is_some_and(ExecutionError::permission_failure)
                }));
                let completed = report
                    .rows
                    .iter()
                    .filter(|row| row.outcome.removed.directory)
                    .count();
                let planned = report.rows.len();
                let title = if report.cancelled {
                    "Cleanup cancelled"
                } else if completed == planned {
                    "Cleanup completed"
                } else {
                    "Cleanup completed with issues"
                };
                let mut summary = format!("{title} · {completed} of {planned} artifacts removed");
                if report.skipped > 0 {
                    summary.push_str(&format!(" · {} skipped at preview", report.skipped));
                }
                window.set_cleanup_result_title(summary.into());
                window.set_cleanup_results(model(
                    report
                        .rows
                        .into_iter()
                        .enumerate()
                        .map(|(index, row)| {
                            let removed = row.outcome.removed;
                            let mut state = match row.outcome.error {
                                None => format!(
                                    "Verified removed · {} files · {} folders · {} logical size",
                                    removed.files,
                                    removed.directories,
                                    format_bytes(removed.bytes)
                                ),
                                Some(error) if removed.files > 0 || removed.directories > 0 => format!(
                                    "Partial or unverified removal · Windows accepted {} file and {} folder removals · {}",
                                    removed.files,
                                    removed.directories,
                                    error.message()
                                ),
                                Some(error) => error.message(),
                            };
                            if let Some((before, after)) = row.outcome.available {
                                let sign = if after > before {
                                    "+"
                                } else if after < before {
                                    "−"
                                } else {
                                    ""
                                };
                                state.push_str(&format!(
                                    " · Observed available-space change {sign}{}",
                                    format_bytes(after.abs_diff(before))
                                ));
                            }
                            CleanupItem {
                                id: index as i32,
                                open: !removed.directory,
                                path: row.path.to_string_lossy().into_owned().into(),
                                state: state.into(),
                                ..CleanupItem::default()
                            }
                        })
                        .collect(),
                ));
                view.rescan = (!report.global).then_some(report.scope);
            }
            Err(error) => {
                window.set_cleanup_result_title(error.into());
            }
        }
        window.set_cleanup_can_rescan(view.rescan.is_some());
    }

    pub(super) fn invalidate(&self, window: &AppWindow) {
        let mut view = self.0.borrow_mut();
        view.session.invalidate();
        view.render_plan(window);
    }

    pub(super) fn request(&self, window: &AppWindow, direct: Option<usize>) -> Option<Request> {
        let mut view = self.0.borrow_mut();
        let request = match direct {
            Some(id) => view.session.request_one(id),
            None => view.session.request(),
        }?;
        view.direct = direct.is_some();
        view.prepare(window);
        Some(request)
    }

    #[cfg(windows)]
    pub(super) fn request_cache(
        &self,
        window: &AppWindow,
        cache: &crate::global_caches::Resource,
    ) -> Option<Request> {
        let mut view = self.0.borrow_mut();
        let request = view.session.request_cache(cache)?;
        view.direct = true;
        view.prepare(window);
        Some(request)
    }

    pub(super) fn finish(&self, window: &AppWindow, result: Result<Plan, String>) {
        let mut view = self.0.borrow_mut();
        match result {
            Ok(plan) => {
                let key = plan.key();
                let permission = plan
                    .rejected()
                    .iter()
                    .any(|(_, error)| *error == Rejection::Permission)
                    || plan.validated().iter().any(|item| {
                        plan.execution_block(item.id)
                            .is_some_and(ExecutionError::permission_failure)
                    });
                if view.session.publish(plan) {
                    window.set_cleanup_permission_help(permission);
                    if view.direct && view.session.begin_confirmation(&key) {
                        window.set_cleanup_confirming(true);
                        window.set_cleanup_acknowledged(false);
                    }
                }
            }
            Err(error) => {
                view.session.invalidate();
                window.set_cleanup_notice(error.into());
            }
        }
        view.render_plan(window);
    }
}

impl View {
    fn prepare(&self, window: &AppWindow) {
        window.set_cleanup_notice("".into());
        window.set_cleanup_permission_help(false);
        window.set_cleanup_progress("Starting metadata validation…".into());
        self.render_plan(window);
    }
    fn project_caches(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        let project = self
            .session
            .registry()
            .candidates
            .get(&id)
            .map(|item| &item.project);
        self.session
            .registry()
            .candidates
            .values()
            .filter_map(move |item| {
                (project == Some(&item.project)
                    && item.eligibility == Eligibility::Eligible
                    && !self.session.selected(item.id)
                    && !self.session.excluded(item.id))
                .then_some(item.id)
            })
    }

    fn change(&mut self, window: &AppWindow, update: impl FnOnce(&mut Self)) {
        if window.get_cleanup_busy() {
            return;
        }
        window.set_cleanup_notice("".into());
        update(self);
        self.render(window);
    }

    fn matches(&self) -> Vec<&Candidate> {
        let mut rows = self
            .session
            .registry()
            .candidates
            .values()
            .map(std::sync::Arc::as_ref)
            .filter(|item| self.query.is_empty() || item.search.contains(&self.query))
            .filter(|item| match self.facet {
                1 => item.eligibility == Eligibility::Eligible,
                2 => item.eligibility == Eligibility::Review,
                3 => !item.eligibility.selectable(),
                4 => self.session.selected(item.id),
                5 => self.session.excluded(item.id),
                _ => true,
            })
            .collect::<Vec<_>>();
        rows.sort_unstable_by(|a, b| {
            b.measurement
                .logical_bytes
                .cmp(&a.measurement.logical_bytes)
                .then_with(|| a.path.cmp(&b.path))
                .then(a.id.cmp(&b.id))
        });
        rows
    }

    fn render(&mut self, window: &AppWindow) {
        let choices = &self.session.registry().candidates;
        let selected = self.session.selection().count();
        let eligible = choices
            .values()
            .filter(|item| item.eligibility.selectable())
            .count();
        let review = self
            .session
            .selection()
            .filter(|item| item.eligibility == Eligibility::Review)
            .count();
        window.set_cleanup_summary(CleanupSummary {
            selected: selected.to_string().into(),
            size: format_bytes(self.session.selected_bytes()).into(),
            eligible: eligible.to_string().into(),
            review: review.to_string().into(),
            unavailable: (choices.len() - eligible).to_string().into(),
        });
        window.set_cleanup_can_preview(selected > 0);
        window.set_cleanup_inventory_ready(!choices.is_empty());
        window.set_cleanup_coverage(if self.session.registry().omitted == 0 {
            "".into()
        } else {
            format!(
                "{} additional records remain in the Artifacts view.",
                self.session.registry().omitted
            )
            .into()
        });
        self.render_rows(window);
        self.render_detail(window);
        self.render_plan(window);
    }

    fn render_rows(&mut self, window: &AppWindow) {
        let rows = self.matches();
        let pages = rows.len().div_ceil(PAGE);
        let page = self.page.min(pages.saturating_sub(1));
        let visible = &rows[(page * PAGE)..rows.len().min((page + 1) * PAGE)];
        let can_select_page = visible.iter().any(|item| {
            item.eligibility == Eligibility::Eligible
                && !self.session.selected(item.id)
                && !self.session.excluded(item.id)
        });
        let visible = visible
            .iter()
            .map(|item| project(item, &self.session))
            .collect();
        window.set_cleanup_matches(format!("{} matching candidates", rows.len()).into());
        self.page = page;
        window.set_cleanup_rows(model(visible));
        window.set_cleanup_can_select_page(can_select_page);
        window.set_cleanup_page_label(if pages == 0 {
            "".into()
        } else {
            format!("{} / {pages}", page + 1).into()
        });
        window.set_cleanup_previous(page > 0);
        window.set_cleanup_next(page + 1 < pages);
    }

    fn render_detail(&self, window: &AppWindow) {
        let mut detail = self
            .detail
            .and_then(|id| self.session.registry().candidates.get(&id))
            .map(|item| project(item, &self.session))
            .unwrap_or_default();
        detail.project_caches = self
            .detail
            .is_some_and(|id| self.project_caches(id).next().is_some());
        window.set_cleanup_detail(detail);
    }

    fn render_plan(&self, window: &AppWindow) {
        let Some(plan) = self.session.plan() else {
            window.set_cleanup_confirming(false);
            window.set_cleanup_acknowledged(false);
            window.set_cleanup_can_execute(false);
            window.set_cleanup_plan_key("".into());
            window.set_cleanup_preview_ready(false);
            window.set_cleanup_plan_rows(ModelRc::default());
            window.set_cleanup_plan_count(0);
            return;
        };
        window.set_cleanup_plan_key(plan.key().into());
        window.set_cleanup_can_execute(plan.can_execute());
        let ready = plan.ready().count();
        let skipped = plan.validated().len() + plan.rejected().len() - ready;
        let bytes = plan
            .ready()
            .map(|item| item.measurement.logical_bytes)
            .fold(0, u64::saturating_add);
        let elapsed = plan.created().elapsed().unwrap_or_default().as_secs_f32();
        window.set_cleanup_plan_title(if plan.cancelled() {
            "Preview cancelled".into()
        } else {
            "Dry-run preview".into()
        });
        let drives = plan
            .ready()
            .filter_map(|item| {
                use std::path::{Component, Prefix};
                match item.path.components().next() {
                    Some(Component::Prefix(prefix)) => match prefix.kind() {
                        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                            Some(format!("{}:", char::from(letter.to_ascii_uppercase())))
                        }
                        _ => None,
                    },
                    _ => None,
                }
            })
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        let volume = if drives.is_empty() {
            "No approved volumes"
        } else {
            drives.as_str()
        };
        window.set_cleanup_plan_summary(format!("{ready} ready to delete · {skipped} skipped · {} logical size · {volume} · policy {} · {elapsed:.1} s",
            format_bytes(bytes), crate::cleanup::POLICY_VERSION).into());
        window.set_cleanup_plan_rows(model(
            plan.ready()
                .chain(
                    plan.validated()
                        .iter()
                        .filter(|item| plan.execution_block(item.id).is_some()),
                )
                .map(|item| {
                    let mut row = project(item, &self.session);
                    row.approved = plan.execution_block(item.id).is_none();
                    row.state = plan.execution_block(item.id).map_or_else(
                        || "Ready to delete".into(),
                        |error| format!("Skipped · {}", error.message()).into(),
                    );
                    row
                })
                .chain(plan.rejected().iter().map(|(item, reason)| {
                    let mut row = project(item, &self.session);
                    row.state = format!("Skipped · {}", reason.label()).into();
                    row
                }))
                .collect(),
        ));
        window.set_cleanup_plan_count(i32::try_from(ready).unwrap_or(i32::MAX));
        window.set_cleanup_preview_ready(true);
    }
}

fn project(item: &Candidate, state: &Session) -> CleanupItem {
    CleanupItem {
        source: state.source_key().into(),
        id: item.id as i32,
        name: item.name.as_str().into(),
        path: item.path.to_string_lossy().as_ref().into(),
        owner: item.project.to_string_lossy().as_ref().into(),
        category: format!("{} · {} · {}", item.ecosystem, item.category, item.risk).into(),
        size: format_bytes(item.measurement.logical_bytes).into(),
        evidence: format!("{} · {}", item.evidence, item.artifact_evidence).into(),
        description: item.description.into(),
        regeneration: item.regeneration.into(),
        warning: item.warning.into(),
        state: if state.excluded(item.id) {
            "Excluded this session".into()
        } else {
            item.eligibility.reason().into()
        },
        selectable: item.eligibility.selectable(),
        approved: false,
        selected: state.selected(item.id),
        project_caches: false,
        excluded: state.excluded(item.id),
        open: true,
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items)).into()
}
