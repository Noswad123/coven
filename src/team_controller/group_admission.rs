//! Private two-group admission bookkeeping, never execution or completion authority.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

const READY1: u8 = 0;
const ACTIVE1: u8 = 1;
const READY2: u8 = 2;
const ACTIVE2: u8 = 3;
const CLOSED: u8 = 4;
const FENCED: u8 = 0x80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompletionDisposition {
    FollowVerify,
    Terminal,
}

pub(crate) struct NormalAdmission(Arc<AtomicU8>, CompletionDisposition);

/// Closed pure-atomic stop hook. Contains no owner, gate, callback or issuer.
#[derive(Clone)]
pub(crate) struct FencePin(Arc<AtomicU8>);
impl FencePin {
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(crate) fn require_active_reserve(&self) -> Result<()> {
        require(
            self.0.load(Ordering::Acquire) == ACTIVE1,
            "group_member_admission_fenced",
        )
    }
    pub(crate) fn require_active_declare(&self) -> Result<()> {
        require(
            self.0.load(Ordering::Acquire) == ACTIVE2,
            "group_declare_admission_fenced",
        )
    }
    pub(crate) fn fence(&self) {
        self.0.fetch_or(FENCED, Ordering::AcqRel);
    }
    pub(crate) fn is_fenced(&self) -> bool {
        self.0.load(Ordering::Acquire) & FENCED != 0
    }
}
impl NormalAdmission {
    pub(crate) fn matches_fence(&self, pin: &FencePin) -> bool {
        Arc::ptr_eq(&self.0, &pin.0)
    }
    pub(crate) fn new() -> Self {
        Self::with_disposition(CompletionDisposition::FollowVerify)
    }
    pub(crate) fn terminal() -> Self {
        Self::with_disposition(CompletionDisposition::Terminal)
    }
    fn with_disposition(disposition: CompletionDisposition) -> Self {
        Self(Arc::new(AtomicU8::new(READY1)), disposition)
    }
    pub(crate) fn disposition(&self) -> CompletionDisposition {
        self.1
    }
    pub(crate) fn fence_pin(&self) -> FencePin {
        FencePin(self.0.clone())
    }
    fn advance(&self, from: u8, to: u8) -> Result<()> {
        self.0
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| crate::Error("group_normal_admission_refused"))
    }
    pub(crate) fn begin_reserve_import(&self) -> Result<()> {
        self.advance(READY1, ACTIVE1)
    }
    /// The trusted facade must first consume completion and retire actual reads.
    pub(crate) fn complete_reserve_import(&self) -> Result<()> {
        self.advance(
            ACTIVE1,
            match self.1 {
                CompletionDisposition::FollowVerify => READY2,
                CompletionDisposition::Terminal => CLOSED,
            },
        )
    }
    pub(crate) fn begin_verify_declare(&self) -> Result<()> {
        self.advance(READY2, ACTIVE2)
    }
    pub(crate) fn finish_verify_declare(&self) -> Result<()> {
        self.advance(ACTIVE2, CLOSED)
    }
}
impl Drop for NormalAdmission {
    fn drop(&mut self) {
        self.fence_pin().fence();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_two_groups_reject_busy_replay_and_third_group() {
        let a = NormalAdmission::new();
        assert!(a.begin_verify_declare().is_err());
        a.begin_reserve_import().unwrap();
        assert!(a.begin_reserve_import().is_err());
        a.complete_reserve_import().unwrap();
        assert!(a.complete_reserve_import().is_err());
        a.begin_verify_declare().unwrap();
        a.finish_verify_declare().unwrap();
        assert!(a.begin_reserve_import().is_err());
        assert!(a.begin_verify_declare().is_err());
    }

    #[test]
    fn sticky_fence_wins_before_completion_or_next_admission() {
        let a = NormalAdmission::new();
        a.begin_reserve_import().unwrap();
        a.fence_pin().fence();
        assert!(a.complete_reserve_import().is_err());
        let b = NormalAdmission::new();
        b.begin_reserve_import().unwrap();
        b.complete_reserve_import().unwrap();
        b.fence_pin().fence();
        assert!(b.begin_verify_declare().is_err());
    }

    #[test]
    fn shared_stop_clones_share_once_installed_fence_and_flag() {
        let stop = crate::team_controller::budget::SharedStop::new();
        let before = stop.clone();
        let a = NormalAdmission::new();
        stop.install_normal_fence(a.fence_pin()).unwrap();
        assert!(Arc::ptr_eq(&stop.flag(), &before.flag()));
        before.close();
        assert!(a.fence_pin().is_fenced());
        assert!(stop.is_closed());
        assert!(stop.install_normal_fence(a.fence_pin()).is_err());
    }

    #[test]
    fn already_closed_stop_refuses_install_and_fences_new_pin() {
        let stop = crate::team_controller::budget::SharedStop::new();
        stop.close();
        let a = NormalAdmission::new();
        assert!(stop.install_normal_fence(a.fence_pin()).is_err());
        assert!(a.fence_pin().is_fenced());
    }

    #[test]
    fn busy_original_gate_try_lock_refuses_and_fences_without_wait() {
        let gate = crate::team_controller::host::ExecutionGate::new();
        let a = NormalAdmission::new();
        gate.stop_flag()
            .install_normal_fence(a.fence_pin())
            .unwrap();
        let held = gate.lock_open().unwrap();
        assert!(gate.try_lock_open().is_err());
        assert!(a.fence_pin().is_fenced());
        drop(held);
    }

    #[test]
    fn scope_drop_fences_retained_pin_without_stopping_read_custody() {
        let stop = crate::team_controller::budget::SharedStop::new();
        let a = NormalAdmission::new();
        let pin = a.fence_pin();
        stop.install_normal_fence(pin.clone()).unwrap();
        drop(a);
        assert!(pin.is_fenced());
        assert!(!stop.is_closed());
    }

    #[test]
    fn observed_bare_stop_write_fences_but_is_not_intercepted() {
        let stop = crate::team_controller::budget::SharedStop::new();
        let a = NormalAdmission::new();
        stop.install_normal_fence(a.fence_pin()).unwrap();
        stop.flag().store(true, Ordering::Release);
        assert!(!a.fence_pin().is_fenced());
        assert!(stop.observe_normal_stop().is_err());
        assert!(a.fence_pin().is_fenced());
    }

    #[test]
    fn terminal_completion_closes_without_next_group_or_replay() {
        let a = NormalAdmission::terminal();
        assert_eq!(a.disposition(), CompletionDisposition::Terminal);
        assert!(a.complete_reserve_import().is_err());
        assert!(a.begin_verify_declare().is_err());
        a.begin_reserve_import().unwrap();
        a.complete_reserve_import().unwrap();
        assert!(!a.fence_pin().is_fenced());
        assert!(a.fence_pin().require_active_reserve().is_err());
        assert!(a.complete_reserve_import().is_err());
        assert!(a.begin_reserve_import().is_err());
        assert!(a.begin_verify_declare().is_err());
        assert!(a.finish_verify_declare().is_err());
    }

    #[test]
    fn terminal_stop_fence_wins_before_completion() {
        let a = NormalAdmission::terminal();
        a.begin_reserve_import().unwrap();
        a.fence_pin().fence();
        assert!(a.complete_reserve_import().is_err());
        assert!(a.begin_verify_declare().is_err());
    }
}
