//! Artifacts-only accounting/custody tests, not native canonical/group authority.
use super::*;
use crate::{
    native_sources::tests::WorkspaceFixture,
    scope_guard::{ScopeIssuer, ScopeKey},
};
use std::{fs, sync::Arc};

const H: usize = 37 + 65536 + 3 * 4096;
const W: usize = 4 * 4096;

struct Fixture {
    f: WorkspaceFixture,
    budget: ArtifactBudget,
    _issuer: ScopeIssuer,
    pin: ScopePin,
    units: Arc<crate::team_controller::linked_history::Units>,
    base: BudgetInventory,
}
impl Fixture {
    fn context(&self) -> SplitPublicationContext<'_> {
        SplitPublicationContext {
            guard: &self.f.guard,
            budget: &self.budget,
            pin: &self.pin,
            unit: &self.units.k,
        }
    }
    fn pair(&self, pool: &mut SplitClaimPool, member: usize) -> SplitFinalPair {
        let claim = self.budget.claim_metadata(&self.f.guard, 12, 2).unwrap();
        let stage = format!("state/coordination-native-v1/{:06}.json", 7 + member * 2);
        let confirm = format!("state/coordination-native-v1/{:06}.json", 8 + member * 2);
        pool.bind_pair(
            &self.context(),
            member,
            claim,
            SplitFrameInput {
                relative: Path::new(&stage),
                bytes: b"stage",
            },
            SplitFrameInput {
                relative: Path::new(&confirm),
                bytes: b"confirm",
            },
        )
        .unwrap()
    }
    fn invoice(&self, finals: usize, frames: usize, unresolved_temp: usize) {
        let a = self.budget.inventory(&self.f.guard).unwrap();
        assert_eq!(
            a.retained,
            self.base.retained + H + finals + unresolved_temp
        );
        assert_eq!(
            a.reserved,
            self.base.reserved + W - finals - unresolved_temp
        );
        assert_eq!(
            a.retained + a.reserved,
            self.base.retained + self.base.reserved + H + W
        );
        assert_eq!(a.frames, 30);
        assert_eq!(a.reserved_frames, 24 - frames);
        assert_eq!(a.temps, 4);
        assert_eq!(a.selected, (0, 0));
    }
}
fn setup() -> (Fixture, SplitClaimPool) {
    let f = WorkspaceFixture::new();
    let budget = ArtifactBudget::provision(&f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
    drop(budget.reserve_metadata(&f.guard, 8 * MIB, 16).unwrap());
    // Genuine generic publications supply six retained frame entries. Their bytes
    // are not NativeFrame encodings and cannot issue any native proof.
    let mut setup = budget.reserve_metadata(&f.guard, 24, 6).unwrap();
    for revision in 1..=6 {
        let relative = PathBuf::from(format!("state/coordination-native-v1/{revision:06}.json"));
        let mut charge = setup.publication(&f.guard, 4, true).unwrap();
        assert_eq!(
            storage::publish_new(&f.guard, &relative, b"base").unwrap(),
            Delivery::Committed
        );
        charge.cleaned(&f.guard).unwrap();
        charge.committed(&f.guard).unwrap();
    }
    drop(setup);
    drop(budget.reserve_metadata(&f.guard, 2 * MIB, 8).unwrap());
    let base = budget.inventory(&f.guard).unwrap();
    assert_eq!(
        (
            base.retained,
            base.reserved,
            base.frames,
            base.reserved_frames
        ),
        (24, 10 * MIB, 30, 24)
    );
    fs::write(f.dir.path().join("original-witness"), [b'o'; 37]).unwrap();
    let mut pool = budget
        .reserve_pool(
            &f.guard,
            PoolSpec {
                bytes: H + W,
                frames: 0,
                temp_slots: 4,
            },
        )
        .unwrap();
    let bound = pool.retain_bound(&f.guard, &budget, H).unwrap();
    assert_eq!(bound.upper_bound(), H);
    let units = crate::team_controller::linked_history::SetupUnits::new()
        .unwrap()
        .units;
    let issuer = ScopeIssuer::new(ScopeKey::from_bytes([81; 32]), units.t.stop().flag());
    let pin = issuer.pin().unwrap();
    let pool = SplitClaimPool::bind(pool, &f.guard, &budget, &pin, units.k.clone()).unwrap();
    (
        Fixture {
            f,
            budget,
            _issuer: issuer,
            pin,
            units,
            base,
        },
        pool,
    )
}
fn role(member: usize, frame: SplitFrame) -> SplitPublicationRole {
    SplitPublicationRole { member, frame }
}

#[test]
fn two_real_pairs_settle_existing_final_claims_without_new_frames_or_temp_reuse() {
    let (f, mut pool) = setup();
    f.invoice(0, 0, 0);
    let mut sources = Vec::new();
    let mut snapshots = Vec::new();
    let mut total = 0;
    for member in 0..2 {
        let mut pair = f.pair(&mut pool, member);
        for frame in [SplitFrame::Stage, SplitFrame::Confirm] {
            let mut source = pair.publication(&f.context(), frame).unwrap();
            assert_eq!(
                source
                    .publish_new_with(&f.context(), &storage::SystemEvidenceIo)
                    .unwrap(),
                Delivery::Committed
            );
            total += if frame == SplitFrame::Stage { 5 } else { 7 };
            let snapshot = source.owned_snapshot(&f.context()).unwrap();
            snapshot.check(&pool, role(member, frame)).unwrap();
            snapshot.revalidate(&pool, &f.context()).unwrap();
            f.invoice(total, sources.len() + 1, 0);
            assert_eq!(snapshot.data()["final_origin"], "existing_metadata_claim");
            sources.push(source);
            snapshots.push(snapshot);
        }
    }
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W, 0));
    let native_free = f.budget.inventory(&f.f.guard).unwrap().reserved - W;
    let all_native = f
        .budget
        .claim_metadata(&f.f.guard, native_free, 20)
        .unwrap();
    assert!(f.budget.claim_metadata(&f.f.guard, 1, 0).is_err());
    drop(all_native);
    f.invoice(24, 4, 0);
    let parked = pool.park();
    drop(sources);
    drop(snapshots);
    drop(parked);
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W, 0));
    f.invoice(24, 4, 0);
}

#[test]
fn foreign_final_allocator_and_preserved_new_allocation_cannot_masquerade_as_claim() {
    for fresh in [false, true] {
        let (f, mut pool) = setup();
        let foreign = ArtifactBudget::provision(&f.f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
        drop(foreign.reserve_metadata(&f.f.guard, 12, 2).unwrap());
        let mut claim = if fresh {
            f.budget.reserve_metadata(&f.f.guard, 12, 2).unwrap()
        } else {
            foreign.claim_metadata(&f.f.guard, 12, 2).unwrap()
        };
        if fresh {
            claim.preserve(&f.f.guard).unwrap();
        }
        assert!(
            pool.bind_pair(
                &f.context(),
                0,
                claim,
                SplitFrameInput {
                    relative: Path::new("state/coordination-native-v1/000007.json"),
                    bytes: b"stage"
                },
                SplitFrameInput {
                    relative: Path::new("state/coordination-native-v1/000008.json"),
                    bytes: b"confirm"
                }
            )
            .is_err()
        );
    }
}

#[test]
fn foreign_temp_pool_allocator_is_rejected_before_binding() {
    let (f, _) = setup();
    let other = ArtifactBudget::provision(&f.f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
    let mut pool = other
        .reserve_pool(
            &f.f.guard,
            PoolSpec {
                bytes: H + W,
                frames: 0,
                temp_slots: 4,
            },
        )
        .unwrap();
    pool.retain_bound(&f.f.guard, &other, H).unwrap();
    assert!(SplitClaimPool::bind(pool, &f.f.guard, &f.budget, &f.pin, f.units.k.clone()).is_err());
}

#[test]
fn equal_deadline_stop_foreign_unit_and_foreign_guard_refuse_without_transfer() {
    for wrong_guard in [false, true] {
        let (f, mut pool) = setup();
        let other_root = WorkspaceFixture::new();
        let t = Arc::new(
            crate::team_controller::ControlUnit::new(
                f.units.t.deadline(),
                f.units.t.stop().clone(),
            )
            .unwrap(),
        );
        let other_unit =
            crate::coordination::native::linked_history_context::original_budget(&t).unwrap();
        let c = SplitPublicationContext {
            guard: if wrong_guard {
                &other_root.guard
            } else {
                &f.f.guard
            },
            unit: if wrong_guard { &f.units.k } else { &other_unit },
            budget: &f.budget,
            pin: &f.pin,
        };
        let before = f.budget.inventory(&f.f.guard).unwrap();
        let claim = f.budget.claim_metadata(&f.f.guard, 12, 2).unwrap();
        assert!(
            pool.bind_pair(
                &c,
                0,
                claim,
                SplitFrameInput {
                    relative: Path::new("state/coordination-native-v1/000007.json"),
                    bytes: b"stage"
                },
                SplitFrameInput {
                    relative: Path::new("state/coordination-native-v1/000008.json"),
                    bytes: b"confirm"
                }
            )
            .is_err()
        );
        assert_eq!(f.budget.inventory(&f.f.guard).unwrap(), before);
    }
}

#[test]
fn duplicate_child_wrong_member_and_wrong_frame_path_cannot_reissue_quota() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let source = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(pair.publication(&f.context(), SplitFrame::Stage).is_err());
    assert!(pair.publication(&f.context(), SplitFrame::Confirm).is_err());
    assert!(!source.status().unwrap().attempted);
    f.invoice(0, 0, 0);
    let (f, mut pool) = setup();
    let claim = f.budget.claim_metadata(&f.f.guard, 12, 2).unwrap();
    assert!(
        pool.bind_pair(
            &f.context(),
            1,
            claim,
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000009.json"),
                bytes: b"stage"
            },
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000010.json"),
                bytes: b"confirm"
            }
        )
        .is_err()
    );
    let (f, mut pool) = setup();
    let claim = f.budget.claim_metadata(&f.f.guard, 12, 2).unwrap();
    assert!(
        pool.bind_pair(
            &f.context(),
            0,
            claim,
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000008.json"),
                bytes: b"stage"
            },
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000007.json"),
                bytes: b"confirm"
            }
        )
        .is_err()
    );
}

struct ProvenUncreated;
impl EvidenceIo for ProvenUncreated {
    fn temporary_outcome(&self, _: &Path) -> TemporaryOutcome {
        TemporaryOutcome::ProvenUncreated(std::io::Error::other("explicit pre-creation refusal"))
    }
}
#[test]
fn proven_uncreated_releases_only_child_lease_and_preserves_spent_host_quota() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut source = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(
        source
            .publish_new_with(&f.context(), &ProvenUncreated)
            .is_err()
    );
    let s = source.status().unwrap();
    assert!(s.proven_uncreated && !s.temp_unresolved && !s.final_claim_held);
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W + 7, 1));
    f.invoice(0, 0, 0);
    assert!(
        source
            .publish_new_with(&f.context(), &storage::SystemEvidenceIo)
            .is_err()
    );
    assert!(pair.publication(&f.context(), SplitFrame::Stage).is_err());
}

struct UnknownCreation;
impl EvidenceIo for UnknownCreation {
    fn temporary_outcome(&self, _: &Path) -> TemporaryOutcome {
        TemporaryOutcome::Unknown(std::io::Error::other("unknown entry outcome"))
    }
}
#[test]
fn unknown_drop_keeps_final_claim_and_worst_temp_accounting_until_parked_teardown() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut source = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(
        source
            .publish_new_with(&f.context(), &UnknownCreation)
            .is_err()
    );
    assert!(source.status().unwrap().final_claim_held);
    assert!(source.owned_snapshot(&f.context()).is_err());
    drop(source);
    drop(pair);
    let parked = pool.park();
    f.invoice(0, 0, 5);
    assert!(
        parked
            .status(role(0, SplitFrame::Stage))
            .unwrap()
            .temp_unresolved
    );
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W - 5 + 12, 2));
    drop(parked);
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W - 5 + 12, 2));
}

struct CleanupFailure;
impl EvidenceIo for CleanupFailure {
    fn cleanup(&self, temp: tempfile::NamedTempFile) -> std::io::Result<()> {
        let (file, _) = temp.keep().map_err(|e| e.error)?;
        drop(file);
        Err(std::io::Error::other("owned cleanup uncertain"))
    }
}
#[test]
fn durable_final_with_uncertain_cleanup_keeps_f_and_u_separate_without_snapshot() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut source = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(
        source
            .publish_new_with(&f.context(), &CleanupFailure)
            .is_err()
    );
    let s = source.status().unwrap();
    assert!(s.final_settled && s.temp_unresolved && s.owned_fd && !s.ready);
    f.invoice(5, 1, 5);
    assert!(source.owned_snapshot(&f.context()).is_err());
    let before = f.budget.inventory(&f.f.guard).unwrap();
    assert!(
        source
            .publish_new_with(&f.context(), &storage::SystemEvidenceIo)
            .is_err()
    );
    assert_eq!(f.budget.inventory(&f.f.guard).unwrap(), before);
    let parked = pool.park();
    drop(source.park());
    assert!(parked.status(role(0, SplitFrame::Stage)).unwrap().owned_fd);
}

struct StopAfterCreate(Arc<AtomicBool>);
impl EvidenceIo for StopAfterCreate {
    fn temporary_outcome(&self, parent: &Path) -> TemporaryOutcome {
        let temp = tempfile::NamedTempFile::new_in(parent).unwrap();
        self.0.store(true, Ordering::Release);
        TemporaryOutcome::Created(temp)
    }
}
#[test]
fn post_create_stop_captures_real_fd_and_does_not_release_final_lease() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut source = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(
        source
            .publish_new_with(&f.context(), &StopAfterCreate(f.units.t.stop().flag()))
            .is_err()
    );
    let s = source.status().unwrap();
    assert!(s.owned_fd && s.final_claim_held && !s.proven_uncreated && !s.final_settled);
    f.invoice(0, 0, 0);
    let parked = pool.park();
    drop(source);
    assert!(parked.status(role(0, SplitFrame::Stage)).unwrap().owned_fd);
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W + 12, 2));
}

struct WrongParent(PathBuf);
impl EvidenceIo for WrongParent {
    fn temporary_outcome(&self, _: &Path) -> TemporaryOutcome {
        TemporaryOutcome::Created(tempfile::NamedTempFile::new_in(&self.0).unwrap())
    }
}
#[test]
fn foreign_parent_temp_fd_is_quarantined_not_linked_or_settled() {
    let (f, mut pool) = setup();
    let foreign = WorkspaceFixture::new();
    let mut pair = f.pair(&mut pool, 0);
    let mut source = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(
        source
            .publish_new_with(&f.context(), &WrongParent(foreign.dir.path().into()))
            .is_err()
    );
    let s = source.status().unwrap();
    assert!(s.owned_fd && s.final_claim_held && s.temp_unresolved && !s.final_settled);
    assert!(
        !f.f.dir
            .path()
            .join("state/coordination-native-v1/000007.json")
            .exists()
    );
    f.invoice(0, 0, 5);
}

struct ForeignLink(PathBuf);
impl EvidenceIo for ForeignLink {
    fn link(&self, _: &Path, to: &Path) -> std::io::Result<()> {
        fs::hard_link(&self.0, to)
    }
}
#[test]
fn matching_bytes_from_foreign_confirm_inode_cannot_settle_or_mint_snapshot() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut stage = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    stage
        .publish_new_with(&f.context(), &storage::SystemEvidenceIo)
        .unwrap();
    let mut confirm = pair.publication(&f.context(), SplitFrame::Confirm).unwrap();
    let foreign = f.f.dir.path().join("foreign-confirm");
    fs::write(&foreign, b"confirm").unwrap();
    fs::set_permissions(
        &foreign,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    assert!(
        confirm
            .publish_new_with(&f.context(), &ForeignLink(foreign))
            .is_err()
    );
    assert!(!confirm.status().unwrap().final_settled);
    assert!(confirm.owned_snapshot(&f.context()).is_err());
    f.invoice(5, 1, 0);
}

#[test]
fn snapshot_is_live_source_bound_and_rejects_wrong_role_or_equal_foreign_pool() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut stage = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    stage
        .publish_new_with(&f.context(), &storage::SystemEvidenceIo)
        .unwrap();
    let snapshot = stage.owned_snapshot(&f.context()).unwrap();
    assert!(snapshot.check(&pool, role(0, SplitFrame::Confirm)).is_err());
    let (_other, other_pool) = setup();
    assert!(
        snapshot
            .check(&other_pool, role(0, SplitFrame::Stage))
            .is_err()
    );
    drop(stage);
    assert!(snapshot.check(&pool, role(0, SplitFrame::Stage)).is_err());
    f.invoice(5, 1, 0);
}

struct PanicWrite;
impl EvidenceIo for PanicWrite {
    fn write(&self, _: &mut File, _: &[u8]) -> std::io::Result<()> {
        panic!("controlled split write unwind");
    }
}
#[test]
fn unwind_parks_created_fd_without_counter_mutation_in_drop() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut stage = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stage.publish_new_with(&f.context(), &PanicWrite)
    }));
    assert!(result.is_err());
    let parked = pool.park();
    drop(stage);
    let s = parked.status(role(0, SplitFrame::Stage)).unwrap();
    assert!(s.owned_fd && s.final_claim_held && s.temp_unresolved);
    f.invoice(0, 0, 5);
}

#[test]
fn dropping_original_pool_revokes_unattempted_child_without_releasing_claims() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut stage = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    let claimed = f.budget.controlled_claimed().unwrap();
    drop(pool);
    assert!(
        stage
            .publish_new_with(&f.context(), &storage::SystemEvidenceIo)
            .is_err()
    );
    assert_eq!(f.budget.controlled_claimed().unwrap(), claimed);
    f.invoice(0, 0, 0);
}

#[test]
fn oversize_frame_is_refused_before_child_transfer_or_temp_effect() {
    let (f, mut pool) = setup();
    let bytes = vec![b'x'; 4097];
    let claim = f
        .budget
        .claim_metadata(&f.f.guard, bytes.len() + 7, 2)
        .unwrap();
    assert!(
        pool.bind_pair(
            &f.context(),
            0,
            claim,
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000007.json"),
                bytes: &bytes
            },
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000008.json"),
                bytes: b"confirm"
            }
        )
        .is_err()
    );
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W, 0));
    f.invoice(0, 0, 0);
}

struct DirectoryFailure;
impl EvidenceIo for DirectoryFailure {
    fn sync_dir(&self, _: &Path) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "unacknowledged directory publication",
        ))
    }
}
#[test]
fn visible_final_without_directory_ack_preserves_base_claim_and_denies_snapshot() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut stage = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(
        stage
            .publish_new_with(&f.context(), &DirectoryFailure)
            .is_err()
    );
    let s = stage.status().unwrap();
    assert!(s.owned_fd && s.file_ack && !s.directory_ack);
    assert!(s.final_claim_held && !s.final_settled && !s.temp_unresolved);
    assert!(
        f.f.dir
            .path()
            .join("state/coordination-native-v1/000007.json")
            .is_file()
    );
    assert!(stage.owned_snapshot(&f.context()).is_err());
    f.invoice(0, 0, 0);
    assert_eq!(f.budget.controlled_claimed().unwrap(), (W + 12, 2));
}

#[test]
fn split_handle_drops_under_actual_freeze_do_not_release_unknown_claims_or_fd_custody() {
    let (f, mut pool) = setup();
    let mut pair = f.pair(&mut pool, 0);
    let mut stage = pair.publication(&f.context(), SplitFrame::Stage).unwrap();
    assert!(
        stage
            .publish_new_with(&f.context(), &DirectoryFailure)
            .is_err()
    );
    let before = f.budget.inventory(&f.f.guard).unwrap();
    let claimed = f.budget.controlled_claimed().unwrap();
    let frozen = f.budget.freeze_read(&f.f.guard).unwrap();
    drop(stage);
    drop(pair);
    let parked = pool.park();
    assert!(parked.status(role(0, SplitFrame::Stage)).unwrap().owned_fd);
    assert_eq!(frozen.read_view().inventory(&f.f.guard).unwrap(), before);
    drop(frozen);
    assert_eq!(f.budget.controlled_claimed().unwrap(), claimed);
}
