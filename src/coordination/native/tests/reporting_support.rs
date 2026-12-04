//! Test-only bridge to the actual guarded four-role K journal and caller.
use super::*;

#[derive(Clone)]
pub(crate) struct ReportingClock {
    pub now: Rc<Cell<u64>>,
    pub advance_to: Rc<Cell<Option<u64>>>,
    pub calls: Rc<Cell<usize>>,
}
impl ReportingClock {
    pub(crate) fn new(now: u64) -> Self {
        Self {
            now: Rc::new(Cell::new(now)),
            advance_to: Rc::new(Cell::new(None)),
            calls: Rc::new(Cell::new(0)),
        }
    }
}
struct ClockedSources {
    base: Box<dyn CoordinationHost>,
    clock: ReportingClock,
}
impl CoordinationHost for ClockedSources {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, revision: u64, now: u64) -> crate::Result<SelectedSources<'_>> {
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
    caller.host = Box::new(ClockedSources {
        base: caller.host,
        clock,
    });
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
