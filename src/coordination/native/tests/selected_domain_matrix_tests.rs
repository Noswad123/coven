//! Unexecuted row-specific public-entry proofs. No provider or worker setup.
use super::*;
use crate::coordination::native::authority_domain::DomainCapability;

#[derive(Debug, PartialEq, Eq)]
enum NativeNamespaceSnapshot {
    Absent,
    Present {
        device: u64,
        inode: u64,
        mode: u32,
        modified: std::time::SystemTime,
        entries: Vec<(String, Vec<u8>, std::time::SystemTime)>,
    },
}

// These matrix cases include pre-initialization denial. Keep namespace absence
// distinct from an existing empty directory without changing legacy snapshots.
// Identity and timestamps are observations, not an atomic filesystem watch.
fn snapshot(root: &Path) -> NativeNamespaceSnapshot {
    use std::os::unix::fs::MetadataExt;
    let path = root.join("state/coordination-native-v1");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return NativeNamespaceSnapshot::Absent;
        }
        Err(error) => panic!("matrix native namespace metadata failed: {error}"),
    };
    assert!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "matrix native namespace must be a real directory"
    );
    NativeNamespaceSnapshot::Present {
        device: metadata.dev(),
        inode: metadata.ino(),
        mode: metadata.mode(),
        modified: metadata.modified().unwrap(),
        entries: super::super::snapshot(root),
    }
}

struct CountHost {
    base: Box<dyn CoordinationHost>,
    calls: Rc<Cell<usize>>,
}
impl CoordinationHost for CountHost {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.calls.set(self.calls.get() + 1);
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.calls.set(self.calls.get() + 1);
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.calls.set(self.calls.get() + 1);
        self.base.profile(r)
    }
    fn sources(&self, c: &Caller, r: u64, n: u64) -> crate::Result<SelectedSources<'_>> {
        self.calls.set(self.calls.get() + 1);
        self.base.sources(c, r, n)
    }
}
fn instrument(mut f: Fixture) -> (Fixture, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0));
    let mut caller = f.engine.into_caller();
    caller.host.map_inner(|base| {
        Box::new(CountHost {
            base,
            calls: calls.clone(),
        })
    });
    f.engine = NativeCoordination::provision(caller);
    (f, calls)
}
fn provision(
    f: &Fixture,
    member: DomainCapability,
    workspace: Workspace,
    authority: String,
    calls: Rc<Cell<usize>>,
) -> crate::Result<TrustedCoordinationCaller> {
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO)?;
    let old = f.engine.caller();
    TrustedCoordinationCaller::provision(
        &guard,
        member,
        authority,
        workspace,
        old.batches.clone(),
        Box::new(DomainCountHost(calls)),
        Box::new(LiveInventory {
            root: old.root.clone(),
            workspace: old.workspace.clone(),
            identity: old.root_identity.clone(),
            complete: Rc::new(Cell::new(true)),
        }),
        old.budget.clone(),
    )
}

#[test]
fn matrix_lookup_found_and_absent_deny_after_intent_before_read_callbacks() {
    let (mut f, calls) = instrument(Fixture::with_selected_domain(None, true));
    let bind = f.bind("matrix-found", 0, 10);
    assert_eq!(f.apply(&bind).durability, Durability::Committed);
    let queries = ["matrix-found", "matrix-absent"].map(|request_id| {
        encode(&LookupQuery {
            contract: CONTRACT.into(),
            authority_id: "authority".into(),
            request_id: request_id.into(),
        })
        .unwrap()
    });
    assert_eq!(
        store::lookup(f.dir.path(), &queries[0], f.engine.caller())
            .unwrap()
            .outcome,
        "found"
    );
    assert_eq!(
        store::lookup(f.dir.path(), &queries[1], f.engine.caller())
            .unwrap()
            .outcome,
        "not_found"
    );
    assert!(calls.get() > 0);
    let unit = effect_budget();
    unit.check().unwrap();
    f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let before = snapshot(f.dir.path());
    let usage = f.usage();
    store::read_trace::reset();
    for query in queries {
        unit.check().unwrap();
        assert_eq!(
            store::lookup(f.dir.path(), &query, f.engine.caller())
                .unwrap_err()
                .reason,
            Reason::Unauthorized
        );
    }
    unit.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(store::read_trace::counts().frame_reads, 0);
    assert_eq!(f.usage(), usage);
    assert_eq!(snapshot(f.dir.path()), before);
}

#[test]
fn matrix_captured_member_constructor_and_new_engine_cannot_reset_retirement() {
    let f = Fixture::with_selected_domain(None, true);
    assert_eq!(snapshot(f.dir.path()), NativeNamespaceSnapshot::Absent);
    let calls = Rc::new(Cell::new(0));
    let member = f.selected_domain.member().unwrap();
    let old = f.engine.caller();
    let caller = provision(
        &f,
        member.fork().unwrap(),
        old.workspace.clone(),
        old.authority.clone(),
        calls.clone(),
    )
    .unwrap();
    caller.domain.admit().unwrap().check().unwrap();
    let mut reset_engine = NativeCoordination::provision(caller);
    let unit = effect_budget();
    f.selected_domain.select_intent().unwrap();
    let before = snapshot(f.dir.path());
    assert_eq!(before, NativeNamespaceSnapshot::Absent);
    let usage = f.usage();
    unit.check().unwrap();
    // Pass the actually captured member to the constructor, not fork().err().
    assert_eq!(
        provision(
            &f,
            member,
            old.workspace.clone(),
            old.authority.clone(),
            calls.clone()
        )
        .err()
        .unwrap()
        .code(),
        "scope_guard_retired"
    );
    let io = DomainCountIo(Cell::new(0));
    let request = f.bind("matrix-reset-engine", 0, 10);
    assert_eq!(
        reset_engine
            .controller_apply_with(&encode(&request).unwrap(), &unit, &io)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    unit.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(io.0.get(), 0);
    assert_eq!(f.usage(), usage);
    let after = snapshot(f.dir.path());
    assert_eq!(after, NativeNamespaceSnapshot::Absent);
    assert_eq!(after, before);
}

#[test]
fn matrix_missing_corrupt_policy_and_generation_refuse_real_constructor_stickily() {
    for fault in ["missing", "corrupt", "policy", "generation"] {
        let f = Fixture::with_selected_domain(None, true);
        let path = f.selected_domain.selected_path().to_owned();
        let original = fs::read(&path).unwrap();
        let saved = path.with_extension("matrix-saved");
        let member = f.selected_domain.member().unwrap();
        let retry = member.fork().unwrap();
        let calls = Rc::new(Cell::new(0));
        let old = f.engine.caller();
        let positive = provision(
            &f,
            member.fork().unwrap(),
            old.workspace.clone(),
            old.authority.clone(),
            calls.clone(),
        )
        .unwrap();
        positive.domain.admit().unwrap().check().unwrap();
        let unit = effect_budget();
        match fault {
            "missing" => fs::rename(&path, &saved).unwrap(),
            "corrupt" => fs::write(&path, b"not a selected policy").unwrap(),
            field => {
                let mut data: serde_json::Value = serde_json::from_slice(&original).unwrap();
                data[field] = if field == "generation" {
                    json!(2)
                } else {
                    json!("immutable-legacy")
                };
                fs::write(&path, encode(&data).unwrap()).unwrap();
            }
        }
        unit.check().unwrap();
        assert_eq!(
            provision(
                &f,
                member,
                old.workspace.clone(),
                old.authority.clone(),
                calls.clone()
            )
            .err()
            .unwrap()
            .code(),
            "scope_guard_retired",
            "{fault}"
        );
        if fault == "missing" {
            fs::rename(saved, &path).unwrap();
        } else {
            fs::write(&path, &original).unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(
            provision(
                &f,
                retry,
                old.workspace.clone(),
                old.authority.clone(),
                calls.clone()
            )
            .err()
            .unwrap()
            .code(),
            "scope_guard_retired",
            "repair {fault}"
        );
        unit.check().unwrap();
        assert_eq!(calls.get(), 0);
    }
}

#[test]
fn matrix_actual_foreign_root_epoch_and_authority_members_cannot_rebind_caller() {
    let f = Fixture::with_selected_domain(None, true);
    let other = Fixture::with_selected_domain(None, true);
    let calls = Rc::new(Cell::new(0));
    let old = f.engine.caller();
    let unit = effect_budget();
    provision(
        &f,
        f.selected_domain.member().unwrap(),
        old.workspace.clone(),
        old.authority.clone(),
        calls.clone(),
    )
    .unwrap();
    let mut epoch = old.workspace.clone();
    epoch.epoch_id = "matrix-foreign-epoch".into();
    for (member, workspace, authority) in [
        (
            other.selected_domain.member().unwrap(),
            old.workspace.clone(),
            old.authority.clone(),
        ),
        (
            f.selected_domain.member().unwrap(),
            epoch,
            old.authority.clone(),
        ),
        (
            f.selected_domain.member().unwrap(),
            old.workspace.clone(),
            "matrix-foreign-authority".into(),
        ),
    ] {
        unit.check().unwrap();
        assert_eq!(
            provision(&f, member, workspace, authority, calls.clone())
                .err()
                .unwrap()
                .code(),
            "selected_domain_binding"
        );
    }
    unit.check().unwrap();
    f.engine.caller().domain.admit().unwrap().check().unwrap();
    other
        .engine
        .caller()
        .domain
        .admit()
        .unwrap()
        .check()
        .unwrap();
    assert_eq!(calls.get(), 0);
}

#[test]
fn matrix_no_directory_enrollment_and_profile_fallback_deny_before_io_after_intent() {
    let (mut f, calls) = instrument(Fixture::with_selected_domain(None, true));
    assert!(f.engine.caller().journal_directory.is_none());
    let initial = f.bind("matrix-fallback-positive", 0, 10);
    let positive_io = DomainCountIo(Cell::new(0));
    assert_eq!(
        f.engine
            .apply_with(&encode(&initial).unwrap(), &positive_io)
            .unwrap()
            .durability,
        Durability::Committed
    );
    assert!(positive_io.0.get() > 0);
    let control = f.declare("c", 2, 10).control;
    f.engine
        .caller()
        .host
        .selected_profile(&control, &f.pins[2].profile_ref)
        .unwrap();
    let unit = effect_budget();
    f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let before = snapshot(f.dir.path());
    let usage = f.usage();
    unit.check().unwrap();
    assert_eq!(
        f.engine
            .caller()
            .host
            .selected_profile(&control, &f.pins[2].profile_ref)
            .err()
            .unwrap()
            .code(),
        "scope_guard_retired"
    );
    let io = DomainCountIo(Cell::new(0));
    let fresh = f.bind("matrix-fallback-negative", 2, 10);
    assert_eq!(
        f.engine
            .controller_apply_with(&encode(&fresh).unwrap(), &unit, &io)
            .unwrap_err()
            .reason,
        Reason::Unauthorized
    );
    unit.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(io.0.get(), 0);
    assert_eq!(f.usage(), usage);
    assert_eq!(snapshot(f.dir.path()), before);
}

#[test]
fn matrix_retired_directory_attachment_refuses_before_guard_acquisition() {
    let (mut f, calls) = instrument(Fixture::with_selected_domain(None, true));
    f.initialize();
    let setup = effect_budget();
    let first = f.engine.enroll_journal_directory(&setup).unwrap();
    let retained = f.engine.enroll_journal_directory(&setup).unwrap();
    first
        .matches_scope(f.dir.path(), &f.engine.caller().workspace, "authority")
        .unwrap();
    f.engine.attach_journal_directory(first, &setup).unwrap();
    let unit = effect_budget();
    f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let before = snapshot(f.dir.path());
    let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
    unit.check().unwrap();
    assert_eq!(
        f.engine
            .attach_journal_directory(retained, &unit)
            .unwrap_err()
            .code(),
        "scope_guard_retired"
    );
    unit.check().unwrap();
    drop(guard);
    assert_eq!(calls.get(), 0);
    assert_eq!(snapshot(f.dir.path()), before);
}

#[test]
fn matrix_actual_reporting_snapshot_and_retained_release_predicate_reject_intent() {
    let (mut f, calls) = instrument(Fixture::with_selected_domain(None, true));
    f.initialize();
    let query = encode(&ProgressQuery {
        contract: CONTRACT.into(),
        authority_id: "authority".into(),
        batch_ref: f.batch.batch_ref.clone(),
        now_unix_ms: 10,
        max_age_ms: 240000,
    })
    .unwrap();
    let unit = effect_budget();
    let guard = unit.guard(f.dir.path()).unwrap();
    let (report, retained) = crate::handoff_reporting::native::derive_snapshot(
        f.dir.path(),
        &query,
        f.engine.caller(),
        &guard,
    )
    .unwrap();
    assert!(retained.valid_at(10));
    assert_eq!(report.basis, retained.basis().clone());
    f.selected_domain.select_intent().unwrap();
    calls.set(0);
    let before = snapshot(f.dir.path());
    unit.check().unwrap();
    assert!(!retained.valid_at(10));
    assert_eq!(
        crate::handoff_reporting::native::derive_snapshot(
            f.dir.path(),
            &query,
            f.engine.caller(),
            &guard
        )
        .err()
        .unwrap()
        .code(),
        "native_reporting_progress_unavailable"
    );
    unit.check().unwrap();
    assert_eq!(calls.get(), 0);
    assert_eq!(snapshot(f.dir.path()), before);
}
