//! Absolute, cooperative units. A nested call never gets a renewed allowance.
use super::*;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(crate) struct SharedStop(Arc<AtomicBool>);
impl SharedStop {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
    pub(crate) fn close(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub(crate) fn is_closed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
}
pub(crate) struct ControlUnit {
    deadline: Instant,
    stop: SharedStop,
}
impl ControlUnit {
    pub(crate) fn checked<T, E: Into<crate::Error>>(
        &self,
        action: impl FnOnce() -> std::result::Result<T, E>,
    ) -> Result<T> {
        self.check()?;
        let value = action().map_err(Into::into)?;
        self.check()?;
        Ok(value)
    }
    pub(crate) fn metadata() -> Result<Self> {
        Self::new(Instant::now() + Duration::from_secs(3), SharedStop::new())
    }
    pub(crate) fn new(deadline: Instant, stop: SharedStop) -> Result<Self> {
        let unit = Self { deadline, stop };
        unit.check()?;
        Ok(unit)
    }
    pub(crate) fn check(&self) -> Result<()> {
        require(!self.stop.is_closed(), "team_controller_stopped")?;
        require(Instant::now() < self.deadline, "team_controller_deadline")
    }
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }
    pub(crate) fn stop(&self) -> &SharedStop {
        &self.stop
    }
    pub(crate) fn guard(&self, root: &Path) -> Result<crate::storage::WorkspaceGuard> {
        loop {
            self.check()?;
            match crate::storage::WorkspaceGuard::existing(root, Duration::ZERO) {
                Ok(guard) => {
                    self.check()?;
                    return Ok(guard);
                }
                Err(e) if e.code() == "workspace_lock_busy" => self.pause()?,
                Err(e) => return Err(e),
            }
        }
    }
    pub(crate) fn pause(&self) -> Result<()> {
        self.check()?;
        std::thread::sleep(
            self.deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(10)),
        );
        self.check()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CleanupCall {
    StopAndScope,
    ReserveLookup(usize),
    AdmitLookup(usize),
    CancelPrepare(usize),
    CancelClaim(usize),
    CancelInvoke(usize),
    CancelImport(usize),
    GlobalEvidenceWait,
    Inspect(usize),
    ObservationImport(usize),
    Checkpoint(usize),
    ConcurrentOwnedJoin,
    FinalPublication,
}
impl CleanupCall {
    pub fn allowance(self) -> Duration {
        Duration::from_secs(match self {
            Self::GlobalEvidenceWait => 5,
            Self::ConcurrentOwnedJoin => 2,
            _ => 3,
        })
    }
}
/// No slot reduction is exposed until actual K terminal/no-execution proofs are
/// connected. Unknown slots always retain the full nine-call allowance.
pub(super) fn cleanup_schedule() -> Vec<CleanupCall> {
    let mut calls = vec![CleanupCall::StopAndScope];
    for slot in 0..4 {
        calls.extend([
            CleanupCall::ReserveLookup(slot),
            CleanupCall::AdmitLookup(slot),
            CleanupCall::CancelPrepare(slot),
            CleanupCall::CancelClaim(slot),
            CleanupCall::CancelInvoke(slot),
            CleanupCall::CancelImport(slot),
        ]);
    }
    calls.push(CleanupCall::GlobalEvidenceWait);
    for slot in 0..4 {
        calls.extend([
            CleanupCall::Inspect(slot),
            CleanupCall::ObservationImport(slot),
            CleanupCall::Checkpoint(slot),
        ]);
    }
    calls.extend([
        CleanupCall::ConcurrentOwnedJoin,
        CleanupCall::FinalPublication,
    ]);
    calls
}
pub(super) fn cleanup_bound() -> Duration {
    cleanup_schedule().iter().map(|c| c.allowance()).sum()
}
/// This enrollment currently qualifies only the original control/wait schedule.
/// A smaller serialized limit is not permission to run the maximum schedule.
pub(super) fn enroll_limits(limits: &Limits) -> Result<()> {
    require(
        limits.control_call_ms == 3000 && limits.stop_wait_ms == 5000,
        "team_controller_limits_unenrolled",
    )
}
pub(super) fn admit_floor(limits: &Limits) -> Result<Duration> {
    let floor = Duration::from_millis(limits.admit_wait_ms)
        .checked_add(cleanup_bound())
        .and_then(|n| n.checked_add(Duration::from_secs(9)))
        .ok_or(crate::Error("team_controller_deadline"))?;
    require(
        floor <= Duration::from_millis(limits.batch_ms),
        "team_controller_deadline",
    )?;
    Ok(floor)
}
