mod execution;
mod policy;
#[cfg(windows)]
mod removal;
pub(crate) use execution::{Approval, ExecutionError, RemovalOutcome, Removed, Report, execute};
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub(crate) use policy::tracked;
#[cfg(windows)]
pub(crate) use removal::{IndexedFile, ManualPlan, manual_file_name};

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

#[cfg(windows)]
use crate::global_caches::{Kind, Resource, Source, Status, Tool};
use crate::{
    detectors::{Confidence, Measurement, Review},
    scanner::{Cancellation, ScanOutcome, ScanResult, ScopeIdentity},
};

use self::policy::Rule;

#[cfg(windows)]
pub(crate) const IDENTITY_LIMIT: usize = 1024;
const CANDIDATE_LIMIT: usize = 1024;
pub(crate) const SELECTION_LIMIT: usize = 64;
pub(crate) const POLICY_VERSION: u32 = 5;

#[cfg(windows)]
pub(crate) fn cache_cleanup_reason(cache: &Resource) -> Option<&'static str> {
    global_cache_candidate(cache).err()
}

#[cfg(windows)]
fn global_cache_candidate(cache: &Resource) -> Result<(Rule, ScopeIdentity), &'static str> {
    let rule = match (cache.tool, cache.kind) {
        (Tool::Npm, Kind::Cache) => Rule::NpmDownload,
        (Tool::Arduino, Kind::Cache) => Rule::ArduinoDownload,
        _ => return Err("ByteBroom can measure this location for review."),
    };
    if cache.source != Source::Default
        || cache.confidence != Confidence::High
        || !rule.global_path(&cache.path)
    {
        return Err("Permanent deletion requires the documented default download cache location.");
    }
    if cache.status != Status::Measured
        || cache.skipped_links != 0
        || !cache.measured.is_some_and(|size| size.inaccessible == 0)
    {
        return Err("Measure the complete cache without inaccessible or linked entries first.");
    }
    if rule == Rule::ArduinoDownload && cache.measured.is_some_and(|size| size.files == 0) {
        return Err("The download cache has no files to remove.");
    }
    let identity = cache
        .scope_identity()
        .filter(|id| rule.global_path(&id.2))
        .ok_or("Windows could not verify the cache identity.")?;
    Ok((rule, identity))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Eligibility {
    Eligible,
    Review,
    Protected,
    Unsupported,
    Incomplete,
    ScanIncomplete,
    IdentityMissing,
}

impl Eligibility {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Eligible => "Eligible for cleanup preview",
            Self::Review => "Add this artifact individually to review its removal",
            Self::Protected => "Protected path or resource",
            Self::Unsupported => "Outside the preview allowlist",
            Self::Incomplete => {
                "Windows could not read part of this folder. Close the tool using it and scan the project again."
            }
            Self::ScanIncomplete => "The scan did not finish. Scan the project again.",
            Self::IdentityMissing => {
                "The folder could not be verified in this scan. Scan the project folder directly."
            }
        }
    }

    pub(crate) fn selectable(self) -> bool {
        matches!(self, Self::Eligible | Self::Review)
    }
}

#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub(crate) struct Candidate {
    pub(crate) id: usize,
    pub(crate) path: PathBuf,
    pub(crate) project: PathBuf,
    pub(crate) name: String,
    pub(crate) ecosystem: &'static str,
    pub(crate) category: &'static str,
    pub(crate) risk: &'static str,
    pub(crate) eligibility: Eligibility,
    pub(crate) measurement: Measurement,
    pub(crate) evidence: &'static str,
    pub(crate) artifact_evidence: &'static str,
    pub(crate) description: &'static str,
    pub(crate) regeneration: &'static str,
    pub(crate) warning: &'static str,
    rule: Option<Rule>,
    identity: Option<ScopeIdentity>,
    project_identity: Option<ScopeIdentity>,
    pub(crate) search: String,
}

#[derive(Clone, Debug)]
struct Scope {
    path: PathBuf,
    identity: Option<ScopeIdentity>,
    global: bool,
}

#[derive(Default)]
pub(crate) struct Registry {
    scope: Option<Arc<Scope>>,
    pub(crate) candidates: BTreeMap<usize, Arc<Candidate>>,
    pub(crate) omitted: usize,
}

impl Registry {
    pub(crate) fn from_scan(scan: &mut ScanResult) -> Self {
        let identities = std::mem::take(&mut scan.cleanup_identities);
        let complete = matches!(scan.outcome, ScanOutcome::Completed);
        let scope_verified = scan
            .identity
            .as_ref()
            .is_some_and(|identity| identity.1 != [0; 16]);
        let scope = Arc::new(Scope {
            path: scan.root.clone(),
            identity: scan.identity.clone(),
            global: false,
        });
        let mut candidates = BTreeMap::new();
        let mut omitted = 0;
        // Results retain scan IDs even where the preview inventory reaches its cap.
        for artifact in &scan.developer.artifacts {
            let Some(project) = scan.developer.projects.get(artifact.project.0) else {
                continue;
            };
            if candidates.len() == CANDIDATE_LIMIT {
                omitted += 1;
                continue;
            }
            let target = identities.get(&artifact.path);
            let owner = identities.get(&project.root);
            let rule = policy::rule(artifact);
            let eligibility = if policy::protected_path(&artifact.path)
                || target.is_some_and(|id| policy::protected_path(&id.2))
                || !policy::strict_child(&artifact.path, &project.root)
                || !artifact.path.starts_with(&scan.root)
                || !project.root.starts_with(&scan.root)
                || matches!(artifact.category, crate::detectors::Category::Environment)
            {
                Eligibility::Protected
            } else if rule.is_none() {
                Eligibility::Unsupported
            } else if !complete {
                Eligibility::ScanIncomplete
            } else if !artifact.measured_completely {
                Eligibility::Incomplete
            } else if !scope_verified || target.is_none() || owner.is_none() {
                Eligibility::IdentityMissing
            } else if artifact.review != Review::Cache || artifact.confidence != Confidence::High {
                Eligibility::Review
            } else {
                Eligibility::Eligible
            };
            let candidate = Candidate {
                id: artifact.id.0,
                name: artifact.name().into_owned(),
                path: artifact.path.clone(),
                project: project.root.clone(),
                ecosystem: artifact.ecosystem.label(),
                category: artifact.category.label(),
                risk: artifact.review.label(),
                eligibility,
                measurement: artifact.measurement,
                evidence: artifact.evidence.project_marker,
                artifact_evidence: artifact.evidence.artifact_marker,
                description: artifact.description,
                regeneration: artifact.regeneration,
                warning: artifact.warning,
                rule,
                identity: target.cloned(),
                project_identity: owner.cloned(),
                search: format!(
                    "{} {} {} {} {}",
                    artifact.path.to_string_lossy(),
                    project.root.to_string_lossy(),
                    artifact.ecosystem.label(),
                    artifact.category.label(),
                    artifact.review.label()
                )
                .to_lowercase(),
            };
            candidates.insert(candidate.id, Arc::new(candidate));
        }
        Self {
            candidates,
            scope: Some(scope),
            omitted,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlanId {
    session: u64,
    scan: u64,
    revision: u64,
}

pub(crate) struct Request {
    id: PlanId,
    scope: Arc<Scope>,
    candidates: Vec<Arc<Candidate>>,
    excluded: Vec<Arc<Candidate>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    Scope,
    Changed,
    Protected,
    Reparse,
    Inaccessible,
    Permission,
    InUse,
    Missing,
    Evidence,
    Overlap,
    Excluded,
    Limit,
    Cancelled,
    #[cfg(not(windows))]
    Unsupported,
}

impl Rejection {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Scope => "Target falls outside the verified local scan or project",
            Self::Changed => "Identity or measured contents changed. Scan again",
            Self::Protected => "Protected or unexpected content was found",
            Self::Reparse => "Link, reparse point, or offline object encountered",
            Self::Inaccessible => "Windows could not validate all metadata",
            Self::Permission => "Windows denied access to this folder",
            Self::InUse => {
                "A file or folder is in use. Close the relevant tool and make a new preview"
            }
            Self::Missing => "Target or required project directory is missing",
            Self::Evidence => "Required project, tool, or generated-output evidence is missing",
            Self::Overlap => "Overlaps another selected target",
            Self::Excluded => "Overlaps an excluded target",
            Self::Limit => "The validation depth or work limit was reached",
            Self::Cancelled => "Validation cancelled",
            #[cfg(not(windows))]
            Self::Unsupported => "Cleanup preview is unavailable on this platform",
        }
    }
}

pub(crate) struct Plan {
    id: PlanId,
    scope: Arc<Scope>,
    created: SystemTime,
    validated: Vec<Arc<Candidate>>,
    rejected: Vec<(Arc<Candidate>, Rejection)>,
    cancelled: bool,
    blocks: BTreeMap<usize, ExecutionError>,
    #[cfg(windows)]
    manifests: BTreeMap<usize, removal::Manifest>,
}

impl Plan {
    pub(crate) fn key(&self) -> String {
        format!("{}-{}-{}", self.id.session, self.id.scan, self.id.revision)
    }

    pub(crate) fn can_execute(&self) -> bool {
        !self.cancelled && self.ready().next().is_some()
    }

    pub(crate) fn ready(&self) -> impl Iterator<Item = &Arc<Candidate>> {
        self.validated
            .iter()
            .filter(|item| self.execution_block(item.id).is_none())
    }

    pub(crate) fn execution_block(&self, id: usize) -> Option<ExecutionError> {
        self.blocks.get(&id).copied().or_else(|| {
            #[cfg(windows)]
            if self.manifests.contains_key(&id) {
                return None;
            }
            Some(ExecutionError::Unsupported)
        })
    }
    pub(crate) fn created(&self) -> SystemTime {
        self.created
    }
    pub(crate) fn validated(&self) -> &[Arc<Candidate>] {
        &self.validated
    }
    pub(crate) fn rejected(&self) -> &[(Arc<Candidate>, Rejection)] {
        &self.rejected
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled
    }
}

pub(crate) struct Session {
    id: u64,
    registry: Registry,
    selected: BTreeSet<usize>,
    excluded: BTreeSet<usize>,
    scan: u64,
    revision: u64,
    active: Option<PlanId>,
    confirming: Option<PlanId>,
    plan: Option<Plan>,
}

impl Default for Session {
    fn default() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            registry: Registry::default(),
            selected: BTreeSet::new(),
            excluded: BTreeSet::new(),
            scan: 0,
            revision: 0,
            active: None,
            confirming: None,
            plan: None,
        }
    }
}

impl Session {
    pub(crate) fn replace(&mut self, registry: Registry) {
        self.scan = self.scan.wrapping_add(1);
        self.registry = registry;
        self.selected.clear();
        self.excluded.clear();
        self.invalidate();
    }

    pub(crate) fn registry(&self) -> &Registry {
        &self.registry
    }

    pub(crate) fn source_key(&self) -> String {
        format!("{}-{}", self.id, self.scan)
    }
    pub(crate) fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }
    pub(crate) fn selected(&self, id: usize) -> bool {
        self.selected.contains(&id)
    }
    pub(crate) fn excluded(&self, id: usize) -> bool {
        self.excluded.contains(&id)
    }
    pub(crate) fn selection(&self) -> impl Iterator<Item = &Candidate> {
        self.selected
            .iter()
            .filter_map(|id| self.registry.candidates.get(id).map(Arc::as_ref))
    }

    pub(crate) fn selected_bytes(&self) -> u64 {
        let mut ordered: Vec<_> = self.selection().collect();
        ordered.sort_unstable_by_key(|item| (item.path.components().count(), item.id));
        let mut distinct = Vec::new();
        for item in ordered {
            if !distinct.iter().any(|&root| overlaps(item, root)) {
                distinct.push(item);
            }
        }
        distinct
            .into_iter()
            .map(|item| item.measurement.logical_bytes)
            .fold(0, u64::saturating_add)
    }

    pub(crate) fn set_selected(&mut self, id: usize, selected: bool) -> bool {
        if selected
            && (self.selected.len() == SELECTION_LIMIT
                || self.excluded(id)
                || !self
                    .registry
                    .candidates
                    .get(&id)
                    .is_some_and(|candidate| candidate.eligibility.selectable()))
        {
            return false;
        }
        if if selected {
            self.selected.insert(id)
        } else {
            self.selected.remove(&id)
        } {
            self.invalidate();
        }
        true
    }

    pub(crate) fn select_visible(&mut self, ids: &[usize]) {
        for &id in ids {
            if self
                .registry
                .candidates
                .get(&id)
                .is_some_and(|item| item.eligibility == Eligibility::Eligible)
            {
                self.set_selected(id, true);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.selected.clear();
        self.invalidate();
    }

    pub(crate) fn exclude(&mut self, id: usize) {
        if !self
            .registry
            .candidates
            .get(&id)
            .is_some_and(|item| item.eligibility.selectable())
        {
            return;
        }
        if !self.excluded.remove(&id) {
            self.excluded.insert(id);
            self.selected.remove(&id);
        }
        self.invalidate();
    }

    pub(crate) fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.active = None;
        self.confirming = None;
        self.plan = None;
    }

    pub(crate) fn request(&mut self) -> Option<Request> {
        if self.selected.is_empty() {
            return None;
        }
        let candidates = self
            .selected
            .iter()
            .map(|id| Arc::clone(&self.registry.candidates[id]))
            .collect();
        self.make_request(candidates)
    }

    pub(crate) fn request_one(&mut self, id: usize) -> Option<Request> {
        let item = self.registry.candidates.get(&id)?;
        if self.excluded(id) || !item.eligibility.selectable() {
            return None;
        }
        self.make_request(vec![Arc::clone(item)])
    }

    fn make_request(&mut self, candidates: Vec<Arc<Candidate>>) -> Option<Request> {
        let scope = self.registry.scope.clone()?;
        Some(self.request_in_scope(scope, candidates))
    }

    #[cfg(windows)]
    pub(crate) fn request_cache(&mut self, cache: &Resource) -> Option<Request> {
        let (rule, identity) = global_cache_candidate(cache).ok()?;
        let parent = cache.path.parent()?.to_owned();
        let scope = Arc::new(Scope {
            path: parent.clone(),
            identity: None,
            global: true,
        });
        let (mut warning, regeneration) = cache.effects();
        let (evidence, artifact_evidence) = if rule == Rule::ArduinoDownload {
            warning = "Finish board and library installations and close Arduino IDE or CLI before deleting this cache. Future installs may download the archives again.";
            (
                "Default Arduino download location",
                "Arduino index and staged archive layout",
            )
        } else {
            (
                "Documented npm location",
                "Expected content-addressed downloads and index",
            )
        };
        let candidate = Arc::new(Candidate {
            id: cache.id,
            path: cache.path.clone(),
            project: parent,
            name: name(&cache.path).into(),
            ecosystem: cache.tool.name(),
            category: cache.kind.label(),
            risk: cache.risk(),
            eligibility: Eligibility::Review,
            measurement: cache.measured?,
            evidence,
            artifact_evidence,
            description: cache.description,
            regeneration,
            warning,
            rule: Some(rule),
            identity: Some(identity),
            project_identity: None,
            search: String::new(),
        });
        Some(self.request_in_scope(scope, vec![candidate]))
    }

    fn request_in_scope(&mut self, scope: Arc<Scope>, candidates: Vec<Arc<Candidate>>) -> Request {
        self.invalidate();
        let id = PlanId {
            session: self.id,
            scan: self.scan,
            revision: self.revision,
        };
        self.active = Some(id);
        Request {
            id,
            scope,
            candidates,
            excluded: self
                .excluded
                .iter()
                .map(|id| Arc::clone(&self.registry.candidates[id]))
                .collect(),
        }
    }

    pub(crate) fn publish(&mut self, plan: Plan) -> bool {
        if self.active != Some(plan.id) {
            return false;
        }
        self.active = None;
        self.plan = Some(plan);
        true
    }

    pub(crate) fn begin_confirmation(&mut self, key: &str) -> bool {
        self.confirming = self
            .plan
            .as_ref()
            .filter(|plan| plan.key() == key && plan.can_execute())
            .map(|plan| plan.id);
        self.confirming.is_some()
    }

    pub(crate) fn close_confirmation(&mut self) {
        self.confirming = None;
    }
}

pub(crate) fn preview(
    request: Request,
    stop: &Cancellation,
    progress: impl FnMut(usize, usize),
) -> Plan {
    #[cfg(windows)]
    {
        let mut request = request;
        let prepared = if request.scope.global {
            windows::scope_identity(&request.scope.path, stop).map(|identity| {
                Arc::make_mut(&mut request.scope).identity = Some(identity);
            })
        } else {
            Ok(())
        };
        let mut blocks = BTreeMap::new();
        let mut manifests = BTreeMap::new();
        let mut remaining = removal::MAX_PLAN_ENTRIES;
        let mut plan = build(request, stop, progress, |scope, item, stop| {
            prepared?;
            validate(scope, item, stop)?;
            let count = item
                .measurement
                .files
                .saturating_add(item.measurement.directories);
            let snapshot = if count > remaining {
                Err(ExecutionError::PlanLimit)
            } else {
                removal::snapshot(scope, item, stop)
            };
            match snapshot {
                Ok(manifest) => {
                    remaining -= count;
                    manifests.insert(item.id, manifest);
                }
                Err(error) => {
                    blocks.insert(item.id, error);
                }
            }
            Ok(())
        });
        plan.blocks = blocks;
        plan.manifests = manifests;
        plan
    }
    #[cfg(not(windows))]
    build(request, stop, progress, validate)
}

fn build(
    mut request: Request,
    stop: &Cancellation,
    mut progress: impl FnMut(usize, usize),
    mut validate: impl FnMut(&Scope, &Candidate, &Cancellation) -> Result<(), Rejection>,
) -> Plan {
    let mut plan = Plan {
        id: request.id,
        scope: Arc::clone(&request.scope),
        created: SystemTime::now(),
        validated: Vec::new(),
        rejected: Vec::new(),
        cancelled: false,
        blocks: BTreeMap::new(),
        #[cfg(windows)]
        manifests: BTreeMap::new(),
    };
    request.candidates.sort_unstable_by(|a, b| {
        a.path
            .components()
            .count()
            .cmp(&b.path.components().count())
            .then(a.id.cmp(&b.id))
    });
    let total = request.candidates.len();
    for (index, item) in request.candidates.into_iter().enumerate() {
        progress(index, total);
        let result = if stop.is_cancelled() {
            Err(Rejection::Cancelled)
        } else if request
            .excluded
            .iter()
            .any(|excluded| overlaps(&item, excluded))
        {
            Err(Rejection::Excluded)
        } else if plan
            .validated
            .iter()
            .any(|validated| overlaps(&item, validated))
        {
            Err(Rejection::Overlap)
        } else {
            validate(&request.scope, &item, stop)
        };
        match if stop.is_cancelled() {
            Err(Rejection::Cancelled)
        } else {
            result
        } {
            Ok(()) => plan.validated.push(item),
            Err(error) => plan.rejected.push((item, error)),
        }
    }
    progress(total, total);
    plan.cancelled = stop.is_cancelled();
    plan
}

fn overlaps(a: &Candidate, b: &Candidate) -> bool {
    match (&a.identity, &b.identity) {
        (Some(a), Some(b)) if a.0 == b.0 => {
            a.1 == b.1 || a.2.starts_with(&b.2) || b.2.starts_with(&a.2)
        }
        _ => a.path.starts_with(&b.path) || b.path.starts_with(&a.path),
    }
}

fn validate(scope: &Scope, candidate: &Candidate, stop: &Cancellation) -> Result<(), Rejection> {
    if !candidate.eligibility.selectable() {
        return Err(Rejection::Protected);
    }
    #[cfg(windows)]
    return windows::validate(scope, candidate, stop);
    #[cfg(not(windows))]
    {
        let _ = (scope, stop);
        Err(Rejection::Unsupported)
    }
}

pub(crate) fn name(path: &Path) -> &str {
    path.file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("")
}
