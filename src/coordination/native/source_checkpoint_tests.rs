//! Prospective ContributorA cases, separate from accepted source-free96.
use super::*;
use crate::coordination::native::captured_sources::SourceFault;

fn grant(
    f: &mut Case,
    before: Option<SourceFault>,
    panic_actor: bool,
) -> (k::Lease, Arc<k::Probe>) {
    let probe = Arc::new(k::Probe::default());
    let lease = k::spawn_source(
        f.seed.take().unwrap(),
        &f.parent,
        before,
        panic_actor,
        probe.clone(),
    )
    .unwrap();
    assert_eq!(f.constructions.load(Ordering::Acquire), 1);
    assert!(probe.source_evaluated.load(Ordering::Acquire));
    assert!(probe.source_pregrant.load(Ordering::Acquire));
    if panic_actor {
        while !probe.actor_panicked.load(Ordering::Acquire) {
            f.parent.target().unit().check().unwrap();
            std::thread::yield_now();
        }
    }
    (lease, probe)
}
fn source(f: &Case) -> Arc<ContributorASourceBundle> {
    f.parent.target().profile().source().unwrap().clone()
}
fn run_fault(at: t::Boundary, action: SourceFault) -> Value {
    let mut f = Case::with_source(Some(240000));
    let (lease, probe) = grant(&mut f, None, false);
    let audit = f
        .parent
        .run(lease, t::Fault::Source(at, action))
        .unwrap()
        .json();
    assert_eq!(audit["progress"]["fault_reached"], true);
    if action == SourceFault::Alias {
        let source_file = File::open(source(&f).source_path()).unwrap();
        let log = File::open(f._inventory.path().join("ownership.log")).unwrap();
        assert_eq!(identity(&source_file).unwrap(), identity(&log).unwrap());
    }
    assert_eq!(
        audit["outcome"],
        match at {
            t::Boundary::BeforeStage => "RefusedBeforePublication",
            t::Boundary::BeforeConfirm => "PublicationUncertain",
            t::Boundary::AfterOrdinary => "CommittedButUnqualified",
        }
    );
    if at != t::Boundary::BeforeStage {
        assert_eq!(audit["progress"]["stage_acknowledged"], true);
    }
    if at == t::Boundary::AfterOrdinary {
        assert_eq!(audit["progress"]["finish_verified"], true);
        assert_eq!(audit["progress"]["ordinary_committed"], true);
        assert_eq!(audit["actual_mutation_result"]["durability"], "committed");
    }
    retired(&probe);
    audit
}

#[test]
fn source_checkpoint_genuine_a_current_fresh_pending_k4_t4_zero_release() {
    let mut f = Case::with_source(Some(240000));
    let original = source(&f);
    let manifest = original.captured.resolved.manifest_ref().clone();
    let check = original.captured.check.reference().clone();
    let (lease, probe) = grant(&mut f, None, false);
    let before = f.k_bytes();
    let audit = f.parent.run(lease, t::Fault::None).unwrap().json();
    assert_eq!(audit["outcome"], "CommittedAndQualified");
    assert_eq!(audit["source"]["row"]["phase"], "pending");
    assert_eq!(audit["source"]["row"]["source_state"], "current");
    assert_eq!(audit["source"]["row"]["freshness"], "fresh");
    assert_eq!(audit["source"]["manifest_ref"], json!(manifest));
    assert_eq!(audit["source"]["check_ref"], json!(check));
    assert_eq!(audit["source"]["bounded"], true);
    let actual = f.parent.inspect().unwrap();
    assert_eq!(actual["frames"], 4);
    assert_eq!(actual["checkpoint"]["revision"], 3);
    assert_eq!(actual["checkpoint"]["phase"], "starting");
    assert!(actual["checkpoint"]["owner_ref"].is_null());
    assert_eq!(
        actual["checkpoint"]["roles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["assignment_revision"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![1, 0, 0, 0]
    );
    assert!(actual["checkpoint"]["roles"][0]["selection"].is_object());
    for field in [
        "future_bytes",
        "future_frames",
        "stop_bytes",
        "stop_frames",
        "native_holds",
    ] {
        assert_eq!(
            actual["inventory"][field],
            actual["initial_inventory"][field]
        );
    }
    assert_eq!(before, f.k_bytes());
    assert_eq!(original.counts()["source_files"], 3);
    // Four explicit integrator validations plus the canonical row group. The
    // counters INCLUDE capture/declaration work; never freeze five callbacks.
    assert_eq!(original.counts()["explicit_validations"], 4);
    assert!(original.counts()["host_selects"].as_u64().unwrap() >= 10);
    assert!(original.counts()["current_read_passes"].as_u64().unwrap() >= 10);
    assert_eq!(original.captured.check.reference(), &check);
    assert_eq!(original.captured.resolved.manifest_ref(), &manifest);
    assert!(probe.consumed.load(Ordering::Acquire));
    retired(&probe);
}
#[test]
fn source_checkpoint_actual_bundle_send_sync_and_owners_are_not_kept_by_arc() {
    fn shared<T: Send + Sync>() {}
    shared::<ContributorASourceBundle>();
    shared::<Arc<ContributorASourceBundle>>();
    let mut f = Case::with_source(Some(240000));
    let bundle = source(&f);
    let (lease, probe) = grant(&mut f, None, false);
    f.parent
        .apply_source_fault(SourceFault::DropGeneration)
        .unwrap();
    assert!(bundle.pure().is_err());
    let resolver = bundle.resolver().unwrap();
    assert!(bundle.validate(&resolver, 10).is_err());
    drop(lease);
    retired(&probe);
}
#[test]
fn source_checkpoint_inclusive_horizon_and_age_boundaries_use_original_window() {
    for (age, fresh, expected) in [
        (240000, 20, "CommittedAndQualified"),
        (240000, 21, "CommittedButUnqualified"),
        (2, 12, "CommittedAndQualified"),
        (2, 13, "CommittedButUnqualified"),
    ] {
        let mut f = Case::with_source(Some(age));
        let (lease, probe) = grant(&mut f, None, false);
        let audit = f
            .parent
            .run(
                lease,
                t::Fault::Source(t::Boundary::AfterOrdinary, SourceFault::Clock(fresh)),
            )
            .unwrap()
            .json();
        assert_eq!(audit["progress"]["fault_reached"], true);
        assert_eq!(audit["progress"]["ordinary_committed"], true);
        assert_eq!(audit["outcome"], expected);
        assert_eq!(
            audit["source"]["valid_through"],
            if age == 2 { 12 } else { 20 }
        );
        retired(&probe);
    }
}
#[test]
fn source_checkpoint_actor20_parent15_regression_inside_window_is_not_reset() {
    let mut f = Case::with_source(Some(240000));
    let (lease, probe) = grant(&mut f, Some(SourceFault::Clock(20)), false);
    assert_eq!(probe.source_actor_sample.load(Ordering::Acquire), 20);
    let audit = f
        .parent
        .run(
            lease,
            t::Fault::Source(t::Boundary::BeforeStage, SourceFault::Clock(15)),
        )
        .unwrap()
        .json();
    assert_eq!(audit["outcome"], "RefusedBeforePublication");
    assert_eq!(audit["error"], "source_checkpoint_clock_regression");
    assert_eq!(audit["source"]["last_sample"], 20);
    assert_eq!(audit["source"]["valid_through"], 20);
    retired(&probe);
}
#[test]
fn source_checkpoint_regression_at_confirm_and_post_commit_keeps_publication_truth() {
    for at in [t::Boundary::BeforeConfirm, t::Boundary::AfterOrdinary] {
        let mut f = Case::with_source(Some(240000));
        let (lease, probe) = grant(&mut f, Some(SourceFault::Clock(20)), false);
        let audit = f
            .parent
            .run(lease, t::Fault::Source(at, SourceFault::Clock(15)))
            .unwrap()
            .json();
        assert_eq!(audit["progress"]["fault_reached"], true);
        assert_eq!(audit["error"], "source_checkpoint_clock_regression");
        assert_eq!(
            audit["outcome"],
            if at == t::Boundary::AfterOrdinary {
                "CommittedButUnqualified"
            } else {
                "PublicationUncertain"
            }
        );
        assert_eq!(audit["progress"]["stage_acknowledged"], true);
        retired(&probe);
    }
}
#[test]
fn source_checkpoint_pregrant_checks_real_source_fds_and_original_owner_drop() {
    for fault in [
        SourceFault::Bytes,
        SourceFault::Inode,
        SourceFault::Root,
        SourceFault::Alias,
        SourceFault::DropGeneration,
        SourceFault::DropClock,
        SourceFault::Clock(21),
    ] {
        let mut f = Case::with_source(Some(240000));
        let probe = Arc::new(k::Probe::default());
        assert!(
            k::spawn_source(
                f.seed.take().unwrap(),
                &f.parent,
                Some(fault),
                false,
                probe.clone()
            )
            .is_err()
        );
        assert!(
            probe.source_evaluated.load(Ordering::Acquire),
            "must finish real canonical A evaluation before injection"
        );
        assert!(!probe.source_pregrant.load(Ordering::Acquire));
        assert!(!probe.granted.load(Ordering::Acquire));
        assert!(f.root.path().join(store::path(4)).is_file());
        if fault == SourceFault::Alias {
            assert_eq!(
                identity(&File::open(source(&f).source_path()).unwrap()).unwrap(),
                identity(&File::open(f._inventory.path().join("ownership.log")).unwrap()).unwrap()
            );
            assert!(
                !f.root
                    .path()
                    .join("state/team-controller-v1/000003.json")
                    .exists()
            );
        } else {
            assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
        }
    }
}
#[test]
fn source_checkpoint_fd_bytes_inode_and_root_drift_reach_all_t_boundaries() {
    for at in [
        t::Boundary::BeforeStage,
        t::Boundary::BeforeConfirm,
        t::Boundary::AfterOrdinary,
    ] {
        for fault in [SourceFault::Bytes, SourceFault::Inode, SourceFault::Root] {
            run_fault(at, fault);
        }
    }
}
#[test]
fn source_checkpoint_generation_and_clock_owner_drop_with_live_pins_at_all_boundaries() {
    for at in [
        t::Boundary::BeforeStage,
        t::Boundary::BeforeConfirm,
        t::Boundary::AfterOrdinary,
    ] {
        for fault in [SourceFault::DropGeneration, SourceFault::DropClock] {
            run_fault(at, fault);
        }
    }
}
#[test]
fn source_checkpoint_clock_horizon_expiry_at_stage_and_confirm_has_no_refresh() {
    for at in [t::Boundary::BeforeStage, t::Boundary::BeforeConfirm] {
        run_fault(at, SourceFault::Clock(21));
    }
}
#[test]
fn source_checkpoint_foreign_clock_and_unbounded_material_cannot_qualify() {
    for tamper in [
        k::Tamper::SourceClock,
        k::Tamper::SourceWindow,
        k::Tamper::SourceHorizon,
        k::Tamper::Purpose,
        k::Tamper::Unit,
        k::Tamper::Origin,
    ] {
        let mut f = Case::with_source(Some(240000));
        let (mut lease, probe) = grant(&mut f, None, false);
        lease.tamper(tamper).unwrap();
        let audit = f.parent.run(lease, t::Fault::None).unwrap().json();
        assert_eq!(audit["outcome"], "RefusedBeforePublication");
        assert_eq!(audit["progress"]["publication_attempted"], false);
        retired(&probe);
    }
}
#[test]
fn source_checkpoint_other_original_bundle_is_not_same_tuple_or_generation() {
    let mut f = Case::with_source(Some(240000));
    let original = source(&f);
    // A separate original registry/clock allocation with IDENTICAL retained
    // JSON refs, captured before either Host is installed. Not a refresh of A.
    let other_owners = OriginalSourceOwners::original();
    let other = other_owners
        .capture(who("a"), original.captured.authority.selection.clone())
        .unwrap();
    assert_eq!(
        original.captured.resolved.manifest_ref(),
        other.captured.resolved.manifest_ref()
    );
    assert_eq!(
        original.captured.check.reference(),
        other.captured.check.reference()
    );
    let (mut lease, probe) = grant(&mut f, None, false);
    lease.substitute_source(other).unwrap();
    let audit = f.parent.run(lease, t::Fault::None).unwrap().json();
    assert_eq!(audit["outcome"], "RefusedBeforePublication");
    assert!(!probe.consumed.load(Ordering::Acquire));
    retired(&probe);
}

#[test]
fn source_checkpoint_real_t_ack_and_finish_tail_errors_do_not_manufacture_committed() {
    for fault in [
        t::IoFault::Begin,
        t::IoFault::Advance,
        t::IoFault::Finish,
        t::IoFault::StageFile,
        t::IoFault::ConfirmDir,
        t::IoFault::FinishVerified,
    ] {
        let mut f = Case::with_source(Some(240000));
        let (lease, probe) = grant(&mut f, None, false);
        let audit = f.parent.run(lease, t::Fault::Io(fault)).unwrap().json();
        assert_eq!(audit["outcome"], "PublicationUncertain");
        assert_eq!(audit["progress"]["fault_reached"], true);
        assert_eq!(audit["progress"]["ordinary_committed"], false);
        assert!(audit["actual_mutation_result"].is_null());
        if fault == t::IoFault::FinishVerified {
            assert_eq!(audit["progress"]["finish_verified"], true);
        }
        retired(&probe);
    }
}
#[test]
fn source_checkpoint_canonical_missing_diagnostic_never_becomes_qualified_success() {
    let mut f = Case::with_source(Some(240000));
    let mut seed = f.seed.take().unwrap();
    seed.canonical_missing = true;
    let probe = Arc::new(k::Probe::default());
    let error = k::spawn_source(seed, &f.parent, None, false, probe.clone())
        .err()
        .unwrap();
    assert_eq!(error.code(), "source_checkpoint_canonical_ineligible");
    assert!(probe.projection_started.load(Ordering::Acquire));
    assert!(!probe.granted.load(Ordering::Acquire));
    assert!(f.sources.load(Ordering::Acquire) > 1);
    assert!(f.root.path().join(store::path(4)).is_file());
}
#[test]
fn source_checkpoint_actual_source_fd_alias_of_t_log_is_refused() {
    for at in [
        t::Boundary::BeforeStage,
        t::Boundary::BeforeConfirm,
        t::Boundary::AfterOrdinary,
    ] {
        run_fault(at, SourceFault::Alias);
    }
}
#[test]
fn source_checkpoint_post_commit_source_retirement_does_not_poison_valid_t_log() {
    let mut f = Case::with_source(Some(240000));
    let bundle = source(&f);
    let (lease, probe) = grant(&mut f, None, false);
    let audit = f
        .parent
        .run(
            lease,
            t::Fault::Source(t::Boundary::AfterOrdinary, SourceFault::DropClock),
        )
        .unwrap()
        .json();
    assert_eq!(audit["outcome"], "CommittedButUnqualified");
    assert_eq!(audit["actual_mutation_result"]["durability"], "committed");
    assert_eq!(f.parent.inspect().unwrap()["frames"], 4);
    assert!(bundle.pure().is_err());
    retired(&probe);
}
#[test]
fn source_checkpoint_original_stop_and_monotonic_expiry_do_not_issue_new_units() {
    for action in [t::Action::Stop, t::Action::Expire] {
        let mut f = Case::with_source(Some(240000));
        let (lease, probe) = grant(&mut f, None, false);
        let deadline = f.parent.target().unit().deadline();
        let audit = f
            .parent
            .run(lease, t::Fault::Drift(t::Boundary::AfterOrdinary, action))
            .unwrap()
            .json();
        assert_eq!(audit["outcome"], "CommittedButUnqualified");
        assert_eq!(audit["progress"]["fault_reached"], true);
        assert_eq!(f.parent.target().unit().deadline(), deadline);
        retired(&probe);
    }
}
#[test]
fn source_checkpoint_both_actor_and_parent_unwind_retain_owner_and_freeze_custody() {
    let mut f = Case::with_source(Some(240000));
    let bundle = source(&f);
    let (lease, probe) = grant(&mut f, None, true);
    let audit = f.parent.run(lease, t::Fault::None).unwrap().json();
    assert_ne!(audit["outcome"], "CommittedAndQualified");
    assert!(bundle.pure().is_ok());
    retired(&probe);
    for at in [t::Boundary::BeforeConfirm, t::Boundary::AfterOrdinary] {
        let mut f = Case::with_source(Some(240000));
        let bundle = source(&f);
        let (lease, probe) = grant(&mut f, None, false);
        let audit = f
            .parent
            .run(lease, t::Fault::Drift(at, t::Action::Panic))
            .unwrap()
            .json();
        assert_eq!(audit["error"], "local_checkpoint_parent_panicked");
        assert_eq!(audit["progress"]["stage_acknowledged"], true);
        assert_eq!(
            audit["outcome"],
            if at == t::Boundary::AfterOrdinary {
                "CommittedButUnqualified"
            } else {
                "PublicationUncertain"
            }
        );
        assert!(bundle.pure().is_ok());
        retired(&probe);
    }
}
#[test]
fn source_checkpoint_lost_or_late_completion_cannot_reactivate_old_source_window() {
    for fault in [t::Fault::DropCompletion, t::Fault::LateCompletion] {
        let mut f = Case::with_source(Some(240000));
        let (lease, probe) = grant(&mut f, None, false);
        let audit = f.parent.run(lease, fault).unwrap().json();
        assert_eq!(audit["outcome"], "CommittedButUnqualified");
        assert_eq!(audit["progress"]["qualified_close"], true);
        assert_eq!(audit["progress"]["ordinary_committed"], true);
        assert!(!probe.consumed.load(Ordering::Acquire));
        retired(&probe);
    }
}
#[test]
fn source_checkpoint_real_policy_basis_scope_and_stored_check_are_not_placeholders() {
    let mut f = Case::with_source(Some(240000));
    let bundle = source(&f);
    let mut seed = f.seed.take().unwrap();
    assert_eq!(
        seed.batch.pins[0].role.source_constraints_ref,
        bundle.captured.authority.selection.basis
    );
    assert_eq!(
        seed.batch.pins[0].scope_ref.sha256,
        bundle.captured.resolved.manifest()["policy_sha256"]
            .as_str()
            .unwrap()
    );
    seed.batch.pins[0].scope_ref = rf("foreign-policy");
    let reached = Arc::new(AtomicBool::new(false));
    seed.policy_rejected = Some(reached.clone());
    let probe = Arc::new(k::Probe::default());
    let error = k::spawn_source(seed, &f.parent, None, false, probe.clone())
        .err()
        .unwrap();
    assert_eq!(error.code(), "local_checkpoint_setup_commit");
    assert!(
        reached.load(Ordering::Acquire),
        "must reach the real declaration BindingMismatch receipt"
    );
    assert!(!probe.granted.load(Ordering::Acquire));
    assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
}
