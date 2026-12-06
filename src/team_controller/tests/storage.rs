use super::*;
use crate::team_controller::publication::{self, Point};
use publication::Primitive;
use sha2::{Digest, Sha256};
use std::{cell::RefCell, rc::Rc};

fn path(f: &Fixture) -> std::path::PathBuf {
    f.inventory.path().join("ownership.log")
}
fn records(raw: &[u8]) -> Vec<serde_json::Value> {
    let mut offset = 0;
    let mut result = vec![];
    while offset < raw.len() {
        let size = u32::from_be_bytes(raw[offset + 12..offset + 16].try_into().unwrap()) as usize;
        result.push(n::parse_json(&raw[offset + 16..offset + 16 + size]).unwrap());
        offset += size + 96;
    }
    result
}
fn rewrite(f: &Fixture, mut values: Vec<serde_json::Value>) {
    let mut raw = vec![];
    let mut previous = serde_json::Value::Null;
    for (seq, value) in values.iter_mut().enumerate() {
        value["sequence"] = seq.into();
        value["prev_body_sha256"] = previous;
        let body = encode(value).unwrap();
        let hash = Sha256::digest(&body);
        raw.extend(b"TOWNBODY");
        raw.extend(3u32.to_be_bytes());
        raw.extend((body.len() as u32).to_be_bytes());
        raw.extend(&body);
        raw.extend(hash);
        raw.extend(b"TOWNSEAL");
        raw.extend((seq as u64).to_be_bytes());
        raw.extend(hash);
        previous = n::raw_sha256(&body).into();
    }
    fs::write(path(f), raw).unwrap();
}
struct Trace {
    events: Rc<RefCell<Vec<&'static str>>>,
    frame: Cell<bool>,
}
impl OwnershipLogIo for Trace {}
impl EvidenceIo for Trace {
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        self.frame.set(bytes.starts_with(b"{"));
        if let Ok(value) = n::parse_json(bytes) {
            if value["phase"] == "confirm" {
                assert!(self.events.borrow().contains(&"frame-dir"));
            }
        }
        SystemEvidenceIo.write(file, bytes)
    }
    fn sync_file(&self, file: &fs::File) -> std::io::Result<()> {
        self.events.borrow_mut().push(if self.frame.get() {
            "frame-file"
        } else {
            "log-file"
        });
        SystemEvidenceIo.sync_file(file)
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        assert!(
            p.ends_with(DIRECTORY),
            "immutable log name must not need an append directory sync"
        );
        self.events.borrow_mut().push("frame-dir");
        SystemEvidenceIo.sync_dir(p)
    }
}

struct ExperimentIo {
    primitive: Primitive,
    trace: Trace,
    fault: Fault,
    delay: Duration,
    barriers: Cell<usize>,
}
impl ExperimentIo {
    fn new(primitive: Primitive, fail_at: usize, delay: Duration) -> Self {
        Self {
            primitive,
            trace: Trace {
                events: Rc::new(RefCell::new(vec![])),
                frame: Cell::new(false),
            },
            fault: Fault {
                event: "file",
                at: fail_at,
                seen: Cell::new(0),
            },
            delay,
            barriers: Cell::new(0),
        }
    }
    fn after_sync(&self) {
        self.barriers.set(self.barriers.get() + 1);
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
    }
}
impl EvidenceIo for ExperimentIo {
    fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.starts_with(b"TOWNSEAL") {
            assert_eq!(self.trace.events.borrow().last(), Some(&"log-file"));
        }
        self.trace.write(file, bytes)
    }
    fn sync_file(&self, file: &fs::File) -> std::io::Result<()> {
        self.fault.hit("file")?;
        self.trace.sync_file(file)?; // Frame files still use sync_all.
        self.after_sync();
        Ok(())
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        self.trace.sync_dir(path)?;
        self.after_sync();
        Ok(())
    }
}
impl OwnershipLogIo for ExperimentIo {
    fn sync_ownership_log(&self, file: &fs::File) -> std::io::Result<()> {
        self.fault.hit("file")?;
        self.trace.events.borrow_mut().push("log-file");
        self.primitive.sync(file)?;
        self.after_sync();
        Ok(())
    }
}

#[test]
fn both_log_sync_primitives_preserve_all_fourteen_start_barriers() {
    for primitive in [Primitive::All, Primitive::Data] {
        let f = Fixture::new();
        let io = ExperimentIo::new(primitive, 0, Duration::ZERO);
        let selection = f.selection(Arc::new(AtomicU64::new(10)));
        let log = path(&f);
        let directory = f.root.path().join(DIRECTORY);
        let _hook = publication::tests::scope(move |point| {
            if point == Point::Link {
                let entries = records(&fs::read(&log).unwrap());
                let delta = &entries.last().unwrap()["delta"];
                let entry = if delta["kind"] == "begin" {
                    &delta["entry"]
                } else {
                    &delta["next"]
                };
                assert!(!directory.join(entry["target"].as_str().unwrap()).exists());
                assert_eq!(entry["source"], "anonymous");
            }
            Ok(())
        });
        let (_, owned) = start(&selection, f.request(), &io).unwrap();
        assert!(owned.is_some(), "{primitive:?}");
        let seven = [
            "log-file",
            "frame-file",
            "frame-dir",
            "log-file",
            "frame-file",
            "frame-dir",
            "log-file",
        ];
        assert_eq!(*io.trace.events.borrow(), seven.repeat(2), "{primitive:?}");
        assert_eq!(io.barriers.get(), 14);
        drop(owned);
    }
}

#[test]
fn both_log_sync_primitives_keep_sync_errors_poisoned_without_permits() {
    for primitive in [Primitive::All, Primitive::Data] {
        for at in 1..=5 {
            let f = Fixture::new();
            let io = ExperimentIo::new(primitive, at, Duration::ZERO);
            let (r, s, o) = f.start_record();
            let result = f.journal.start(r.clone(), s, &o, &unit(), &io);
            assert_eq!(io.fault.seen.get(), at, "{primitive:?}/{at}");
            assert!(result.as_ref().map_or(true, |r| r.1.is_none()));
            let mut other = r.clone();
            other.request.request_id = "new-key-after-sync-error".into();
            assert!(f.journal.apply(other, &unit(), &io).is_err());
            let replay = f.journal.start(r, s, &o, &unit(), &io);
            assert!(replay.as_ref().map_or(true, |r| r.1.is_none()));
            let before = fs::read(path(&f)).unwrap();
            let _ = f.reopen().lookup("run-original", &unit());
            assert_eq!(fs::read(path(&f)).unwrap(), before);
        }
    }
}

#[test]
fn both_log_sync_primitives_keep_original_host_deadline_under_barrier_delay() {
    for primitive in [Primitive::All, Primitive::Data] {
        let f = Fixture::new();
        let selection = f.selection(Arc::new(AtomicU64::new(10)));
        let io = ExperimentIo::new(primitive, 0, Duration::from_millis(250));
        let result = start(&selection, f.request(), &io);
        assert_eq!(result.err().unwrap().code(), "team_controller_deadline");
        assert!(
            io.barriers.get() >= 11,
            "must reach Run plus Owner barriers: {primitive:?}"
        );
        assert!(!f.root.path().join("foundation-released").exists());
        let lookup = f.reopen().lookup("run-original", &unit());
        assert!(lookup.as_ref().map_or(true, |found| {
            found.as_ref().is_some_and(|r| r.handle.is_none())
        }));
        drop(f.journal.batch_lock().unwrap());
    }
}

#[test]
fn actual_anonymous_decision_has_seven_ordered_barriers_and_no_link_before_ownership() {
    let f = Fixture::new();
    let events = Rc::new(RefCell::new(vec![]));
    let log = path(&f);
    let dir = f.root.path().join(DIRECTORY);
    let observed = events.clone();
    let _hook = publication::tests::scope(move |p| {
        if p == Point::Link {
            let entries = records(&fs::read(&log).unwrap());
            let delta = &entries.last().unwrap()["delta"];
            let entry = if delta["kind"] == "begin" {
                &delta["entry"]
            } else {
                &delta["next"]
            };
            assert_eq!(entry["source"], "anonymous");
            assert!(!dir.join(entry["target"].as_str().unwrap()).exists());
            assert_eq!(observed.borrow().last(), Some(&"frame-file"));
            assert!(observed.borrow().contains(&"log-file"));
            if entry["phase"] == "confirm" {
                assert!(observed.borrow().contains(&"frame-dir"));
            }
        }
        Ok(())
    });
    let io = Trace {
        events: events.clone(),
        frame: Cell::new(false),
    };
    let (r, s, o) = f.start_record();
    let (result, permit) = f.journal.start(r, s, &o, &unit(), &io).unwrap();
    assert_eq!(
        *events.borrow(),
        [
            "log-file",
            "frame-file",
            "frame-dir",
            "log-file",
            "frame-file",
            "frame-dir",
            "log-file"
        ]
    );
    assert_eq!(result.durability, Durability::Committed);
    assert!(permit.is_some());
    let entries = records(&fs::read(path(&f)).unwrap());
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[3]["delta"]["kind"], "finish");
    assert_eq!(
        fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
        3
    );
}
#[test]
fn each_private_create_link_append_and_seal_cut_withholds_permit() {
    for point in [
        Point::Anonymous,
        Point::Link,
        Point::Linked,
        Point::Replace,
        Point::Replaced,
        Point::Cleanup,
    ] {
        for at in 1..=if matches!(point, Point::Replace | Point::Replaced | Point::Cleanup) {
            3
        } else {
            2
        } {
            let f = Fixture::new();
            let (r, s, o) = f.start_record();
            let seen = Cell::new(0);
            let hook = publication::tests::scope(move |p| {
                if p == point {
                    seen.set(seen.get() + 1);
                    if seen.get() == at {
                        return Err(std::io::Error::other("controlled append cut"));
                    }
                }
                Ok(())
            });
            let attempted = f
                .journal
                .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo);
            assert!(
                attempted.as_ref().map_or(true, |v| v.1.is_none()),
                "{point:?}/{at}"
            );
            drop(hook);
            let before = fs::read(path(&f)).unwrap();
            let j = f.reopen();
            let lookup = j.lookup("run-original", &unit());
            assert_eq!(fs::read(path(&f)).unwrap(), before);
            if let Ok(Some(_)) = lookup {
                let mut other = r.clone();
                other.request.request_id = "new-key".into();
                assert!(j.apply(other, &unit(), &SystemEvidenceIo).is_err());
                let replay = j.start(r, s, &o, &unit(), &SystemEvidenceIo);
                assert!(replay.as_ref().map_or(true, |v| v.1.is_none()));
            }
        }
    }
}
#[test]
fn every_log_frame_write_sync_and_directory_sync_cut_withholds_permit() {
    for (event, count) in [("write", 8), ("file", 5), ("dir", 2)] {
        for at in 1..=count {
            let f = Fixture::new();
            let (r, s, o) = f.start_record();
            let fault = Fault {
                event,
                at,
                seen: Cell::new(0),
            };
            let result = f.journal.start(r, s, &o, &unit(), &fault);
            assert!(fault.seen.get() >= at, "{event}/{at}");
            assert!(result.as_ref().map_or(true, |v| v.1.is_none()));
            let before = fs::read(path(&f)).unwrap();
            let _ = f.reopen().lookup("run-original", &unit());
            assert_eq!(fs::read(path(&f)).unwrap(), before);
        }
    }
}
#[test]
fn linked_stage_and_confirm_cuts_are_pure_data_exact_recovery_never_permits() {
    for at in 1..=2 {
        let f = Fixture::new();
        let (r, s, o) = f.start_record();
        let seen = Cell::new(0);
        let hook = publication::tests::scope(move |p| {
            if p == Point::Linked {
                seen.set(seen.get() + 1);
                if seen.get() == at {
                    return Err(std::io::Error::other("linked"));
                }
            }
            Ok(())
        });
        assert!(
            f.journal
                .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
                .unwrap()
                .1
                .is_none()
        );
        drop(hook);
        let before = fs::read(path(&f)).unwrap();
        let j = f.reopen();
        let found = j.lookup("run-original", &unit()).unwrap().unwrap();
        assert_eq!(found.durability, Durability::DurabilityUncertain);
        assert!(found.handle.is_none());
        assert_eq!(fs::read(path(&f)).unwrap(), before);
        let recovered = j.start(r, s, &o, &unit(), &SystemEvidenceIo).unwrap();
        assert_eq!(recovered.0.durability, Durability::Committed);
        assert!(recovered.1.is_none());
    }
}
#[test]
fn pending_wrong_inode_alias_target_source_and_namespace_never_adopt() {
    for change in ["inode", "alias", "target", "source", "namespace"] {
        let f = Fixture::new();
        let (r, s, o) = f.start_record();
        let hook = publication::tests::scope(|p| {
            if p == Point::Linked {
                Err(std::io::Error::other("linked"))
            } else {
                Ok(())
            }
        });
        let _ = f.journal.start(r, s, &o, &unit(), &SystemEvidenceIo);
        drop(hook);
        let target = f.root.path().join(DIRECTORY).join("000001.json");
        match change {
            "inode" => {
                let b = fs::read(&target).unwrap();
                fs::rename(&target, f.root.path().join("old")).unwrap();
                fs::write(&target, b).unwrap();
            }
            "alias" => fs::hard_link(&target, f.root.path().join("alias")).unwrap(),
            "namespace" => {
                fs::write(f.root.path().join(DIRECTORY).join("unowned"), b"inert").unwrap()
            }
            _ => {
                let mut v = records(&fs::read(path(&f)).unwrap());
                v[1]["delta"]["entry"][if change == "target" {
                    "target"
                } else {
                    "source"
                }] = if change == "target" {
                    "000002.json".into()
                } else {
                    "named".into()
                };
                rewrite(&f, v);
            }
        }
        assert!(
            f.reopen().lookup("run-original", &unit()).is_err(),
            "{change}"
        );
    }
}
#[test]
fn legacy_v1_v2_queries_are_pure_mutations_deny_unknown_catalog_versions_reject() {
    for v2 in [false, true] {
        let f = Fixture::new();
        f.record_start();
        let mut catalog =
            n::parse_json(&fs::read(f.inventory.path().join("catalog")).unwrap()).unwrap();
        catalog.as_object_mut().unwrap().remove("format_version");
        catalog
            .as_object_mut()
            .unwrap()
            .remove("ownership_log_identity");
        let mut snapshot = f.journal.test_inventory().unwrap();
        snapshot["catalog_sha256"] = n::raw_sha256(&encode(&catalog).unwrap()).into();
        if v2 {
            snapshot["format_version"] = 2.into();
        } else {
            snapshot.as_object_mut().unwrap().remove("format_version");
            snapshot.as_object_mut().unwrap().remove("publication");
        }
        fs::remove_file(path(&f)).unwrap();
        fs::write(
            f.inventory.path().join("catalog"),
            encode(&catalog).unwrap(),
        )
        .unwrap();
        let old = encode(&snapshot).unwrap();
        fs::write(f.inventory.path().join("inventory"), &old).unwrap();
        let j = f.reopen();
        assert!(j.lookup("run-original", &unit()).unwrap().is_some());
        assert_eq!(fs::read(f.inventory.path().join("inventory")).unwrap(), old);
        let (r, s, o) = f.start_record();
        assert_eq!(
            j.start(r, s, &o, &unit(), &SystemEvidenceIo)
                .err()
                .unwrap()
                .code(),
            "team_controller_legacy_read_only"
        );
        catalog["format_version"] = serde_json::Value::Null;
        fs::write(
            f.inventory.path().join("catalog"),
            encode(&catalog).unwrap(),
        )
        .unwrap();
        assert!(
            TrustedControllerCaller::controlled(
                f.root.path(),
                f.inventory.path(),
                selected_plans(f.root.path()),
                false
            )
            .is_err(),
            "explicit null is not an absent legacy version"
        );
        catalog.as_object_mut().unwrap().remove("format_version");
        fs::write(
            f.inventory.path().join("catalog"),
            encode(&catalog).unwrap(),
        )
        .unwrap();
        for version in [serde_json::Value::Null, 1.into(), 3.into(), "2".into()] {
            snapshot["format_version"] = version;
            snapshot["publication"] = serde_json::Value::Null;
            fs::write(
                f.inventory.path().join("inventory"),
                encode(&snapshot).unwrap(),
            )
            .unwrap();
            assert!(f.reopen().lookup("run-original", &unit()).is_err());
        }
    }
    for version in [serde_json::Value::Null, 2.into(), 4.into(), "3".into()] {
        let f = Fixture::new();
        let p = f.inventory.path().join("catalog");
        let mut c = n::parse_json(&fs::read(&p).unwrap()).unwrap();
        c["format_version"] = version;
        fs::write(p, encode(&c).unwrap()).unwrap();
        assert!(
            TrustedControllerCaller::controlled(
                f.root.path(),
                f.inventory.path(),
                selected_plans(f.root.path()),
                false
            )
            .and_then(|caller| Journal::new(caller).lookup("absent", &unit()))
            .is_err()
        );
    }
}
#[test]
fn bounded_charges_and_closed_deltas_reject_without_writes() {
    for field in [
        "future_frames",
        "future_bytes",
        "stop_frames",
        "stop_bytes",
        "unknown",
    ] {
        let f = Fixture::new();
        f.record_start();
        let mut v = records(&fs::read(path(&f)).unwrap());
        v[1]["delta"]["charges"][field] = (16 * MIB + 1).into();
        rewrite(&f, v);
        let before = fs::read(path(&f)).unwrap();
        assert!(f.reopen().lookup("absent", &unit()).is_err());
        assert_eq!(fs::read(path(&f)).unwrap(), before);
    }
}

#[test]
fn closed_envelope_catalog_identity_refs_and_only_four_delta_forms_are_enforced() {
    for change in [
        "extra",
        "catalog",
        "identity",
        "advance-ref",
        "finish-ref",
        "delete",
        "update_leaf",
        "rollback",
        "prune",
        "init-again",
        "native-holds",
    ] {
        let f = Fixture::new();
        f.record_start();
        let mut values = records(&fs::read(path(&f)).unwrap());
        match change {
            "extra" => values[1]["extra"] = true.into(),
            "catalog" => values[1]["catalog_hash"] = "f".repeat(64).into(),
            "identity" => values[1]["log_identity"]["inode"] = "0".into(),
            "advance-ref" => {
                values[2]["delta"]["completed_stage_ref"] =
                    serde_json::to_value(rf("other")).unwrap()
            }
            "finish-ref" => {
                values[3]["delta"]["completed_confirm_ref"] =
                    serde_json::to_value(rf("other")).unwrap()
            }
            "init-again" => values[1]["delta"] = values[0]["delta"].clone(),
            "native-holds" => {
                values[1]["delta"]["charges"]["native_holds"] = serde_json::Value::Object(
                    (0..5)
                        .map(|i| {
                            (
                                format!("{i:064}"),
                                serde_json::json!({"bytes":0,"frames":0,"outcomes":0}),
                            )
                        })
                        .collect(),
                )
            }
            _ => values[1]["delta"]["kind"] = change.into(),
        }
        rewrite(&f, values);
        let before = fs::read(path(&f)).unwrap();
        assert!(f.reopen().lookup("absent", &unit()).is_err(), "{change}");
        assert_eq!(fs::read(path(&f)).unwrap(), before);
    }
}
#[test]
fn every_truncated_byte_of_representative_records_fences_without_resync_or_repair() {
    let f = Fixture::new();
    f.record_start();
    let raw = fs::read(path(&f)).unwrap();
    let values = records(&raw);
    let init = encode(&values[0]).unwrap().len() + 96;
    let begin = init + encode(&values[1]).unwrap().len() + 96;
    let finish = raw.len() - encode(values.last().unwrap()).unwrap().len() - 96;
    let j = f.reopen();
    let (r, s, o) = f.start_record();
    for end in (0..init)
        .chain(init + 1..begin)
        .chain(begin + 1..finish)
        .chain(finish + 1..raw.len())
    {
        fs::write(path(&f), &raw[..end]).unwrap();
        assert!(j.lookup("absent", &unit()).is_err(), "cut {end}");
        assert!(
            j.start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
                .is_err()
        );
        assert_eq!(fs::read(path(&f)).unwrap(), raw[..end]);
    }
    let mut corrupt = raw.clone();
    corrupt[init] = 0;
    fs::write(path(&f), &corrupt).unwrap();
    assert!(
        f.reopen().lookup("run-original", &unit()).is_err(),
        "no forward resync to a later seal"
    );
}

#[test]
fn strict_canonical_json_scalar_duplicate_depth_and_preallocation_length_checks() {
    let f = Fixture::new();
    let original = fs::read(path(&f)).unwrap();
    let size = u32::from_be_bytes(original[12..16].try_into().unwrap()) as usize;
    let json = std::str::from_utf8(&original[16..16 + size]).unwrap();
    for malformed in [
        format!("{json}\n"),
        json.replacen("\"sequence\":0", "\"sequence\":0,\"sequence\":0", 1),
        json.replace("\"stop_frames\":16", "\"stop_frames\":16.0"),
        json.replace("\"stop_frames\":16", "\"stop_frames\":9007199254740992"),
        json.replace("\"stop_frames\":16", "\"stop_frames\":\"16\""),
        format!("{}0{}", "[".repeat(17), "]".repeat(17)),
    ] {
        let hash = Sha256::digest(malformed.as_bytes());
        let mut raw = b"TOWNBODY".to_vec();
        raw.extend(3u32.to_be_bytes());
        raw.extend((malformed.len() as u32).to_be_bytes());
        raw.extend(malformed.as_bytes());
        raw.extend(hash);
        raw.extend(b"TOWNSEAL");
        raw.extend(0u64.to_be_bytes());
        raw.extend(hash);
        fs::write(path(&f), &raw).unwrap();
        assert!(f.reopen().lookup("absent", &unit()).is_err());
        assert_eq!(fs::read(path(&f)).unwrap(), raw);
    }
    for length in [u32::MAX, (MIB + 4097) as u32] {
        let mut raw = original.clone();
        raw[12..16].copy_from_slice(&length.to_be_bytes());
        fs::write(path(&f), raw).unwrap();
        assert!(f.reopen().lookup("absent", &unit()).is_err());
    }
}
#[test]
fn actual_child_late_monotonic_start_unit_withholds_owner_and_latch_without_reset() {
    let f = Fixture::new();
    let selection = f.selection(Arc::new(AtomicU64::new(10)));
    let ready = Cell::new(false);
    let result = start_before_owner(&selection, f.request(), &SystemEvidenceIo, |_| {
        ready.set(true);
        std::thread::sleep(Duration::from_millis(3050));
        Ok(())
    });
    assert!(ready.get());
    assert_eq!(result.err().unwrap().code(), "team_controller_deadline");
    assert!(!f.root.path().join("foundation-released").exists());
    assert!(f.latest().owner_ref.is_none());
    drop(f.journal.batch_lock().unwrap());
    assert!(
        start(&selection, f.request(), &SystemEvidenceIo)
            .unwrap()
            .1
            .is_none()
    );
}
#[test]
fn matching_frame_bytes_on_substituted_source_fd_cannot_publish() {
    struct Swap(std::path::PathBuf);
    impl OwnershipLogIo for Swap {}
    impl EvidenceIo for Swap {
        fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
            if bytes.starts_with(b"{") {
                let mut other = publication::anonymous(&self.0).unwrap();
                SystemEvidenceIo.write(&mut other, bytes)?;
                *file = other;
                Ok(())
            } else {
                SystemEvidenceIo.write(file, bytes)
            }
        }
    }
    let f = Fixture::new();
    let (r, s, o) = f.start_record();
    let result = f
        .journal
        .start(
            r.clone(),
            s,
            &o,
            &unit(),
            &Swap(f.root.path().join(DIRECTORY)),
        )
        .unwrap();
    assert!(result.1.is_none());
    assert_eq!(result.0.durability, Durability::DurabilityUncertain);
    assert_eq!(
        fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
        1
    );
    assert!(
        f.reopen()
            .start(r, s, &o, &unit(), &SystemEvidenceIo)
            .is_err()
    );
}
#[test]
fn selected_lock_catalog_and_log_identity_alias_or_substitution_are_not_adopted() {
    for change in ["lock", "catalog", "log", "log-alias", "log-mode"] {
        let f = Fixture::new();
        f.record_start();
        match change {
            "lock" => {
                let p = f.root.path().join(DIRECTORY).join(".batch.lock");
                fs::rename(&p, f.root.path().join("old-lock")).unwrap();
                fs::write(p, b"").unwrap();
            }
            "catalog" => {
                let p = f.inventory.path().join("catalog");
                let mut v = n::parse_json(&fs::read(&p).unwrap()).unwrap();
                v["root_identity"]["inode"] = "0".into();
                fs::write(p, encode(&v).unwrap()).unwrap();
            }
            "log" => {
                let p = path(&f);
                let b = fs::read(&p).unwrap();
                fs::rename(&p, f.inventory.path().join("old-log")).unwrap();
                fs::write(p, b).unwrap();
            }
            "log-mode" => {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path(&f), fs::Permissions::from_mode(0o644)).unwrap();
            }
            _ => fs::hard_link(path(&f), f.root.path().join("log-alias")).unwrap(),
        }
        assert!(f.journal.lookup("run-original", &unit()).is_err());
    }
}
#[test]
fn unsupported_owned_fd_link_has_no_fallback_or_permit_keeps_intent_spent() {
    let f = Fixture::new();
    let (r, s, o) = f.start_record();
    let hook = publication::tests::scope(|p| {
        if p == Point::Link {
            Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))
        } else {
            Ok(())
        }
    });
    assert_eq!(
        f.journal
            .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
            .err()
            .unwrap()
            .code(),
        "team_controller_publication_unsupported"
    );
    drop(hook);
    assert_eq!(
        fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
        1
    );
    assert!(
        f.reopen()
            .lookup("run-original", &unit())
            .unwrap()
            .is_some()
    );
    assert!(
        f.reopen()
            .start(r, s, &o, &unit(), &SystemEvidenceIo)
            .is_err()
    );
}

#[test]
fn short_header_body_checksum_and_partial_seal_fence_all_mutations() {
    struct Cut {
        part: &'static str,
        at: usize,
        seen: Cell<usize>,
    }
    impl OwnershipLogIo for Cut {}
    impl EvidenceIo for Cut {
        fn write(&self, f: &mut fs::File, b: &[u8]) -> std::io::Result<()> {
            let body = b.starts_with(b"TOWNBODY");
            if body {
                self.seen.set(self.seen.get() + 1);
            }
            if self.seen.get() == self.at && (body != (self.part == "seal")) {
                let length = match self.part {
                    "header" => 7,
                    "body" => 16 + (b.len() - 48) / 2,
                    "checksum" => b.len() - 17,
                    _ => 23,
                };
                SystemEvidenceIo.write(f, &b[..length])?;
                return Err(std::io::Error::other("short controlled write"));
            }
            SystemEvidenceIo.write(f, b)
        }
    }
    for part in ["header", "body", "checksum", "seal"] {
        for at in 1..=3 {
            let f = Fixture::new();
            let (r, s, o) = f.start_record();
            let attempted = f.journal.start(
                r.clone(),
                s,
                &o,
                &unit(),
                &Cut {
                    part,
                    at,
                    seen: Cell::new(0),
                },
            );
            assert!(attempted.as_ref().map_or(true, |v| v.1.is_none()));
            let before = fs::read(path(&f)).unwrap();
            assert!(
                f.journal
                    .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
                    .is_err()
            );
            let j = f.reopen();
            assert!(j.lookup("run-original", &unit()).is_err());
            assert!(j.lookup("absent", &unit()).is_err());
            assert!(j.start(r, s, &o, &unit(), &SystemEvidenceIo).is_err());
            assert_eq!(fs::read(path(&f)).unwrap(), before);
        }
    }
}

#[test]
fn successful_body_sync_without_seal_is_not_proof_and_visible_seal_cannot_unpoison_live_cursor() {
    for cut in [Point::Replaced, Point::Cleanup] {
        let f = Fixture::new();
        let (r, s, o) = f.start_record();
        let hook = publication::tests::scope(move |p| {
            if p == cut {
                Err(std::io::Error::other("after successful sync"))
            } else {
                Ok(())
            }
        });
        assert!(
            f.journal
                .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
                .is_err()
        );
        drop(hook);
        let before = fs::read(path(&f)).unwrap();
        assert!(
            f.journal
                .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
                .is_err()
        );
        let cold = f.reopen();
        if cut == Point::Replaced {
            assert!(cold.lookup("run-original", &unit()).is_err());
        } else {
            assert_eq!(
                cold.lookup("run-original", &unit())
                    .unwrap()
                    .unwrap()
                    .durability,
                Durability::DurabilityUncertain
            );
        }
        assert!(
            cold.start(r, s, &o, &unit(), &SystemEvidenceIo).is_err(),
            "missing anonymous inode is never recreated"
        );
        assert_eq!(fs::read(path(&f)).unwrap(), before);
    }
}

#[test]
fn final_original_unit_expiry_after_visible_seal_never_issues_live_or_recovered_permit() {
    struct Late(Cell<usize>);
    impl OwnershipLogIo for Late {}
    impl EvidenceIo for Late {
        fn write(&self, f: &mut fs::File, b: &[u8]) -> std::io::Result<()> {
            SystemEvidenceIo.write(f, b)?;
            if b.starts_with(b"TOWNSEAL") {
                self.0.set(self.0.get() + 1);
                if self.0.get() == 3 {
                    std::thread::sleep(Duration::from_millis(3050));
                }
            }
            Ok(())
        }
    }
    let f = Fixture::new();
    let (r, s, o) = f.start_record();
    assert_eq!(
        f.journal
            .start(r.clone(), s, &o, &unit(), &Late(Cell::new(0)))
            .err()
            .unwrap()
            .code(),
        "team_controller_deadline"
    );
    assert!(
        f.journal
            .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
            .is_err()
    );
    let cold = f.reopen();
    assert_eq!(
        cold.lookup("run-original", &unit())
            .unwrap()
            .unwrap()
            .durability,
        Durability::Committed
    );
    assert!(
        cold.start(r, s, &o, &unit(), &SystemEvidenceIo)
            .unwrap()
            .1
            .is_none()
    );
}

#[test]
fn controlled_per_barrier_delay_crosses_original_host_deadline_without_owner_latch() {
    struct Delayed(Cell<usize>);
    impl Delayed {
        fn barrier(&self) {
            self.0.set(self.0.get() + 1);
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    impl OwnershipLogIo for Delayed {}
    impl EvidenceIo for Delayed {
        fn sync_file(&self, f: &fs::File) -> std::io::Result<()> {
            SystemEvidenceIo.sync_file(f)?;
            self.barrier();
            Ok(())
        }
        fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
            SystemEvidenceIo.sync_dir(p)?;
            self.barrier();
            Ok(())
        }
    }
    let f = Fixture::new();
    let selection = f.selection(Arc::new(AtomicU64::new(10)));
    let io = Delayed(Cell::new(0));
    let result = start(&selection, f.request(), &io);
    assert_eq!(result.err().unwrap().code(), "team_controller_deadline");
    assert!(
        io.0.get() >= 11,
        "must cross real Run plus Owner publication barriers, not fail in setup"
    );
    assert!(!f.root.path().join("foundation-released").exists());
    let lookup = f.reopen().lookup("run-original", &unit());
    assert!(
        lookup.as_ref().map_or(true, |found| found
            .as_ref()
            .is_some_and(|r| r.handle.is_none())),
        "no complete Owner handle from a prefix"
    );
    drop(f.journal.batch_lock().unwrap());
}

#[test]
fn owned_log_kill_child() {
    let Some(root) = std::env::var_os("COVEN_T_LOG_KILL_ROOT") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let dir = std::path::PathBuf::from(std::env::var_os("COVEN_T_LOG_KILL_INVENTORY").unwrap());
    let journal = Journal::new(
        TrustedControllerCaller::controlled(&root, &dir, selected_plans(&root), false).unwrap(),
    );
    let p = plan(&root);
    let q = Request {
        contract: CONTRACT.into(),
        authority_id: "controller".into(),
        request_id: "run-original".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &p).unwrap(),
        }),
    };
    let (r, s) = starting(&p, q).unwrap();
    let o = owner_record(&r, &rf("test-host"), "0".repeat(64), 10).unwrap();
    struct KillIo {
        dir: std::path::PathBuf,
        seal: bool,
    }
    impl OwnershipLogIo for KillIo {}
    impl EvidenceIo for KillIo {
        fn write(&self, f: &mut fs::File, b: &[u8]) -> std::io::Result<()> {
            if b.starts_with(if self.seal { b"TOWNSEAL" } else { b"TOWNBODY" }) {
                SystemEvidenceIo.write(f, &b[..b.len() / 2])?;
                fs::write(self.dir.join("kill-ready"), b"ready")?;
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            SystemEvidenceIo.write(f, b)
        }
    }
    let _ = journal.start(
        r,
        s,
        &o,
        &unit(),
        &KillIo {
            dir,
            seal: std::env::var_os("COVEN_T_LOG_KILL_SEAL").is_some(),
        },
    );
    panic!("parent must kill child during write");
}

#[test]
fn real_owned_subprocess_kill_mid_body_and_seal_reopens_fenced_without_destructor_cleanup() {
    struct Owned(std::process::Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    for seal in [false, true] {
        let f = Fixture::new();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "team_controller::tests::storage_tests::owned_log_kill_child",
            "--nocapture",
        ])
        .env("COVEN_T_LOG_KILL_ROOT", f.root.path())
        .env("COVEN_T_LOG_KILL_INVENTORY", f.inventory.path());
        if seal {
            cmd.env("COVEN_T_LOG_KILL_SEAL", "1");
        }
        let mut child = Owned(cmd.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(3);
        let ready = f.inventory.path().join("kill-ready");
        while !ready.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let reached = ready.exists();
        child.0.kill().unwrap();
        let status = child.0.wait().unwrap();
        assert!(reached, "must reach actual in-progress write");
        assert!(!status.success());
        fs::remove_file(ready).unwrap();
        let before = fs::read(path(&f)).unwrap();
        let j = f.reopen();
        assert!(j.lookup("run-original", &unit()).is_err());
        assert!(j.lookup("absent", &unit()).is_err());
        let (r, s, o) = f.start_record();
        assert!(j.start(r, s, &o, &unit(), &SystemEvidenceIo).is_err());
        assert_eq!(fs::read(path(&f)).unwrap(), before);
        assert_eq!(
            fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
            1
        );
    }
}

#[test]
fn p2_storage_finish_seal_failure_fences_live_reads_but_cold_replay_is_data_only() {
    let f = Fixture::new();
    let (r, s, o) = f.start_record();
    let handle = r.handle.clone().unwrap();
    let seen = Rc::new(Cell::new(0));
    let observed = seen.clone();
    let hook = publication::tests::scope(move |point| {
        if point == Point::Cleanup {
            observed.set(observed.get() + 1);
            if observed.get() == 3 {
                return Err(std::io::Error::other("after FULL Finish seal"));
            }
        }
        Ok(())
    });
    assert!(
        f.journal
            .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
            .is_err()
    );
    assert_eq!(
        seen.get(),
        3,
        "must fail after Finish, not an earlier publication"
    );
    drop(hook);
    let before = fs::read(path(&f)).unwrap();
    let catalog = fs::read(f.inventory.path().join("catalog")).unwrap();
    let entries = records(&before);
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[3]["delta"]["kind"], "finish");
    let charges = entries[1]["delta"]["charges"].clone();
    for key in ["run-original", "absent"] {
        assert_eq!(
            f.journal.lookup(key, &unit()).unwrap_err().code(),
            "team_controller_storage_uncertain"
        );
        assert_eq!(
            f.journal
                .read_lookup(
                    &LookupQuery {
                        contract: CONTRACT.into(),
                        authority_id: "controller".into(),
                        request_id: key.into()
                    },
                    &unit()
                )
                .unwrap_err()
                .code(),
            "team_controller_storage_uncertain"
        );
    }
    assert_eq!(
        f.journal.status(&handle, None, &unit()).unwrap_err().code(),
        "team_controller_storage_uncertain"
    );
    assert_eq!(
        f.journal
            .read_status(
                &StatusQuery {
                    contract: CONTRACT.into(),
                    handle_ref: reference(Domain::Handle, &handle).unwrap(),
                    now_unix_ms: 10
                },
                None,
                &unit()
            )
            .unwrap_err()
            .code(),
        "team_controller_storage_uncertain"
    );
    assert_eq!(
        f.journal
            .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
            .err()
            .unwrap()
            .code(),
        "team_controller_storage_uncertain"
    );
    assert!(
        f.journal
            .apply(o.clone(), &unit(), &SystemEvidenceIo)
            .is_err()
    );
    let cold = f.reopen();
    let found = cold.lookup("run-original", &unit()).unwrap().unwrap();
    assert_eq!(found.durability, Durability::Committed);
    assert!(
        found.handle.is_none(),
        "Run alone has no confirmed Owner handle"
    );
    assert!(cold.lookup("absent", &unit()).unwrap().is_none());
    let status = cold.status(&handle, None, &unit()).unwrap();
    assert!(status.read_only && !status.dispatch_authorized);
    let replay = cold.start(r, s, &o, &unit(), &SystemEvidenceIo).unwrap();
    assert_eq!(replay.0.durability, Durability::Committed);
    assert!(replay.1.is_none());
    assert_eq!(
        records(&fs::read(path(&f)).unwrap())[1]["delta"]["charges"],
        charges
    );
    assert_eq!(fs::read(path(&f)).unwrap(), before);
    assert_eq!(
        fs::read(f.inventory.path().join("catalog")).unwrap(),
        catalog
    );
    assert_eq!(
        fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
        3
    );
    assert!(!f.root.path().join("foundation-released").exists());
}

#[test]
fn p2_storage_fifo_child() {
    let Some(root) = std::env::var_os("COVEN_T_FIFO_ROOT") else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let inventory = std::path::PathBuf::from(std::env::var_os("COVEN_T_FIFO_INVENTORY").unwrap());
    let journal = Journal::new(
        TrustedControllerCaller::controlled(&root, &inventory, selected_plans(&root), false)
            .unwrap(),
    );
    for append in [false, true] {
        let started = Instant::now();
        assert_eq!(
            journal.test_log_open(append).unwrap_err().code(),
            "team_controller_identity"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "FIFO descriptor open must not wait for peers"
        );
    }
    assert!(journal.lookup("absent", &unit()).is_err());
    let p = plan(&root);
    let q = Request {
        contract: CONTRACT.into(),
        authority_id: "controller".into(),
        request_id: "run-original".into(),
        expected_revision: 0,
        at_unix_ms: 10,
        operation: Operation::Run,
        payload: RequestPayload::Run(PlanSelector {
            plan_ref: reference(Domain::Plan, &p).unwrap(),
        }),
    };
    let (r, s) = starting(&p, q).unwrap();
    let o = owner_record(&r, &rf("host"), "0".repeat(64), 10).unwrap();
    assert!(journal.start(r, s, &o, &unit(), &SystemEvidenceIo).is_err());
}

#[test]
fn p2_storage_fifo_substitution_returns_bounded_error_without_adoption() {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    struct Owned(std::process::Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let f = Fixture::new();
    for append in [false, true] {
        let file = f.journal.test_log_open(append).unwrap();
        // SAFETY: F_GETFL only reads flags on our live descriptor.
        assert_ne!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) } & libc::O_NONBLOCK,
            0
        );
    }
    let original = fs::read(path(&f)).unwrap();
    let selected = identity(&path(&f)).unwrap();
    let retained = f.root.path().join("retained-owned-log");
    fs::rename(path(&f), &retained).unwrap();
    let fifo = std::ffi::CString::new(path(&f).as_os_str().as_bytes()).unwrap();
    // SAFETY: the C string lives through mkfifo, which creates only this owned fixture path.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let mut child = Owned(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "team_controller::tests::storage_tests::p2_storage_fifo_child",
                "--nocapture",
            ])
            .env("COVEN_T_FIFO_ROOT", f.root.path())
            .env("COVEN_T_FIFO_INVENTORY", f.inventory.path())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    if status.is_none() {
        child.0.kill().unwrap();
        child.0.wait().unwrap();
    }
    assert!(
        status.is_some_and(|s| s.success()),
        "FIFO query must return an error rather than block"
    );
    assert_eq!(identity(&retained).unwrap(), selected);
    assert_ne!(identity(&path(&f)).unwrap(), selected);
    assert_eq!(fs::read(&retained).unwrap(), original);
    assert_eq!(
        fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
        1
    );
    assert!(!f.root.path().join("foundation-released").exists());
}

#[test]
fn p2_storage_frame_modes_reject_completed_and_planned_reads_and_confirmation() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    for state in ["complete", "stage", "confirm"] {
        for mode in [0o640, 0o604, 0o660, 0o606, 0o666] {
            let f = Fixture::new();
            let (r, s, o) = f.start_record();
            let handle = r.handle.clone().unwrap();
            let seen = Cell::new(0);
            let hook = publication::tests::scope(move |p| {
                if p == Point::Linked {
                    seen.set(seen.get() + 1);
                    if (state == "stage" && seen.get() == 1)
                        || (state == "confirm" && seen.get() == 2)
                    {
                        return Err(std::io::Error::other("retain linked planned frame"));
                    }
                }
                Ok(())
            });
            let result = f
                .journal
                .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
                .unwrap();
            assert_eq!(
                result.0.durability == Durability::Committed,
                state == "complete"
            );
            assert_eq!(result.1.is_some(), state == "complete");
            drop(hook);
            let frame = f.root.path().join(DIRECTORY).join(if state == "confirm" {
                "000002.json"
            } else {
                "000001.json"
            });
            let selected = identity(&frame).unwrap();
            let raw = fs::read(&frame).unwrap();
            let metadata = fs::metadata(&frame).unwrap();
            assert!(publication::private_owner_mode(
                metadata.uid(),
                metadata.mode()
            ));
            assert!(
                !publication::private_owner_mode(metadata.uid().wrapping_add(1), metadata.mode()),
                "foreign owner must reject without privileged chown"
            );
            fs::set_permissions(&frame, fs::Permissions::from_mode(mode)).unwrap();
            let before = fs::read(path(&f)).unwrap();
            assert_eq!(identity(&frame).unwrap(), selected);
            assert_eq!(fs::read(&frame).unwrap(), raw);
            assert!(f.journal.lookup("run-original", &unit()).is_err());
            assert!(f.journal.lookup("absent", &unit()).is_err());
            assert!(f.journal.status(&handle, None, &unit()).is_err());
            let cold = f.reopen();
            assert!(cold.lookup("run-original", &unit()).is_err());
            assert!(cold.start(r, s, &o, &unit(), &SystemEvidenceIo).is_err());
            assert_eq!(fs::read(path(&f)).unwrap(), before);
            assert_eq!(fs::metadata(&frame).unwrap().mode() & 0o7777, mode);
        }
    }
}

#[test]
fn p2_storage_exact_confirmation_checks_privacy_on_the_returned_sync_descriptor() {
    use std::os::unix::fs::PermissionsExt;
    struct Chmod(Cell<bool>);
    impl OwnershipLogIo for Chmod {}
    impl EvidenceIo for Chmod {
        fn open_for_sync(&self, path: &Path) -> std::io::Result<fs::File> {
            let file = SystemEvidenceIo.open_for_sync(path)?;
            file.set_permissions(fs::Permissions::from_mode(0o666))?;
            self.0.set(true);
            Ok(file)
        }
    }
    let f = Fixture::new();
    let (r, s, o) = f.start_record();
    let hook = publication::tests::scope(|p| {
        if p == Point::Linked {
            Err(std::io::Error::other("planned"))
        } else {
            Ok(())
        }
    });
    assert!(
        f.journal
            .start(r.clone(), s, &o, &unit(), &SystemEvidenceIo)
            .unwrap()
            .1
            .is_none()
    );
    drop(hook);
    let before = fs::read(path(&f)).unwrap();
    let io = Chmod(Cell::new(false));
    assert!(f.reopen().start(r, s, &o, &unit(), &io).is_err());
    assert!(io.0.get(), "reach exact confirmation after clean preflight");
    assert_eq!(fs::read(path(&f)).unwrap(), before);
    assert_eq!(
        fs::read_dir(f.root.path().join(DIRECTORY)).unwrap().count(),
        2
    );
}

#[test]
fn p2_storage_prelink_callback_chmod_never_links_or_issues_permit() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    struct Capture(Rc<RefCell<Option<fs::File>>>);
    impl OwnershipLogIo for Capture {}
    impl EvidenceIo for Capture {
        fn write(&self, file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
            SystemEvidenceIo.write(file, bytes)?;
            if bytes.starts_with(b"{") {
                *self.0.borrow_mut() = Some(file.try_clone()?);
            }
            Ok(())
        }
    }
    for at in 1..=2 {
        let f = Fixture::new();
        let (r, s, o) = f.start_record();
        let fd = Rc::new(RefCell::new(None::<fs::File>));
        let observed = fd.clone();
        let seen = Rc::new(Cell::new(0));
        let count = seen.clone();
        let hook = publication::tests::scope(move |p| {
            if p == Point::Link {
                count.set(count.get() + 1);
                if count.get() == at {
                    observed
                        .borrow()
                        .as_ref()
                        .unwrap()
                        .set_permissions(fs::Permissions::from_mode(0o666))?;
                }
            }
            Ok(())
        });
        let result = f
            .journal
            .start(r.clone(), s, &o, &unit(), &Capture(fd.clone()))
            .unwrap();
        assert_eq!(seen.get(), at);
        assert_eq!(result.0.durability, Durability::DurabilityUncertain);
        assert!(result.1.is_none());
        assert!(
            !f.root
                .path()
                .join(DIRECTORY)
                .join(format!("{at:06}.json"))
                .exists()
        );
        let log = fs::read(path(&f)).unwrap();
        let entries = records(&log);
        let pending = if at == 1 {
            &entries[1]["delta"]["entry"]
        } else {
            &entries[2]["delta"]["next"]
        };
        let file = fd.borrow();
        let file = file.as_ref().unwrap();
        let metadata = file.metadata().unwrap();
        assert_eq!(metadata.nlink(), 0);
        assert_eq!(
            metadata.dev().to_string(),
            pending["identity"]["device"].as_str().unwrap()
        );
        assert_eq!(
            metadata.ino().to_string(),
            pending["identity"]["inode"].as_str().unwrap()
        );
        assert_eq!(metadata.len(), pending["bytes"].as_u64().unwrap());
        let mut raw = vec![0; metadata.len() as usize];
        std::os::unix::fs::FileExt::read_exact_at(file, &mut raw, 0).unwrap();
        assert_eq!(n::raw_sha256(&raw), pending["sha256"].as_str().unwrap());
        drop(hook);
        assert!(
            f.reopen()
                .start(r, s, &o, &unit(), &SystemEvidenceIo)
                .is_err()
        );
        assert_eq!(fs::read(path(&f)).unwrap(), log);
    }
}
