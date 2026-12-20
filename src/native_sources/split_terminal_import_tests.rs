//! Additive 8 KiB accounting/custody cases. Generic files, never Native Host authority.
use super::*;
use crate::{
    native_sources::tests::WorkspaceFixture,
    scope_guard::{ScopeIssuer, ScopeKey},
};
use std::sync::Arc;

const H: usize = 37 + 65536 + 3 * 4096;
struct Fixture {
    root: WorkspaceFixture,
    budget: ArtifactBudget,
    _issuer: ScopeIssuer,
    pin: ScopePin,
    units: Arc<crate::team_controller::linked_history::Units>,
    base: BudgetInventory,
}
impl Fixture {
    fn new() -> Self {
        let root = WorkspaceFixture::new();
        let budget = ArtifactBudget::provision(&root.guard, 0, 0, 0, 0, (0, 0)).unwrap();
        drop(budget.reserve_metadata(&root.guard, 8 * MIB, 16).unwrap());
        let mut setup = budget.reserve_metadata(&root.guard, 24, 6).unwrap();
        for revision in 1..=6 {
            let path = PathBuf::from(format!("state/coordination-native-v1/{revision:06}.json"));
            let mut charge = setup.publication(&root.guard, 4, true).unwrap();
            assert_eq!(
                storage::publish_new(&root.guard, &path, b"base").unwrap(),
                Delivery::Committed
            );
            charge.cleaned(&root.guard).unwrap();
            charge.committed(&root.guard).unwrap();
        }
        drop(setup);
        drop(budget.reserve_metadata(&root.guard, 2 * MIB, 8).unwrap());
        let base = budget.inventory(&root.guard).unwrap();
        let units = crate::team_controller::linked_history::SetupUnits::new()
            .unwrap()
            .units;
        let issuer = ScopeIssuer::new(ScopeKey::from_bytes([82; 32]), units.t.stop().flag());
        let pin = issuer.pin().unwrap();
        Self {
            root,
            budget,
            _issuer: issuer,
            pin,
            units,
            base,
        }
    }
    fn context(&self) -> SplitPublicationContext<'_> {
        SplitPublicationContext {
            guard: &self.root.guard,
            budget: &self.budget,
            pin: &self.pin,
            unit: &self.units.k,
        }
    }
    fn pool(&self, working: usize) -> ArtifactPool {
        let mut pool = self
            .budget
            .reserve_pool(
                &self.root.guard,
                PoolSpec {
                    bytes: H + working,
                    frames: 0,
                    temp_slots: 4,
                },
            )
            .unwrap();
        pool.retain_bound(&self.root.guard, &self.budget, H)
            .unwrap();
        pool
    }
    fn bind(
        &self,
        pool: &mut SplitClaimPool,
        member: usize,
        stage: &[u8],
        confirm: &[u8],
    ) -> Result<SplitFinalPair> {
        let claim = self
            .budget
            .claim_metadata(&self.root.guard, stage.len() + confirm.len(), 2)
            .unwrap();
        pool.bind_pair(
            &self.context(),
            member,
            claim,
            SplitFrameInput {
                relative: Path::new(&format!(
                    "state/coordination-native-v1/{:06}.json",
                    7 + 2 * member
                )),
                bytes: stage,
            },
            SplitFrameInput {
                relative: Path::new(&format!(
                    "state/coordination-native-v1/{:06}.json",
                    8 + 2 * member
                )),
                bytes: confirm,
            },
        )
    }
}

#[test]
fn terminal_8k_settles_4202_and_maximum_frames_from_existing_claims_with_protected_w() {
    let f = Fixture::new();
    let mut pool = SplitClaimPool::bind_terminal_import_8k(
        f.pool(32768),
        &f.root.guard,
        &f.budget,
        &f.pin,
        f.units.k.clone(),
    )
    .unwrap();
    let mut sources = Vec::new();
    let mut snapshots = Vec::new();
    let mut settled = 0;
    for (member, (s, c)) in [(4202, 652), (8192, 8192)].into_iter().enumerate() {
        let stage = vec![b's'; s];
        let confirm = vec![b'c'; c];
        let mut pair = f.bind(&mut pool, member, &stage, &confirm).unwrap();
        for (frame, len) in [(SplitFrame::Stage, s), (SplitFrame::Confirm, c)] {
            let mut source = pair.publication(&f.context(), frame).unwrap();
            assert_eq!(
                source
                    .publish_new_with(&f.context(), &storage::SystemEvidenceIo)
                    .unwrap(),
                Delivery::Committed
            );
            let snapshot = source.owned_snapshot(&f.context()).unwrap();
            snapshot
                .check(&pool, SplitPublicationRole { member, frame })
                .unwrap();
            snapshot.revalidate(&pool, &f.context()).unwrap();
            assert_eq!(snapshot.data()["native_frame_limit"], 8192);
            assert_eq!(source.status().unwrap().native_frame_limit, 8192);
            settled += len;
            sources.push(source);
            snapshots.push(snapshot);
            let a = f.budget.inventory(&f.root.guard).unwrap();
            assert_eq!(a.retained, f.base.retained + H + settled);
            assert_eq!(a.reserved, f.base.reserved + 32768 - settled);
            assert_eq!(a.frames, 30);
            assert_eq!(a.reserved_frames, 24 - sources.len());
            assert_eq!(a.temps, 4);
            assert_eq!(a.selected, (0, 0));
        }
    }
    pool.require_profile(SplitPublicationProfile::TerminalImport8k)
        .unwrap();
    assert_eq!(f.budget.controlled_claimed().unwrap(), (32768, 0));
    let free = f.budget.inventory(&f.root.guard).unwrap().reserved - 32768;
    let native = f.budget.claim_metadata(&f.root.guard, free, 20).unwrap();
    assert!(f.budget.claim_metadata(&f.root.guard, 1, 0).is_err());
    drop(native);
    let claim = f.budget.claim_metadata(&f.root.guard, 2, 2).unwrap();
    assert!(
        pool.bind_pair(
            &f.context(),
            2,
            claim,
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000011.json"),
                bytes: b"s"
            },
            SplitFrameInput {
                relative: Path::new("state/coordination-native-v1/000012.json"),
                bytes: b"c"
            }
        )
        .is_err()
    );
    assert!(
        !f.root
            .dir
            .path()
            .join("state/coordination-native-v1/000011.json")
            .exists()
    );
    assert_eq!(f.budget.controlled_claimed().unwrap(), (32768, 0));
}

#[test]
fn default_4k_rejects_4202_and_selected_8k_rejects_8193_before_effect() {
    for (profile, bytes) in [
        (SplitPublicationProfile::Prepared4k, 4202),
        (SplitPublicationProfile::TerminalImport8k, 8193),
    ] {
        let f = Fixture::new();
        let raw = f.pool(profile.working_bytes());
        let mut pool = match profile {
            SplitPublicationProfile::Prepared4k => {
                SplitClaimPool::bind(raw, &f.root.guard, &f.budget, &f.pin, f.units.k.clone())
            }
            SplitPublicationProfile::TerminalImport8k => SplitClaimPool::bind_terminal_import_8k(
                raw,
                &f.root.guard,
                &f.budget,
                &f.pin,
                f.units.k.clone(),
            ),
        }
        .unwrap();
        let before = f.budget.inventory(&f.root.guard).unwrap();
        assert_eq!(
            f.bind(&mut pool, 0, &vec![b's'; bytes], b"confirm")
                .err()
                .unwrap()
                .code(),
            "split_frame_selection"
        );
        assert_eq!(f.budget.inventory(&f.root.guard).unwrap(), before);
        assert_eq!(
            f.budget.controlled_claimed().unwrap(),
            (profile.working_bytes(), 0)
        );
        assert!(
            !f.root
                .dir
                .path()
                .join("state/coordination-native-v1/000007.json")
                .exists()
        );
        assert!(
            !f.root
                .dir
                .path()
                .join("state/coordination-native-v1/000008.json")
                .exists()
        );
    }
}

#[test]
fn selected_split_profiles_reject_wrong_pool_shapes_and_profile_mismatch() {
    for (profile, wrong) in [
        (SplitPublicationProfile::Prepared4k, 32768),
        (SplitPublicationProfile::TerminalImport8k, 16384),
    ] {
        let f = Fixture::new();
        let raw = f.pool(wrong);
        let result = match profile {
            SplitPublicationProfile::Prepared4k => {
                SplitClaimPool::bind(raw, &f.root.guard, &f.budget, &f.pin, f.units.k.clone())
            }
            SplitPublicationProfile::TerminalImport8k => SplitClaimPool::bind_terminal_import_8k(
                raw,
                &f.root.guard,
                &f.budget,
                &f.pin,
                f.units.k.clone(),
            ),
        };
        assert_eq!(result.err().unwrap().code(), "split_pool_shape");
    }
    for profile in [
        SplitPublicationProfile::Prepared4k,
        SplitPublicationProfile::TerminalImport8k,
    ] {
        let f = Fixture::new();
        let raw = f.pool(profile.working_bytes());
        let pool = match profile {
            SplitPublicationProfile::Prepared4k => {
                SplitClaimPool::bind(raw, &f.root.guard, &f.budget, &f.pin, f.units.k.clone())
            }
            SplitPublicationProfile::TerminalImport8k => SplitClaimPool::bind_terminal_import_8k(
                raw,
                &f.root.guard,
                &f.budget,
                &f.pin,
                f.units.k.clone(),
            ),
        }
        .unwrap();
        pool.require_profile(profile).unwrap();
        let wrong = match profile {
            SplitPublicationProfile::Prepared4k => SplitPublicationProfile::TerminalImport8k,
            SplitPublicationProfile::TerminalImport8k => SplitPublicationProfile::Prepared4k,
        };
        assert_eq!(
            pool.require_profile(wrong).unwrap_err().code(),
            "split_publication_profile"
        );
        assert!(
            !f.root
                .dir
                .path()
                .join("state/coordination-native-v1/000007.json")
                .exists()
        );
    }
}
