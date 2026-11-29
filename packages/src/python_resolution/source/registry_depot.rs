//! Resolve-mode coordination of genuine registry, lock and metadata owners.
//!
//! The prepared result retains the original declarations and exact observed
//! files. It is neither a closed graph nor permission to publish or install.
//! Strict locked-graph replay is a separate operation, not a one-candidate solve.

#[path = "registry_depot/active_policy.rs"]
mod active_policy;
#[path = "built.rs"]
mod built;
pub(in crate::packages::python_resolution::source) use built::BuiltRegistryWheel as ReplayedBuiltRegistryWheel;
pub(in crate::packages::python_resolution::source) use built::PublishedRegistryWheel as ReplayedPublishedRegistryWheel;
use built::{BuiltRegistryWheel, PublishedRegistryWheel, RetainedBuiltRegistryWheel};

use super::*;
pub(crate) mod closed;
pub(crate) mod conda_metadata;
mod held_wheel;
use futures_util::{FutureExt, future::BoxFuture};
use std::collections::BTreeMap;
use std::time::Instant;
#[cfg(test)]
pub(crate) use tests::project_fixture::ProjectRegistryFixture;

use crate::packages::python_resolution::candidate_policy::{
    CachedCandidateUniverse, CandidatePolicy, CandidatePolicyLimits, CandidatePolicyUsage,
    PolicyNotice, Prereleases, Yanked, classify_candidate_universe,
    order_fresh_candidates_with_usage, prefer_candidate_priorities,
};
use crate::packages::python_resolution::lock_model::{ContentPin, LockModelLimits};
use crate::packages::python_resolution::lock_session::{
    BoundPythonLock, FilePinLookup, ResolutionIntent,
};
use crate::packages::python_resolution::marker_truth::ExtraTruthLimits;
use crate::packages::python_resolution::metadata_input::checked_metadata_context;
use crate::packages::python_resolution::metadata_input::{
    DependencyConstraint, MetadataInputError, MetadataInputLimits, PythonCompatibility,
    compile_metadata_input,
};
use crate::packages::python_wheel::{WheelLimits, WheelManifest};
use pakro_index::SupportedWheelTags;
use pakro_index::python_markers::{
    MarkerSemantics, PythonMarkerEnvironment, PythonMarkerLimits, PythonMarkerScope,
    evaluate_python_marker,
};
use pakro_index::python_metadata::{PythonDependencyMetadataFacts, PythonMetadataLimits};
use pakro_index::python_requirements::{
    PythonRequirementLimits, PythonRequirementSyntax, parse_python_requirement,
};
use pakro_index::python_source::{PythonSourcePolicy, ordered_python_source_indices};
use pakro_resolver::python_native::policy::{NativePolicyLimits, solve_step_with_policy};
use pakro_resolver::python_native::{
    CandidateKey, CandidateMetadata, CandidateRejection, CandidateVersion, Dependency, ExtraTruth,
    MetadataDepot, NativePlan, NativeSolveLimits, Requirement, RequirementConstraint, SolveStep,
    solve_step,
};

use super::caller_deadline::{
    acquire_fresh_registry_file_at_deadline, fetch_registry_project_at_deadline,
};
use super::fresh::wheel::sidecar::{
    CheckedFreshWheel, FreshSidecarError, SidecarLimits, verify_advertised_core_metadata,
};
use super::fresh::wheel::{FreshMetadataState, FreshWheelError, route_fresh_metadata};
use super::fresh::{FreshPinError, FreshPinnedArtifact, selected_file_ref};
use super::replay::metadata::{
    LockedMetadataError, LockedMetadataState, LockedWheelCandidate, route_locked_metadata,
};
use super::replay::{
    LockedRegistryArtifact, LockedReplayContext, LockedReplayError,
    acquire_selected_existing_registry_file,
};

pub(crate) type RegistryDepotResult<T> = Result<T, RegistryDepotError>;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum RegistryDepotError {
    #[error("registry coordination is not implemented")]
    NotImplemented,
    #[error("registry coordination limits must be positive")]
    InvalidLimits,
    #[error("registry coordination budget exceeded: {0}")]
    Limit(String),
    #[error("registry coordination deadline expired")]
    Deadline,
    #[error("registry coordination configuration is inconsistent")]
    InvalidConfiguration,
    #[error("invalid Python requirement declaration: {0}")]
    InvalidRoot(String),
    #[error("a root marker cannot be evaluated in its explicit scope")]
    RootMarker,
    #[error("the actual project lock is no longer current")]
    Revoked,
    #[error("registry project acquisition failed for {package}: {source}")]
    Project {
        package: String,
        #[source]
        source: SourceResolutionError,
    },
    #[error("registry candidate policy failed: {0}")]
    CandidatePolicy(String),
    #[error("registry file acquisition failed for {file}: {source}")]
    FreshAcquisition {
        file: String,
        #[source]
        source: FreshPinError,
    },
    #[error("registry wheel inspection failed for {file}: {source}")]
    FreshWheel {
        file: String,
        #[source]
        source: FreshWheelError,
    },
    #[error("registry advertised metadata verification failed for {file}: {source}")]
    Sidecar {
        file: String,
        #[source]
        source: FreshSidecarError,
    },
    #[error("registry locked file acquisition failed for {file}: {source}")]
    LockedAcquisition {
        file: String,
        #[source]
        source: LockedReplayError,
    },
    #[error("registry locked wheel inspection failed for {file}: {source}")]
    LockedWheel {
        file: String,
        #[source]
        source: LockedMetadataError,
    },
    #[error("registry dependency metadata compilation failed for {package}: {source}")]
    MetadataInput {
        package: String,
        #[source]
        source: MetadataInputError,
    },
    #[error("registry source build preparation or output verification failed: {0}")]
    Build(String),
    #[error("native Python constraints have no solution: {0}")]
    NoSolution(String),
    #[error("registry candidate identity is inconsistent")]
    IdentityMismatch,
}

pub(crate) use crate::packages::python_resolution::root_scopes::OwnedRootMarkerScope as RegistryRootScope;

struct RegistryEnvironment {
    os_name: String,
    sys_platform: String,
    platform_release: String,
    platform_system: String,
    platform_version: String,
    platform_machine: String,
    platform_python_implementation: String,
    python_version: String,
    python_full_version: String,
    implementation_name: String,
    implementation_version: String,
}
impl RegistryEnvironment {
    fn from_checked(value: PythonMarkerEnvironment<'_>) -> Self {
        Self {
            os_name: value.os_name.to_owned(),
            sys_platform: value.sys_platform.to_owned(),
            platform_release: value.platform_release.to_owned(),
            platform_system: value.platform_system.to_owned(),
            platform_version: value.platform_version.to_owned(),
            platform_machine: value.platform_machine.to_owned(),
            platform_python_implementation: value.platform_python_implementation.to_owned(),
            python_version: value.python_version.to_owned(),
            python_full_version: value.python_full_version.to_owned(),
            implementation_name: value.implementation_name.to_owned(),
            implementation_version: value.implementation_version.to_owned(),
        }
    }
    fn view(&self) -> PythonMarkerEnvironment<'_> {
        PythonMarkerEnvironment {
            os_name: &self.os_name,
            sys_platform: &self.sys_platform,
            platform_release: &self.platform_release,
            platform_system: &self.platform_system,
            platform_version: &self.platform_version,
            platform_machine: &self.platform_machine,
            platform_python_implementation: &self.platform_python_implementation,
            python_version: &self.python_version,
            python_full_version: &self.python_full_version,
            implementation_name: &self.implementation_name,
            implementation_version: &self.implementation_version,
        }
    }
}

/// Sessions are fixed for the attempt; callers cannot replace authentication
/// or routing after an immutable project observation has issued local keys.
pub(crate) struct RegistryEndpoint<'a> {
    pub(crate) project: PythonSourceSession<'a>,
    pub(crate) file: SourceFileSession<'a>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RegistryDepotLimits {
    pub(crate) max_roots: usize,
    pub(crate) max_projects: usize,
    pub(crate) max_candidates: usize,
    pub(crate) max_metadata: usize,
    pub(crate) max_steps: usize,
    pub(crate) max_retained_bytes: u64,
    pub(crate) max_utf8_bytes: usize,
    pub(crate) requirements: PythonRequirementLimits,
    pub(crate) markers: PythonMarkerLimits,
    pub(crate) project: SimpleClientLimits,
    pub(crate) source: SourceObservationLimits,
    pub(crate) lock: LockModelLimits,
    pub(crate) wheel: WheelLimits,
    pub(crate) metadata: PythonMetadataLimits,
    pub(crate) input: MetadataInputLimits,
    pub(crate) truth: ExtraTruthLimits,
    pub(crate) solver: NativeSolveLimits,
    pub(crate) candidates: CandidatePolicyLimits,
    pub(crate) policy: NativePolicyLimits,
}
impl Default for RegistryDepotLimits {
    fn default() -> Self {
        Self {
            max_roots: 4096,
            max_projects: 4096,
            max_candidates: 65536,
            max_metadata: 8192,
            max_steps: 131072,
            max_retained_bytes: 64 * 1024 * 1024 * 1024,
            max_utf8_bytes: 64 * 1024 * 1024,
            requirements: Default::default(),
            markers: Default::default(),
            project: Default::default(),
            source: Default::default(),
            lock: Default::default(),
            wheel: Default::default(),
            metadata: Default::default(),
            input: Default::default(),
            truth: Default::default(),
            solver: Default::default(),
            candidates: Default::default(),
            policy: Default::default(),
        }
    }
}
impl RegistryDepotLimits {
    fn validate(self) -> RegistryDepotResult<()> {
        if [
            self.max_roots,
            self.max_projects,
            self.max_candidates,
            self.max_metadata,
            self.max_steps,
            self.max_utf8_bytes,
            self.requirements.max_input_bytes,
            self.requirements.max_requested_extras,
            self.requirements.max_syntax_tokens,
            self.requirements.max_marker_comparisons,
            self.candidates.max_files,
            self.candidates.max_constraints,
            self.candidates.max_supported_tags,
            self.candidates.max_field_bytes,
            self.candidates.max_total_utf8_bytes,
            self.candidates.max_work_units,
            self.input.max_dependencies,
            self.input.max_retained_utf8_bytes,
            self.input.max_total_truth_states,
            self.input.max_total_evaluation_nodes,
            self.truth.max_relevant_extras,
            self.truth.max_truth_states,
            self.truth.max_total_evaluation_nodes,
            self.truth.max_name_bytes,
            self.solver.max_projects,
            self.solver.max_candidates,
            self.solver.max_dependencies,
            self.solver.max_field_bytes,
            self.solver.max_total_utf8_bytes,
            self.solver.max_solver_calls,
            self.solver.max_extras_per_requirement,
            self.solver.max_truth_extras,
            self.solver.max_total_extra_references,
            self.solver.max_total_guard_states,
            self.solver.max_truth_work,
        ]
        .contains(&0)
            || self.max_retained_bytes == 0
        {
            return Err(RegistryDepotError::InvalidLimits);
        }
        self.markers
            .validate()
            .map_err(|_| RegistryDepotError::InvalidLimits)?;
        self.requirements
            .marker
            .validate()
            .map_err(|_| RegistryDepotError::InvalidLimits)?;
        self.lock
            .validate()
            .map_err(|_| RegistryDepotError::InvalidLimits)?;
        self.policy
            .validate()
            .map_err(|_| RegistryDepotError::InvalidLimits)?;
        self.project
            .validate()
            .map_err(|_| RegistryDepotError::InvalidLimits)?;
        self.source
            .validate()
            .map_err(|_| RegistryDepotError::InvalidLimits)?;
        super::wheel_metadata::validate_limits(self.wheel, self.metadata)
            .map_err(|_| RegistryDepotError::InvalidLimits)
    }
}

pub(crate) struct RegistryProgressTracker {
    report: std::sync::Arc<dyn pakro_util::progress::SingleReport>,
    indices: std::sync::atomic::AtomicUsize,
    files: std::sync::atomic::AtomicUsize,
    bytes: std::sync::atomic::AtomicU64,
}

impl RegistryProgressTracker {
    pub(crate) fn new(report: std::sync::Arc<dyn pakro_util::progress::SingleReport>) -> Self {
        Self {
            report,
            indices: std::sync::atomic::AtomicUsize::new(0),
            files: std::sync::atomic::AtomicUsize::new(0),
            bytes: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub(crate) fn downloaded_bytes(&self) -> u64 {
        self.bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn status_prefix(&self) -> String {
        let indices = self.indices.load(std::sync::atomic::Ordering::Relaxed);
        let files = self.files.load(std::sync::atomic::Ordering::Relaxed);
        let bytes = self.bytes.load(std::sync::atomic::Ordering::Relaxed);
        if files == 0 {
            format!("resolving ({indices} indices)")
        } else {
            format!(
                "resolving ({indices} indices, {files} wheels, {})",
                format_byte_size(bytes)
            )
        }
    }

    fn fetching_index(&self, name: &str) {
        self.indices
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.report
            .set_message(format!("{} index {name}", self.status_prefix()));
    }

    fn downloading_file(&self, filename: &str) {
        self.report
            .set_message(format!("{} download {filename}", self.status_prefix()));
    }

    fn finished_file(&self, filename: &str, size: u64) {
        self.files
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.bytes
            .fetch_add(size, std::sync::atomic::Ordering::Relaxed);
        self.report
            .set_message(format!("{} fetched {filename}", self.status_prefix()));
    }
}

pub(crate) fn format_byte_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Clone)]
pub(crate) struct RegistryDepotContext<'a> {
    pub(crate) client: &'a SimpleIndexClient,
    pub(crate) endpoints: &'a [RegistryEndpoint<'a>],
    pub(crate) source_policy: &'a PythonSourcePolicy,
    pub(crate) candidate_policy: CandidatePolicy<'a>,
    /// Soft preferences from the caller's old active runtime graph. These
    /// descriptors grant no source, installed-state or file-pin authority.
    pub(crate) preferred_pins: Vec<ContentPin>,
    pub(crate) supported: &'a SupportedWheelTags,
    pub(crate) environment: PythonMarkerEnvironment<'a>,
    pub(crate) root_scope: RegistryRootScope,
    pub(crate) semantics: MarkerSemantics,
    pub(crate) fetch: SimpleFetchPolicy,
    pub(crate) limits: RegistryDepotLimits,
    pub(crate) cache_root: &'a Path,
    pub(crate) scratch_root: &'a Path,
    pub(crate) deadline: Instant,
    pub(crate) progress: Option<std::sync::Arc<RegistryProgressTracker>>,
}

/// The local key is issued only while inserting a genuine immutable project.
struct ProjectEntry {
    owner: Option<BoundRegistryProject>,
    endpoint: usize,
    candidates: Vec<CandidateVersion>,
    universe: Option<CachedCandidateUniverse>,
}
struct FileEntry {
    project: String,
    file_index: usize,
}
struct MetadataEntry<'root> {
    owner: RegistryMetadataOwner<'root>,
    input: CandidateMetadata,
}
struct CondaEntry<'root> {
    owner: conda_metadata::CondaDistribution<'root>,
    input: CandidateMetadata,
}

pub(crate) enum RegistryMetadataOwner<'root> {
    Fresh(CheckedFreshWheel<'root>),
    Locked(LockedWheelCandidate<'root>),
    Built(BuiltRegistryWheel<'root>),
    Published(PublishedRegistryWheel<'root>),
    #[allow(dead_code)]
    Held(held_wheel::HeldRegistryWheel<'root>),
}
impl RegistryMetadataOwner<'_> {
    pub(crate) fn pin(&self) -> &ContentPin {
        match self {
            Self::Fresh(value) => value.wheel().pin(),
            Self::Locked(value) => value.pin(),
            Self::Built(value) => value.pin(),
            Self::Published(value) => value.pin(),
            Self::Held(value) => value.pin(),
        }
    }
    pub(crate) fn manifest(&self) -> Option<&WheelManifest> {
        match self {
            Self::Fresh(value) => Some(value.wheel().manifest()),
            Self::Locked(value) => Some(value.manifest()),
            Self::Built(value) => Some(value.manifest()),
            Self::Published(_) | Self::Held(_) => None,
        }
    }
    pub(crate) fn core_metadata(&self) -> &crate::packages::python_wheel::WheelCoreMetadata {
        match self {
            Self::Fresh(value) => value.wheel().manifest().core_metadata(),
            Self::Locked(value) => value.manifest().core_metadata(),
            Self::Built(value) => value.manifest().core_metadata(),
            Self::Published(value) => value.metadata(),
            Self::Held(value) => value.metadata(),
        }
    }
    pub(crate) fn facts(&self) -> &PythonDependencyMetadataFacts {
        match self {
            Self::Fresh(value) => value.wheel().facts(),
            Self::Locked(value) => value.facts(),
            Self::Built(value) => value.facts(),
            Self::Published(value) => value.facts(),
            Self::Held(value) => value.facts(),
        }
    }
    pub(crate) fn recheck_for(&self, root: &BoundPythonLock) -> RegistryDepotResult<()> {
        match self {
            Self::Fresh(value) => value
                .recheck_for(root)
                .map_err(|_| RegistryDepotError::Revoked),
            Self::Locked(value) => value
                .recheck_for(root)
                .map_err(|_| RegistryDepotError::Revoked),
            Self::Built(value) => value.recheck_for(root),
            Self::Published(value) => value.recheck_for(root),
            Self::Held(value) => value.recheck_for(root),
        }
    }
    pub(crate) fn output_filename(&self) -> &str {
        self.build_record()
            .map_or(self.pin().file().filename(), |record| {
                &record.output_filename
            })
    }
    pub(crate) fn output_digest(&self) -> Digest {
        match self {
            Self::Built(value) => value.output_digest(),
            Self::Published(value) => value.output_digest(),
            _ => self.pin().digest(),
        }
    }
    pub(crate) fn output_size(&self) -> u64 {
        self.build_record()
            .map_or(self.pin().size(), |record| record.output_size)
    }
    pub(crate) fn build_record(
        &self,
    ) -> Option<&crate::packages::python_environment::model::SourceBuildRecord> {
        match self {
            Self::Built(value) => Some(value.record()),
            Self::Published(value) => Some(value.record()),
            _ => None,
        }
    }
}
impl fmt::Debug for RegistryMetadataOwner<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("RegistryMetadataOwner")
            .field("pin", self.pin())
            .finish_non_exhaustive()
    }
}

pub(crate) struct ResolveRegistryDepot<'root, 'config> {
    root: &'root BoundPythonLock,
    context: RegistryDepotContext<'config>,
    roots: Vec<PythonRequirementSyntax>,
    root_scopes: Option<Vec<RegistryRootScope>>,
    active_roots: Vec<usize>,
    environment: RegistryEnvironment,
    requirements: Vec<Requirement>,
    projects: BTreeMap<String, ProjectEntry>,
    files: BTreeMap<CandidateKey, FileEntry>,
    metadata: BTreeMap<CandidateKey, MetadataEntry<'root>>,
    conda: BTreeMap<CandidateKey, CondaEntry<'root>>,
    source_order: Vec<usize>,
    steps: usize,
    retained_bytes: u64,
    retained_utf8: usize,
    policy_usage: CandidatePolicyUsage,
    preferred_projects: BTreeMap<String, usize>,
}
impl<'root, 'config> ResolveRegistryDepot<'root, 'config> {
    #[cfg(test)]
    pub(crate) fn new_scoped(
        root: &'root BoundPythonLock,
        raw_roots: &[&str],
        root_scopes: &[RegistryRootScope],
        context: RegistryDepotContext<'config>,
    ) -> RegistryDepotResult<Self> {
        Self::new_inner(root, raw_roots, Some(root_scopes), context)
    }
    pub(crate) fn new(
        root: &'root BoundPythonLock,
        raw_roots: &[&str],
        context: RegistryDepotContext<'config>,
    ) -> RegistryDepotResult<Self> {
        Self::new_inner(root, raw_roots, None, context)
    }
    fn new_inner(
        root: &'root BoundPythonLock,
        raw_roots: &[&str],
        root_scopes: Option<&[RegistryRootScope]>,
        context: RegistryDepotContext<'config>,
    ) -> RegistryDepotResult<Self> {
        let limits = context.limits;
        limits.validate()?;
        if Instant::now() >= context.deadline {
            return Err(RegistryDepotError::Deadline);
        }
        root.recheck().map_err(|_| RegistryDepotError::Revoked)?;
        if raw_roots.len() > limits.max_roots {
            return Err(RegistryDepotError::Limit(format!(
                "max_roots ({} > {})",
                raw_roots.len(),
                limits.max_roots
            )));
        }
        if root_scopes.is_some_and(|scopes| scopes.len() != raw_roots.len()) {
            return Err(RegistryDepotError::InvalidConfiguration);
        }
        if context.endpoints.len() > limits.max_projects {
            return Err(RegistryDepotError::Limit(format!(
                "endpoints > max_projects ({} > {})",
                context.endpoints.len(),
                limits.max_projects
            )));
        }
        if context.preferred_pins.len() > limits.lock.max_pins
            || context.preferred_pins.len() > limits.max_candidates
            || context.preferred_pins.len() > limits.max_steps
        {
            return Err(RegistryDepotError::Limit(format!(
                "preferred_pins ({}) exceeds limits",
                context.preferred_pins.len()
            )));
        }
        let mut bytes = 0usize;
        let mut preferred_projects = BTreeMap::new();
        for (index, pin) in context.preferred_pins.iter().enumerate() {
            if Instant::now() >= context.deadline {
                return Err(RegistryDepotError::Deadline);
            }
            let file = pin.file();
            for value in [
                file.registry_id(),
                file.project(),
                file.version(),
                file.filename(),
            ] {
                if value.len() > limits.lock.max_field_bytes {
                    return Err(RegistryDepotError::Limit(format!(
                        "preferred pin field bytes ({} > {})",
                        value.len(),
                        limits.lock.max_field_bytes
                    )));
                }
                bytes = bytes
                    .checked_add(value.len())
                    .filter(|n| {
                        *n <= limits.max_utf8_bytes && *n <= limits.lock.max_total_utf8_bytes
                    })
                    .ok_or_else(|| {
                        RegistryDepotError::Limit(format!(
                            "max_utf8_bytes ({})",
                            limits.max_utf8_bytes
                        ))
                    })?;
            }
            if pin.size() > limits.lock.max_artifact_bytes {
                return Err(RegistryDepotError::Limit(format!(
                    "preferred pin size ({} > {})",
                    pin.size(),
                    limits.lock.max_artifact_bytes
                )));
            }
            // A valid active graph has one selected node for each normalized
            // project. Conflicting historical graphs are not merged here.
            if preferred_projects
                .insert(file.project().to_owned(), index)
                .is_some()
            {
                return Err(RegistryDepotError::InvalidConfiguration);
            }
            if preferred_projects.len() > limits.max_projects {
                return Err(RegistryDepotError::Limit(format!(
                    "preferred projects > max_projects ({} > {})",
                    preferred_projects.len(),
                    limits.max_projects
                )));
            }
        }
        for raw in raw_roots {
            bytes = bytes
                .checked_add(raw.len())
                .filter(|n| *n <= limits.max_utf8_bytes)
                .ok_or_else(|| {
                    RegistryDepotError::Limit(format!(
                        "root text > max_utf8_bytes ({})",
                        limits.max_utf8_bytes
                    ))
                })?;
        }
        // Charge the original context input before cloning any scope. Include
        // duplicates and inactive roots; the environment cannot hide a budget.
        let mut scope_values = 0usize;
        for scope in std::iter::once(&context.root_scope).chain(root_scopes.into_iter().flatten()) {
            let mut entries = 0usize;
            for value in scope.values() {
                entries = entries
                    .checked_add(1)
                    .filter(|n| *n <= limits.markers.max_set_entries)
                    .ok_or_else(|| {
                        RegistryDepotError::Limit(format!(
                            "markers.max_set_entries ({})",
                            limits.markers.max_set_entries
                        ))
                    })?;
                scope_values = scope_values
                    .checked_add(1)
                    .filter(|n| *n <= limits.solver.max_total_extra_references)
                    .ok_or_else(|| {
                        RegistryDepotError::Limit(format!(
                            "solver.max_total_extra_references ({})",
                            limits.solver.max_total_extra_references
                        ))
                    })?;
                bytes = bytes
                    .checked_add(value.len())
                    .filter(|n| *n <= limits.max_utf8_bytes)
                    .ok_or_else(|| {
                        RegistryDepotError::Limit(format!(
                            "scope text > max_utf8_bytes ({})",
                            limits.max_utf8_bytes
                        ))
                    })?;
                if value.len() > limits.markers.max_environment_field_bytes {
                    return Err(RegistryDepotError::Limit(format!(
                        "markers.max_environment_field_bytes ({} > {})",
                        value.len(),
                        limits.markers.max_environment_field_bytes
                    )));
                }
                pakro_index::python_source::NormalizedPythonName::new(value)
                    .map_err(|_| RegistryDepotError::InvalidConfiguration)?;
            }
        }
        for value in [
            context.environment.os_name,
            context.environment.sys_platform,
            context.environment.platform_release,
            context.environment.platform_system,
            context.environment.platform_version,
            context.environment.platform_machine,
            context.environment.platform_python_implementation,
            context.environment.python_version,
            context.environment.python_full_version,
            context.environment.implementation_name,
            context.environment.implementation_version,
        ] {
            bytes = bytes
                .checked_add(value.len())
                .filter(|n| *n <= limits.max_utf8_bytes)
                .ok_or_else(|| {
                    RegistryDepotError::Limit(format!(
                        "environment text > max_utf8_bytes ({})",
                        limits.max_utf8_bytes
                    ))
                })?;
        }
        checked_metadata_context(context.environment, limits.markers)
            .map_err(|_| RegistryDepotError::InvalidConfiguration)?;
        // Source configuration is checked before observing any availability.
        let registries: Vec<_> = context
            .endpoints
            .iter()
            .map(|endpoint| endpoint.project.registry)
            .collect();
        let source_order = ordered_python_source_indices(&registries, context.source_policy)
            .map_err(|_| RegistryDepotError::InvalidConfiguration)?;
        let mut roots = Vec::new();
        let mut active_roots = Vec::new();
        roots
            .try_reserve_exact(raw_roots.len())
            .map_err(|_| RegistryDepotError::Limit("root allocation".into()))?;
        active_roots
            .try_reserve_exact(raw_roots.len())
            .map_err(|_| RegistryDepotError::Limit("active root allocation".into()))?;
        for (index, raw) in raw_roots.iter().enumerate() {
            if Instant::now() >= context.deadline {
                return Err(RegistryDepotError::Deadline);
            }
            let declaration = parse_python_requirement(raw, limits.requirements).map_err(|e| {
                RegistryDepotError::InvalidRoot(format!("{raw:?} ({e})"))
            })?;
            let active = match declaration.marker() {
                None => true,
                Some(expression) => root_scopes
                    .map_or(&context.root_scope, |scopes| &scopes[index])
                    .with_scope(|scope| {
                        evaluate_python_marker(
                            expression,
                            context.environment,
                            scope,
                            context.semantics,
                            limits.markers,
                        )
                    })
                    .map_err(|_| RegistryDepotError::RootMarker)?
                    .value(),
            };
            if active {
                active_roots.push(index);
            }
            roots.push(declaration);
        }
        if Instant::now() >= context.deadline {
            return Err(RegistryDepotError::Deadline);
        }
        let preference_steps = context.preferred_pins.len();
        Ok(Self {
            root,
            environment: RegistryEnvironment::from_checked(context.environment),
            context,
            roots,
            root_scopes: root_scopes.map(<[RegistryRootScope]>::to_vec),
            active_roots,
            requirements: Vec::new(),
            projects: BTreeMap::new(),
            files: BTreeMap::new(),
            metadata: BTreeMap::new(),
            conda: BTreeMap::new(),
            source_order,
            steps: preference_steps,
            retained_bytes: 0,
            retained_utf8: bytes,
            policy_usage: Default::default(),
            preferred_projects,
        })
    }

    /// Register verified Conda-provided distributions as the only candidate
    /// for their names. The owners remain held throughout resolution.
    pub(crate) fn with_conda(
        mut self,
        distributions: Vec<conda_metadata::CondaDistribution<'root>>,
    ) -> RegistryDepotResult<Self> {
        for owner in distributions {
            self.check_live()?;
            owner.recheck().map_err(|_| RegistryDepotError::Revoked)?;
            let facts = owner.facts();
            let name = facts.name().as_str().to_owned();
            let version = facts.version().to_owned();
            if self.projects.contains_key(&name) || self.conda.len() >= self.context.limits.max_candidates {
                return Err(RegistryDepotError::InvalidConfiguration);
            }
            let input = compile_metadata_input(
                facts, self.environment.view(), self.context.semantics,
                self.context.limits.markers, self.context.limits.truth, self.context.limits.input,
            ).map_err(|source| RegistryDepotError::MetadataInput {
                package: format!("{name}=={version}"),
                source,
            })?;
            let dependencies = input.dependencies.into_iter().map(|dependency| Dependency {
                requirement: Requirement {
                    name: dependency.name,
                    constraint: match dependency.constraint {
                        DependencyConstraint::Version(value) => RequirementConstraint::Version(value),
                        DependencyConstraint::SourceReference(_) => RequirementConstraint::SourceReference,
                    },
                    requested_extras: dependency.requested_extras,
                },
                extra_truth: dependency.condition.map(|truth| ExtraTruth {
                    extra_names: truth.extra_names().to_vec(),
                    enabled_masks: truth.enabled_masks().to_vec(),
                }),
            }).collect();
            let mut hash = Sha256::new();
            hash_field(&mut hash, b"pakro.conda-python-distribution/v1");
            hash_field(&mut hash, &owner.package().manifest().key());
            hash_field(&mut hash, name.as_bytes());
            hash_field(&mut hash, version.as_bytes());
            let key = CandidateKey(hash.finalize().into());
            self.charge(name.len() + version.len() + owner.metadata().raw().len())?;
            if self.conda.insert(key, CondaEntry {
                owner,
                input: CandidateMetadata {
                    dependencies,
                    rejection: (input.python_compatibility == PythonCompatibility::RequiresPythonMismatch)
                        .then_some(CandidateRejection::RequiresPython),
                },
            }).is_some() {
                return Err(RegistryDepotError::IdentityMismatch);
            }
            self.projects.insert(name, ProjectEntry {
                owner: None, endpoint: 0, candidates: vec![CandidateVersion { key, version }], universe: None,
            });
        }
        Ok(self)
    }

    // Keep recursive source-build callers from embedding the complete
    // resolver/network future in every suspended preparation frame.
    pub(crate) fn prepare<'call>(
        mut self,
    ) -> BoxFuture<'call, RegistryDepotResult<RegistryPreparation<'root, 'config>>>
    where
        'root: 'call,
        'config: 'call,
    {
        Box::pin(async move {
            self.check_live()?;
            for position in 0..self.active_roots.len() {
                let index = self.active_roots[position];
                let root = &self.roots[index];
                if root.unresolved_reference().is_some() {
                    let declaration = root.raw_for_semantic_resolution().to_owned();
                    return Ok(RegistryPreparation::NeedsSourceAdapter(
                        RegistrySourceContinuation {
                            depot: self,
                            declaration,
                            request: RegistrySourceRequest::Root { declaration: index },
                        },
                    ));
                }
                let requirement = Requirement {
                    name: root.name().to_owned(),
                    constraint: RequirementConstraint::Version(
                        root.raw_version_specifiers().unwrap_or_default().to_owned(),
                    ),
                    requested_extras: root.requested_extras().map(str::to_owned).collect(),
                };
                self.charge(requirement.name.len())?;
                if let RequirementConstraint::Version(value) = &requirement.constraint {
                    self.charge(value.len())?;
                }
                for extra in &requirement.requested_extras {
                    self.charge(extra.len())?;
                }
                self.requirements.push(requirement);
            }
            // Conditional fallback needs the actual backtracking constraints.
            if self.context.candidate_policy.installed_version.is_some() {
                return Ok(RegistryPreparation::NeedsConstraintPolicy(
                    RegistryPolicyContinuation { depot: self },
                ));
            }
            self.solve().await
        })
    }

    fn solve<'call>(
        mut self,
    ) -> BoxFuture<'call, RegistryDepotResult<RegistryPreparation<'root, 'config>>>
    where
        'root: 'call,
        'config: 'call,
    {
        Box::pin(async move {
            loop {
                self.tick()?;
                let mut policy_notices = BTreeMap::new();
                let result = if self.uses_active_policy() {
                    let usage = std::cell::RefCell::new(std::mem::take(&mut self.policy_usage));
                    let notices = std::cell::RefCell::new(BTreeMap::new());
                    let adapter = active_policy::RegistryActivePolicy {
                        depot: &self,
                        usage: &usage,
                        notices: &notices,
                    };
                    let result = solve_step_with_policy(
                        &self.requirements,
                        &self,
                        &adapter,
                        self.context.limits.solver,
                        self.context.limits.policy,
                    );
                    self.policy_usage = usage.into_inner();
                    policy_notices = notices.into_inner();
                    result
                } else {
                    solve_step(&self.requirements, &self, self.context.limits.solver)
                };
                self.check_live()?;
                let step = result.map_err(|error| match error {
                    pakro_resolver::python_native::NativeSolveError::NoSolution(solver_detail) => {
                        RegistryDepotError::NoSolution(self.explain_no_solution(&solver_detail))
                    }
                    pakro_resolver::python_native::NativeSolveError::Limit(label) => {
                        RegistryDepotError::Limit(format!("solver {label}"))
                    }
                    _ => RegistryDepotError::IdentityMismatch,
                })?;
                match step {
                    SolveStep::NeedProject(name) => self.observe_project(&name).boxed().await?,
                    SolveStep::NeedMetadata(key) => match self.observe_metadata(key).boxed().await?
                    {
                        MetadataObservation::Wheel(owner) => {
                            self.insert_metadata(key, owner)?;
                        }
                        MetadataObservation::Build(source) => {
                            return Ok(RegistryPreparation::NeedsBuild(
                                RegistryBuildContinuation {
                                    depot: self,
                                    candidate: key,
                                    source,
                                },
                            ));
                        }
                    },
                    SolveStep::NeedSource {
                        parent,
                        declaration,
                    } => {
                        if self.conda.contains_key(&parent) {
                            return Err(RegistryDepotError::NotImplemented);
                        }
                        let owner = &self
                            .metadata
                            .get(&parent)
                            .ok_or(RegistryDepotError::IdentityMismatch)?
                            .owner;
                        let raw = owner
                            .facts()
                            .requirements()
                            .get(declaration)
                            .ok_or(RegistryDepotError::IdentityMismatch)?;
                        if raw.unresolved_reference().is_none() {
                            return Err(RegistryDepotError::IdentityMismatch);
                        }
                        let request = RegistrySourceRequest::Dependency {
                            parent,
                            declaration,
                        };
                        let declaration = raw.raw_for_semantic_resolution().to_owned();
                        return Ok(RegistryPreparation::NeedsSourceAdapter(
                            RegistrySourceContinuation {
                                depot: self,
                                declaration,
                                request,
                            },
                        ));
                    }
                    SolveStep::Complete(plan) => {
                        policy_notices
                            .retain(|key, _| plan.selected.iter().any(|node| node.key == *key));
                        return self.finish(plan, policy_notices);
                    }
                }
            }
        })
    }

    fn insert_metadata(
        &mut self,
        key: CandidateKey,
        owner: RegistryMetadataOwner<'root>,
    ) -> RegistryDepotResult<()> {
        let input = compile_metadata_input(
            owner.facts(),
            self.environment.view(),
            self.context.semantics,
            self.context.limits.markers,
            self.context.limits.truth,
            self.context.limits.input,
        )
        .map_err(|source| RegistryDepotError::MetadataInput {
            package: format!("{}=={}", owner.facts().name().as_str(), owner.facts().version()),
            source,
        })?;
        let dependencies: Vec<Dependency> = input
            .dependencies
            .into_iter()
            .map(|dependency| Dependency {
                requirement: Requirement {
                    name: dependency.name,
                    constraint: match dependency.constraint {
                        DependencyConstraint::Version(value) => {
                            RequirementConstraint::Version(value)
                        }
                        DependencyConstraint::SourceReference(_) => {
                            RequirementConstraint::SourceReference
                        }
                    },
                    requested_extras: dependency.requested_extras,
                },
                extra_truth: dependency.condition.map(|truth| ExtraTruth {
                    extra_names: truth.extra_names().to_vec(),
                    enabled_masks: truth.enabled_masks().to_vec(),
                }),
            })
            .collect();
        for dependency in &dependencies {
            self.charge(dependency.requirement.name.len())?;
            if let RequirementConstraint::Version(value) = &dependency.requirement.constraint {
                self.charge(value.len())?;
            }
            for extra in &dependency.requirement.requested_extras {
                self.charge(extra.len())?;
            }
            if let Some(truth) = &dependency.extra_truth {
                for extra in &truth.extra_names {
                    self.charge(extra.len())?;
                }
            }
        }
        let rejection = (input.python_compatibility == PythonCompatibility::RequiresPythonMismatch)
            .then_some(CandidateRejection::RequiresPython);
        self.metadata.insert(
            key,
            MetadataEntry {
                owner,
                input: CandidateMetadata {
                    dependencies,
                    rejection,
                },
            },
        );
        Ok(())
    }

    fn uses_active_policy(&self) -> bool {
        self.context.candidate_policy.prereleases == Prereleases::IfNoMatchingFinal
            || self.context.candidate_policy.yanked == Yanked::ExactPinIfNoUnyanked
    }
    fn check_live(&self) -> RegistryDepotResult<()> {
        if Instant::now() >= self.context.deadline {
            return Err(RegistryDepotError::Deadline);
        }
        self.root
            .recheck()
            .map_err(|_| RegistryDepotError::Revoked)?;
        if Instant::now() >= self.context.deadline {
            return Err(RegistryDepotError::Deadline);
        }
        Ok(())
    }
    fn explain_no_solution(&self, solver_detail: &str) -> String {
        use pakro_index::python_requires_matches_for_context;
        use pakro_index::simple::PythonDistributionKind;
        use pakro_resolver::pyver::{RawVersionConstraint, RawVersionConstraintLimits};
        let mut details = Vec::new();
        let mut push_unique = |msg: String| {
            if details.len() < 16 && !details.iter().any(|existing| existing == &msg) {
                details.push(msg);
            }
        };
        if !solver_detail.is_empty() {
            push_unique(solver_detail.to_owned());
        }
        if !self.conda.is_empty() {
            for entry in self.conda.values() {
                let owner = &entry.owner;
                let record = &owner.tree().record().package_record;
                push_unique(format!(
                    "Conda package {} {} build {} provides fixed {}=={}",
                    record.name.as_normalized(),
                    record.version,
                    record.build,
                    owner.facts().name().as_str(),
                    owner.facts().version(),
                ));
            }
            push_unique(
                "Conda-provided versions are fixed and cannot be replaced by PyPI packages".into(),
            );
        }
        let python = checked_metadata_context(self.environment.view(), self.context.limits.markers)
            .ok();
        let current_py = self.environment.python_full_version.as_str();
        for req in &self.requirements {
            let RequirementConstraint::Version(spec) = &req.constraint else {
                continue;
            };
            let Some(entry) = self.projects.get(&req.name) else {
                continue;
            };
            let Some(owner) = &entry.owner else {
                push_unique(format!(
                    "{} was not found on the configured index",
                    req.name
                ));
                continue;
            };
            let Ok(parsed_spec) = RawVersionConstraint::parse(
                spec,
                RawVersionConstraintLimits {
                    max_specifier_bytes: spec.len().max(1),
                    max_clauses: 64,
                    max_literal_bytes: spec.len().max(1),
                    max_candidate_bytes: 256,
                },
            ) else {
                continue;
            };
            let has_compatible = entry
                .candidates
                .iter()
                .any(|c| parsed_spec.matches(&c.version).unwrap_or(false));
            if has_compatible {
                continue;
            }
            // Explain specifically why files matching this requirement were filtered out.
            let mut matched_files = 0usize;
            let mut py_mismatches = Vec::new();
            let mut yanked_only = true;
            let mut has_sdist = false;
            let mut has_compatible_wheel = false;
            for file in owner.data.project.files() {
                let Some(ver) = file.version() else { continue };
                if !parsed_spec.matches(ver).unwrap_or(false) {
                    continue;
                }
                matched_files += 1;
                if !file.yanked().is_yanked() {
                    yanked_only = false;
                }
                if let Some(rp) = file.requires_python()
                    && let Some(py_ctx) = &python
                    && !matches!(python_requires_matches_for_context(rp, py_ctx), Ok(true))
                    && !py_mismatches.iter().any(|existing| existing == rp)
                {
                    py_mismatches.push(rp.to_owned());
                }
                match file.kind() {
                    PythonDistributionKind::Sdist => has_sdist = true,
                    PythonDistributionKind::Wheel(wheel) => {
                        if self
                            .context
                            .supported
                            .best_rank(&wheel.tags)
                            .ok()
                            .flatten()
                            .is_some()
                        {
                            has_compatible_wheel = true;
                        }
                    }
                    PythonDistributionKind::HistoricalFormat | PythonDistributionKind::Other => {}
                }
            }
            let latest_hint = entry
                .candidates
                .first()
                .map(|c| format!("; latest compatible for Python {current_py}: {}", c.version))
                .unwrap_or_default();
            if matched_files == 0 {
                push_unique(format!(
                    "{}{spec} was not found on the index{latest_hint}",
                    req.name
                ));
            } else if !py_mismatches.is_empty() {
                push_unique(format!(
                    "{}{spec} requires Python {} (current Python is {current_py}{latest_hint})",
                    req.name,
                    py_mismatches.join(" / ")
                ));
            } else if yanked_only {
                push_unique(format!("{}{spec} is yanked{latest_hint}", req.name));
            } else if !has_compatible_wheel && !has_sdist {
                push_unique(format!(
                    "{}{spec} has no compatible wheel or source archive for this platform and Python {current_py}{latest_hint}",
                    req.name
                ));
            } else {
                push_unique(format!(
                    "{}{spec} has no eligible candidate for Python {current_py}{latest_hint}",
                    req.name
                ));
            }
        }
        details.join("; ")
    }
    fn tick(&mut self) -> RegistryDepotResult<()> {
        self.check_live()?;
        self.steps = self
            .steps
            .checked_add(1)
            .filter(|n| *n <= self.context.limits.max_steps)
            .ok_or_else(|| {
                RegistryDepotError::Limit(format!("max_steps ({})", self.context.limits.max_steps))
            })?;
        Ok(())
    }
    async fn observe_project(&mut self, name: &str) -> RegistryDepotResult<()> {
        if self.projects.contains_key(name) {
            return Err(RegistryDepotError::IdentityMismatch);
        }
        if self.projects.len() >= self.context.limits.max_projects {
            return Err(RegistryDepotError::Limit(format!(
                "max_projects ({})",
                self.context.limits.max_projects
            )));
        }
        let name =
            NormalizedPythonName::new(name).map_err(|_| RegistryDepotError::IdentityMismatch)?;
        let python = checked_metadata_context(self.environment.view(), self.context.limits.markers)
            .map_err(|_| RegistryDepotError::InvalidConfiguration)?;
        for endpoint_index in self.source_order.clone() {
            self.tick()?;
            if let Some(progress) = &self.context.progress {
                progress.fetching_index(name.as_str());
            }
            let endpoint = &self.context.endpoints[endpoint_index];
            let lookup = fetch_registry_project_at_deadline(
                self.context.client,
                project_session(&endpoint.project),
                &name,
                self.context.fetch,
                self.context.limits.project,
                self.context.deadline,
            )
            .await
            .map_err(|source| {
                stage_error(
                    self.context.deadline,
                    RegistryDepotError::Project {
                        package: name.as_str().to_owned(),
                        source,
                    },
                )
            })?;
            self.check_live()?;
            let RegistryProjectLookup::Present(owner) = lookup else {
                continue;
            };
            self.charge_project(&owner)?;
            let (mut ordered, mut universe) = if self.uses_active_policy() {
                classify_candidate_universe(
                    &owner.data.project,
                    self.context.supported,
                    &python,
                    self.context.candidate_policy,
                    self.context.limits.candidates,
                    &mut self.policy_usage,
                ).map(|(ordered, universe)| (ordered, Some(universe)))
            } else {
                order_fresh_candidates_with_usage(
                    &owner.data.project,
                    &[],
                    self.context.supported,
                    &python,
                    self.context.candidate_policy,
                    self.context.limits.candidates,
                    &mut self.policy_usage,
                ).map(|ordered| (ordered, None))
            }
            .map_err(|error| match error {
                crate::packages::python_resolution::candidate_policy::CandidatePolicyError::Limit => {
                    RegistryDepotError::Limit(format!(
                        "candidate policy budget on {}",
                        name.as_str()
                    ))
                }
                other => RegistryDepotError::CandidatePolicy(format!(
                    "{}: {other}",
                    name.as_str()
                )),
            })?;
            self.apply_preferences(name.as_str(), &owner, &mut ordered, universe.as_mut())?;
            if self
                .files
                .len()
                .checked_add(ordered.candidates().len())
                .is_none_or(|n| n > self.context.limits.max_candidates)
            {
                return Err(RegistryDepotError::Limit(format!(
                    "max_candidates ({} + {} > {}) while observing {}",
                    self.files.len(),
                    ordered.candidates().len(),
                    self.context.limits.max_candidates,
                    name.as_str()
                )));
            }
            let mut candidates = Vec::new();
            candidates
                .try_reserve_exact(ordered.candidates().len())
                .map_err(|_| RegistryDepotError::Limit("candidate allocation".into()))?;
            for candidate in ordered.candidates() {
                let version = candidate
                    .file()
                    .version()
                    .ok_or(RegistryDepotError::IdentityMismatch)?
                    .to_owned();
                self.charge(version.len())?;
                self.charge(name.as_str().len())?;
                let mut hash = Sha256::new();
                hash_field(&mut hash, b"pakro.registry-depot.local-candidate/v1");
                hash_field(&mut hash, owner.source_key().as_bytes());
                hash_field(&mut hash, &(candidate.file_index() as u64).to_be_bytes());
                hash_field(&mut hash, &(self.files.len() as u64).to_be_bytes());
                let key = CandidateKey(hash.finalize().into());
                if self
                    .files
                    .insert(
                        key,
                        FileEntry {
                            project: name.as_str().to_owned(),
                            file_index: candidate.file_index(),
                        },
                    )
                    .is_some()
                {
                    return Err(RegistryDepotError::IdentityMismatch);
                }
                candidates.push(CandidateVersion { key, version });
            }
            self.projects.insert(
                name.as_str().to_owned(),
                ProjectEntry {
                    owner: Some(owner),
                    endpoint: endpoint_index,
                    candidates,
                    universe,
                },
            );
            return Ok(());
        }
        self.projects.insert(
            name.as_str().to_owned(),
            ProjectEntry {
                owner: None,
                endpoint: 0,
                candidates: Vec::new(),
                universe: None,
            },
        );
        Ok(())
    }

    fn apply_preferences(
        &mut self,
        name: &str,
        owner: &BoundRegistryProject,
        ordered: &mut crate::packages::python_resolution::candidate_policy::OrderedCandidates<'_>,
        universe: Option<&mut CachedCandidateUniverse>,
    ) -> RegistryDepotResult<()> {
        use pakro_resolver::solve::{Pep440, VersionAdapter};
        let Some(index) = self.preferred_projects.get(name) else {
            return Ok(());
        };
        self.check_live()?;
        let preferred = self.context.preferred_pins[*index].file();
        let version = Pep440::parse_version(preferred.version())
            .ok_or(RegistryDepotError::InvalidConfiguration)?;
        let count = ordered.candidates().len();
        self.steps = self
            .steps
            .checked_add(count)
            .filter(|steps| *steps <= self.context.limits.max_steps)
            .ok_or_else(|| {
                RegistryDepotError::Limit(format!(
                    "max_steps ({} + {count} > {}) while applying preferences for {name}",
                    self.steps, self.context.limits.max_steps
                ))
            })?;
        let mut priorities = Vec::new();
        priorities
            .try_reserve_exact(count)
            .map_err(|_| RegistryDepotError::Limit("preference allocation".into()))?;
        for candidate in ordered.candidates() {
            if Instant::now() >= self.context.deadline {
                return Err(RegistryDepotError::Deadline);
            }
            let selected = SelectedRegistryFile {
                project: owner,
                file_index: candidate.file_index(),
            };
            let reference = selected_file_ref(&selected, self.context.limits.lock)
                .map_err(|_| RegistryDepotError::IdentityMismatch)?;
            let priority = if crate::packages::python_resolution::lock_session::same_file(
                preferred, &reference,
            ) {
                0
            } else if Pep440::parse_version(reference.version()).as_ref() == Some(&version) {
                1
            } else {
                2
            };
            priorities.push(priority);
        }
        prefer_candidate_priorities(
            ordered,
            universe,
            &priorities,
            self.context.limits.candidates,
            &mut self.policy_usage,
        )
        .map_err(|error| match error {
            crate::packages::python_resolution::candidate_policy::CandidatePolicyError::Limit => {
                RegistryDepotError::Limit(format!("preference policy budget on {name}"))
            }
            other => RegistryDepotError::CandidatePolicy(format!("{name}: {other}")),
        })?;
        self.check_live()
    }

    async fn observe_metadata(
        &mut self,
        key: CandidateKey,
    ) -> RegistryDepotResult<MetadataObservation<'root>> {
        self.tick()?;
        if self.metadata.len() >= self.context.limits.max_metadata
            || self.metadata.contains_key(&key)
        {
            return Err(RegistryDepotError::Limit(format!(
                "max_metadata ({} / {})",
                self.metadata.len(),
                self.context.limits.max_metadata
            )));
        }
        let limits = self.context.limits;
        let temporary = limits
            .source
            .transfer
            .max_wire_bytes
            .checked_mul(2)
            .ok_or_else(|| RegistryDepotError::Limit("wire byte headroom overflow".into()))?;
        if self
            .retained_bytes
            .checked_add(temporary)
            .is_none_or(|n| n > limits.max_retained_bytes)
        {
            return Err(RegistryDepotError::Limit(format!(
                "max_retained_bytes ({} + {} > {})",
                self.retained_bytes, temporary, limits.max_retained_bytes
            )));
        }
        let file = self
            .files
            .get(&key)
            .ok_or(RegistryDepotError::IdentityMismatch)?;
        let entry = self
            .projects
            .get(&file.project)
            .ok_or(RegistryDepotError::IdentityMismatch)?;
        let project = entry
            .owner
            .as_ref()
            .ok_or(RegistryDepotError::IdentityMismatch)?;
        let selected = SelectedRegistryFile {
            project,
            file_index: file.file_index,
        };
        let filename = selected.filename().to_owned();
        if let Some(progress) = &self.context.progress {
            progress.downloading_file(&filename);
        }
        let reference = selected_file_ref(&selected, limits.lock)
            .map_err(|_| RegistryDepotError::IdentityMismatch)?;
        let endpoint = &self.context.endpoints[entry.endpoint];
        let observation = match self
            .root
            .lookup(&reference, ResolutionIntent::Resolve)
            .map_err(|_| RegistryDepotError::Revoked)?
        {
            FilePinLookup::Fresh(slot) => {
                let source = acquire_fresh_registry_file_at_deadline(
                    slot,
                    selected,
                    self.context.client,
                    file_session(&endpoint.file),
                    self.context.fetch.network,
                    limits.source,
                    limits.lock,
                    self.context.scratch_root,
                    self.context.deadline,
                )
                .await
                .map_err(|source| {
                    stage_error(
                        self.context.deadline,
                        RegistryDepotError::FreshAcquisition {
                            file: filename.clone(),
                            source,
                        },
                    )
                })?;
                match route_fresh_metadata(
                    source,
                    self.context.supported,
                    limits.wheel,
                    limits.metadata,
                )
                .map_err(|source| RegistryDepotError::FreshWheel {
                    file: filename.clone(),
                    source,
                })?
                {
                    FreshMetadataState::NeedsBuild(source) => {
                        MetadataObservation::Build(BuildOwner::Fresh(source))
                    }
                    FreshMetadataState::Wheel(wheel) => {
                        let raw = u64::try_from(wheel.manifest().core_metadata().raw().len())
                            .map_err(|_| RegistryDepotError::Limit("metadata size overflow".into()))?;
                        let wire = raw.min(limits.source.transfer.max_wire_bytes);
                        let spool = wire
                            .checked_mul(2)
                            .ok_or_else(|| RegistryDepotError::Limit("sidecar spool overflow".into()))?;
                        let additional =
                            match wheel.file_facts().core_metadata() {
                                pakro_index::simple::CoreMetadataAvailability::Available {
                                    hashes,
                                } if hashes.preferred_digest().is_some() => spool,
                                _ => 0,
                            };
                        if self
                            .retained_bytes
                            .checked_add(wheel.pin().size())
                            .and_then(|n| n.checked_add(additional))
                            .is_none_or(|n| n > limits.max_retained_bytes)
                        {
                            return Err(RegistryDepotError::Limit(format!(
                                "max_retained_bytes ({} + {} + {} > {})",
                                self.retained_bytes,
                                wheel.pin().size(),
                                additional,
                                limits.max_retained_bytes
                            )));
                        }
                        let transfer = SourceFileLimits {
                            max_wire_bytes: wire,
                            ..limits.source.transfer
                        };
                        let wheel = verify_advertised_core_metadata(
                            wheel,
                            self.context.client,
                            file_session(&endpoint.file),
                            self.context.fetch.network,
                            SidecarLimits {
                                transfer,
                                max_spool_bytes: limits.source.max_spool_bytes.min(spool),
                                max_identity_bytes: limits.source.max_identity_bytes,
                                deadline: self.context.deadline,
                            },
                            self.context.scratch_root,
                        )
                        .await
                        .map_err(|source| {
                            stage_error(
                                self.context.deadline,
                                RegistryDepotError::Sidecar {
                                    file: filename.clone(),
                                    source,
                                },
                            )
                        })?;
                        MetadataObservation::Wheel(RegistryMetadataOwner::Fresh(wheel))
                    }
                }
            }
            FilePinLookup::Existing(slot) => {
                let source = acquire_selected_existing_registry_file(
                    slot,
                    &selected,
                    LockedReplayContext {
                        client: self.context.client,
                        project_session: project_session(&endpoint.project),
                        file_session: file_session(&endpoint.file),
                        policy: self.context.fetch,
                        project_limits: limits.project,
                        source_limits: limits.source,
                        lock_limits: limits.lock,
                        cache_root: self.context.cache_root,
                        scratch_root: self.context.scratch_root,
                        deadline: self.context.deadline,
                    },
                )
                .await
                .map_err(|source| {
                    stage_error(
                        self.context.deadline,
                        RegistryDepotError::LockedAcquisition {
                            file: filename.clone(),
                            source,
                        },
                    )
                })?;
                match route_locked_metadata(
                    source,
                    self.context.supported,
                    limits.wheel,
                    limits.metadata,
                )
                .map_err(|source| RegistryDepotError::LockedWheel {
                    file: filename.clone(),
                    source,
                })?
                {
                    LockedMetadataState::NeedsBuild(source) => {
                        MetadataObservation::Build(BuildOwner::Locked(source))
                    }
                    LockedMetadataState::Wheel(wheel) => {
                        MetadataObservation::Wheel(RegistryMetadataOwner::Locked(wheel))
                    }
                }
            }
            #[cfg(test)]
            FilePinLookup::Missing => return Err(RegistryDepotError::IdentityMismatch),
        };
        self.check_live()?;
        let size = match &observation {
            MetadataObservation::Wheel(owner) => owner.pin().size(),
            MetadataObservation::Build(BuildOwner::Fresh(owner)) => owner.size(),
            MetadataObservation::Build(BuildOwner::Locked(owner)) => owner.size(),
        };
        if let Some(progress) = &self.context.progress {
            progress.finished_file(&filename, size);
        }
        self.retained_bytes = self
            .retained_bytes
            .checked_add(size)
            .filter(|n| *n <= limits.max_retained_bytes)
            .ok_or_else(|| {
                RegistryDepotError::Limit(format!(
                    "max_retained_bytes ({} + {size} > {})",
                    self.retained_bytes, limits.max_retained_bytes
                ))
            })?;
        if let MetadataObservation::Wheel(owner) = &observation {
            self.charge_metadata(owner)?;
        }
        Ok(observation)
    }

    fn charge_metadata(&mut self, owner: &RegistryMetadataOwner<'_>) -> RegistryDepotResult<()> {
        // Count the complete raw observation, including Description. The
        // existing A limits bound the single-step parse peak; this is a
        // logical retained-payload budget, not an allocator/RSS claim.
        self.charge(owner.core_metadata().raw().len())?;
        // A retains parsed headers alongside their raw bytes. Reserving
        // one additional raw extent conservatively covers their text,
        // including unknown header names and values, without reopening A.
        self.charge(owner.core_metadata().raw().len())?;
        self.charge(owner.core_metadata().description().len())?;
        for value in [
            owner.facts().name().as_str(),
            owner.facts().version(),
            owner.facts().requires_python().unwrap_or_default(),
            owner.pin().file().registry_id(),
            owner.pin().file().project(),
            owner.pin().file().version(),
            owner.pin().file().filename(),
            owner.facts().name().as_str(),
            owner.facts().version(),
        ] {
            self.charge(value.len())?;
        }
        for declaration in owner.facts().requirements() {
            self.charge(declaration.raw_for_semantic_resolution().len())?;
            self.charge(declaration.name().len())?;
            for extra in declaration.requested_extras() {
                self.charge(extra.len())?;
            }
            if let Some(reference) = declaration.unresolved_reference() {
                self.charge(reference.raw_for_source_binding().len())?;
            }
            if let Some(marker) = declaration.exact_marker() {
                self.charge(marker.raw_for_semantic_resolution().len())?;
            }
        }
        for extra in owner.facts().provided_extras() {
            self.charge(extra.len())?;
        }
        for field in owner.facts().dynamic_fields() {
            self.charge(field.len())?;
        }
        if let Some(manifest) = owner.manifest() {
            self.charge(manifest.dist_info().len())?;
            for member in manifest.members() {
                self.charge(member.archive_path().len())?;
                self.charge(member.relative_path().len())?;
            }
        } else if let RegistryMetadataOwner::Published(owner) = owner {
            self.charge(
                serde_json::to_vec(owner.record())
                    .map_err(|e| RegistryDepotError::Build(format!("serialize record: {e}")))?
                    .len(),
            )?;
            for entry in owner.package().manifest().storage.inventory.entries() {
                self.charge(entry.relative.as_os_str().len())?;
            }
        }
        Ok(())
    }

    fn charge(&mut self, bytes: usize) -> RegistryDepotResult<()> {
        self.retained_utf8 = self
            .retained_utf8
            .checked_add(bytes)
            .filter(|n| *n <= self.context.limits.max_utf8_bytes)
            .ok_or_else(|| {
                RegistryDepotError::Limit(format!(
                    "max_utf8_bytes ({} + {bytes} > {})",
                    self.retained_utf8, self.context.limits.max_utf8_bytes
                ))
            })?;
        Ok(())
    }
    fn charge_project(&mut self, owner: &BoundRegistryProject) -> RegistryDepotResult<()> {
        let project = &owner.data.project;
        for value in [
            owner.data.registry.id().as_str(),
            owner.data.registry.canonical_base().as_url().as_str(),
            owner
                .data
                .registry
                .credential_ref()
                .map_or("", |value| value.as_str()),
        ] {
            self.charge(value.len())?;
        }
        self.charge(project.name().as_str().len())?;
        self.charge(project.source().as_str().len())?;
        for version in project.versions() {
            self.charge(version.len())?;
        }
        for file in project.files() {
            self.charge(file.filename().len())?;
            self.charge(file.locator().url().as_str().len())?;
            for value in [
                file.version(),
                file.requires_python(),
                file.yanked().reason(),
                file.upload_time(),
            ]
            .into_iter()
            .flatten()
            {
                self.charge(value.len())?;
            }
            if let Some(value) = file.provenance() {
                self.charge(value.url().as_str().len())?;
            }
            for (algorithm, digest) in file.hashes().entries() {
                self.charge(algorithm.len())?;
                self.charge(digest.len())?;
            }
            if let pakro_index::simple::CoreMetadataAvailability::Available { hashes } =
                file.core_metadata()
            {
                for (algorithm, digest) in hashes.entries() {
                    self.charge(algorithm.len())?;
                    self.charge(digest.len())?;
                }
            }
            if let PythonDistributionKind::Wheel(wheel) = file.kind() {
                self.charge(wheel.name.len())?;
                self.charge(wheel.version.len())?;
                for value in wheel
                    .tags
                    .python
                    .iter()
                    .chain(&wheel.tags.abi)
                    .chain(&wheel.tags.platform)
                {
                    self.charge(value.len())?;
                }
                if let Some(build) = &wheel.build {
                    for value in [build.raw(), build.number(), build.suffix()] {
                        self.charge(value.len())?;
                    }
                }
            }
        }
        for locator in project
            .relations()
            .tracks()
            .iter()
            .chain(project.relations().alternate_locations())
        {
            self.charge(locator.url().as_str().len())?;
        }
        if let Some(status) = project.status() {
            self.charge(status.raw().len())?;
            if let Some(reason) = status.reason() {
                self.charge(reason.len())?;
            }
        }
        Ok(())
    }

    fn finish(
        mut self,
        plan: NativePlan,
        policy_notices: BTreeMap<CandidateKey, Vec<PolicyNotice>>,
    ) -> RegistryDepotResult<RegistryPreparation<'root, 'config>> {
        self.check_live()?;
        let usage = RegistryDepotUsage {
            retained_bytes: self.retained_bytes,
            retained_utf8: self.retained_utf8,
            steps: self.steps,
            projects: self.projects.len(),
            metadata: self.metadata.len() + self.conda.len(),
            policy_work: self.policy_usage.usage().0,
            policy_utf8: self.policy_usage.usage().1,
        };
        let mut owners = BTreeMap::new();
        let mut conda = BTreeMap::new();
        for selected in &plan.selected {
            if let Some(entry) = self.conda.remove(&selected.key) {
                entry.owner.recheck().map_err(|_| RegistryDepotError::Revoked)?;
                if entry.owner.facts().name().as_str() != selected.name {
                    return Err(RegistryDepotError::IdentityMismatch);
                }
                conda.insert(selected.key, entry.owner);
                continue;
            }
            let entry = self
                .metadata
                .remove(&selected.key)
                .ok_or(RegistryDepotError::IdentityMismatch)?;
            if entry.owner.pin().file().project() != selected.name {
                return Err(RegistryDepotError::IdentityMismatch);
            }
            entry.owner.recheck_for(self.root)?;
            if owners.insert(selected.key, entry.owner).is_some() {
                return Err(RegistryDepotError::IdentityMismatch);
            }
        }
        self.check_live()?;
        let prepared = RegistryPreparedPlan {
            root: self.root,
            roots: self.roots,
            root_scopes: self.root_scopes,
            environment: self.environment,
            root_scope: self.context.root_scope,
            semantics: self.context.semantics,
            supported: self.context.supported.clone(),
            deadline: self.context.deadline,
            marker_limits: self.context.limits.markers,
            plan,
            owners,
            policy_notices,
            usage,
        };
        if conda.is_empty() {
            Ok(RegistryPreparation::Ready(prepared))
        } else {
            Ok(RegistryPreparation::Mixed(MixedRegistryPreparedPlan { prepared, conda }))
        }
    }
}

fn project_session<'a>(session: &PythonSourceSession<'a>) -> PythonSourceSession<'a> {
    PythonSourceSession {
        registry: session.registry,
        auth_scope: session.auth_scope,
        credentials: session.credentials,
        auth_origins: session.auth_origins,
        transport: session.transport,
    }
}
fn file_session<'a>(session: &SourceFileSession<'a>) -> SourceFileSession<'a> {
    SourceFileSession {
        credential_ref: session.credential_ref,
        auth_scope: session.auth_scope,
        credentials: session.credentials,
        auth_origins: session.auth_origins,
        transport: session.transport,
    }
}
fn stage_error(deadline: Instant, fallback: RegistryDepotError) -> RegistryDepotError {
    if Instant::now() >= deadline {
        RegistryDepotError::Deadline
    } else {
        fallback
    }
}
enum MetadataObservation<'root> {
    Wheel(RegistryMetadataOwner<'root>),
    Build(BuildOwner<'root>),
}
impl fmt::Debug for ResolveRegistryDepot<'_, '_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("ResolveRegistryDepot")
            .field("roots", &self.roots.len())
            .field("projects", &self.projects.len())
            .field("metadata", &self.metadata.len())
            .finish_non_exhaustive()
    }
}
impl MetadataDepot for ResolveRegistryDepot<'_, '_> {
    fn project(&self, name: &str) -> Option<&[CandidateVersion]> {
        self.projects
            .get(name)
            .map(|entry| entry.candidates.as_slice())
    }
    fn metadata(&self, key: CandidateKey) -> Option<&CandidateMetadata> {
        self.conda.get(&key).map(|entry| &entry.input)
            .or_else(|| self.metadata.get(&key).map(|entry| &entry.input))
    }
}

pub(crate) struct RegistryPreparedPlan<'root> {
    root: &'root BoundPythonLock,
    roots: Vec<PythonRequirementSyntax>,
    root_scopes: Option<Vec<RegistryRootScope>>,
    environment: RegistryEnvironment,
    root_scope: RegistryRootScope,
    semantics: MarkerSemantics,
    supported: SupportedWheelTags,
    deadline: Instant,
    marker_limits: PythonMarkerLimits,
    plan: NativePlan,
    owners: BTreeMap<CandidateKey, RegistryMetadataOwner<'root>>,
    #[allow(dead_code)]
    policy_notices: BTreeMap<CandidateKey, Vec<PolicyNotice>>,
    usage: RegistryDepotUsage,
}

/// Mixed preparation keeps fixed Conda evidence separate from registry pins.
pub(crate) struct MixedRegistryPreparedPlan<'root> {
    prepared: RegistryPreparedPlan<'root>,
    conda: BTreeMap<CandidateKey, conda_metadata::CondaDistribution<'root>>,
}
impl<'root> RegistryPreparedPlan<'root> {
    pub(in crate::packages::python_resolution::source) fn from_replayed(
        root: &'root BoundPythonLock,
        roots: Vec<PythonRequirementSyntax>,
        root_scopes: Option<Vec<RegistryRootScope>>,
        target: super::locked_graph::FrozenRegistryTarget,
        owners: BTreeMap<CandidateKey, RegistryMetadataOwner<'root>>,
        derived: crate::packages::python_resolution::graph_check::DerivedGraphData,
        deadline: Instant,
        retained_utf8: usize,
    ) -> Result<Self, super::locked_graph::LockedGraphError> {
        use super::locked_graph::LockedGraphError;
        use pakro_resolver::python_native::SelectedCandidate;
        root.recheck().map_err(|_| LockedGraphError::Revoked)?;
        let mut selected = owners
            .iter()
            .map(|(key, owner)| SelectedCandidate {
                name: owner.facts().name().as_str().to_owned(),
                key: *key,
                version: owner.facts().version().to_owned(),
                requested_extras: derived.extras.get(key).cloned().unwrap_or_default(),
            })
            .collect::<Vec<_>>();
        selected.sort_by(|a, b| a.name.cmp(&b.name));
        let retained_bytes = owners.values().try_fold(0u64, |total, owner| {
            total
                .checked_add(owner.pin().size())
                .and_then(|n| {
                    if owner.build_record().is_some() {
                        n.checked_add(owner.output_size())
                    } else {
                        Some(n)
                    }
                })
                .ok_or(LockedGraphError::Limit)
        })?;
        let metadata_count = owners.len();
        Ok(Self {
            root,
            roots,
            root_scopes,
            environment: RegistryEnvironment::from_checked(target.environment()),
            root_scope: target.with_root_scope(|scope| match scope {
                PythonMarkerScope::Environment => RegistryRootScope::Environment,
                PythonMarkerScope::Dependency { requested_extras } => {
                    RegistryRootScope::ProjectExtras(
                        requested_extras
                            .iter()
                            .map(|value| (*value).to_owned())
                            .collect(),
                    )
                }
                PythonMarkerScope::Lock {
                    selected_extras,
                    dependency_groups,
                } => RegistryRootScope::Lock {
                    extras: selected_extras
                        .iter()
                        .map(|value| (*value).to_owned())
                        .collect(),
                    groups: dependency_groups
                        .iter()
                        .map(|value| (*value).to_owned())
                        .collect(),
                },
            }),
            semantics: target.semantics(),
            supported: target.supported().clone(),
            deadline,
            marker_limits: Default::default(),
            plan: NativePlan { selected },
            owners,
            policy_notices: BTreeMap::new(),
            usage: RegistryDepotUsage {
                retained_bytes,
                retained_utf8,
                steps: 0,
                projects: 0,
                metadata: metadata_count,
                policy_work: 0,
                policy_utf8: 0,
            },
        })
    }
}
impl<'root> MixedRegistryPreparedPlan<'root> {
    pub(crate) fn usage(&self) -> RegistryDepotUsage {
        self.prepared.usage
    }
    pub(crate) fn into_prepared(self) -> Result<RegistryPreparedPlan<'root>, Self> {
        if self.conda.is_empty() {
            Ok(self.prepared)
        } else {
            Err(self)
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(in crate::packages::python_resolution::source) fn from_replayed(
        root: &'root BoundPythonLock,
        roots: Vec<PythonRequirementSyntax>,
        root_scopes: Option<Vec<RegistryRootScope>>,
        target: super::locked_graph::FrozenRegistryTarget,
        owners: BTreeMap<CandidateKey, RegistryMetadataOwner<'root>>,
        conda: BTreeMap<CandidateKey, conda_metadata::CondaDistribution<'root>>,
        derived: crate::packages::python_resolution::graph_check::DerivedGraphData,
        deadline: Instant,
        retained_utf8: usize,
    ) -> Result<Self, super::locked_graph::LockedGraphError> {
        use super::locked_graph::LockedGraphError;
        use pakro_resolver::python_native::SelectedCandidate;
        for owner in conda.values() {
            owner.recheck().map_err(|_| LockedGraphError::Revoked)?;
        }
        let conda_extras: BTreeMap<_, _> = conda
            .keys()
            .map(|key| (*key, derived.extras.get(key).cloned().unwrap_or_default()))
            .collect();
        let mut prepared = RegistryPreparedPlan::from_replayed(
            root,
            roots,
            root_scopes,
            target,
            owners,
            derived,
            deadline,
            retained_utf8,
        )?;
        for (key, owner) in &conda {
            prepared.plan.selected.push(SelectedCandidate {
                name: owner.facts().name().as_str().to_owned(),
                key: *key,
                version: owner.facts().version().to_owned(),
                requested_extras: conda_extras.get(key).cloned().unwrap_or_default(),
            });
        }
        prepared.plan.selected.sort_by(|a, b| a.name.cmp(&b.name));
        prepared.usage.metadata += conda.len();
        Ok(Self { prepared, conda })
    }
}
impl<'root> RegistryPreparedPlan<'root> {
    pub(crate) fn into_mixed(self) -> MixedRegistryPreparedPlan<'root> {
        MixedRegistryPreparedPlan { prepared: self, conda: BTreeMap::new() }
    }
    #[cfg(test)]
    pub(crate) fn policy_notices(&self, key: CandidateKey) -> &[PolicyNotice] {
        self.policy_notices
            .get(&key)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(crate) fn roots(&self) -> &[PythonRequirementSyntax] {
        &self.roots
    }
    pub(crate) fn environment(&self) -> PythonMarkerEnvironment<'_> {
        self.environment.view()
    }
    #[cfg(test)]
    pub(crate) fn root_scope(&self) -> &RegistryRootScope {
        &self.root_scope
    }
    pub(crate) fn with_root_scopes<T>(
        &self,
        use_scopes: impl FnOnce(
            crate::packages::python_resolution::graph_check::RootMarkerScopes<'_>,
        ) -> T,
    ) -> T {
        use crate::packages::python_resolution::graph_check::RootMarkerScopes;
        match &self.root_scopes {
            Some(scopes) => use_scopes(RootMarkerScopes::OwnedDeclarations(scopes)),
            None => self
                .root_scope
                .with_scope(|scope| use_scopes(RootMarkerScopes::Uniform(scope))),
        }
    }
    pub(crate) fn semantics(&self) -> MarkerSemantics {
        self.semantics
    }
    pub(crate) fn supported(&self) -> &SupportedWheelTags {
        &self.supported
    }
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
    pub(crate) fn marker_limits(&self) -> PythonMarkerLimits {
        self.marker_limits
    }
    pub(crate) fn plan(&self) -> &NativePlan {
        &self.plan
    }
    pub(crate) fn usage(&self) -> RegistryDepotUsage {
        self.usage
    }
    pub(crate) fn owner(&self, key: CandidateKey) -> Option<&RegistryMetadataOwner<'_>> {
        self.owners.get(&key)
    }
    pub(crate) fn recheck_for(&self, root: &BoundPythonLock) -> RegistryDepotResult<()> {
        if !std::ptr::eq(self.root, root) {
            return Err(RegistryDepotError::Revoked);
        }
        self.root
            .recheck()
            .map_err(|_| RegistryDepotError::Revoked)?;
        for owner in self.owners.values() {
            owner.recheck_for(root)?;
        }
        Ok(())
    }
}
impl fmt::Debug for RegistryPreparedPlan<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("RegistryPreparedPlan")
            .field("plan", &self.plan)
            .field("original_roots", &self.roots.len())
            .finish_non_exhaustive()
    }
}

enum BuildOwner<'root> {
    Fresh(FreshPinnedArtifact<'root>),
    Locked(LockedRegistryArtifact<'root>),
}
pub(crate) struct RegistryBuildContinuation<'root, 'config> {
    depot: ResolveRegistryDepot<'root, 'config>,
    candidate: CandidateKey,
    source: BuildOwner<'root>,
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct RegistryDepotUsage {
    pub retained_bytes: u64,
    pub retained_utf8: usize,
    pub steps: usize,
    pub projects: usize,
    pub metadata: usize,
    pub policy_work: usize,
    pub policy_utf8: usize,
}
impl<'root, 'config> RegistryBuildContinuation<'root, 'config> {
    pub(crate) fn pin(&self) -> &ContentPin {
        match &self.source {
            BuildOwner::Fresh(value) => value.pin(),
            BuildOwner::Locked(value) => value.pin(),
        }
    }
    /// Locator from this continuation's actual selected project observation.
    pub(crate) fn observed_url(&self) -> RegistryDepotResult<&str> {
        self.depot.check_live()?;
        let file = self.depot.files.get(&self.candidate).ok_or(RegistryDepotError::IdentityMismatch)?;
        let project = self.depot.projects.get(&file.project).and_then(|entry| entry.owner.as_ref())
            .ok_or(RegistryDepotError::IdentityMismatch)?;
        Ok(project.data.project.files().get(file.file_index)
            .ok_or(RegistryDepotError::IdentityMismatch)?.locator().url().as_str())
    }

    #[cfg(test)]
    pub(crate) fn registry_context(&self) -> RegistryDepotContext<'config> {
        self.depot.context.clone()
    }
    pub(crate) fn usage(&self) -> RegistryDepotUsage {
        RegistryDepotUsage {
            retained_bytes: self.depot.retained_bytes,
            retained_utf8: self.depot.retained_utf8,
            steps: self.depot.steps,
            projects: self.depot.projects.len(),
            metadata: self.depot.metadata.len(),
            policy_work: self.depot.policy_usage.usage().0,
            policy_utf8: self.depot.policy_usage.usage().1,
        }
    }
    pub(crate) fn source_verified_copy(
        &mut self,
        scratch: &Path,
    ) -> RegistryDepotResult<crate::artifact_snapshot::VerifiedArtifact> {
        self.depot.check_live()?;
        self.source.recheck_for(self.depot.root)?;
        let pin = self.pin().clone();
        let retained = self
            .depot
            .retained_bytes
            .checked_add(pin.size())
            .filter(|n| *n <= self.depot.context.limits.max_retained_bytes)
            .ok_or_else(|| {
                RegistryDepotError::Limit(format!(
                    "max_retained_bytes ({} + {} > {})",
                    self.depot.retained_bytes,
                    pin.size(),
                    self.depot.context.limits.max_retained_bytes
                ))
            })?;
        self.source
            .seek(SeekFrom::Start(0))
            .map_err(|e| RegistryDepotError::Build(format!("rewind source archive: {e}")))?;
        let copy = crate::artifact_snapshot::spool_verified_reader(
            super::caller_deadline::Reader::new(
                &mut self.source,
                Some(self.depot.context.deadline),
            ),
            pin.file().filename(),
            pin.digest(),
            self.depot.context.limits.source.transfer.max_wire_bytes,
            scratch,
        )
        .map_err(|e| {
            stage_error(
                self.depot.context.deadline,
                RegistryDepotError::Build(format!("copy source archive: {e}")),
            )
        })?;
        self.depot.check_live()?;
        self.source.recheck_for(self.depot.root)?;
        if copy.size() != pin.size() {
            return Err(RegistryDepotError::IdentityMismatch);
        }
        self.depot.retained_bytes = retained;
        Ok(copy)
    }
}
pub(crate) struct RegistrySourceContinuation<'root, 'config> {
    #[allow(dead_code)]
    depot: ResolveRegistryDepot<'root, 'config>,
    #[allow(dead_code)]
    declaration: String,
    #[allow(dead_code)]
    request: RegistrySourceRequest,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegistrySourceRequest {
    Root {
        declaration: usize,
    },
    Dependency {
        parent: CandidateKey,
        declaration: usize,
    },
}
impl RegistrySourceContinuation<'_, '_> {
    #[cfg(test)]
    pub(crate) fn declaration_for_source_binding(&self) -> &str {
        &self.declaration
    }
    #[cfg(test)]
    pub(crate) fn request(&self) -> RegistrySourceRequest {
        self.request
    }
}
pub(crate) struct RegistryPolicyContinuation<'root, 'config> {
    #[allow(dead_code)]
    depot: ResolveRegistryDepot<'root, 'config>,
}
pub(crate) enum RegistryPreparation<'root, 'config> {
    Ready(RegistryPreparedPlan<'root>),
    Mixed(MixedRegistryPreparedPlan<'root>),
    NeedsBuild(RegistryBuildContinuation<'root, 'config>),
    NeedsSourceAdapter(#[allow(dead_code)] RegistrySourceContinuation<'root, 'config>),
    NeedsConstraintPolicy(#[allow(dead_code)] RegistryPolicyContinuation<'root, 'config>),
}
impl fmt::Debug for RegistryPreparation<'_, '_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Ready(_) => "RegistryPreparation::Ready",
            Self::Mixed(_) => "RegistryPreparation::Mixed",
            Self::NeedsBuild(_) => "RegistryPreparation::NeedsBuild",
            Self::NeedsSourceAdapter(_) => "RegistryPreparation::NeedsSourceAdapter",
            Self::NeedsConstraintPolicy(_) => "RegistryPreparation::NeedsConstraintPolicy",
        })
    }
}

#[cfg(test)]
#[path = "registry_depot/tests.rs"]
mod tests;
