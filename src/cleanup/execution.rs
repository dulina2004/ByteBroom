use crate::scanner::Cancellation;
use std::{io, path::PathBuf, sync::Arc};

use super::{Candidate, Plan, Rejection, Scope, Session};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionError {
    Unsupported,
    Scope,
    Changed,
    UnsafeEntry,
    Filesystem,
    Limit,
    PlanLimit,
    Cancelled,
    Unverified,
    Validation(Rejection),
    Windows(i32),
}

impl ExecutionError {
    #[cfg(windows)]
    pub(super) fn os(error: io::Error) -> Self {
        Self::Windows(error.raw_os_error().unwrap_or(13))
    }

    pub(crate) fn message(self) -> String {
        match self {
            Self::Unsupported => "This artifact or platform does not support permanent deletion.".into(),
            Self::Scope => "The artifact is outside the verified project or scan scope.".into(),
            Self::Changed => {
                "The artifact or its contents changed. Rescan and review a new preview.".into()
            }
            Self::UnsafeEntry => {
                "The artifact contains a protected, linked, read-only, or otherwise unsupported entry."
                    .into()
            }
            Self::Filesystem => "Permanent deletion requires a direct local NTFS volume.".into(),
            Self::Limit => {
                "The artifact exceeds the cleanup limit of 32,768 entries or 128 levels, or its path is too deep.".into()
            }
            Self::PlanLimit => "This selection exceeds 65,536 total entries. Select fewer artifacts and preview again.".into(),
            Self::Cancelled => "Cancelled before completing this target.".into(),
            Self::Unverified => {
                "Windows accepted removal, but the target's absence could not be verified.".into()
            }
            Self::Validation(reason) => reason.label().into(),
            Self::Windows(5) => "Windows denied access. Check your permissions and review a new cleanup plan.".into(),
            Self::Windows(19) => "Windows reports that this volume is write-protected.".into(),
            Self::Windows(740) => "Windows requires an elevated process for this operation.".into(),
            Self::Windows(code @ (32 | 33)) => format!(
                "Windows reports a file in use (error {code}). Close the relevant tool and make a new preview."
            ),
            Self::Windows(code) => format!(
                "Windows error {code}: {}",
                io::Error::from_raw_os_error(code)
            ),
        }
    }

    pub(crate) fn permission_failure(self) -> bool {
        matches!(
            self,
            Self::Windows(5 | 740) | Self::Validation(Rejection::Permission)
        )
    }
}

/// A permanent-removal capability owning one exact, consumed preview.
pub(crate) struct Approval {
    plan: Plan,
    scope: Arc<Scope>,
}

impl Session {
    pub(crate) fn authorize_permanent(
        &mut self,
        key: &str,
        acknowledged: bool,
    ) -> Option<Approval> {
        let plan = self.plan.as_ref()?;
        if !acknowledged
            || self.confirming != Some(plan.id)
            || plan.key() != key
            || !plan.can_execute()
        {
            return None;
        }
        let scope = Arc::clone(&plan.scope);
        let plan = self.plan.take()?;
        self.invalidate();
        Some(Approval { plan, scope })
    }
}

#[derive(Default)]
pub(crate) struct Removed {
    pub(crate) files: u64,
    pub(crate) directories: u64,
    pub(crate) bytes: u64,
    pub(crate) directory: bool,
}

pub(crate) struct RemovalOutcome {
    pub(crate) removed: Removed,
    pub(crate) error: Option<ExecutionError>,
    pub(crate) available: Option<(u64, u64)>,
}

pub(crate) struct ResultRow {
    pub(crate) path: PathBuf,
    pub(crate) outcome: RemovalOutcome,
}

pub(crate) struct Report {
    pub(crate) rows: Vec<ResultRow>,
    pub(crate) skipped: usize,
    pub(crate) cancelled: bool,
    pub(crate) scope: PathBuf,
    pub(crate) global: bool,
}

pub(crate) fn execute(
    approval: Approval,
    stop: &Cancellation,
    mut progress: impl FnMut(usize, usize, &Candidate, u64),
) -> Report {
    let Approval { plan, scope } = approval;
    let mut rows = Vec::new();
    let total = plan.ready().count();
    let skipped = plan.validated.len() + plan.rejected.len() - total;
    for (index, item) in plan.ready().enumerate() {
        progress(index, total, item, 0);
        let outcome = if stop.is_cancelled() {
            RemovalOutcome {
                removed: Removed::default(),
                error: Some(ExecutionError::Cancelled),
                available: None,
            }
        } else {
            #[cfg(windows)]
            {
                match plan.manifests.get(&item.id) {
                    Some(manifest) => {
                        super::removal::execute(&scope, item, manifest, stop, |files| {
                            progress(index, total, item, files);
                        })
                    }
                    None => RemovalOutcome {
                        removed: Removed::default(),
                        error: Some(ExecutionError::Unsupported),
                        available: None,
                    },
                }
            }
            #[cfg(not(windows))]
            RemovalOutcome {
                removed: Removed::default(),
                error: Some(ExecutionError::Unsupported),
                available: None,
            }
        };
        rows.push(ResultRow {
            path: item.path.clone(),
            outcome,
        });
    }
    Report {
        rows,
        skipped,
        cancelled: stop.is_cancelled(),
        scope: scope.path.clone(),
        global: scope.global,
    }
}
