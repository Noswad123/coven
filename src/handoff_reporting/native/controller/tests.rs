use super::*;

impl<'a> ControllerReporting<'a> {
    pub(in crate::handoff_reporting::native) fn into_controlled_store(
        self,
    ) -> (
        super::super::journal::Journal,
        super::super::transport::SelectedChannel,
    ) {
        self.service.into_controlled_store()
    }
    pub(crate) fn controlled_lane(
        root: &std::path::Path,
        outside: &std::path::Path,
        workspace: n::wire::Workspace,
        report: &n::wire::Report,
        clock: (u64, Instant, String),
        stopped: Arc<AtomicBool>,
        deadline: Instant,
    ) -> Result<super::super::transport::tests::normal_lane::ControlledLane> {
        super::super::transport::tests::normal_lane::ControlledLane::new(
            root, outside, workspace, report, clock, stopped, deadline,
        )
    }
}

#[test]
fn opaque_controller_port_is_not_wire_authority() {
    trait NotData<A> {
        fn prove() {}
    }
    struct IfClone;
    struct IfSerialize;
    struct IfDeserialize;
    impl<T: ?Sized> NotData<()> for T {}
    impl<T: ?Sized + Clone> NotData<IfClone> for T {}
    impl<T: ?Sized + serde::Serialize> NotData<IfSerialize> for T {}
    impl<T: serde::de::DeserializeOwned> NotData<IfDeserialize> for T {}
    let _ = <ControllerReporting<'_> as NotData<_>>::prove;
}

#[test]
fn lane_construction_closed_stop_preempts_lock_and_host_callbacks() {
    use super::super::service::{ReportingCaller, ReportingHost};
    use crate::storage::WorkspaceGuard;
    use std::{cell::Cell, rc::Rc, sync::atomic::Ordering, time::Duration};

    struct StoppedHost {
        stopped: Arc<AtomicBool>,
        calls: Rc<Cell<usize>>,
    }
    impl StoppedHost {
        fn check(&self) -> Result<()> {
            self.calls.set(self.calls.get() + 1);
            require(
                !self.stopped.load(Ordering::Acquire),
                "native_reporting_cancelled",
            )
        }
    }
    impl ReportingHost for StoppedHost {
        fn now_unix_ms(&self) -> Result<u64> {
            self.check()?;
            Ok(10)
        }
        fn authorize(&self, _: &Request, _: bool) -> Result<()> {
            self.check()
        }
        fn authorize_read(&self, _: Option<&ExactRef>) -> Result<()> {
            self.check()
        }
        fn owner_generation(&self) -> Result<String> {
            self.check()?;
            Ok("original-owner".into())
        }
        fn current(&self, _: &str) -> Result<()> {
            self.check()
        }
    }

    crate::coordination::native::with_reporting_fixture(|root, caller, query, _| {
        let stopped = Arc::new(AtomicBool::new(false));
        let calls = Rc::new(Cell::new(0));
        // A separately opened flock conflicts even in this process. Keeping the
        // guard here makes contention deterministic without a timer or helper.
        let writer = WorkspaceGuard::existing(root, Duration::ZERO).unwrap();
        let budget =
            CallBudget::new(Instant::now() + Duration::from_secs(2), stopped.clone()).unwrap();
        stopped.store(true, Ordering::Release);
        let started = Instant::now();
        let result = ReportingCaller::provision_with_budget(
            root,
            caller,
            query,
            Box::new(StoppedHost {
                stopped,
                calls: calls.clone(),
            }),
            Some(&budget),
        );
        let elapsed = started.elapsed();
        drop(writer);
        let error = match result {
            Ok(_) => panic!("contended constructor unexpectedly acquired the workspace lock"),
            Err(error) => error,
        };
        assert_eq!(error.code(), "native_reporting_cancelled");
        assert_eq!(calls.get(), 0, "stop-aware host was never consulted");
        assert!(
            elapsed < Duration::from_millis(250),
            "closed budget entered an independent lock wait: {elapsed:?}"
        );
        eprintln!(
            "ARC0038_J_CONSTRUCTION stop_closed=true host_calls=0 error={} elapsed_ms={} preemption_ms=250",
            error.code(),
            elapsed.as_millis()
        );
    });
}
