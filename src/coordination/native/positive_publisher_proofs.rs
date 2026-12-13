//! Admission-only checks. These are not synthetic substitutes for the separate
//! genuine Consume/publication integration proofs.
use super::*;
use std::{
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn fixture() -> (tempfile::TempDir, TrustedBootstrapSelection, ArtifactBudget) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("coven.json"),
        br#"{"name":"candidate-lease","agents":["owner"]}"#,
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("state")).unwrap();
    std::fs::write(dir.path().join("state/tasks.json"), b"[]").unwrap();
    let guard = WorkspaceGuard::acquire(dir.path(), Duration::ZERO).unwrap();
    let revision = crate::tasks::capture_snapshot(dir.path())
        .unwrap()
        .revision()
        .to_owned();
    let imported = crate::ledger::import_tasks(dir.path(), &revision, &guard).unwrap();
    let workspace = crate::native_delivery::wire::Workspace {
        workspace_id: imported.view().workspace_id().into(),
        epoch_id: imported.view().epoch_id().into(),
    };
    let owner =
        TrustedBootstrapSelection::create_fixture(&guard, workspace, "authority", true).unwrap();
    let budget = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0)).unwrap();
    drop(guard);
    (dir, owner, budget)
}
fn request() -> Request {
    let exact = ExactRef {
        id: "selected".into(),
        sha256: "1".repeat(64),
    };
    Request {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        request_id: "lease-unit".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        control: Control::Consume(Consume {
            caller: crate::native_delivery::wire::Caller {
                authority_id: "authority".into(),
                run_id: "run".into(),
                assignment_id: "a".into(),
                attempt_id: "a-1".into(),
            },
            assignment_revision: 1,
            seal_ref: exact.clone(),
            result_artifact_ref: exact.clone(),
            source_manifest_ref: exact,
        }),
    }
}
fn capacity(
    guard: &WorkspaceGuard,
    artifact: &ArtifactBudget,
    budget: &EffectBudget,
) -> (ArtifactPool, ActivationCapacity) {
    let bytes = CONTROL_ALLOWANCE + 16384;
    let mut pool = artifact
        .reserve_pool(
            guard,
            PoolSpec {
                bytes,
                frames: 2,
                temp_slots: 2,
            },
        )
        .unwrap();
    let bound = pool
        .retain_bound(guard, artifact, CONTROL_ALLOWANCE)
        .unwrap();
    (
        pool,
        ActivationCapacity {
            bytes,
            overhead: CONTROL_ALLOWANCE,
            bound,
            budget: artifact.clone(),
            original_budget: std::ptr::from_ref(budget) as usize,
        },
    )
}
#[test]
fn candidate_lease_binds_scope_request_predecessor_and_original_unit() {
    let (dir, owner, artifact) = fixture();
    let guard = WorkspaceGuard::existing(dir.path(), Duration::ZERO).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_secs(3);
    let budget = EffectBudget::new(deadline, stop.clone()).unwrap();
    let (_pool, capacity) = capacity(&guard, &artifact, &budget);
    let request = request();
    let (lease, domain) = owner
        .activate_consume(&guard, &request, None, &budget, &capacity)
        .unwrap();
    lease.check(&request, None, &budget).unwrap();
    let replacement = EffectBudget::new(deadline, stop).unwrap();
    assert!(lease.check(&request, None, &replacement).is_err());
    assert!(domain.require_original_budget(&replacement).is_err());
    let mut wrong = request.clone();
    wrong.request_id = "other".into();
    assert!(lease.check(&wrong, None, &budget).is_err());
    assert!(domain.admit_consume(&wrong).is_err());
    let predecessor = ExactRef {
        id: "other".into(),
        sha256: "2".repeat(64),
    };
    assert!(lease.check(&request, Some(&predecessor), &budget).is_err());
    lease.pin().unwrap().check().unwrap();
    let pin = lease.pin().unwrap();
    drop(lease);
    assert!(pin.check().is_err());
}
#[test]
fn candidate_private_session_does_not_export_owner_membership() {
    let (dir, owner, artifact) = fixture();
    let guard = WorkspaceGuard::existing(dir.path(), Duration::ZERO).unwrap();
    let budget =
        EffectBudget::new(Instant::now() + Duration::from_secs(3), Arc::default()).unwrap();
    let (_pool, capacity) = capacity(&guard, &artifact, &budget);
    let r = request();
    let (lease, domain) = owner
        .activate_consume(&guard, &r, None, &budget, &capacity)
        .unwrap();
    assert!(domain.admit().is_err());
    assert!(domain.fork().is_err());
    assert!(owner.member().is_err());
    domain.admit_consume(&r).unwrap();
    let domain = Arc::new(domain);
    domain
        .callback(|| {
            assert!(domain.admit_consume(&r).is_err());
            assert!(domain.admit().is_err());
            Ok(())
        })
        .unwrap();
    let host =
        super::super::authority_callbacks::DomainHost::new(Box::new(DenyHost), domain, artifact);
    assert!(
        host.profile(&ExactRef {
            id: "profile".into(),
            sha256: "3".repeat(64)
        })
        .is_err()
    );
    assert!(host.authorize_read("authority").is_err());
    assert!(host.settlement_read_authority().is_err());
    lease.pin().unwrap().check().unwrap();
}
struct DenyHost;
impl CoordinationHost for DenyHost {
    fn authorize_control(&self, _: &Request, _: &Control) -> crate::Result<()> {
        panic!("unsupported callback reached")
    }
    fn authorize_read(&self, _: &str) -> crate::Result<()> {
        panic!("unsupported callback reached")
    }
    fn profile(&self, _: &ExactRef) -> crate::Result<&crate::native_profile::NativeProfile> {
        panic!("unsupported callback reached")
    }
    fn sources(
        &self,
        _: &crate::native_delivery::wire::Caller,
        _: u64,
        _: u64,
    ) -> crate::Result<SelectedSources<'_>> {
        panic!("unsupported callback reached")
    }
}
