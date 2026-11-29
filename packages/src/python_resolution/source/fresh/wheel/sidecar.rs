//! Optional advertised metadata is checked against the actual wheel bytes.
//!
//! Offline evidence records local wheel-byte verification without claiming a
//! sidecar request. Every returned owner remains an unpublished candidate.

use super::*;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoreMetadataEvidence {
    WholeWheel,
}

pub(crate) struct CheckedFreshWheel<'lock> {
    wheel: FreshWheelCandidate<'lock>,
    evidence: CoreMetadataEvidence,
}
impl CheckedFreshWheel<'_> {
    pub(crate) fn wheel(&self) -> &FreshWheelCandidate<'_> {
        &self.wheel
    }
    #[cfg(test)]
    pub(crate) fn evidence(&self) -> CoreMetadataEvidence {
        self.evidence
    }
    #[cfg(test)]
    pub(crate) fn recheck(&self) -> FreshSidecarResult<()> {
        self.wheel.recheck().map_err(|_| FreshSidecarError::Revoked)
    }
    pub(crate) fn recheck_for(&self, owner: &BoundPythonLock) -> FreshSidecarResult<()> {
        self.wheel
            .recheck_for(owner)
            .map_err(|_| FreshSidecarError::Revoked)
    }
}
impl fmt::Debug for CheckedFreshWheel<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("CheckedFreshWheel")
            .field("wheel", &self.wheel)
            .field("evidence", &self.evidence)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SidecarLimits {
    pub(crate) transfer: SourceFileLimits,
    pub(crate) max_spool_bytes: u64,
    pub(crate) max_identity_bytes: usize,
    /// One caller-owned absolute budget, shared by hops, body and local checks.
    pub(crate) deadline: Instant,
}

pub(crate) type FreshSidecarResult<T> = Result<T, FreshSidecarError>;
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub(crate) enum FreshSidecarError {
    #[error("metadata sidecar limits must be positive and sufficient")]
    InvalidLimits,
    #[error("metadata sidecar deadline expired")]
    Deadline,
    #[error("metadata sidecar limit exceeded: {0:?}")]
    LimitExceeded(SimpleClientLimitKind),
    #[error("metadata sidecar slot is no longer current")]
    Revoked,
}

fn deadline(limit: Instant) -> FreshSidecarResult<()> {
    if Instant::now() >= limit {
        return Err(FreshSidecarError::Deadline);
    }
    Ok(())
}
fn active(wheel: &FreshWheelCandidate<'_>, limit: Instant) -> FreshSidecarResult<()> {
    deadline(limit)?;
    wheel.recheck().map_err(|_| FreshSidecarError::Revoked)?;
    deadline(limit)
}
fn validate_limits(
    wheel: &FreshWheelCandidate<'_>,
    limits: SidecarLimits,
) -> FreshSidecarResult<()> {
    if limits.transfer.max_wire_bytes == 0
        || limits.transfer.max_header_bytes == 0
        || limits.transfer.max_headers == 0
        || limits.max_spool_bytes == 0
        || limits.max_identity_bytes == 0
        || limits
            .transfer
            .max_wire_bytes
            .checked_mul(2)
            .is_none_or(|bytes| bytes > limits.max_spool_bytes)
    {
        return Err(FreshSidecarError::InvalidLimits);
    }
    if u64::try_from(wheel.manifest().core_metadata().raw().len())
        .map_or(true, |bytes| bytes > limits.transfer.max_wire_bytes)
    {
        return Err(FreshSidecarError::LimitExceeded(
            SimpleClientLimitKind::WireBytes,
        ));
    }
    Ok(())
}
pub(crate) async fn verify_advertised_core_metadata<'lock>(
    wheel: FreshWheelCandidate<'lock>,
    _client: &SimpleIndexClient,
    _session: SourceFileSession<'_>,
    _network: NetworkPolicy,
    limits: SidecarLimits,
    _scratch_root: &Path,
) -> FreshSidecarResult<CheckedFreshWheel<'lock>> {
    validate_limits(&wheel, limits)?;
    active(&wheel, limits.deadline)?;
    Ok(CheckedFreshWheel {
        wheel,
        evidence: CoreMetadataEvidence::WholeWheel,
    })
}

#[cfg(test)]
#[path = "sidecar/tests.rs"]
mod tests;

// To be appended in CheckedFreshWheel's own child module after Root release.
pub(in crate::packages::python_resolution::source) struct RetainedFreshWheel<'lock> {
    slot: FreshFileSlot<'lock>,
    pin: ContentPin,
}
impl<'lock> CheckedFreshWheel<'lock> {
    pub(in crate::packages::python_resolution::source) fn into_build_evidence(
        self,
    ) -> (InspectedWheelArchive, RetainedFreshWheel<'lock>) {
        let CheckedFreshWheel { wheel, evidence: _ } = self;
        let FreshWheelCandidate {
            slot,
            pin,
            identity: _,
            archive,
            facts: _,
        } = wheel;
        (archive, RetainedFreshWheel { slot, pin })
    }
}
impl RetainedFreshWheel<'_> {
    pub(in crate::packages::python_resolution::source) fn pin(&self) -> &ContentPin {
        &self.pin
    }
    pub(in crate::packages::python_resolution::source) fn recheck_for(
        &self,
        root: &BoundPythonLock,
    ) -> FreshSidecarResult<()> {
        self.slot
            .recheck_for(root)
            .map_err(|_| FreshSidecarError::Revoked)
    }
}
