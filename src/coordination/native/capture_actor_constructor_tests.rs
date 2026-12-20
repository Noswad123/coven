//! Source-review manifest: twenty constructor-only cases, UNEXECUTED until
//! independent review. No K mutation/invocation/operational RPC is exposed.
use super::*;
use std::time::Instant;

/// Join even during a parent assertion unwind; TempDir is declared earlier and
/// therefore cannot clean selected resources while the owning actor is running.
struct OwnedActor(Option<JoinHandle<crate::Result<ConstructorAudit>>>);
impl OwnedActor {
    fn start(seed: TypedCaptureSeed, command: AuditCommand) -> Self {
        Self(Some(spawn_audit(seed, command)))
    }
    fn join(mut self) -> thread::Result<crate::Result<ConstructorAudit>> {
        self.0.take().unwrap().join()
    }
}
impl Drop for OwnedActor {
    fn drop(&mut self) {
        if let Some(actor) = self.0.take() {
            let _ = actor.join();
        }
    }
}
/// Close BOTH handshake endpoints before joining on success, error, or unwind.
/// `schedule` is only the deterministic late-ready proof's one-shot test gate.
struct OwnedHandshake {
    ready: Option<mpsc::Receiver<()>>,
    resume: Option<mpsc::SyncSender<()>>,
    schedule: Option<mpsc::SyncSender<()>>,
    actor: Option<OwnedActor>,
}
impl OwnedHandshake {
    fn close_endpoints(&mut self) {
        drop(self.ready.take());
        drop(self.resume.take());
        drop(self.schedule.take());
    }
    fn join(mut self) -> thread::Result<crate::Result<ConstructorAudit>> {
        self.close_endpoints();
        self.actor.take().unwrap().join()
    }
}
impl Drop for OwnedHandshake {
    fn drop(&mut self) {
        self.close_endpoints();
        drop(self.actor.take());
    }
}
fn capture() -> (tempfile::TempDir, TypedCaptureSeed, CaptureControls) {
    let root = tempfile::tempdir().unwrap();
    let setup = FreshSetup::enroll(root.path()).unwrap();
    let unit = EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let (seed, controls) = setup.capture(unit).unwrap();
    (root, seed, controls)
}
fn error(result: thread::Result<crate::Result<ConstructorAudit>>, expected: &str) {
    assert_eq!(result.unwrap().unwrap_err().code(), expected);
}
fn assert_closed(controls: &CaptureControls) {
    assert_eq!(
        controls.scope.check().unwrap_err().code(),
        "scope_guard_retired"
    );
    assert!(!controls.registry.live());
    assert!(!controls.consent.live());
    assert!(!controls.clock.live());
}
fn parent_change(
    change: impl FnOnce(&CaptureControls),
    expected: Option<&str>,
) -> Option<ConstructorAudit> {
    let (_root, seed, controls) = capture();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    let actor = OwnedActor::start(
        seed,
        AuditCommand::ParentChange {
            ready: ready_tx,
            resume: resume_rx,
        },
    );
    let handshake = OwnedHandshake {
        ready: Some(ready_rx),
        resume: Some(resume_tx),
        schedule: None,
        actor: Some(actor),
    };
    let ready = handshake
        .ready
        .as_ref()
        .unwrap()
        .recv_timeout(controls.deadline.saturating_duration_since(Instant::now()));
    if ready.is_err() {
        let result = handshake.join();
        panic!("actor never reached qualified original snapshot: {result:?}");
    }
    change(&controls);
    match handshake.resume.as_ref().unwrap().try_send(()) {
        Ok(()) => (),
        Err(mpsc::TrySendError::Disconnected(())) => assert!(
            Instant::now() >= controls.deadline || controls.stop.load(Ordering::Acquire),
            "a helper/channel error cannot masquerade as original-unit expiry"
        ),
        Err(mpsc::TrySendError::Full(())) => panic!("duplicate bounded resume notice"),
    }
    let result = handshake.join();
    assert_closed(&controls);
    match expected {
        Some(code) => {
            error(result, code);
            None
        }
        None => Some(result.unwrap().unwrap()),
    }
}

#[test]
fn capture_seed_is_send_and_actor_builds_real_coordination() {
    fn assert_send<T: Send>() {}
    assert_send::<TypedCaptureSeed>();
    assert_send::<Box<NativeProfile>>();
    assert_send::<ConstructorAudit>();
    let (_root, seed, controls) = capture();
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 0);
    let result = OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_ne!(result.actor_thread, thread::current().id());
    assert_eq!(result.native_frames, 0);
    assert_eq!(
        result.semantic_code,
        Some("controller_semantic_not_fresh_committed")
    );
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 1);
    assert_eq!(result.deadline, controls.deadline);
    assert_closed(&controls);
}
#[test]
fn capture_seed_has_no_live_budget_or_pointer_snapshots() {
    trait AmbiguousIfSend<A> {
        fn prove() {}
    }
    struct IfSend;
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<IfSend> for T {}
    let _ = <ConsentSnapshot as AmbiguousIfSend<_>>::prove;
    let _ = <ReceiptResponseBound as AmbiguousIfSend<_>>::prove;
    let _ = <ArtifactBudget as AmbiguousIfSend<_>>::prove;
    let _ = <ActorSession as AmbiguousIfSend<_>>::prove;
    let (_root, seed, controls) = capture();
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 0);
    drop(seed);
    assert_closed(&controls);
}
#[test]
fn actor_preserves_original_scope_fds_policy_batch_and_roles() {
    let (_root, seed, controls) = capture();
    let before = [
        file_id(&seed.scope.root).unwrap(),
        file_id(&seed.scope.state).unwrap(),
        file_id(&seed.scope.namespace).unwrap(),
    ];
    let selector = seed.scope.owner.cold_data().unwrap();
    assert!(
        selector
            .windows(b"controlled-original-setup".len())
            .any(|s| s == b"controlled-original-setup")
    );
    assert!(seed.original_pin.matches(&controls.scope));
    for (i, pin) in seed.batch.pins.iter().enumerate() {
        assert_eq!(pin.role.caller, who(i));
        assert_eq!(pin.role.purpose, purpose(i));
        assert_eq!(
            pin.profile_ref,
            serde_json::from_value(seed.profiles[i].profile_ref().clone()).unwrap()
        );
    }
    let path = seed.scope.path.clone();
    let audit = OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(
        before,
        [
            file_id(&directory(&path).unwrap()).unwrap(),
            file_id(&directory(&path.join("state")).unwrap()).unwrap(),
            file_id(&directory(&path.join(NATIVE)).unwrap()).unwrap()
        ]
    );
    assert!(audit.descriptor_bound <= MAX_OWNED_FDS);
    assert_eq!(fs::read_dir(path.join(NATIVE)).unwrap().count(), 1); // raw constructor directory, zero frames.
    assert_closed(&controls);
}
#[test]
fn actor_parent_capture_adapter_drop_preserves_original_source_owner() {
    let (_root, seed, controls) = capture();
    assert!(controls.registry.live());
    for source in &seed.sources {
        let adapter = SourceAdapter(source.authority.clone());
        assert_eq!(
            adapter.select(&source.authority.caller, 1).unwrap(),
            source.authority.selection
        );
        drop(adapter);
        assert!(controls.registry.live());
    }
    OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_closed(&controls);
}
#[test]
fn actor_validates_moved_sources_without_reresolve_or_horizon_refresh() {
    let (_root, seed, controls) = capture();
    // Preconditions come from the REAL successful resolver packet, never a
    // handcrafted ResolvedSources or a replacement currentness snapshot.
    for (index, source) in seed.sources.iter().enumerate() {
        let packet = source.resolved.packet();
        assert_eq!(packet["request"]["purpose"], purpose(index));
        for kind in ["rules", "contracts", "criteria", "dependencies", "evidence"] {
            let required = packet["requirements"][kind].as_array().unwrap();
            if matches!(kind, "rules" | "contracts" | "criteria") || index == 3 {
                assert!(!required.is_empty());
            }
            for reference in required {
                let item = packet["manifest"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["source"]["source_ref"] == *reference)
                    .unwrap();
                assert_eq!(item["ranges"][0]["start"], 0);
                assert_eq!(item["ranges"][0]["end"], item["source"]["bytes"]);
            }
        }
        if index == 2 {
            assert_eq!(packet["contributor_refs"].as_array().unwrap().len(), 1);
        }
        if index == 3 {
            assert!(!packet["candidate_ref"].is_null());
            assert_eq!(packet["independence"]["fresh_context"], true);
            assert!(
                !packet["requirements"]["dependencies"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            let candidate = packet["manifest"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["source"]["source_ref"] == packet["candidate_ref"])
                .unwrap();
            let evidence = packet["requirements"]["evidence"].as_array().unwrap();
            assert!(!evidence.is_empty());
            for reference in evidence {
                let item = packet["manifest"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["source"]["source_ref"] == *reference)
                    .unwrap();
                assert_ne!(reference["sha256"], packet["candidate_ref"]["sha256"]);
                assert_ne!(item["file_identity"], candidate["file_identity"]);
            }
        }
    }
    let original: [Value; 4] = std::array::from_fn(|i| seed.sources[i].check.data().clone());
    for check in &original {
        assert_eq!(check["checked_at_unix_ms"], 10);
        assert_eq!(check["valid_until_unix_ms"], 20);
    }
    let audit = OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(audit.source_checks, original);
    assert_closed(&controls);
}
#[test]
fn actor_uses_original_semantic_identity_and_approval() {
    let (_root, seed, controls) = capture();
    let snapshot = seed
        .semantic
        .approval
        .snapshot(&seed.semantic.exact)
        .unwrap();
    snapshot
        .bind(&seed.semantic.exact, &seed.semantic.identity)
        .unwrap();
    assert_eq!(
        snapshot
            .bind(&seed.semantic.exact, &SemanticIdentity::new())
            .unwrap_err()
            .code(),
        "controller_semantic_issuer"
    );
    drop(snapshot);
    let audit = OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(
        audit.semantic_code,
        Some("controller_semantic_not_fresh_committed")
    );
    assert_closed(&controls);
}
#[test]
fn actor_original_semantic_revocation_and_owner_drop_invalidate_context() {
    parent_change(
        |c| c.semantic.invalidate(),
        Some("controller_semantic_approval_expired"),
    );
    let (_root, seed, controls) = capture();
    error(
        OwnedActor::start(seed, AuditCommand::DropSemantic).join(),
        "controller_semantic_approval_expired",
    );
    assert_closed(&controls);
}
#[test]
fn actor_original_registry_retirement_reaches_local_checks() {
    parent_change(
        |c| c.registry.invalidate(),
        Some("controller_selection_invalidated"),
    );
    let (_root, seed, controls) = capture();
    error(
        OwnedActor::start(seed, AuditCommand::DropRegistry).join(),
        "capture_source_retired_or_foreign",
    );
    assert_closed(&controls);
}
#[test]
fn actor_original_consent_retirement_and_drop_invalidate_snapshot() {
    parent_change(
        |c| c.consent.invalidate(),
        Some("controller_consent_expired_or_revoked"),
    );
    let (_root, seed, controls) = capture();
    error(
        OwnedActor::start(seed, AuditCommand::DropConsent).join(),
        "controller_consent_expired_or_revoked",
    );
    assert_closed(&controls);
}
#[test]
fn actor_original_clock_updates_and_retirement_are_observed() {
    let audit = parent_change(|c| c.clock.advance(15), None).unwrap();
    assert_eq!(audit.sampled, 15);
    assert_eq!(audit.consent_until, 19);
    parent_change(|c| c.clock.retire(), Some("capture_clock_retired"));
}
#[test]
fn actor_original_horizons_expire_without_rebase() {
    parent_change(
        |c| c.clock.advance(21),
        Some("controller_semantic_approval_expired"),
    );
    let (_root, seed, controls) = capture();
    controls.clock.advance(21);
    error(
        OwnedActor::start(seed, AuditCommand::Inspect).join(),
        "native_sources_check_expired_or_foreign",
    );
    assert_closed(&controls);
}
#[test]
fn actor_profile_address_is_stable_before_pointer_bound_captures() {
    let (_root, seed, controls) = capture();
    let addresses = controls.addresses;
    let audit = OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(audit.addresses, addresses);
    assert_eq!(audit.consent_until, 19);
    assert_closed(&controls);
}
#[test]
fn actor_native_verification_history_rejects_regression_after_move() {
    let (_root, seed, controls) = capture();
    assert_eq!(
        crate::native_delivery::parse_json(&fd_bytes(&seed.records[0]).unwrap()).unwrap()["observation"]
            ["authority_revision"],
        5
    );
    error(
        OwnedActor::start(seed, AuditCommand::RegressObservation).join(),
        "native_profile_observation_regression",
    );
    assert_closed(&controls);
}
#[test]
fn actor_constructs_one_budget_shared_by_caller_store_and_pool() {
    let (_root, seed, controls) = capture();
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 0);
    let audit = OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 1);
    assert_eq!(
        audit.inventory,
        BudgetInventory {
            retained: HOST_BYTES,
            reserved: PROTECTED + PROBE,
            temps: 0,
            frames: 16,
            reserved_frames: 16,
            selected: (1, 64)
        }
    );
    assert_eq!(audit.constructor_directory_acks, 2);
    assert_eq!(
        audit.capture_acks,
        SetupAcks {
            files: 4,
            directories: 0
        }
    );
    assert_eq!(
        audit.setup_acks,
        SetupAcks {
            files: 31,
            directories: 51
        }
    );
    assert_closed(&controls);
}
#[test]
fn actor_foreign_root_workspace_batch_or_profile_is_rejected() {
    for fault in 0..4 {
        let (_root, mut seed, controls) = capture();
        let expected = match fault {
            0 => {
                seed.scope.path = seed.scope.path.join("foreign-root");
                "input_or_storage_unavailable"
            }
            1 => {
                seed.scope.workspace.epoch_id = "foreign-epoch".into();
                "selected_domain_binding"
            }
            2 => {
                seed.batch.batch_ref = rf("foreign-batch");
                "controller_semantic_selection_changed"
            }
            _ => {
                seed.profiles.swap(0, 1);
                "capture_seed_binding"
            }
        };
        error(
            OwnedActor::start(seed, AuditCommand::Inspect).join(),
            expected,
        );
        assert_closed(&controls);
    }
}
#[test]
fn actor_missing_source_or_retired_clock_is_unsupported() {
    let (_root, seed, controls) = capture();
    fs::remove_file(seed.scope.path.join("sources-0/rule")).unwrap();
    error(
        OwnedActor::start(seed, AuditCommand::Inspect).join(),
        "capture_file_policy",
    );
    assert_closed(&controls);
    let (_root, seed, controls) = capture();
    controls.clock.retire();
    error(
        OwnedActor::start(seed, AuditCommand::Inspect).join(),
        "capture_clock_retired",
    );
    assert_closed(&controls);
}
#[test]
fn actor_honors_original_deadline_and_stop_without_new_unit() {
    let (_root, seed, controls) = capture();
    assert!(seed.unit.same_unit(controls.deadline, &controls.stop));
    controls.stop.store(true, Ordering::Release);
    error(
        OwnedActor::start(seed, AuditCommand::Inspect).join(),
        "controller_effect_budget",
    );
    assert_closed(&controls);
    parent_change(
        |c| {
            while Instant::now() <= c.deadline {
                thread::sleep(
                    c.deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(2))
                        + Duration::from_micros(100),
                );
            }
        },
        Some("controller_effect_budget"),
    );
}
#[test]
fn actor_failure_and_panic_drop_owned_resources_before_joined_cleanup() {
    let (root, seed, controls) = capture();
    let result = OwnedActor::start(seed, AuditCommand::Panic).join();
    assert!(result.is_err());
    assert_closed(&controls);
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 1);
    drop(controls);
    root.close().unwrap();
    let (root, mut seed, controls) = capture();
    seed.initial.host_bound += 1;
    error(
        OwnedActor::start(seed, AuditCommand::Inspect).join(),
        "capture_initial_inventory",
    );
    assert_closed(&controls);
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 0);
    drop(controls);
    root.close().unwrap();
}

#[test]
fn actor_ready_timeout_disconnects_before_join_without_blocking_sender() {
    let (root, seed, controls) = capture();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (resume_tx, resume_rx) = mpsc::sync_channel(1);
    let (schedule_tx, schedule_rx) = mpsc::sync_channel(1);
    let attempted = Arc::new(AtomicUsize::new(0));
    let actor_attempted = attempted.clone();
    let actor = OwnedActor(Some(thread::spawn(move || {
        let actor = ActorSession::construct(seed)?;
        // This gate only makes the parent timeout deterministic. Disconnecting
        // it releases the actor; it never authorizes work or renews the unit.
        match schedule_rx.recv_timeout(
            actor
                .unit
                .absolute_deadline()
                .saturating_duration_since(Instant::now()),
        ) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => (),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                actor.unit.check()?;
                return Err(crate::Error("capture_ready_schedule_timeout"));
            }
        }
        actor.unit.check()?;
        actor_attempted.store(1, Ordering::Release);
        notify_ready(&ready_tx, &actor.unit)?;
        // A correct late-ready path never reaches this second endpoint.
        match resume_rx.recv_timeout(
            actor
                .unit
                .absolute_deadline()
                .saturating_duration_since(Instant::now()),
        ) {
            Ok(()) => actor.audit(),
            Err(_) => {
                actor.unit.check()?;
                Err(crate::Error("capture_resume_closed"))
            }
        }
    })));
    let handshake = OwnedHandshake {
        ready: Some(ready_rx),
        resume: Some(resume_tx),
        schedule: Some(schedule_tx),
        actor: Some(actor),
    };
    assert_eq!(
        handshake
            .ready
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::ZERO),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    // Closes ready/resume FIRST, then releases the schedule gate and joins. A
    // blocking ready.send would deadlock here; the shared try_send must refuse.
    error(handshake.join(), "capture_ready_closed");
    assert_eq!(
        attempted.load(Ordering::Acquire),
        1,
        "must reach the real constructor's ready-notice boundary"
    );
    assert_eq!(controls.budget_constructions.load(Ordering::Acquire), 1);
    assert_closed(&controls);
    drop(controls);
    root.close().unwrap();
}

#[test]
fn actor_native_reader_probe_releases_guard_before_native_io() {
    let (_root, seed, controls) = capture();
    let binding = seed.profiles[0].store_binding().clone();
    let root = directory(&seed.scope.path.join("store-0")).unwrap();
    let reader = RecordReader {
        workspace: seed.scope.path.clone(),
        binding: binding.clone(),
        record: selected_file(&seed.scope.path.join("record-0"), false).unwrap(),
        producer: seed.producer.clone(),
    };
    let selector = observation_selector(&seed.profiles[0]).unwrap();
    let raw = encode(&selector.data()["selector"]).unwrap();
    let guard = seed.unit.guard(&seed.scope.path).unwrap();
    assert_eq!(
        reader.check_binding(&root, &binding).unwrap_err().code(),
        "workspace_lock_busy"
    );
    assert_eq!(
        reader
            .read(&root, &binding, ReadOperation::Inspect, &raw)
            .unwrap_err()
            .code(),
        "workspace_lock_busy"
    );
    assert_eq!(
        seed.profiles[0].validate_selected().unwrap_err().code(),
        "workspace_lock_busy"
    );
    drop(guard);
    reader.check_binding(&root, &binding).unwrap();
    let response = crate::native_delivery::parse_json(
        &reader
            .read(&root, &binding, ReadOperation::Inspect, &raw)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(response["observation"]["authority_revision"], 5);
    // Actual verifier re-entry requires the same original profile/history and a
    // successful outside-guard native read, not a dummy JSON or Boolean result.
    NativeVerifier
        .verify(
            &seed.profiles[0],
            selector,
            seed.clock.pin().now_unix_ms().unwrap(),
        )
        .unwrap();
    seed.unit.check().unwrap();
    drop(WorkspaceGuard::existing(&seed.scope.path, Duration::ZERO).unwrap());
    drop(reader);
    drop(root);
    OwnedActor::start(seed, AuditCommand::Inspect)
        .join()
        .unwrap()
        .unwrap();
    assert_closed(&controls);
}
