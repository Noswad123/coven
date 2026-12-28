//! Nonlocking, one-ID physical evidence probe. Never reserves, repairs or purges.
use super::store::JobIdentity;
use std::fs::File;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetirementState {
    Prepared,
    Retired,
    Purging,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RetirementEvidence {
    pub state: RetirementState,
    pub migration_scopes: Vec<String>,
}

pub(super) fn probe(
    root: &File,
    id: &str,
    expected: JobIdentity,
    deadline: Instant,
    interrupted: &dyn Fn() -> bool,
    remaining_bytes: &mut usize,
) -> std::result::Result<Option<RetirementEvidence>, &'static str> {
    super::removal::retirement_probe(root, id, expected, deadline, interrupted, remaining_bytes)
}
