use super::*;
struct Fixture {
    host: Option<Host>,
    root: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let host =
            Host::enroll(root.path(), PrototypeSelection::LiveOnlyV1, 1, &Unit::new()).unwrap();
        Self {
            host: Some(host),
            root,
        }
    }
    fn host(&self) -> &Host {
        self.host.as_ref().unwrap()
    }
    fn cold(&self) -> ColdHistory {
        ColdHistory::read(&self.root.path().join("pair")).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.host.take();
    }
}
fn run(host: &Host, unit: &Unit, fault: &Fault) -> Result<LiveAck> {
    let mut token = host.begin(Pair::synthetic(1), unit, fault)?;
    host.stage(&mut token, unit, fault)?;
    host.commit(token, unit, fault)
}
fn expect_error<T>(result: Result<T>, expected: &str) {
    match result {
        Err(e) => assert_eq!(e.code(), expected),
        Ok(_) => panic!("expected {expected}"),
    }
}
fn accounting(f: &Fixture) -> usize {
    let p = f.host().pool.borrow();
    p.check().unwrap();
    let (r, u, future, h) = p.totals();
    assert_eq!(
        (p.existing, p.protected, p.capacity),
        (CONTROL, PROTECTED, POOL)
    );
    assert_eq!(h, LEDGER);
    assert!(r + u + future + h <= p.capacity);
    assert!(p.existing + p.protected + r + u + future + h <= p.charged_once());
    assert!(p.charged_once() <= 64 * 1024 * 1024);
    assert_eq!(p.charged_once(), CONTROL + PROTECTED + POOL);
    p.charged_once()
}
fn refused(f: &Fixture, unit: &Unit, fault: &Fault) {
    let original_charge = accounting(f);
    let error = match run(f.host(), unit, fault) {
        Err(e) => e,
        Ok(_) => panic!("fault unexpectedly succeeded"),
    };
    let expected = match fault.injection {
        Injection::Cut(..) => "prototype_cut",
        Injection::Partial(..) => "prototype_partial",
        Injection::WrongBytes(..) => "prototype_payload",
        Injection::Stop(..) => "prototype_unit",
        Injection::SubstituteCleanup => "prototype_cleanup_identity",
        _ => panic!("not a refusal fault"),
    };
    assert_eq!(error.code(), expected);
    assert!(fault.reached.get(), "fault boundary not reached");
    assert_eq!(f.host().life.gate.get(), Gate::Unknown);
    assert!(f.host().pool.borrow().leased);
    assert_eq!(accounting(f), original_charge);
    assert_eq!(f.cold().pool_hold, POOL);
    expect_error(
        f.host()
            .begin(Pair::synthetic(1), unit, &Fault::new(Injection::None)),
        "prototype_live_only",
    );
    assert_eq!(accounting(f), original_charge);
}
#[test]
fn model_pool_is_charged_once_without_usage_double_count() {
    let mut p = PoolModel::new();
    let before = p.charged_once();
    p.lease(&Pair::synthetic(1)).unwrap();
    for i in 0..2 {
        for phase in 1..=4 {
            p.advance(i, phase).unwrap();
            assert_eq!(p.charged_once(), before);
        }
    }
    assert!(p.lease(&Pair::synthetic(2)).is_err());
}
#[test]
fn model_prefixes_conserve_uncertain_and_protected_capacity() {
    let mut p = PoolModel::new();
    p.lease(&Pair::synthetic(1)).unwrap();
    for i in 0..2 {
        for phase in 0..=4 {
            p.advance(i, phase).unwrap();
            let (r, u, f, h) = p.totals();
            assert!(r + u + f + h <= p.capacity);
            assert_eq!(p.protected, 4096);
        }
    }
}
#[test]
fn model_competing_leases_and_limits_refuse_overcommit() {
    let mut p = PoolModel::new();
    p.capacity = LEDGER;
    assert!(p.lease(&Pair::synthetic(1)).is_err());
    assert!(!p.leased);
    p = PoolModel::new();
    p.existing = 64 * 1024 * 1024;
    assert!(p.check().is_err());
    p = PoolModel::new();
    p.lease(&Pair::synthetic(1)).unwrap();
    assert!(p.lease(&Pair::synthetic(1)).is_err());
    for (frames, temps) in [(3, 16), (256, 1)] {
        let mut p = PoolModel::new();
        p.max_frames = frames;
        p.max_temps = temps;
        assert!(p.lease(&Pair::synthetic(1)).is_err());
    }
}
#[test]
fn model_wrong_generation_and_reentrancy_are_denied() {
    let life = Life {
        alive: Cell::new(true),
        gate: Cell::new(Gate::Fresh),
        generation: 1,
    };
    assert!(life.may_begin(1));
    assert!(!life.may_begin(2));
    life.gate.set(Gate::Busy);
    assert!(!life.may_begin(1));
}
#[test]
fn model_late_or_revoked_ack_cannot_mint_live_ack() {
    // Eligibility simulation only, not an elapsed-time or durability test.
    fn model_transition(now: u64, end: u64, live: bool, current: bool, acknowledged: bool) -> Gate {
        if now < end && live && current && acknowledged {
            Gate::AckReady
        } else {
            Gate::Unknown
        }
    }
    assert_eq!(model_transition(1, 3, true, true, true), Gate::AckReady);
    for (now, live, current, ack) in [
        (3, true, true, true),
        (1, false, true, true),
        (1, true, false, true),
        (1, true, true, false),
    ] {
        assert_eq!(model_transition(now, 3, live, current, ack), Gate::Unknown);
    }
    let mut p = PoolModel::new();
    p.lease(&Pair::synthetic(1)).unwrap();
    let charged = p.charged_once();
    drop(p.clone());
    assert_eq!(p.charged_once(), charged);
}
#[test]
fn fs_unselected_or_wrong_format_never_enrolls_live_host() {
    let root = tempfile::tempdir().unwrap();
    assert!(Host::enroll(root.path(), PrototypeSelection::Unselected, 1, &Unit::new()).is_err());
    assert!(!root.path().join("pair").exists());
    let f = Fixture::new();
    fs::write(f.host().path.join("catalog"), b"{}").unwrap();
    assert!(ColdHistory::read(&f.host().path).is_err());
}
#[test]
fn fs_private_namespace_and_second_opener_exclusion() {
    let f = Fixture::new();
    let other = opened(&f.host().dir, "host.lock", false).unwrap();
    assert_ne!(
        unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EWOULDBLOCK)
    );
    assert!(
        Host::enroll(
            f.root.path(),
            PrototypeSelection::LiveOnlyV1,
            1,
            &Unit::new()
        )
        .is_err()
    );
    f.host().namespace().unwrap();
    assert_eq!(f.host().syncs.borrow().enrollment, 5);
    let unit = Unit::new();
    let fault = Fault::new(Injection::Reenter);
    let ack = run(f.host(), &unit, &fault).unwrap();
    assert!(fault.reached.get());
    f.host().accept_ack(ack, &unit).unwrap();
}
#[test]
fn fs_begin_is_intent_only_and_confirm_is_gated() {
    let f = Fixture::new();
    let u = Unit::new();
    let fault = Fault::new(Injection::None);
    let token = f.host().begin(Pair::synthetic(1), &u, &fault).unwrap();
    let cold = f.cold();
    assert_eq!(cold.records.len(), 1);
    assert!(cold.records[0].facts.is_empty());
    assert!(!f.host().path.join("stage.tmp").exists());
    assert!(f.host().commit(token, &u, &fault).is_err());
    assert!(!f.host().path.join("confirm.tmp").exists());
}
#[test]
fn fs_actual_pair_ack_sequence_and_single_use_live_ack() {
    let f = Fixture::new();
    let u = Unit::new();
    let fault = Fault::new(Injection::None);
    let original_charge = accounting(&f);
    let ack = run(f.host(), &u, &fault).unwrap();
    assert_eq!(
        *fault.seen.borrow(),
        STEPS
            .into_iter()
            .flat_map(|s| [(s, Edge::Before), (s, Edge::After)])
            .collect::<Vec<_>>()
    );
    assert_eq!(f.cold().records.len(), 3);
    assert!(!f.cold().ledger_torn);
    let pair = Pair::synthetic(1);
    assert!(
        fs::metadata(f.host().path.join("catalog")).unwrap().len()
            + fs::metadata(f.host().path.join("host.lock")).unwrap().len()
            <= CONTROL as u64
    );
    assert!(fs::metadata(f.host().path.join("ledger")).unwrap().len() <= LEDGER as u64);
    assert_eq!(
        f.host().observed_logical().unwrap(),
        (pair.stage.len() + pair.confirm.len(), 5)
    );
    let counts = f.host().syncs.borrow();
    assert_eq!(
        (
            counts.witness,
            counts.file,
            counts.directory,
            counts.cleanup
        ),
        (3, 2, 2, 2)
    );
    drop(counts);
    f.host().accept_ack(ack, &u).unwrap();
    assert_eq!(f.host().life.gate.get(), Gate::Spent);
    assert_eq!(accounting(&f), CONTROL + PROTECTED + POOL);
    assert!(f.host().pool.borrow().leased);
    expect_error(
        f.host()
            .begin(Pair::synthetic(1), &u, &Fault::new(Injection::None)),
        "prototype_live_only",
    );
    assert_eq!(accounting(&f), original_charge);
}
#[test]
fn fs_every_io_prefix_cut_leaves_cold_readonly() {
    assert_eq!(STEPS.len(), 23);
    for step in STEPS {
        for edge in [Edge::Before, Edge::After] {
            let f = Fixture::new();
            refused(&f, &Unit::new(), &Fault::new(Injection::Cut(step, edge)));
            if step == Step::StageCreate && edge == Edge::After {
                assert!(f.host().path.join("stage.tmp").exists());
                assert!(f.host().frames.borrow()[0].is_none());
                assert!(f.cold().records[0].facts.is_empty());
                assert_eq!(
                    fs::metadata(f.host().path.join("stage.tmp")).unwrap().len(),
                    0
                );
                let pool = f.host().pool.borrow();
                let (_, uncertain, future, _) = pool.totals();
                // Unsettled allowance is retained; neither U nor F asserts the
                // identity/ownership of an inode in this registry gap.
                assert!(uncertain + future >= Pair::synthetic(1).stage.len());
                assert!(pool.leased);
                drop(pool);
                let cold = f.cold();
                assert_eq!(cold.pool_hold, POOL);
                assert!(cold.records.iter().all(|r| r.facts.is_empty()));
                assert!(f.host().frames.borrow()[0].is_none());
            }
        }
    }
}
#[test]
fn fs_partial_checkpoint_and_frame_writes_fail_closed() {
    for step in [
        Step::BeginBody,
        Step::BeginSeal,
        Step::AckBody,
        Step::AckSeal,
        Step::CommitBody,
        Step::CommitSeal,
        Step::StageWrite,
        Step::ConfirmWrite,
    ] {
        let f = Fixture::new();
        refused(&f, &Unit::new(), &Fault::new(Injection::Partial(step)));
    }
}
#[test]
fn fs_actual_sync_ack_errors_deny_dependent_advance() {
    for step in [
        Step::BeginSync,
        Step::StageFileSync,
        Step::StageDirSync,
        Step::AckSync,
        Step::ConfirmFileSync,
        Step::ConfirmDirSync,
        Step::CommitSync,
    ] {
        let f = Fixture::new();
        refused(
            &f,
            &Unit::new(),
            &Fault::new(Injection::Cut(step, Edge::After)),
        );
        if matches!(
            step,
            Step::StageFileSync | Step::StageDirSync | Step::AckSync
        ) {
            assert!(!f.host().path.join("confirm.tmp").exists());
        }
    }
}
#[test]
fn fs_cleanup_errors_do_not_release_uncertain_lease() {
    for step in [
        Step::StageCleanup,
        Step::StageCleanupSync,
        Step::ConfirmCleanup,
        Step::ConfirmCleanupSync,
        Step::StageLink,
        Step::ConfirmLink,
    ] {
        let f = Fixture::new();
        refused(
            &f,
            &Unit::new(),
            &Fault::new(Injection::Cut(step, Edge::After)),
        );
    }
    let f = Fixture::new();
    refused(&f, &Unit::new(), &Fault::new(Injection::SubstituteCleanup));
    assert_eq!(
        fs::read(f.host().path.join("stage.tmp")).unwrap(),
        b"FOREIGN"
    );
}
#[test]
fn fs_cold_begin_stage_commit_never_reenroll_live() {
    for phase in 0..3 {
        let mut f = Fixture::new();
        let u = Unit::new();
        let fault = Fault::new(Injection::None);
        let mut token = f.host().begin(Pair::synthetic(1), &u, &fault).unwrap();
        if phase > 0 {
            f.host().stage(&mut token, &u, &fault).unwrap();
        }
        if phase == 2 {
            drop(f.host().commit(token, &u, &fault).unwrap());
        } else {
            drop(token);
        }
        f.host.take();
        let history = f.cold();
        assert_eq!(history.records.len(), phase + 1);
        assert_eq!(history.pool_hold, POOL);
        assert!(
            Host::enroll(
                f.root.path(),
                PrototypeSelection::LiveOnlyV1,
                2,
                &Unit::new()
            )
            .is_err()
        );
    }
}
#[test]
fn fs_commit_ack_error_never_creates_live_ack() {
    for injection in [
        Injection::Cut(Step::CommitSeal, Edge::After),
        Injection::Stop(Step::CommitSeal),
    ] {
        let f = Fixture::new();
        refused(&f, &Unit::new(), &Fault::new(injection));
        assert_eq!(f.cold().records.len(), 3);
    }
}
#[test]
fn fs_identity_bytes_and_namespace_substitution_refuse() {
    for step in [Step::StageWrite, Step::ConfirmWrite] {
        let f = Fixture::new();
        refused(&f, &Unit::new(), &Fault::new(Injection::WrongBytes(step)));
    }
    let f = Fixture::new();
    fs::write(f.host().path.join("unexpected"), b"data").unwrap();
    assert!(
        f.host()
            .begin(
                Pair::synthetic(1),
                &Unit::new(),
                &Fault::new(Injection::None)
            )
            .is_err()
    );
    let f = Fixture::new();
    let u = Unit::new();
    let ack = run(f.host(), &u, &Fault::new(Injection::None)).unwrap();
    fs::write(f.host().path.join("stage.final"), b"changed after commit").unwrap();
    assert!(f.host().accept_ack(ack, &u).is_err());
}
#[test]
fn fs_original_unit_stop_and_expiry_are_not_renewed() {
    let f = Fixture::new();
    let u = Unit {
        deadline: Instant::now() - Duration::from_millis(1),
        stop: Rc::new(Cell::new(false)),
    };
    assert!(
        f.host()
            .begin(Pair::synthetic(1), &u, &Fault::new(Injection::None))
            .is_err()
    );
    let f = Fixture::new();
    refused(
        &f,
        &Unit::new(),
        &Fault::new(Injection::Stop(Step::AckSeal)),
    );
    assert!(!f.host().path.join("confirm.tmp").exists());
    let f = Fixture::new();
    let u = Unit::new();
    let mut t = f
        .host()
        .begin(Pair::synthetic(1), &u, &Fault::new(Injection::None))
        .unwrap();
    assert!(
        f.host()
            .stage(&mut t, &Unit::new(), &Fault::new(Injection::None))
            .is_err()
    );
}
#[test]
fn fs_history_is_data_without_authority_conversion() {
    let a = Fixture::new();
    let b = Fixture::new();
    let u = Unit::new();
    let fault = Fault::new(Injection::None);
    let mut token = a.host().begin(Pair::synthetic(1), &u, &fault).unwrap();
    expect_error(b.host().stage(&mut token, &u, &fault), "prototype_token");
    assert_eq!(b.host().life.gate.get(), Gate::Fresh);
    assert!(!b.host().pool.borrow().leased);
    assert_eq!(accounting(&b), CONTROL + PROTECTED + POOL);
    drop(token);
    assert_eq!(a.host().life.gate.get(), Gate::Unknown);
    assert!(a.host().pool.borrow().leased);
    assert_eq!(accounting(&a), CONTROL + PROTECTED + POOL);
    let a = Fixture::new();
    let mut token = a.host().begin(Pair::synthetic(1), &u, &fault).unwrap();
    token.pair.generation = 2;
    expect_error(a.host().stage(&mut token, &u, &fault), "prototype_token");
    assert_eq!(a.host().life.gate.get(), Gate::Unknown);
    assert_eq!(accounting(&a), CONTROL + PROTECTED + POOL);
    // No serde/Clone/From implementation exists for live tokens/ACKs and no
    // K, native-profile, resource-join or execution APIs are imported here.
    assert!(a.cold().records.iter().all(|r| r.kind == "BEGIN"));
}

#[test]
fn fs_fifo_substitutions_refuse_without_blocking_or_type_confusion() {
    for name in ["catalog", "ledger", "host.lock", "stage.final"] {
        let f = Fixture::new();
        let u = Unit::new();
        let ack = if name == "stage.final" {
            Some(run(f.host(), &u, &Fault::new(Injection::None)).unwrap())
        } else {
            None
        };
        let charge = accounting(&f);
        fs::rename(
            f.host().path.join(name),
            f.root.path().join(format!("saved-{name}")),
        )
        .unwrap();
        assert_eq!(
            unsafe {
                libc::mkfifoat(
                    f.host().dir.as_raw_fd(),
                    cstr(name).unwrap().as_ptr(),
                    0o600,
                )
            },
            0
        );
        assert_eq!(
            fs::symlink_metadata(f.host().path.join(name))
                .unwrap()
                .mode()
                & libc::S_IFMT,
            libc::S_IFIFO
        );
        expect_error(opened(&f.host().dir, name, false), "prototype_file_privacy");
        if let Some(ack) = ack {
            expect_error(f.host().accept_ack(ack, &u), "prototype_file_privacy");
        } else {
            expect_error(f.host().namespace(), "prototype_file_privacy");
            expect_error(ColdHistory::read(&f.host().path), "prototype_file_privacy");
        }
        assert_eq!(accounting(&f), charge);
    }
}

fn replace_ledger_identically(f: &Fixture) -> PathBuf {
    let original = fs::read(f.host().path.join("ledger")).unwrap();
    assert!(!original.is_empty());
    let saved = f.root.path().join("saved-ledger");
    fs::rename(f.host().path.join("ledger"), &saved).unwrap();
    let mut replacement = opened(&f.host().dir, "ledger", true).unwrap();
    replacement.write_all(&original).unwrap();
    assert_eq!(replacement.metadata().unwrap().mode() & 0o7777, 0o600);
    assert_eq!(replacement.metadata().unwrap().nlink(), 1);
    assert_ne!(id(&replacement).unwrap(), f.host().catalog.ledger);
    assert_eq!(fs::read(f.host().path.join("ledger")).unwrap(), original);
    assert_eq!(fs::read_dir(&f.host().path).unwrap().count(), 3);
    saved
}

#[test]
fn fs_identical_ledger_bytes_cannot_replace_selected_inode() {
    let f = Fixture::new();
    let u = Unit::new();
    let token = f
        .host()
        .begin(Pair::synthetic(1), &u, &Fault::new(Injection::None))
        .unwrap();
    let charge = accounting(&f);
    let _saved = replace_ledger_identically(&f);
    expect_error(f.host().namespace(), "prototype_identity");
    assert_eq!(accounting(&f), charge);
    drop(token);
}

#[test]
fn fs_owned_namespace_validation_failure_is_sticky_after_restoration() {
    let f = Fixture::new();
    let u = Unit::new();
    let fault = Fault::new(Injection::None);
    let mut token = f.host().begin(Pair::synthetic(1), &u, &fault).unwrap();
    let charge = accounting(&f);
    let saved = replace_ledger_identically(&f);
    expect_error(f.host().stage(&mut token, &u, &fault), "prototype_identity");
    assert_eq!(f.host().life.gate.get(), Gate::Unknown);
    fs::remove_file(f.host().path.join("ledger")).unwrap();
    fs::rename(saved, f.host().path.join("ledger")).unwrap();
    f.host().namespace().unwrap();
    expect_error(f.host().stage(&mut token, &u, &fault), "prototype_token");
    assert_eq!(f.host().life.gate.get(), Gate::Unknown);
    assert_eq!(accounting(&f), charge);
    assert_eq!(f.cold().pool_hold, POOL);
}

#[test]
fn fs_pair_input_bounds_refuse_before_lease_or_serialization() {
    for case in 0..9 {
        let f = Fixture::new();
        let u = Unit::new();
        let fault = Fault::new(Injection::None);
        let mut pair = Pair::synthetic(1);
        match case {
            0 => pair.key.clear(),
            1 => pair.key = "k".repeat(METADATA + 1),
            2 => pair.predecessor.clear(),
            3 => pair.predecessor = "p".repeat(METADATA + 1),
            4 => pair.stage.clear(),
            5 => pair.stage = vec![b's'; PAYLOAD + 1],
            6 => pair.confirm.clear(),
            7 => pair.confirm = vec![b'c'; PAYLOAD + 1],
            _ => pair.generation = 0,
        }
        let charge = accounting(&f);
        expect_error(pair.digest(), "prototype_pair");
        expect_error(f.host().begin(pair, &u, &fault), "prototype_pair");
        assert!(!f.host().pool.borrow().leased);
        assert_eq!(f.host().life.gate.get(), Gate::Fresh);
        assert_eq!(f.host().ledger.borrow().metadata().unwrap().len(), 0);
        assert!(fault.seen.borrow().is_empty());
        assert!(f.host().frames.borrow().iter().all(Option::is_none));
        assert_eq!(f.host().observed_logical().unwrap(), (0, 3));
        assert_eq!(accounting(&f), charge);
    }
}

#[test]
fn fs_ack_dispositions_hold_charge_without_recycling() {
    for disposition in 0..4 {
        let f = Fixture::new();
        let u = Unit::new();
        let ack = run(f.host(), &u, &Fault::new(Injection::None)).unwrap();
        let charge = accounting(&f);
        match disposition {
            0 => drop(ack),
            1 => expect_error(f.host().accept_ack(ack, &Unit::new()), "prototype_ack"),
            2 => {
                u.stop.set(true);
                expect_error(f.host().accept_ack(ack, &u), "prototype_unit");
            }
            _ => {
                let other = Fixture::new();
                expect_error(other.host().accept_ack(ack, &u), "prototype_ack");
                assert_eq!(other.host().life.gate.get(), Gate::Fresh);
                assert!(!other.host().pool.borrow().leased);
            }
        }
        assert_eq!(f.host().life.gate.get(), Gate::Unknown);
        assert!(f.host().pool.borrow().leased);
        assert_eq!(accounting(&f), charge);
        expect_error(
            f.host().begin(
                Pair::synthetic(1),
                &Unit::new(),
                &Fault::new(Injection::None),
            ),
            "prototype_live_only",
        );
        assert_eq!(f.cold().pool_hold, POOL);
    }
}

#[test]
fn model_expired_ack_retains_charge_and_denies_new_transaction() {
    // Model-only RAM envelope and past-deadline injection, not a real COMMIT ACK
    // or a claim that three seconds elapsed during actual file I/O.
    let life = Rc::new(Life {
        alive: Cell::new(true),
        gate: Cell::new(Gate::AckReady),
        generation: 1,
    });
    let mut pool = PoolModel::new();
    pool.lease(&Pair::synthetic(1)).unwrap();
    let charge = pool.charged_once();
    let expired = Unit {
        deadline: Instant::now() - Duration::from_millis(1),
        stop: Rc::new(Cell::new(false)),
    };
    let ack = LiveAck {
        life: life.clone(),
        deadline: expired.deadline,
        stop: expired.stop.clone(),
        generation: 1,
        consumed: false,
    };
    expect_error(expired.check(), "prototype_unit");
    drop(ack);
    assert_eq!(life.gate.get(), Gate::Unknown);
    assert!(!life.may_begin(1));
    pool.check().unwrap();
    assert!(pool.leased);
    assert_eq!(pool.charged_once(), charge);
}

#[test]
fn fs_cold_commit_is_ledger_history_not_current_payload_inventory() {
    let f = Fixture::new();
    let u = Unit::new();
    drop(run(f.host(), &u, &Fault::new(Injection::None)).unwrap());
    let charge = accounting(&f);
    fs::write(f.host().path.join("stage.final"), b"not current payload").unwrap();
    let history = f.cold();
    assert_eq!(history.records.len(), 3);
    assert!(!history.ledger_torn);
    assert_eq!(history.pool_hold, POOL);
    assert_ne!(
        raw_sha256(&fs::read(f.host().path.join("stage.final")).unwrap()),
        history.records[2].facts[0].digest
    );
    assert_eq!(accounting(&f), charge);
    expect_error(
        f.host()
            .begin(Pair::synthetic(1), &u, &Fault::new(Injection::None)),
        "prototype_live_only",
    );
}
