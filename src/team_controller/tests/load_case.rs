//! Ordinary semantic metadata observation, deliberately NOT a controller budget experiment.
use super::*;
use crate::team_controller::measurement as m;
struct Exact {
    request: Request,
    original_through: u64,
}
impl SemanticAuthority for Exact {
    fn authorize(&self, request: &Request) -> crate::Result<()> {
        require(
            request == &self.request && (10..=self.original_through).contains(&request.at_unix_ms),
            "load_explicit_request",
        )
    }
}
pub(super) fn metadata_stream() {
    let origin = Instant::now();
    let mut f = Flow::new();
    f.d.initialize();
    for name in ["c", "a", "b"] {
        f.declare(name);
    }
    f.reserve("c");
    for name in ["a", "b"] {
        f.reserve(name);
        f.admit(name);
    }
    let state = f.state();
    let revision = f.revision();
    let mut bindings = Vec::new();
    let mut through = 240010u64.min(10 + state.freshness);
    for name in ["a", "b"] {
        let binding = service::binding(&state, &who(name)).unwrap();
        let selected =
            f.d.f
                .engine
                .caller()
                .host
                .sources(&who(name), binding.assignment_revision, 10)
                .unwrap();
        through = through.min(
            selected.check.data()["valid_until_unix_ms"]
                .as_u64()
                .unwrap(),
        );
        bindings.push(binding);
    }
    let budget = EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let cap = f.d.f.engine.enroll_journal_directory(&budget).unwrap();
    f.d.f.engine.attach_journal_directory(cap, &budget).unwrap();
    m::ready_go().unwrap();
    let mut attempted = 0usize;
    let mut outcome = m::Status::Ok;
    for index in 0..4usize {
        if m::supervisor_stop_requested() {
            outcome = m::Status::Censored;
            break;
        }
        // ONE original fixture/approval anchor, established before provisioning.
        // GO and individual operations never reset it or any retained cap/window.
        let logical_at = 10 + origin.elapsed().as_millis() as u64;
        if logical_at > through {
            outcome = m::Status::SupportExpired;
            break;
        }
        m::metadata_start(index as u16, logical_at, through);
        let start = m::now();
        let actual = Instant::now();
        attempted += 1;
        let binding = &bindings[index % 2];
        let request = req(
            &format!("load-consume-{index}"),
            revision + 2 * index as u64,
            logical_at,
            Control::Consume(Consume {
                caller: binding.caller.clone(),
                assignment_revision: binding.assignment_revision,
                seal_ref: binding.seal_ref.clone(),
                result_artifact_ref: binding.result_artifact_ref.clone(),
                source_manifest_ref: binding.source_manifest_ref.clone(),
            }),
        );
        let grant_result = (|| -> crate::Result<TrustedContributionReview> {
            let guard = WorkspaceGuard::existing(f.d.f.dir.path(), Duration::ZERO)?;
            TrustedContributionReview::provision(
                &guard,
                f.d.f.engine.caller(),
                f.d.f.batch.batch_ref.clone(),
                rf("explicit-load-review"),
                Box::new(Exact {
                    request: request.clone(),
                    original_through: through,
                }),
            )
        })();
        // NO EffectBudget here. This is the existing ORDINARY semantic API plus
        // its independent witness budget save, with exact frozen requests/grants.
        let status = match grant_result {
            Err(_) => m::Status::Error,
            Ok(grant) => match f.service(
                &request,
                SemanticAuthorization::Consume(&grant),
                &storage::SystemEvidenceIo,
            ) {
                Ok(report)
                    if report.durability == Durability::Committed
                        && report.receipt.outcome == Outcome::Recorded =>
                {
                    m::Status::Ok
                }
                Ok(_) => m::Status::Unknown,
                Err(e) if e.reason == Reason::StorageLimit => m::Status::StorageLimit,
                Err(_) => m::Status::Error,
            },
        };
        let end = m::now();
        let threshold = actual.elapsed() > Duration::from_secs(15);
        let expired = 10 + origin.elapsed().as_millis() as u64 > through;
        m::metadata_end(index as u16, end, status); // Immediate pairing; rich rows remain buffered.
        outcome = if m::supervisor_stop_requested() {
            m::Status::Censored
        } else if threshold {
            m::Status::Threshold
        } else if expired {
            m::Status::SupportExpired
        } else {
            status
        };
        m::record_interval(
            m::Metric::MetadataOperation,
            index as u16,
            start,
            end,
            status,
        );
        if threshold {
            m::event(m::Metric::ObservationThreshold, m::Status::Threshold);
        }
        if outcome != m::Status::Ok {
            break;
        }
    }
    for index in attempted..4 {
        m::record(
            m::Metric::NotStarted,
            index as u16,
            m::now(),
            m::Status::NotStarted,
        );
    }
    m::event(m::Metric::SampleOutcome, outcome);
}
