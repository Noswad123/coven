//! Test-only bridge to the actual guarded four-role K journal and caller.
use super::*;

#[derive(Clone)]
pub(crate) struct ReportingClock {
    pub now: Rc<Cell<u64>>,
    pub advance_to: Rc<Cell<Option<u64>>>,
    pub calls: Rc<Cell<usize>>,
    pub final_sampled: Rc<Cell<bool>>,
    pub callbacks_after_final: Rc<Cell<usize>>,
    selected_owner:
        Option<Rc<crate::coordination::native::authority_domain::TrustedBootstrapSelection>>,
}
impl ReportingClock {
    pub(crate) fn new(now: u64) -> Self {
        Self {
            now: Rc::new(Cell::new(now)),
            advance_to: Rc::new(Cell::new(None)),
            calls: Rc::new(Cell::new(0)),
            final_sampled: Rc::new(Cell::new(false)),
            callbacks_after_final: Rc::new(Cell::new(0)),
            selected_owner: None,
        }
    }
    pub(crate) fn observe_callback(&self) {
        if self.final_sampled.get() {
            self.callbacks_after_final
                .set(self.callbacks_after_final.get() + 1);
        }
    }
    pub(crate) fn retire_selected_domain(&self) -> crate::Result<()> {
        self.selected_owner
            .as_ref()
            .ok_or(crate::Error("reporting_test_owner_unavailable"))?
            .select_intent()
    }
    pub(crate) fn check_selected_member(&self) -> crate::Result<()> {
        self.selected_owner
            .as_ref()
            .ok_or(crate::Error("reporting_test_owner_unavailable"))?
            .member()
            .map(|_| ())
    }
    /// Explicit controlled-owner test fixture; the legacy helpers below retain
    /// their immutable selection and unchanged clock behavior.
    pub(crate) fn with_controlled_fixture<T>(
        f: impl FnOnce(&Path, &TrustedCoordinationCaller, Vec<u8>, Workspace, Self) -> T,
    ) -> T {
        let mut fixture =
            DurableFixture::from_fixture(Fixture::with_selected_domain(None, true), false, None);
        fixture.initialize();
        let mut clock = Self::new(1100);
        clock.selected_owner = Some(Rc::new(fixture.f.selected_domain));
        let caller = fixture.f.engine.into_caller();
        fixture.f.engine = NativeCoordination::provision(clock_caller(caller, clock.clone()));
        let query = encode(&ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            batch_ref: fixture.f.batch.batch_ref.clone(),
            now_unix_ms: 1100,
            max_age_ms: 240000,
        })
        .unwrap();
        f(
            fixture.f.dir.path(),
            fixture.f.engine.caller(),
            query,
            fixture.f.engine.caller().workspace.clone(),
            clock,
        )
    }
}
struct ClockedSources {
    base: Box<dyn CoordinationHost>,
    clock: ReportingClock,
}
impl CoordinationHost for ClockedSources {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.clock.observe_callback();
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.clock.observe_callback();
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.clock.observe_callback();
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, revision: u64, now: u64) -> crate::Result<SelectedSources<'_>> {
        self.clock.observe_callback();
        let selected = self.base.sources(c, revision, now)?;
        self.clock.calls.set(self.clock.calls.get() + 1);
        if let Some(time) = self.clock.advance_to.take() {
            self.clock.now.set(time);
        }
        Ok(selected)
    }
}
pub(super) fn clock_caller(
    mut caller: TrustedCoordinationCaller,
    clock: ReportingClock,
) -> TrustedCoordinationCaller {
    caller
        .host
        .map_inner(|base| Box::new(ClockedSources { base, clock }));
    caller
}

pub(crate) fn with_reporting_temporal_fixture<T>(
    f: impl FnOnce(&Path, &TrustedCoordinationCaller, Vec<u8>, Workspace, ReportingClock) -> T,
) -> T {
    let mut fixture = DurableFixture::new(false);
    fixture.initialize();
    let declaration = fixture.f.declare("a", 2, 10);
    assert_eq!(
        fixture.apply(&declaration).receipt.outcome,
        Outcome::Recorded
    );
    let clock = ReportingClock::new(900);
    let caller = fixture.f.engine.into_caller();
    fixture.f.engine = NativeCoordination::provision(clock_caller(caller, clock.clone()));
    let query = encode(&ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: fixture.f.batch.batch_ref.clone(),
        now_unix_ms: 900,
        max_age_ms: 240000,
    })
    .unwrap();
    f(
        fixture.f.dir.path(),
        fixture.f.engine.caller(),
        query,
        fixture.f.engine.caller().workspace.clone(),
        clock,
    )
}

pub(crate) fn with_reporting_fixture<T>(
    f: impl FnOnce(&Path, &TrustedCoordinationCaller, Vec<u8>, Workspace) -> T,
) -> T {
    let mut fixture = DurableFixture::new(false);
    fixture.initialize();
    let query = encode(&ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: fixture.f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    })
    .unwrap();
    f(
        fixture.f.dir.path(),
        fixture.f.engine.caller(),
        query,
        fixture.f.engine.caller().workspace.clone(),
    )
}
