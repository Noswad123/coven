//! Domain-neutral, process-local retirement. Keys are data, never authority.
use crate::{Result, error::require};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScopeKey([u8; 32]);
impl ScopeKey {
    #[cfg(test)]
    pub(crate) const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

/// Trusted selected-owner admission only: bounded validation of already selected
/// descriptors, exact bytes, and root binding. No discovery, policy selection,
/// clock access, host/user callbacks, or selection/storage effects. Retain only
/// descriptor custody, not this scope's issuer or pins (which would form an
/// ownership cycle), and never call back into this scope. The association is
/// immutable after construction.
pub(crate) trait ScopeAdmission {
    /// Continuation observation: ignore the entry busy latch. A validation
    /// failure retires the scope; transient exclusion belongs only to try_enter.
    fn validate(&self) -> Result<()>;

    /// Entry-only exclusion, never continuation observation. Actual selected
    /// owners must acquire their SAME callback busy latch. None is reserved for
    /// positively recognized ordinary/model consumers, not selected domains.
    fn try_enter(&self) -> Result<Option<ScopeEntryLease>> {
        Ok(None)
    }
}

/// Exclusion only, not scope authority or an owner-forwarding capability. No
/// Clone/serde, issuer custody, callback, filesystem, clock, or thread-local state.
pub(crate) struct ScopeEntryLease {
    busy: Arc<AtomicBool>,
}
impl ScopeEntryLease {
    pub(crate) fn acquire(busy: Arc<AtomicBool>) -> Result<Self> {
        require(
            busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "scope_guard_busy",
        )?;
        Ok(Self { busy })
    }
}
impl Drop for ScopeEntryLease {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
    }
}

struct ScopeState {
    key: ScopeKey,
    mode: AtomicU8,
    stop: Arc<AtomicBool>,
    admission: Option<Arc<dyn ScopeAdmission + Send + Sync>>,
}

/// Custody belongs to the independently qualified owner, never to store aliases.
/// Every generation uses a fresh issuer; retirement cannot be reversed.
pub(crate) struct ScopeIssuer {
    state: Arc<ScopeState>,
}
pub(crate) struct ScopePin {
    state: Arc<ScopeState>,
}
impl ScopeIssuer {
    /// Pure no-admission issuer for ordinary/model proofs, never an actual
    /// selected coordination scope. Actual selected factories use with_admission.
    #[cfg(test)]
    pub(crate) fn new(key: ScopeKey, stop: Arc<AtomicBool>) -> Self {
        Self {
            state: Arc::new(ScopeState {
                key,
                mode: AtomicU8::new(1),
                stop,
                admission: None,
            }),
        }
    }
    /// Only trusted selected owners may install admission. The domain-lifetime
    /// stop latch must never reset; per-operation clocks remain caller-owned.
    /// Current selected-owner creation is confined to proof prototypes.
    #[cfg(test)]
    pub(crate) fn with_admission(
        key: ScopeKey,
        stop: Arc<AtomicBool>,
        admission: Arc<dyn ScopeAdmission + Send + Sync>,
    ) -> Self {
        Self {
            state: Arc::new(ScopeState {
                key,
                mode: AtomicU8::new(1),
                stop,
                admission: Some(admission),
            }),
        }
    }
    #[cfg(test)]
    pub(crate) fn denied(key: ScopeKey, stop: Arc<AtomicBool>) -> Self {
        let issuer = Self::new(key, stop);
        issuer.retire();
        issuer
    }
    pub(crate) fn pin(&self) -> Result<ScopePin> {
        let pin = ScopePin {
            state: self.state.clone(),
        };
        pin.check()?;
        Ok(pin)
    }
    pub(crate) fn retire(&self) {
        self.state.mode.store(0, Ordering::Release);
    }
}
impl Drop for ScopeIssuer {
    fn drop(&mut self) {
        self.retire();
    }
}
impl ScopePin {
    /// Acquire once at the outer operation boundary, before selected FD reads or
    /// effects. Busy refusal is transient and never retires this scope. Internal
    /// continuation uses admit(), not another entry or a busy-flag exception.
    pub(crate) fn enter(&self) -> Result<Option<ScopeEntryLease>> {
        self.check()?;
        let lease = match &self.state.admission {
            Some(admission) => admission.try_enter()?,
            None => None,
        };
        self.admit()?;
        Ok(lease)
    }
    /// Admission is deliberately separate from the pure final check. Any lost
    /// selection irreversibly retires every alias, even after pathname repair.
    pub(crate) fn admit(&self) -> Result<()> {
        self.check()?;
        if self
            .state
            .admission
            .as_ref()
            .is_some_and(|admission| admission.validate().is_err())
        {
            self.state.mode.store(0, Ordering::Release);
        }
        self.check()
    }
    /// Pure latch checks only: no filesystem, callback, clock, or policy lookup.
    pub(crate) fn check(&self) -> Result<()> {
        require(
            self.state.mode.load(Ordering::Acquire) == 1
                && !self.state.stop.load(Ordering::Acquire),
            "scope_guard_retired",
        )
    }
    pub(crate) fn fork(&self) -> Result<Self> {
        self.check()?;
        let pin = Self {
            state: self.state.clone(),
        };
        pin.check()?;
        Ok(pin)
    }
    /// Identity comparison is not a liveness check or an authorization grant.
    pub(crate) fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state) && self.state.key == other.state.key
    }
    #[cfg(test)]
    pub(crate) fn key(&self) -> &ScopeKey {
        &self.state.key
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct EntryModel {
        busy: Arc<AtomicBool>,
        fail: AtomicBool,
        validations: AtomicUsize,
    }
    impl ScopeAdmission for EntryModel {
        fn validate(&self) -> Result<()> {
            self.validations.fetch_add(1, Ordering::Relaxed);
            require(!self.fail.load(Ordering::Acquire), "entry_model_invalid")
        }
        fn try_enter(&self) -> Result<Option<ScopeEntryLease>> {
            ScopeEntryLease::acquire(self.busy.clone()).map(Some)
        }
    }
    fn entry_model() -> Arc<EntryModel> {
        Arc::new(EntryModel {
            busy: Arc::default(),
            fail: AtomicBool::new(false),
            validations: AtomicUsize::new(0),
        })
    }

    #[test]
    fn scope_entry_busy_refusal_is_transient_and_continuation_ignores_busy() {
        let admission = entry_model();
        let key = ScopeKey::from_bytes([3; 32]);
        let issuer = ScopeIssuer::with_admission(key, Arc::default(), admission.clone());
        let pin = issuer.pin().unwrap();
        let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
        assert_eq!(pin.enter().err().unwrap().code(), "scope_guard_busy");
        assert_eq!(admission.validations.load(Ordering::Relaxed), 0);
        pin.check().unwrap();
        pin.admit().unwrap();
        assert_eq!(admission.validations.load(Ordering::Relaxed), 1);
        assert_eq!(pin.enter().err().unwrap().code(), "scope_guard_busy");
        assert!(admission.busy.load(Ordering::Acquire));
        drop(callback);
        assert!(!admission.busy.load(Ordering::Acquire));
        let entry = pin.enter().unwrap();
        assert!(entry.is_some());
        assert!(admission.busy.load(Ordering::Acquire));
        assert_eq!(pin.enter().err().unwrap().code(), "scope_guard_busy");
        drop(entry);
        drop(pin.enter().unwrap());
        assert!(!admission.busy.load(Ordering::Acquire));
        pin.check().unwrap();

        // Explicit ordinary/model consumers keep the no-entry default. Neither
        // equal key DATA nor these issuers can replace the selected issuer.
        struct OrdinaryModel;
        impl ScopeAdmission for OrdinaryModel {
            fn validate(&self) -> Result<()> {
                Ok(())
            }
        }
        let ordinary = ScopeIssuer::with_admission(key, Arc::default(), Arc::new(OrdinaryModel));
        let model = ScopeIssuer::new(key, Arc::default());
        assert!(ordinary.pin().unwrap().enter().unwrap().is_none());
        assert!(model.pin().unwrap().enter().unwrap().is_none());
        assert!(!pin.matches(&ordinary.pin().unwrap()));
        assert!(!pin.matches(&model.pin().unwrap()));
    }

    #[test]
    fn scope_entry_lease_releases_on_error_unwind_and_failed_admission() {
        let admission = entry_model();
        let issuer = ScopeIssuer::with_admission(
            ScopeKey::from_bytes([4; 32]),
            Arc::default(),
            admission.clone(),
        );
        let pin = issuer.pin().unwrap();
        let result = (|| -> Result<()> {
            let _entry = pin.enter()?;
            assert!(admission.busy.load(Ordering::Acquire));
            Err(crate::Error("entry_model_operation_error"))
        })();
        assert_eq!(result.unwrap_err().code(), "entry_model_operation_error");
        assert!(!admission.busy.load(Ordering::Acquire));
        pin.check().unwrap();
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _entry = pin.enter().unwrap();
            assert!(admission.busy.load(Ordering::Acquire));
            panic!("controlled entry-model unwind");
        }));
        assert!(unwind.is_err());
        assert!(!admission.busy.load(Ordering::Acquire));
        pin.check().unwrap();
        admission.fail.store(true, Ordering::Release);
        let callback = ScopeEntryLease::acquire(admission.busy.clone()).unwrap();
        let before = admission.validations.load(Ordering::Relaxed);
        assert_eq!(pin.enter().err().unwrap().code(), "scope_guard_busy");
        assert_eq!(admission.validations.load(Ordering::Relaxed), before);
        pin.check().unwrap();
        drop(callback);
        assert_eq!(pin.enter().err().unwrap().code(), "scope_guard_retired");
        assert!(!admission.busy.load(Ordering::Acquire));
        let validations = admission.validations.load(Ordering::Relaxed);
        assert!(pin.enter().is_err());
        assert_eq!(admission.validations.load(Ordering::Relaxed), validations);
    }

    #[test]
    fn scope_issuer_retire_and_drop_deny_all_retained_pins() {
        for explicit in [false, true] {
            let owner = ScopeIssuer::new(ScopeKey::from_bytes([1; 32]), Arc::default());
            let pin = owner.pin().unwrap();
            let other = pin.fork().unwrap();
            if explicit {
                owner.retire();
                assert!(owner.pin().is_err());
            }
            drop(owner);
            assert!(pin.check().is_err());
            assert!(other.check().is_err());
            assert!(pin.fork().is_err());
        }
    }

    #[test]
    fn equal_scope_data_from_different_issuers_is_not_authority() {
        let key = ScopeKey::from_bytes([2; 32]);
        let stop = Arc::new(AtomicBool::new(false));
        let owner = ScopeIssuer::new(key, stop.clone());
        let other = ScopeIssuer::new(key, stop.clone());
        let pin = owner.pin().unwrap();
        assert_eq!(pin.key(), other.pin().unwrap().key());
        assert!(!pin.matches(&other.pin().unwrap()));
        assert!(pin.matches(&pin.fork().unwrap()));
        stop.store(true, Ordering::Release);
        assert!(pin.check().is_err());
        assert!(other.pin().is_err());
        assert!(ScopeIssuer::denied(key, Arc::default()).pin().is_err());
    }
}
