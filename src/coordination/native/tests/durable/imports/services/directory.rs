//! Real selected callers, K publication and independent witnesses; no fabricated receipts.
use super::*;
use crate::coordination::native::{EffectBudget, EnrolledJournalDirectory};
use std::time::Instant;

fn unit() -> EffectBudget {
    EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap()
}
fn attach(d: &mut DurableFixture) {
    let budget = unit();
    let cap = d.f.engine.enroll_journal_directory(&budget).unwrap();
    d.f.engine.attach_journal_directory(cap, &budget).unwrap();
}
struct DirectoryAck<'a> {
    root: PathBuf,
    at: usize,
    fail: bool,
    calls: Cell<usize>,
    stop: Option<&'a EffectBudget>,
}
impl EvidenceIo for DirectoryAck<'_> {
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        storage::SystemEvidenceIo.sync_dir(p)?;
        let at = self.calls.get() + 1;
        self.calls.set(at);
        if at == self.at {
            if let Some(budget) = self.stop {
                budget.stop_for_controlled_test();
                return Ok(());
            }
            if self.fail {
                return Err(std::io::Error::other(
                    "selected enrollment acknowledgement lost",
                ));
            }
            let path = self.root.join("state/coordination-native-v1");
            fs::rename(&path, self.root.join("retired-journal")).unwrap();
            fs::create_dir(&path).unwrap();
        }
        Ok(())
    }
}

#[test]
fn directory_enrollment_requires_both_real_acks_and_post_callback_pins() {
    for mode in [
        witness_backend::Mode::Replace,
        witness_backend::Mode::Append,
    ] {
        for (at, fail, stop) in [
            (1, true, false),
            (2, true, false),
            (1, false, false),
            (2, false, false),
            (1, false, true),
        ] {
            let d = DurableFixture::new_with_mode(false, Some(mode));
            let budget = unit();
            let io = DirectoryAck {
                root: d.disk.root.clone(),
                at,
                fail,
                calls: Cell::new(0),
                stop: stop.then_some(&budget),
            };
            let result = EnrolledJournalDirectory::enroll_with(d.f.engine.caller(), &budget, &io);
            assert!(result.is_err(), "{mode:?}/{at}/{fail}/{stop}");
            if stop {
                assert_eq!(result.err().unwrap().code(), "controller_effect_budget");
            }
            assert_eq!(io.calls.get(), at);
            assert!(d.f.engine.caller().journal_directory.is_none());
        }
    }
}

#[test]
fn directory_first_bind_keeps_publication_barriers_and_legacy_none_preparation() {
    for mode in [
        witness_backend::Mode::Replace,
        witness_backend::Mode::Append,
    ] {
        for enrolled in [false, true] {
            let mut d = DurableFixture::new_with_mode(false, Some(mode));
            if enrolled {
                attach(&mut d);
            }
            let before = d.disk.backend.counts();
            let request = d.f.bind("directory-first-bind", 0, 10);
            let report = d.apply(&request);
            assert_eq!(report.durability, Durability::Committed);
            assert_eq!(report.receipt.outcome, Outcome::Recorded);
            let after = d.disk.backend.counts();
            assert_eq!(after.k_file_syncs - before.k_file_syncs, 2);
            assert_eq!(
                after.k_dir_syncs - before.k_dir_syncs,
                if enrolled { 2 } else { 4 }
            );
            assert_eq!(
                after.witness_syncs - before.witness_syncs,
                11 * if mode == witness_backend::Mode::Replace {
                    2
                } else {
                    1
                }
            );
            assert_eq!(
                after.redundant_matched_durable_saves_skipped
                    - before.redundant_matched_durable_saves_skipped,
                0
            );
            let usage = d.f.usage();
            let mut cold = d.reopen();
            assert!(
                cold.f.engine.caller().journal_directory.is_none(),
                "cold inventory is not a live resource grant"
            );
            let before = cold.disk.backend.counts();
            assert_eq!(store::load(cold.f.engine.caller()).unwrap().frames, 2);
            assert_eq!(cold.f.usage(), usage);
            let after = cold.disk.backend.counts();
            assert_eq!(after.k_dir_syncs, before.k_dir_syncs);
            assert_eq!(after.witness_syncs, before.witness_syncs);
            let before = cold.disk.backend.counts();
            let request = cold.f.bind("cold-legacy-preparation", 2, 10);
            assert_eq!(cold.apply(&request).durability, Durability::Committed);
            let after = cold.disk.backend.counts();
            assert_eq!(after.k_file_syncs - before.k_file_syncs, 2);
            assert_eq!(
                after.k_dir_syncs - before.k_dir_syncs,
                4,
                "cold None still performs both preparation acknowledgements even for an existing directory"
            );
        }
    }
}

#[test]
fn directory_namespace_scope_and_epoch_faults_refuse_without_adoption() {
    use std::os::unix::fs::symlink;
    for mode in [
        witness_backend::Mode::Replace,
        witness_backend::Mode::Append,
    ] {
        for fault in [
            "root",
            "parent",
            "journal",
            "missing",
            "symlink",
            "epoch",
            "foreign_scope",
        ] {
            let mut d = DurableFixture::new_with_mode(false, Some(mode));
            let budget = unit();
            let cap = d.f.engine.enroll_journal_directory(&budget).unwrap();
            if fault == "foreign_scope" {
                let mut foreign = DurableFixture::new_with_mode(false, Some(mode));
                assert!(
                    foreign
                        .f
                        .engine
                        .attach_journal_directory(cap, &budget)
                        .is_err()
                );
                assert!(foreign.f.engine.caller().journal_directory.is_none());
                continue;
            }
            d.f.engine.attach_journal_directory(cap, &budget).unwrap();
            let root = d.disk.root.clone();
            let journal = root.join("state/coordination-native-v1");
            // Both old and substituted trees remain fixture-owned on failure or
            // panic: the extra TempDir owns a moved root, never an external tree.
            let retired = tempfile::tempdir().unwrap();
            match fault {
                "root" => {
                    fs::rename(&root, retired.path().join("root")).unwrap();
                    fs::create_dir(&root).unwrap();
                }
                "parent" => {
                    fs::rename(root.join("state"), root.join("retired-state")).unwrap();
                    fs::create_dir(root.join("state")).unwrap();
                }
                "journal" => {
                    fs::rename(&journal, root.join("retired-journal")).unwrap();
                    fs::create_dir(&journal).unwrap();
                }
                "missing" => fs::remove_dir(&journal).unwrap(),
                "symlink" => {
                    fs::rename(&journal, root.join("retired-journal")).unwrap();
                    symlink(root.join("retired-journal"), &journal).unwrap();
                }
                "epoch" => {
                    // A stale trusted-caller epoch cannot inherit the original cap.
                    let placeholder = NativeCoordination::provision(dummy_caller(&d));
                    let mut caller = std::mem::replace(&mut d.f.engine, placeholder).into_caller();
                    caller.workspace.epoch_id = if caller.workspace.epoch_id == "f".repeat(32) {
                        "e".repeat(32)
                    } else {
                        "f".repeat(32)
                    };
                    d.f.engine = NativeCoordination::provision(caller);
                }
                _ => unreachable!(),
            }
            let request = d.f.bind("must-not-create", 0, 10);
            assert!(
                d.f.engine
                    .controller_apply(&encode(&request).unwrap(), &budget)
                    .is_err(),
                "{mode:?}/{fault}"
            );
            if fault == "journal" {
                fs::remove_dir(&journal).unwrap();
                fs::rename(root.join("retired-journal"), &journal).unwrap();
                assert!(
                    d.f.engine
                        .caller()
                        .journal_directory
                        .as_ref()
                        .unwrap()
                        .validate_paths()
                        .is_err(),
                    "observed invalidation must remain closed even after restoring the original inode"
                );
                assert!(
                    d.f.engine
                        .controller_apply(&encode(&request).unwrap(), &budget)
                        .is_err()
                );
            }
            if fault == "missing" {
                assert!(
                    !journal.exists(),
                    "claimed invalid enrollment must not recreate"
                );
            }
            assert!(d.f.engine.caller().journal_directory.is_some());
            assert!(
                d.f.engine.enroll_journal_directory(&budget).is_err(),
                "no re-enrollment inside an operation"
            );
        }
    }
}

struct FileBoundary<'a> {
    calls: Cell<usize>,
    fail_at: usize,
    stop: Option<&'a EffectBudget>,
}
impl EvidenceIo for FileBoundary<'_> {
    fn sync_file(&self, file: &File) -> std::io::Result<()> {
        storage::SystemEvidenceIo.sync_file(file)?;
        let at = self.calls.get() + 1;
        self.calls.set(at);
        if at == self.fail_at {
            return Err(std::io::Error::other("selected file acknowledgement lost"));
        }
        if let Some(unit) = self.stop {
            unit.stop_for_controlled_test();
        }
        Ok(())
    }
}
#[test]
fn directory_stage_confirm_faults_and_shared_original_unit_still_fence() {
    for mode in [
        witness_backend::Mode::Replace,
        witness_backend::Mode::Append,
    ] {
        for fault in [
            "stage_file",
            "stage_dir",
            "confirm_file",
            "confirm_dir",
            "original_unit",
        ] {
            let mut d = DurableFixture::new_with_mode(false, Some(mode));
            attach(&mut d);
            let request = d.f.bind("publication-fault", 0, 10);
            let budget = unit();
            let before = d.disk.backend.counts();
            let result = if fault.ends_with("dir") {
                d.apply_with(
                    &request,
                    &SyncFault {
                        at: if fault == "stage_dir" { 1 } else { 2 },
                        count: Cell::new(0),
                    },
                )
            } else {
                let io = FileBoundary {
                    calls: Cell::new(0),
                    fail_at: if fault == "stage_file" {
                        1
                    } else if fault == "confirm_file" {
                        2
                    } else {
                        0
                    },
                    stop: (fault == "original_unit").then_some(&budget),
                };
                if fault == "original_unit" {
                    let owned = OwnedIo {
                        disk: &d.disk,
                        inner: &io,
                        active: RefCell::new(None),
                    };
                    d.f.engine
                        .controller_apply_with(&encode(&request).unwrap(), &budget, &owned)
                } else {
                    d.apply_with(&request, &io)
                }
            };
            if let Ok(report) = result {
                assert_eq!(
                    report.durability,
                    Durability::DurabilityUncertain,
                    "{mode:?}/{fault}"
                );
            }
            let after = d.disk.backend.counts();
            assert_eq!(
                after.k_file_syncs - before.k_file_syncs,
                if fault.starts_with("confirm") { 2 } else { 1 },
                "actual named publication file boundary: {mode:?}/{fault}"
            );
            if fault.ends_with("dir") {
                assert_eq!(
                    after.k_dir_syncs - before.k_dir_syncs,
                    if fault == "stage_dir" { 1 } else { 2 }
                );
            }
            if fault == "original_unit" {
                assert!(budget.check().is_err());
                assert_eq!(after.k_dir_syncs - before.k_dir_syncs, 0);
                assert!(
                    d.f.usage().retained + d.f.usage().reserved > 0,
                    "failed original unit retains actual/unknown charges"
                );
            }
        }
    }
}

#[test]
fn directory_cold_none_readonly_never_enrolls_or_creates() {
    for mode in [
        witness_backend::Mode::Replace,
        witness_backend::Mode::Append,
    ] {
        let d = DurableFixture::new_with_mode(false, Some(mode));
        let path = d.disk.root.join("state/coordination-native-v1");
        assert!(!path.exists());
        let before = d.disk.backend.counts();
        assert_eq!(store::load(d.f.engine.caller()).unwrap().frames, 0);
        assert!(d.f.engine.caller().journal_directory.is_none());
        assert!(!path.exists());
        let after = d.disk.backend.counts();
        assert_eq!(after.k_dir_syncs, before.k_dir_syncs);
        assert_eq!(after.witness_syncs, before.witness_syncs);
    }
}

struct SwapSources {
    base: Box<dyn CoordinationHost>,
    root: PathBuf,
    changed: Cell<bool>,
}
impl CoordinationHost for SwapSources {
    fn authorize_control(&self, r: &Request, c: &Control) -> crate::Result<()> {
        self.base.authorize_control(r, c)
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        self.base.authorize_read(a)
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.profile(r)
    }
    fn selected_profile(&self, c: &Control, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.base.selected_profile(c, r)
    }
    fn receipt_response_bound(
        &self,
        p: &NativeProfile,
        r: &Value,
    ) -> crate::Result<crate::coordination::native::responses::ReceiptResponseBound> {
        self.base.receipt_response_bound(p, r)
    }
    fn admission_consent(&self, c: &Caller, r: u64) -> crate::Result<&dyn AdmissionConsent> {
        self.base.admission_consent(c, r)
    }
    fn controller_selection_snapshot(
        &self,
        b: crate::coordination::native::SelectionBinding<'_>,
    ) -> crate::Result<crate::coordination::native::ControllerSelectionSnapshot> {
        self.base.controller_selection_snapshot(b)
    }
    fn sources(&self, c: &Caller, r: u64, t: u64) -> crate::Result<SelectedSources<'_>> {
        let selected = self.base.sources(c, r, t)?;
        if !self.changed.replace(true) {
            let path = self.root.join("state/coordination-native-v1");
            fs::rename(&path, self.root.join("retired-journal"))?;
            fs::create_dir(path)?;
        }
        Ok(selected)
    }
}
#[test]
fn directory_after_source_callback_swap_refuses_current_effect_before_permit() {
    let mut f = Flow::new();
    f.d.initialize();
    f.declare("c");
    f.declare("a");
    f.reserve("c");
    f.reserve("a");
    f.controller_admission(20);
    f.prepare("a", PilotOperation::Admit, 10);
    let history = store::load(f.d.f.engine.caller()).unwrap();
    let prepared = history.entries["prepare-admit-a"]
        .stage
        .receipt
        .as_ref()
        .unwrap()
        .record_ref
        .clone()
        .unwrap();
    attach(&mut f.d);
    let placeholder = NativeCoordination::provision(dummy_caller(&f.d));
    let mut caller = std::mem::replace(&mut f.d.f.engine, placeholder).into_caller();
    caller.host.map_inner(|base| {
        Box::new(SwapSources {
            base,
            root: f.d.disk.root.clone(),
            changed: Cell::new(false),
        })
    });
    caller.qualify_directory_host();
    f.d.f.engine = NativeCoordination::provision(caller);
    assert!(
        f.d.f
            .engine
            .controller_current_effect("prepare-admit-a", &prepared, 10, &unit())
            .is_err()
    );
    assert!(
        f.d.f
            .engine
            .caller()
            .journal_directory
            .as_ref()
            .unwrap()
            .validate_paths()
            .is_err()
    );
}

struct SwapOnFileSync {
    root: PathBuf,
    foreign: RefCell<Option<PathBuf>>,
}
impl EvidenceIo for SwapOnFileSync {
    fn sync_file(&self, file: &File) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        storage::SystemEvidenceIo.sync_file(file)?;
        let leaf = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?
            .file_name()
            .unwrap()
            .to_owned();
        let path = self.root.join("state/coordination-native-v1");
        fs::rename(&path, self.root.join("retired-journal"))?;
        fs::create_dir(&path)?;
        let foreign = path.join(leaf);
        fs::write(&foreign, b"unowned substituted temp must survive")?;
        *self.foreign.borrow_mut() = Some(foreign);
        Ok(())
    }
}
#[test]
fn directory_invalid_namespace_cleanup_retains_holds_and_never_unlinks_substituted_temp() {
    for mode in [
        witness_backend::Mode::Replace,
        witness_backend::Mode::Append,
    ] {
        let mut d = DurableFixture::new_with_mode(false, Some(mode));
        attach(&mut d);
        let fault = SwapOnFileSync {
            root: d.disk.root.clone(),
            foreign: RefCell::new(None),
        };
        let owned = OwnedIo {
            disk: &d.disk,
            inner: &fault,
            active: RefCell::new(None),
        };
        let r = d.f.bind("namespace-cleanup", 0, 10);
        assert!(
            d.f.engine
                .controller_apply_with(&encode(&r).unwrap(), &unit(), &owned)
                .is_err()
        );
        let foreign = fault.foreign.borrow().clone().unwrap();
        assert_eq!(
            fs::read(&foreign).unwrap(),
            b"unowned substituted temp must survive"
        );
        assert!(
            d.disk
                .root
                .join("retired-journal")
                .join(foreign.file_name().unwrap())
                .exists()
        );
        assert!(d.f.usage().retained + d.f.usage().reserved > 0);
    }
}
