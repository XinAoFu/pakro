//! Simple atomic lockfile writes without backup-journal / PendingRecovery gates.

use crate::libraries::project::snapshot::ObservedProjectInputs;
use crate::programs::OperationContext;
use eyre::{ContextCompat, Result, ensure};
use pakro_store::control::StoreWriter;
use std::io::Write;
use std::path::Path;
use uuid::Uuid;

pub(crate) fn own_pending_lock_commit(
    context: &OperationContext,
    _observed: &ObservedProjectInputs,
) -> Result<bool> {
    context.checkpoint()?;
    Ok(false)
}

pub(crate) fn ensure_project_consistent(
    context: &OperationContext,
    _observed: &ObservedProjectInputs,
) -> Result<()> {
    context.checkpoint()?;
    Ok(())
}

pub(crate) fn ensure_identity_consistent(context: &OperationContext, _project: Uuid) -> Result<()> {
    context.checkpoint()?;
    Ok(())
}

pub(super) fn project_state(
    model: &crate::packages::python_environment::model::CatalogModel,
    project: Uuid,
) -> [u8; 32] {
    use sha2::Digest as _;
    let mut hash = sha2::Sha256::new_with_prefix(b"pakro.project-selection-state.v1");
    for (key, stamp) in model
        .selection_slots()
        .filter(|(key, _)| key.project() == project)
    {
        hash.update(key.group().as_bytes());
        hash.update([0]);
        hash.update(key.target());
        hash.update(stamp.revision().to_le_bytes());
        hash.update(stamp.transaction().as_bytes());
        hash.update(stamp.generation().unwrap_or("").as_bytes());
        hash.update([0]);
        hash.update(stamp.language().unwrap_or("").as_bytes());
        hash.update([0]);
    }
    hash.finalize().into()
}

pub(crate) struct PendingProjectProtection {
    pub journal: String,
    pub project: Uuid,
    pub transaction: Uuid,
    pub references: Vec<[u8; 32]>,
}

pub(crate) fn pending_protections(
    _context: &OperationContext,
) -> Result<Vec<PendingProjectProtection>> {
    Ok(Vec::new())
}

pub(crate) fn pending_reference_chains(
    _context: &OperationContext,
    _target: [u8; 32],
) -> Result<Vec<String>> {
    Ok(Vec::new())
}

pub(super) struct PendingLockCommit;

impl PendingLockCommit {
    pub(super) fn apply(
        context: &OperationContext,
        _observed: &ObservedProjectInputs,
        _writer: std::sync::Arc<StoreWriter>,
        _project: Uuid,
        _transaction: Uuid,
        _expected_revision: u64,
        _expected_project: [u8; 32],
        _references: Vec<String>,
        path: &Path,
        bytes: &[u8],
    ) -> Result<Self> {
        ensure!(
            context.policy().writes.project_selection
                && context.policy().writes.lockfile
                && !context.policy().locked,
            "operation policy forbids lock publication"
        );
        let parent = path.parent().context("lockfile path has no parent")?;
        let mut tmp = tempfile::NamedTempFile::with_prefix_in(".pakro.lock.", parent)?;
        tmp.write_all(bytes)?;
        tmp.flush()?;
        if let Ok(meta) = std::fs::metadata(path) {
            let _ = tmp.as_file().set_permissions(meta.permissions());
        }
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(Self)
    }
    pub(super) fn finalize(self) -> Result<()> {
        Ok(())
    }
}

pub(super) fn commit_cutpoint(_stage: &str) {}

pub(crate) fn recover_project_lock_and_observe(
    _context: &OperationContext,
    _observed: &ObservedProjectInputs,
) -> Result<Option<ObservedProjectInputs>> {
    Ok(None)
}
