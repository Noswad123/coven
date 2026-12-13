use super::guard_tests::{CallbackIo, PUBLICATION, Side, Step, owner};
use super::*;
use crate::native_sources::tests::WorkspaceFixture;

fn spec() -> PoolSpec {
    PoolSpec {
        bytes: 100,
        frames: 2,
        temp_slots: 2,
    }
}
fn budget(f: &WorkspaceFixture) -> ArtifactBudget {
    ArtifactBudget::provision(&f.guard, 17, 0, 0, 7, (0, 0)).unwrap()
}
fn invoice(b: &ArtifactBudget, f: &WorkspaceFixture, full: BudgetInventory) {
    let actual = b.inventory(&f.guard).unwrap();
    assert_eq!(
        actual.retained + actual.reserved,
        full.retained + full.reserved
    );
    assert_eq!(actual.frames, full.frames);
    assert_eq!(actual.temps, full.temps);
}

#[test]
fn pool_whole_charge_once_including_bounds_and_two_actual_publications() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let legacy = b.reserve_metadata(&f.guard, 19, 2).unwrap();
    let base = b.inventory(&f.guard).unwrap();
    let mut pool = b.reserve_pool(&f.guard, spec()).unwrap();
    let full = b.inventory(&f.guard).unwrap();
    assert_eq!(full.reserved, base.reserved + 100);
    assert_eq!(full.frames, base.frames + 2);
    assert_eq!(full.reserved_frames, base.reserved_frames + 2);
    assert_eq!(full.temps, base.temps + 2);
    let mut overhead = pool.retain_bound(&f.guard, &b, 13).unwrap();
    assert_eq!(overhead.upper_bound(), 13);
    assert_eq!(overhead.observed_len(), None);
    overhead.record_observed_len(5).unwrap();
    assert!(overhead.record_observed_len(14).is_err());
    assert_eq!(overhead.observed_len(), Some(5));
    invoice(&b, &f, full);
    let owner = owner();
    let pin = owner.pin().unwrap();
    for path in [
        "state/coordination-native-v1/pool-stage",
        "state/coordination-native-v1/pool-confirm",
    ] {
        let mut publication = pool
            .publication(&f.guard, &b, &pin, Path::new(path), b"abc", true)
            .unwrap();
        publication.require_scope(&pin).unwrap();
        let foreign_owner = self::owner();
        assert!(
            publication
                .require_scope(&foreign_owner.pin().unwrap())
                .is_err()
        );
        let io = CallbackIo {
            invoice: Some((&b, &f.guard, full)),
            ..Default::default()
        };
        assert_eq!(
            publication.publish_new_with(&f.guard, &b, &io).unwrap(),
            Delivery::Committed
        );
        assert_eq!(std::fs::read(f.dir.path().join(path)).unwrap(), b"abc");
        invoice(&b, &f, full);
        let settled = b.inventory(&f.guard).unwrap();
        assert_eq!(
            publication
                .confirm_existing_exact_bytes_with(&f.guard, &b, &io)
                .unwrap(),
            Delivery::Committed
        );
        assert_eq!(b.inventory(&f.guard).unwrap(), settled);
    }
    let final_counts = b.inventory(&f.guard).unwrap();
    assert_eq!(final_counts.retained, base.retained + 13 + 6);
    assert_eq!(final_counts.reserved, base.reserved + 100 - 13 - 6);
    assert_eq!(final_counts.reserved_frames, base.reserved_frames);
    assert_eq!(
        (legacy.bytes, legacy.frames, legacy.refundable),
        (19, 2, true)
    );
    assert_eq!(
        pool.available,
        PoolSpec {
            bytes: 75,
            frames: 0,
            temp_slots: 0
        }
    );
    assert!(b.claim_metadata(&f.guard, 1, 0).is_err());
}

#[test]
fn pool_all_prefix_transfers_keep_invoice_and_actual_uncertain_holds() {
    let mut cases = Vec::new();
    for step in PUBLICATION {
        for side in [Side::Before, Side::After] {
            for cleanup_fails in [false, true] {
                cases.push((Some((step, side)), None, cleanup_fails));
            }
        }
    }
    for fail in [
        None,
        Some(Step::Temporary),
        Some(Step::Write),
        Some(Step::FileSync),
        Some(Step::Link),
        Some(Step::DirSync),
    ] {
        for cleanup_fails in [false, true] {
            cases.push((None, fail, cleanup_fails));
        }
    }
    for (retire, fail, cleanup_fails) in cases {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let mut pool = b.reserve_pool(&f.guard, spec()).unwrap();
        let full = b.inventory(&f.guard).unwrap();
        let owner = owner();
        let path = Path::new("state/coordination-native-v1/pool-prefix");
        let mut publication = pool
            .publication(&f.guard, &b, &owner.pin().unwrap(), path, b"abc", true)
            .unwrap();
        assert_eq!(b.inventory(&f.guard).unwrap(), full);
        let io = CallbackIo {
            owner: Some(&owner),
            retire,
            fail,
            cleanup_fails,
            invoice: Some((&b, &f.guard, full)),
            ..Default::default()
        };
        let result = publication.publish_new_with(&f.guard, &b, &io);
        // A retained temp is still a hard-link alias of the final leaf. Exact
        // selected-file observation rejects that alias rather than minting ACK.
        let committed = retire.is_none() && fail.is_none() && !cleanup_fails;
        assert_eq!(
            result.is_ok(),
            committed || (retire.is_none() && fail == Some(Step::DirSync) && !cleanup_fails),
            "{retire:?}/{fail:?}/{cleanup_fails}"
        );
        assert_eq!(publication.settled, committed);
        let created = fail != Some(Step::Temporary);
        assert_eq!(publication.temporary, created && cleanup_fails);
        let after = b.inventory(&f.guard).unwrap();
        let moved = 3 * (usize::from(committed) + usize::from(created && cleanup_fails));
        assert_eq!(after.retained, full.retained + moved);
        assert_eq!(after.reserved, full.reserved - moved);
        assert_eq!(
            after.reserved_frames,
            full.reserved_frames - usize::from(committed)
        );
        invoice(&b, &f, full);
        let linked = io.reached(Step::Link);
        assert_eq!(f.dir.path().join(path).exists(), linked);
        let entries = std::fs::read_dir(f.dir.path().join(path.parent().unwrap()))
            .unwrap()
            .count();
        assert_eq!(
            entries,
            usize::from(linked) + usize::from(created && cleanup_fails)
        );
        if linked {
            assert_eq!(std::fs::read(f.dir.path().join(path)).unwrap(), b"abc");
        }
        if retire.is_some() {
            let trace = io.trace.borrow().clone();
            assert!(
                publication
                    .confirm_existing_exact_bytes_with(&f.guard, &b, &io)
                    .is_err()
            );
            assert_eq!(*io.trace.borrow(), trace);
        } else if fail == Some(Step::DirSync) && !cleanup_fails {
            assert_eq!(
                publication
                    .confirm_existing_exact_bytes_with(&f.guard, &b, &storage::SystemEvidenceIo)
                    .unwrap(),
                Delivery::Committed
            );
            assert!(publication.settled);
            invoice(&b, &f, full);
        }
        let last = b.inventory(&f.guard).unwrap();
        drop(publication);
        drop(pool);
        assert_eq!(b.inventory(&f.guard).unwrap(), last);
    }
    for step in [
        Step::Read,
        Step::Open,
        Step::Regular,
        Step::FileSync,
        Step::DirSync,
    ] {
        for side in [Side::Before, Side::After] {
            let f = WorkspaceFixture::new();
            let b = budget(&f);
            let mut pool = b.reserve_pool(&f.guard, spec()).unwrap();
            let full = b.inventory(&f.guard).unwrap();
            let owner = owner();
            let path = Path::new("state/coordination-native-v1/pool-confirm-prefix");
            let mut publication = pool
                .publication(&f.guard, &b, &owner.pin().unwrap(), path, b"abc", true)
                .unwrap();
            let uncertain = CallbackIo {
                fail: Some(Step::DirSync),
                ..Default::default()
            };
            assert_eq!(
                publication
                    .publish_new_with(&f.guard, &b, &uncertain)
                    .unwrap(),
                Delivery::DurabilityUncertain
            );
            let before = b.inventory(&f.guard).unwrap();
            let io = CallbackIo {
                owner: Some(&owner),
                retire: Some((step, side)),
                invoice: Some((&b, &f.guard, full)),
                ..Default::default()
            };
            assert!(
                publication
                    .confirm_existing_exact_bytes_with(&f.guard, &b, &io)
                    .is_err()
            );
            assert!(!publication.settled);
            assert_eq!(b.inventory(&f.guard).unwrap(), before);
            assert_eq!(std::fs::read(f.dir.path().join(path)).unwrap(), b"abc");
        }
    }
}

#[test]
fn pool_competitors_cannot_spend_promised_bytes_frames_or_sixteenth_temp() {
    for dimension in ["bytes", "frames", "temps"] {
        let f = WorkspaceFixture::new();
        let b = ArtifactBudget::provision(
            &f.guard,
            if dimension == "bytes" {
                64 * MIB - 10
            } else {
                0
            },
            0,
            if dimension == "temps" { 15 } else { 0 },
            if dimension == "frames" { 255 } else { 0 },
            (0, 0),
        )
        .unwrap();
        let mut pool = b
            .reserve_pool(
                &f.guard,
                PoolSpec {
                    bytes: 10,
                    frames: 1,
                    temp_slots: 1,
                },
            )
            .unwrap();
        let before = b.inventory(&f.guard).unwrap();
        assert!(b.claim_metadata(&f.guard, 1, 0).is_err());
        assert!(b.claim_metadata(&f.guard, 0, 1).is_err());
        match dimension {
            "bytes" => assert!(b.reserve_metadata(&f.guard, 1, 0).is_err()),
            "frames" => assert!(b.reserve_metadata(&f.guard, 0, 1).is_err()),
            "temps" => assert!(b.charge_publication(&f.guard, 0, false).is_err()),
            _ => unreachable!(),
        }
        assert!(b.charge_publication(&f.guard, 1, true).is_err());
        assert!(
            b.reserve_pool(
                &f.guard,
                PoolSpec {
                    bytes: usize::MAX,
                    frames: 0,
                    temp_slots: 0
                }
            )
            .is_err()
        );
        assert!(
            b.reserve_pool(
                &f.guard,
                PoolSpec {
                    bytes: 1,
                    frames: usize::MAX,
                    temp_slots: 0
                }
            )
            .is_err()
        );
        assert!(
            b.reserve_pool(
                &f.guard,
                PoolSpec {
                    bytes: 1,
                    frames: 0,
                    temp_slots: usize::MAX
                }
            )
            .is_err()
        );
        let foreign = budget(&f);
        assert!(pool.retain_bound(&f.guard, &foreign, 1).is_err());
        let owner = owner();
        assert!(
            pool.publication(
                &f.guard,
                &foreign,
                &owner.pin().unwrap(),
                Path::new("foreign"),
                b"a",
                false
            )
            .is_err()
        );
        let pin = owner.pin().unwrap();
        owner.retire();
        let available = pool.available;
        assert!(
            pool.publication(&f.guard, &b, &pin, Path::new("retired"), b"a", false)
                .is_err()
        );
        assert_eq!(pool.available, available);
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
    }
}

#[test]
fn pool_refund_is_preallocation_only_and_precreation_retry_never_double_charges() {
    let f = WorkspaceFixture::new();
    let b = budget(&f);
    let base = b.inventory(&f.guard).unwrap();
    b.reserve_pool(&f.guard, spec())
        .unwrap()
        .rollback_uncreated(&f.guard)
        .unwrap();
    assert_eq!(b.inventory(&f.guard).unwrap(), base);
    let mut pool = b.reserve_pool(&f.guard, spec()).unwrap();
    let full = b.inventory(&f.guard).unwrap();
    let owner = owner();
    let mut publication = pool
        .publication(
            &f.guard,
            &b,
            &owner.pin().unwrap(),
            Path::new("state/coordination-native-v1/retry"),
            b"abc",
            true,
        )
        .unwrap();
    let io = CallbackIo {
        fail: Some(Step::Temporary),
        invoice: Some((&b, &f.guard, full)),
        ..Default::default()
    };
    assert!(publication.publish_new_with(&f.guard, &b, &io).is_err());
    assert!(!publication.attempted);
    assert!(!publication.temporary);
    assert_eq!(b.inventory(&f.guard).unwrap(), full);
    assert!(pool.rollback_uncreated(&f.guard).is_err());
    assert_eq!(b.inventory(&f.guard).unwrap(), full);
    assert_eq!(
        publication
            .publish_new_with(&f.guard, &b, &storage::SystemEvidenceIo)
            .unwrap(),
        Delivery::Committed
    );
    invoice(&b, &f, full);
}

#[test]
fn pool_drop_never_refunds_or_releases_exclusive_claims() {
    for issued in [false, true] {
        let f = WorkspaceFixture::new();
        let b = budget(&f);
        let mut pool = b.reserve_pool(&f.guard, spec()).unwrap();
        if issued {
            let owner = owner();
            let token = pool
                .publication(
                    &f.guard,
                    &b,
                    &owner.pin().unwrap(),
                    Path::new("unused"),
                    b"abc",
                    true,
                )
                .unwrap();
            drop(token);
        }
        let before = b.inventory(&f.guard).unwrap();
        drop(pool);
        assert_eq!(b.inventory(&f.guard).unwrap(), before);
        assert!(b.claim_metadata(&f.guard, 1, 0).is_err());
        assert!(b.claim_metadata(&f.guard, 0, 1).is_err());
    }
}

#[test]
fn cold_inventory_data_cannot_restore_live_pool_or_adopt_existing_commit() {
    let f = WorkspaceFixture::new();
    let b = ArtifactBudget::provision(&f.guard, 0, 0, 0, 0, (0, 0)).unwrap();
    let mut pool = b
        .reserve_pool(
            &f.guard,
            PoolSpec {
                bytes: 64 * MIB,
                frames: 2,
                temp_slots: 2,
            },
        )
        .unwrap();
    let owner = owner();
    let path = Path::new("state/coordination-native-v1/physical-commit");
    let mut publication = pool
        .publication(&f.guard, &b, &owner.pin().unwrap(), path, b"COMMIT", true)
        .unwrap();
    let io = CallbackIo {
        fail: Some(Step::DirSync),
        ..Default::default()
    };
    assert_eq!(
        publication.publish_new_with(&f.guard, &b, &io).unwrap(),
        Delivery::DurabilityUncertain
    );
    let before = b.inventory(&f.guard).unwrap();
    drop(owner);
    assert!(
        publication
            .confirm_existing_exact_bytes_with(&f.guard, &b, &storage::SystemEvidenceIo)
            .is_err()
    );
    drop(publication);
    drop(pool);
    let cold = ArtifactBudget::provision_inventory(&f.guard, before).unwrap();
    assert_eq!(cold.inventory(&f.guard).unwrap(), before);
    assert!(
        cold.reserve_pool(
            &f.guard,
            PoolSpec {
                bytes: 1,
                frames: 0,
                temp_slots: 0
            }
        )
        .is_err()
    );
    assert_eq!(std::fs::read(f.dir.path().join(path)).unwrap(), b"COMMIT");
    // There is deliberately no inventory -> ArtifactPool/PoolPublication API.
    // Even a fresh live issuer cannot adopt a preexisting target.
    let fresh = self::owner();
    let other = budget(&f);
    let mut other_pool = other.reserve_pool(&f.guard, spec()).unwrap();
    let mut candidate = other_pool
        .publication(
            &f.guard,
            &other,
            &fresh.pin().unwrap(),
            path,
            b"COMMIT",
            true,
        )
        .unwrap();
    let held = other.inventory(&f.guard).unwrap();
    assert!(
        candidate
            .confirm_existing_exact_bytes_with(&f.guard, &other, &storage::SystemEvidenceIo)
            .is_err()
    );
    assert!(
        candidate
            .publish_new_with(&f.guard, &other, &storage::SystemEvidenceIo)
            .is_err()
    );
    assert_eq!(other.inventory(&f.guard).unwrap(), held);
    assert_eq!(cold.inventory(&f.guard).unwrap(), before);
}
