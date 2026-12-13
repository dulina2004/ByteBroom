use std::{cell::RefCell, path::PathBuf, rc::Rc};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{storage::format_bytes, updates::Inventory};

use super::{AppWindow, UpdateRow};

const PAGE_SIZE: usize = 8;

#[derive(Default)]
pub(super) struct UpdateView {
    inventory: Inventory,
    page: usize,
}

impl UpdateView {
    pub(super) fn attach(window: &AppWindow) -> Rc<RefCell<Self>> {
        let view = Rc::new(RefCell::new(Self::default()));
        let (state, ui) = (Rc::clone(&view), window.as_weak());
        window.on_update_turn(move |delta| {
            if let Some(window) = ui.upgrade() {
                let mut view = state.borrow_mut();
                let last = view.page_count().saturating_sub(1);
                view.page = view.page.saturating_add_signed(delta as isize).min(last);
                view.publish(&window);
            }
        });
        view
    }

    pub(super) fn begin(&mut self, window: &AppWindow) {
        *self = Self::default();
        self.publish(window);
        window.set_update_notice("".into());
        window.set_update_summary("Checking known download locations…".into());
        window.set_update_busy(true);
        window.set_update_cancelling(false);
    }

    pub(super) fn finish(&mut self, window: &AppWindow, result: Result<Inventory, String>) {
        window.set_update_busy(false);
        window.set_update_cancelling(false);
        match result {
            Ok(inventory) => self.inventory = inventory,
            Err(error) => {
                window.set_update_summary("Scan failed".into());
                window.set_update_notice(error.into());
                return;
            }
        }
        let inventory = &self.inventory;
        let bytes = inventory
            .packages
            .iter()
            .fold(0_u64, |sum, package| sum.saturating_add(package.bytes));
        let count = inventory.packages.len();
        let summary = if count == 0 {
            if inventory.inspected == 0 || inventory.cancelled || !inventory.incomplete.is_empty() {
                "No packages found in the locations checked so far".into()
            } else {
                "No matching old packages found".into()
            }
        } else if inventory.matched > count {
            format!(
                "Showing the {count} largest of {} matches · {} listed",
                inventory.matched,
                format_bytes(bytes)
            )
        } else {
            let label = if count == 1 { "package" } else { "packages" };
            format!("{count} {label} to review · {}", format_bytes(bytes))
        };
        let mut notes = Vec::new();
        if inventory.cancelled {
            notes.push("Scan cancelled. Showing results found so far.".into());
        }
        if let Some(first) = inventory.incomplete.first() {
            notes.push(format!(
                "{} location checks were incomplete. {first}",
                inventory.incomplete.len()
            ));
        }
        window.set_update_summary(summary.into());
        window.set_update_notice(notes.join("\n").into());
        self.publish(window);
    }

    pub(super) fn path(&self, id: usize) -> Option<PathBuf> {
        self.inventory
            .packages
            .get(id)
            .map(|package| package.path.clone())
    }

    fn page_count(&self) -> usize {
        self.inventory.packages.len().div_ceil(PAGE_SIZE)
    }

    fn publish(&self, window: &AppWindow) {
        let start = self.page * PAGE_SIZE;
        let rows: Vec<_> = self
            .inventory
            .packages
            .iter()
            .enumerate()
            .skip(start)
            .take(PAGE_SIZE)
            .map(|(id, package)| UpdateRow {
                id: id as i32,
                name: package
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref()
                    .into(),
                path: package.path.to_string_lossy().as_ref().into(),
                size: format_bytes(package.bytes).into(),
                age: format!("{} days since last modified", package.age_days).into(),
                evidence: package.evidence.into(),
            })
            .collect();
        window.set_update_rows(ModelRc::new(VecModel::from(rows)));
        let pages = self.page_count();
        window.set_update_page_label(if pages > 1 {
            format!("Page {} of {pages}", self.page + 1).into()
        } else {
            Default::default()
        });
        window.set_update_can_previous(self.page > 0);
        window.set_update_can_next(self.page + 1 < pages);
    }
}
