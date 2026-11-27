//! Actual high-water resource facts from the one original inspection.

use eyre::Result;

use super::WheelLimits;

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct InspectionUsage {
    pub archive_bytes: u64,
    pub directory_bytes: u64,
    pub candidate_work_bytes: u64,
    pub members: u64,
    pub member_bytes: u64,
    pub total_uncompressed: u64,
    pub metadata_bytes: usize,
    pub record_rows: usize,
    pub record_field_bytes: usize,
    pub header_fields: usize,
    pub tag_triples: usize,
}

impl InspectionUsage {
    pub(super) fn check(&self, _limits: WheelLimits) -> Result<()> {
        let _ = (
            self.archive_bytes,
            self.directory_bytes,
            self.candidate_work_bytes,
            self.members,
            self.member_bytes,
            self.total_uncompressed,
            self.metadata_bytes,
            self.record_rows,
            self.record_field_bytes,
            self.header_fields,
            self.tag_triples,
        );
        Ok(())
    }
}
