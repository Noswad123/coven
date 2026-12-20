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
pub(crate) struct SharedStop(
    Arc<AtomicBool>,
    #[cfg(all(test, target_os = "linux"))]
    Arc<std::sync::OnceLock<super::group_admission::FencePin>>,
);
impl SharedStop {
    pub(crate) fn new() -> Self {
        Self(
            Arc::new(AtomicBool::new(false)),
            #[cfg(all(test, target_os = "linux"))]
            Arc::new(std::sync::OnceLock::new()),
        )
    }
    pub(crate) fn close(&self) {
        #[cfg(all(test, target_os = "linux"))]
        self.fence_normal();
        self.0.store(true, Ordering::Release);
        // Cover a concurrent installation between the first hook and the store.
        #[cfg(all(test, target_os = "linux"))]
        self.fence_normal();
    }
    pub(crate) fn is_closed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn install_normal_fence(&self, pin: super::group_admission::FencePin) -> Result<()> {
        if let Err(pin) = self.1.set(pin) {
            pin.fence();
            self.fence_normal();
            return Err(crate::Error("group_normal_fence_already_installed"));
        }
        self.observe_normal_stop()
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn fence_normal(&self) {
        if let Some(pin) = self.1.get() {
            pin.fence();
        }
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn normal_fence_installed(&self) -> bool {
        self.1.get().is_some()
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn installed_normal_fence(&self) -> Result<super::group_admission::FencePin> {
        self.1
            .get()
            .cloned()
            .ok_or(crate::Error("group_normal_fence_missing"))
    }
    /// Observes bare Stop writes; it cannot intercept arbitrary AtomicBool stores.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn observe_normal_stop(&self) -> Result<()> {
        if self.is_closed() {
            self.fence_normal();
            return Err(crate::Error("team_controller_stopped"));
        }
        Ok(())
    }
}
pub(crate) struct ControlUnit {
    deadline: Instant,
    stop: SharedStop,
    #[cfg(all(test, target_os = "linux"))]
    native: std::sync::OnceLock<Arc<crate::coordination::native::EffectBudget>>,
}

/// A borrowed original controlled budget or the legacy call-local wrapper.
/// Neither variant supplies execution or selection authority.
pub(super) enum NativeBudget<'a> {
    Original(&'a crate::coordination::native::EffectBudget),
    Legacy(crate::coordination::native::EffectBudget),
}
impl std::ops::Deref for NativeBudget<'_> {
    type Target = crate::coordination::native::EffectBudget;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Original(budget) => budget,
            Self::Legacy(budget) => budget,
        }
    }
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
        let unit = Self {
            deadline,
            stop,
            #[cfg(all(test, target_os = "linux"))]
            native: std::sync::OnceLock::new(),
        };
        unit.check()?;
        Ok(unit)
    }
    /// Bind once at the trusted controlled factory, before projection/selection.
    /// Actual T object identity is checked by that factory's retained association.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn bind_controlled_native_budget(
        &self,
        budget: Arc<crate::coordination::native::EffectBudget>,
    ) -> Result<()> {
        self.check()?;
        budget.check()?;
        require(
            budget.same_unit(self.deadline, &self.stop.flag())
                && self.deadline.saturating_duration_since(Instant::now())
                    <= Duration::from_secs(120),
            "team_controller_native_unit_binding",
        )?;
        self.native
            .set(budget)
            .map_err(|_| crate::Error("team_controller_native_unit_already_bound"))
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn controlled_native_budget(
        &self,
    ) -> Result<&Arc<crate::coordination::native::EffectBudget>> {
        let budget = self
            .native
            .get()
            .ok_or(crate::Error("team_controller_native_unit_unbound"))?;
        self.check()?;
        require(
            budget.same_unit(self.deadline, &self.stop.flag()),
            "team_controller_native_unit_binding",
        )?;
        budget.check()?;
        Ok(budget)
    }
    pub(super) fn native_budget(&self) -> Result<NativeBudget<'_>> {
        #[cfg(all(test, target_os = "linux"))]
        if self.native.get().is_some() {
            return Ok(NativeBudget::Original(
                self.controlled_native_budget()?.as_ref(),
            ));
        }
        crate::coordination::native::EffectBudget::new(self.deadline, self.stop.flag())
            .map(NativeBudget::Legacy)
    }
    pub(crate) fn check(&self) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        self.stop.observe_normal_stop()?;
        #[cfg(not(all(test, target_os = "linux")))]
        require(!self.stop.is_closed(), "team_controller_stopped")?;
        let result = require(Instant::now() < self.deadline, "team_controller_deadline");
        #[cfg(all(test, target_os = "linux"))]
        if result.is_err() {
            self.stop.fence_normal();
        }
        result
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

#[cfg(all(test, target_os = "linux"))]
mod controlled_native_budget_tests {
    use super::*;
    use crate::coordination::native::EffectBudget;

    #[test]
    fn duplicate_binding_rejects_even_the_same_original_arc() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let stop = SharedStop::new();
        let unit = ControlUnit::new(deadline, stop.clone()).unwrap();
        let native = Arc::new(EffectBudget::new(deadline, stop.flag()).unwrap());
        unit.bind_controlled_native_budget(native.clone()).unwrap();
        assert_eq!(
            unit.bind_controlled_native_budget(native.clone())
                .unwrap_err()
                .code(),
            "team_controller_native_unit_already_bound"
        );
        assert!(Arc::ptr_eq(
            unit.controlled_native_budget().unwrap(),
            &native
        ));
        assert_eq!(unit.deadline(), deadline);
    }

    #[test]
    fn mismatched_deadline_or_stop_arc_rejects_without_binding_or_rebase() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let stop = SharedStop::new();
        let unit = ControlUnit::new(deadline, stop.clone()).unwrap();
        let wrong_deadline =
            Arc::new(EffectBudget::new(deadline + Duration::from_millis(1), stop.flag()).unwrap());
        let wrong_stop = Arc::new(EffectBudget::new(deadline, SharedStop::new().flag()).unwrap());
        for candidate in [wrong_deadline, wrong_stop] {
            assert_eq!(
                unit.bind_controlled_native_budget(candidate)
                    .unwrap_err()
                    .code(),
                "team_controller_native_unit_binding"
            );
            assert_eq!(
                unit.controlled_native_budget().err().unwrap().code(),
                "team_controller_native_unit_unbound"
            );
            assert_eq!(unit.deadline(), deadline);
            assert!(Arc::ptr_eq(&unit.stop().flag(), &stop.flag()));
        }
    }

    #[test]
    fn repeated_native_views_borrow_the_actual_bound_budget_object() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let stop = SharedStop::new();
        let unit = ControlUnit::new(deadline, stop.clone()).unwrap();
        let native = Arc::new(EffectBudget::new(deadline, stop.flag()).unwrap());
        unit.bind_controlled_native_budget(native.clone()).unwrap();
        let first = unit.native_budget().unwrap();
        let second = unit.native_budget().unwrap();
        assert!(matches!(&first, NativeBudget::Original(_)));
        assert!(matches!(&second, NativeBudget::Original(_)));
        assert!(std::ptr::eq(&*first, native.as_ref()));
        assert!(std::ptr::eq(&*second, native.as_ref()));
        assert!(std::ptr::eq(&*first, &*second));
        assert_eq!(unit.deadline(), deadline);
    }

    #[test]
    fn unbound_legacy_native_view_keeps_production_three_second_limit() {
        let deadline = Instant::now() + Duration::from_secs(30);
        let unit = ControlUnit::new(deadline, SharedStop::new()).unwrap();
        assert_eq!(
            unit.native_budget().err().unwrap().code(),
            "controller_effect_unit_limit"
        );
        assert_eq!(
            unit.controlled_native_budget().err().unwrap().code(),
            "team_controller_native_unit_unbound"
        );
        assert_eq!(unit.deadline(), deadline);
    }
}
