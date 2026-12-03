use super::*;
use super::{artifacts::*, selection::*};
use crate::{
    native_delivery::wire::{Caller, Workspace},
    storage::{self, Delivery, WorkspaceGuard},
};
use std::{cell::RefCell, fs, path::Path, rc::Rc, time::Duration};

fn rf(id: &str) -> ExactRef {
    ExactRef {
        id: id.into(),
        sha256: codec::bytes_hash(id.as_bytes()),
    }
}
fn caller() -> Caller {
    Caller {
        authority_id: "authority".into(),
        run_id: "run".into(),
        assignment_id: "assignment".into(),
        attempt_id: "attempt".into(),
    }
}
struct Host(Rc<RefCell<HostSelection>>);
impl SourceHost for Host {
    fn select(&self, _: &Caller, _: u64) -> Result<HostSelection> {
        Ok(self.0.borrow().clone())
    }
}
struct Fixture {
    dir: tempfile::TempDir,
    host: Rc<RefCell<HostSelection>>,
    resolver: SourceResolver,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut sources = Vec::new();
        for (name, class) in [
            ("a", Class::Rule),
            ("b", Class::AcceptedContract),
            ("c", Class::Requirement),
        ] {
            fs::write(dir.path().join(name), name).unwrap();
            sources.push(Source {
                reference: raw_ref(name.as_bytes()),
                root_index: 0,
                path: name.into(),
                bytes: 1,
                class,
                audiences: vec![Purpose::Contribute],
                allowed: true,
                current: true,
                applicability: Some(Applicability {
                    reference: rf(name),
                    valid_from: 100,
                    valid_until: 500,
                }),
            });
        }
        let host = Rc::new(RefCell::new(HostSelection {
            basis: rf("basis"),
            generation: rf("generation"),
            purpose: Purpose::Contribute,
            roots: vec![dir.path().to_str().unwrap().into()],
            private_trees: vec![],
            sources,
            actions: vec![Action::ReadFile],
            role: RoleInputs::Ordinary,
            exclusions: vec![],
            applicability: vec![],
            decisions: vec![],
        }));
        let resolver = SourceResolver::provision(Box::new(Host(host.clone())), 300_000).unwrap();
        Self {
            dir,
            host,
            resolver,
        }
    }
    fn resolve(&self) -> Result<ResolvedSources> {
        self.resolver
            .resolve(&caller(), 1, "Exact assignment", 100)
            .map(|(selected, _)| selected)
    }
}
#[test]
fn exact_retained_domains_and_original_inclusive_horizons() {
    let f = Fixture::new();
    let selected = f.resolve().unwrap();
    assert_eq!(selected.manifest().as_object().unwrap().len(), 9);
    assert_eq!(
        *selected.manifest_ref(),
        reference("source-manifest", selected.manifest()).unwrap()
    );
    assert_eq!(
        selected.manifest()["packet_ref"],
        json!(raw_ref(&codec::canonical(selected.packet()).unwrap()))
    );
    let check = f.resolver.check(&selected, 100).unwrap();
    assert_eq!(check.data().as_object().unwrap().len(), 9);
    assert_eq!(
        *check.reference(),
        reference("source-check", check.data()).unwrap()
    );
    assert_eq!(check.data()["valid_until_unix_ms"], 500);
    assert_eq!(
        check.data()["applicability_refs"].as_array().unwrap().len(),
        3
    );
    assert!(f.resolver.validate(&selected, &check, 99).is_err());
    f.resolver.validate(&selected, &check, 500).unwrap();
    assert!(f.resolver.validate(&selected, &check, 501).is_err());
    assert!(f.resolver.check(&selected, 99).is_err());
    assert!(f.resolver.check(&selected, 501).is_err());
    assert!(
        f.resolver
            .resolve(&caller(), 1, "Exact assignment", 99)
            .is_err()
    );
    assert!(
        f.resolver
            .resolve(&caller(), 1, "Exact assignment", 501)
            .is_err()
    );
    assert_eq!(fs::read_dir(f.dir.path()).unwrap().count(), 3);
    assert!(selected.packet().get("execution_authorized").is_none());
}
#[test]
fn safe_saturation_and_all_original_decision_horizons() {
    let f = Fixture::new();
    {
        let mut h = f.host.borrow_mut();
        for s in &mut h.sources {
            let a = s.applicability.as_mut().unwrap();
            a.valid_from = 0;
            a.valid_until = SAFE;
        }
        h.decisions.push(Applicability {
            reference: rf("decision"),
            valid_from: 0,
            valid_until: SAFE - 1,
        });
    }
    let selected = f.resolve().unwrap();
    let check = f.resolver.check(&selected, SAFE - 2).unwrap();
    assert_eq!(check.data()["valid_until_unix_ms"], SAFE - 1);
    assert_eq!(check.data()["decision_refs"], json!([rf("decision")]));
    assert!(f.resolver.validate(&selected, &check, SAFE).is_err());
    assert!(f.resolver.check(&selected, SAFE + 1).is_err());
    f.host.borrow_mut().decisions.clear();
    let selected = f.resolve().unwrap();
    assert_eq!(
        f.resolver.check(&selected, SAFE).unwrap().data()["valid_until_unix_ms"],
        SAFE
    );
}

#[test]
fn second_original_applicability_or_decision_sets_the_inclusive_minimum() {
    for decisions in [false, true] {
        let f = Fixture::new();
        {
            let mut h = f.host.borrow_mut();
            let facts = if decisions {
                &mut h.decisions
            } else {
                &mut h.applicability
            };
            facts.extend([
                Applicability {
                    reference: rf("first"),
                    valid_from: 100,
                    valid_until: 400,
                },
                Applicability {
                    reference: rf("second"),
                    valid_from: 100,
                    valid_until: 200,
                },
            ]);
        }
        let (selected, check) = f
            .resolver
            .resolve(&caller(), 1, "Exact assignment", 100)
            .unwrap();
        assert_eq!(check.data()["valid_until_unix_ms"], 200);
        f.resolver.validate(&selected, &check, 200).unwrap();
        assert!(f.resolver.validate(&selected, &check, 201).is_err());
        assert_eq!(
            f.resolver.check(&selected, 200).unwrap().data()["valid_until_unix_ms"],
            200
        );
        assert!(f.resolver.check(&selected, 201).is_err());
        assert!(
            f.resolver
                .resolve(&caller(), 1, "Exact assignment", 201)
                .is_err()
        );
    }
}

#[test]
fn multiroot_files_use_numeric_order_and_retained_refs_sort_and_dedup_exact_pairs() {
    let f = Fixture::new();
    let mut roots = Vec::new();
    for index in 0..11 {
        let root = f.dir.path().join(format!("root-{index:02}"));
        fs::create_dir(&root).unwrap();
        roots.push(root.to_str().unwrap().to_owned());
    }
    let low = ExactRef {
        id: "equal".into(),
        sha256: "0".repeat(64),
    };
    let high = ExactRef {
        id: "equal".into(),
        sha256: "f".repeat(64),
    };
    let early = rf("aaa");
    let late = rf("zzz");
    {
        let mut h = f.host.borrow_mut();
        h.roots = roots.clone();
        // Paths deliberately run opposite to root order; root 10 must follow 2.
        for (s, (index, path)) in h.sources.iter_mut().zip([(0, "z"), (2, "m"), (10, "a")]) {
            fs::write(
                Path::new(&roots[index]).join(path),
                fs::read(f.dir.path().join(&s.path)).unwrap(),
            )
            .unwrap();
            s.root_index = index;
            s.path = path.into();
            s.applicability.as_mut().unwrap().reference = high.clone();
        }
        let facts: Vec<_> = [
            late.clone(),
            high.clone(),
            low.clone(),
            early.clone(),
            high.clone(),
        ]
        .into_iter()
        .map(|reference| Applicability {
            reference,
            valid_from: 100,
            valid_until: 500,
        })
        .collect();
        h.applicability = facts.clone();
        h.decisions = facts;
    }
    let (selected, check) = f
        .resolver
        .resolve(&caller(), 1, "Exact assignment", 100)
        .unwrap();
    let files = selected.manifest()["files"].as_array().unwrap();
    assert_eq!(
        files
            .iter()
            .map(|v| v["root_index"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![0, 2, 10]
    );
    assert_eq!(
        files
            .iter()
            .map(|v| v["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["z", "m", "a"]
    );
    let expected = json!([early, low, high, late]);
    assert_eq!(check.data()["applicability_refs"], expected);
    assert_eq!(check.data()["decision_refs"], expected);
    f.host.borrow_mut().sources.swap(1, 2);
    assert!(f.resolve().is_err());
}

#[test]
fn private_prefix_neighbor_is_allowed_but_nested_private_source_is_excluded() {
    let f = Fixture::new();
    let private = f.dir.path().join("private");
    let neighbor = f.dir.path().join("private-neighbor");
    fs::create_dir(&private).unwrap();
    fs::create_dir(private.join("nested")).unwrap();
    fs::create_dir(&neighbor).unwrap();
    {
        let mut h = f.host.borrow_mut();
        h.private_trees = vec![private.to_str().unwrap().into()];
        for s in &mut h.sources {
            let old = s.path.clone();
            fs::rename(f.dir.path().join(&old), neighbor.join(&old)).unwrap();
            s.path = format!("private-neighbor/{old}");
        }
    }
    assert!(f.resolve().is_ok());
    {
        let mut h = f.host.borrow_mut();
        fs::rename(neighbor.join("a"), private.join("nested/a")).unwrap();
        h.sources[0].path = "private/nested/a".into();
    }
    assert!(matches!(f.resolve(),Err(e) if e.code() == "native_sources_private_tree"));
    assert_eq!(fs::read(private.join("nested/a")).unwrap(), b"a");
}

#[test]
fn refresh_does_not_renew_an_original_check_or_mint_acceptance() {
    let f = Fixture::new();
    assert!(SourceResolver::provision(Box::new(Host(f.host.clone())), 0).is_err());
    assert!(SourceResolver::provision(Box::new(Host(f.host.clone())), 300_001).is_err());
    let resolver = SourceResolver::provision(Box::new(Host(f.host.clone())), 100).unwrap();
    let (selected, original) = resolver
        .resolve(&caller(), 1, "Exact assignment", 100)
        .unwrap();
    let refreshed = resolver.check(&selected, 200).unwrap();
    assert_eq!(original.data()["valid_until_unix_ms"], 200);
    assert_eq!(refreshed.data()["valid_until_unix_ms"], 300);
    assert!(resolver.validate(&selected, &original, 201).is_err());
    resolver.validate(&selected, &refreshed, 201).unwrap();
    for grant in [
        "accepted",
        "execution_authorized",
        "native_provenance",
        "consumed",
    ] {
        assert!(refreshed.data().get(grant).is_none());
    }
}
#[test]
fn drift_identity_generation_and_missing_fail_closed() {
    let f = Fixture::new();
    let selected = f.resolve().unwrap();
    let check = f.resolver.check(&selected, 100).unwrap();
    fs::write(f.dir.path().join("a"), b"z").unwrap();
    assert!(f.resolver.validate(&selected, &check, 100).is_err());
    fs::write(f.dir.path().join("a"), b"a").unwrap();
    assert!(f.resolver.check(&selected, 100).is_err()); // same bytes, changed stamp
    let selected = f.resolve().unwrap();
    fs::rename(f.dir.path().join("a"), f.dir.path().join("old")).unwrap();
    fs::write(f.dir.path().join("a"), b"a").unwrap();
    assert!(f.resolver.check(&selected, 100).is_err());
    let selected = f.resolve().unwrap();
    f.host.borrow_mut().generation = rf("next");
    assert!(f.resolver.check(&selected, 100).is_err());
    fs::remove_file(f.dir.path().join("a")).unwrap();
    assert!(f.resolve().is_err());
}
#[test]
fn denied_private_excluded_role_and_instruction_completeness() {
    for mutation in 0..7 {
        let f = Fixture::new();
        {
            let mut h = f.host.borrow_mut();
            match mutation {
                0 => h.sources[0].allowed = false,
                1 => h.sources[0].current = false,
                2 => h.private_trees = vec![f.dir.path().to_str().unwrap().into()],
                3 => h.exclusions = vec![(h.sources[0].reference.clone(), "excluded".into())],
                4 => h.sources[0].audiences = vec![Purpose::Verify],
                5 => {
                    h.sources.remove(0);
                }
                _ => {
                    h.role = RoleInputs::Compose {
                        contributors: vec![],
                    }
                }
            }
        }
        assert!(f.resolve().is_err(), "mutation {mutation}");
        assert_eq!(fs::read_dir(f.dir.path()).unwrap().count(), 3);
    }
}
#[cfg(unix)]
#[test]
fn anchored_reader_rejects_links_fifo_size_and_root_replacement() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    for kind in 0..4 {
        let f = Fixture::new();
        let path = f.dir.path().join("a");
        fs::remove_file(&path).unwrap();
        match kind {
            0 => symlink("b", &path).unwrap(),
            1 => fs::hard_link(f.dir.path().join("b"), &path).unwrap(),
            2 => {
                let p = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(p.as_ptr(), 0o600) }, 0);
            }
            _ => fs::write(&path, vec![0; MIB + 1]).unwrap(),
        }
        assert!(f.resolve().is_err());
    }
    let f = Fixture::new();
    let selected = f.resolve().unwrap();
    let root = f.dir.path().join("replacement");
    fs::create_dir(&root).unwrap();
    for name in ["a", "b", "c"] {
        fs::write(root.join(name), name).unwrap();
    }
    f.host.borrow_mut().roots = vec![root.to_str().unwrap().into()];
    assert!(f.resolver.check(&selected, 100).is_err());
}

pub(super) struct WorkspaceFixture {
    pub(super) dir: tempfile::TempDir,
    pub(super) guard: WorkspaceGuard,
    pub(super) binding: Workspace,
}
impl WorkspaceFixture {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("coven.json"),
            br#"{"name":"sources-test","agents":["owner"]}"#,
        )
        .unwrap();
        fs::create_dir(dir.path().join("state")).unwrap();
        fs::write(dir.path().join("state/tasks.json"), b"[]").unwrap();
        let guard = WorkspaceGuard::acquire(dir.path(), Duration::ZERO).unwrap();
        let revision = crate::tasks::capture_snapshot(dir.path())
            .unwrap()
            .revision()
            .to_owned();
        let imported = crate::ledger::import_tasks(dir.path(), &revision, &guard).unwrap();
        let binding = Workspace {
            workspace_id: imported.view().workspace_id().into(),
            epoch_id: imported.view().epoch_id().into(),
        };
        fs::create_dir(dir.path().join("state/coordination-native-v1")).unwrap();
        Self {
            dir,
            guard,
            binding,
        }
    }
    fn store(
        &self,
        name: &str,
        bodies: &[&[u8]],
        retained: usize,
        temps: usize,
    ) -> Result<ArtifactStore> {
        let budget = ArtifactBudget::provision(&self.guard, retained, 0, temps, 0, (0, 0))?;
        ArtifactStore::provision(
            &self.guard,
            self.binding.clone(),
            name,
            bodies
                .iter()
                .map(|b| SelectedRaw {
                    reference: raw_ref(b),
                    bytes: b.len(),
                })
                .collect(),
            budget,
        )
    }
}
#[test]
fn exact_empty_binary_immutable_replay_and_tamper() {
    let f = WorkspaceFixture::new();
    let mut store = f.store("exact", &[b"", b"\xff\0\xfe"], 0, 0).unwrap();
    assert!(store.materialize(&f.guard, 2, b"").is_err());
    assert!(store.materialize(&f.guard, 1, b"bad").is_err());
    for (index, bytes) in [b"".as_slice(), b"\xff\0\xfe"].iter().enumerate() {
        let (artifact, delivery) = store.materialize(&f.guard, index, bytes).unwrap();
        assert_eq!(delivery, Delivery::Committed);
        assert_eq!(artifact.reference(), &raw_ref(bytes));
        assert_eq!(
            fs::read(f.dir.path().join(artifact.relative_path())).unwrap(),
            *bytes
        );
        assert_eq!(
            store.materialize(&f.guard, index, bytes).unwrap().1,
            Delivery::Committed
        );
    }
    fs::write(
        f.dir
            .path()
            .join("state/coordination-native-v1/raw-exact/1.raw"),
        b"bad",
    )
    .unwrap();
    assert!(store.materialize(&f.guard, 1, b"\xff\0\xfe").is_err());
    assert_eq!(
        fs::read(
            f.dir
                .path()
                .join("state/coordination-native-v1/raw-exact/1.raw")
        )
        .unwrap(),
        b"bad"
    );
    assert!(f.store("exact", &[b""], 0, 0).is_err());
}
#[test]
fn quotas_foreign_guards_binding_and_missing_no_effects() {
    let f = WorkspaceFixture::new();
    let other = WorkspaceFixture::new();
    let mut store = f.store("quota", &[b"a"], 64 * MIB, 0).unwrap();
    assert!(store.materialize(&f.guard, 0, b"a").is_err());
    let mut store = f.store("temps", &[b""], 0, 16).unwrap();
    assert!(store.materialize(&f.guard, 0, b"").is_err());
    let mut store = f.store("foreign", &[b"a"], 0, 0).unwrap();
    assert!(store.materialize(&other.guard, 0, b"a").is_err());
    assert!(f.store("large", &[&vec![0; MIB + 1]], 0, 0).is_err());
    assert!(f.store("five", &[b"", b"", b"", b"", b""], 0, 0).is_err());
    let missing = tempfile::tempdir().unwrap();
    assert!(WorkspaceGuard::existing(missing.path(), Duration::ZERO).is_err());
    assert_eq!(fs::read_dir(missing.path()).unwrap().count(), 0);
    fs::remove_file(f.dir.path().join(crate::ledger::MARKER)).unwrap();
    assert!(store.materialize(&f.guard, 0, b"a").is_err());
    assert!(
        !f.dir
            .path()
            .join("state/coordination-native-v1/raw-foreign/0.raw")
            .exists()
    );
}
struct Uncertain;
impl storage::EvidenceIo for Uncertain {
    fn sync_dir(&self, _: &Path) -> std::io::Result<()> {
        Err(std::io::Error::other("injected"))
    }
}
struct Failed;
impl storage::EvidenceIo for Failed {
    fn sync_file(&self, _: &fs::File) -> std::io::Result<()> {
        Err(std::io::Error::other("injected"))
    }
}
#[test]
fn uncertainty_retains_owned_bytes_and_never_adopts_or_retries_failed_leaves() {
    let f = WorkspaceFixture::new();
    let mut store = f.store("uncertain", &[b"a", b"b"], 0, 0).unwrap();
    assert_eq!(
        store
            .materialize_with(&f.guard, 0, b"a", &Uncertain)
            .unwrap()
            .1,
        Delivery::DurabilityUncertain
    );
    assert_eq!(
        store.materialize(&f.guard, 0, b"a").unwrap().1,
        Delivery::Committed
    );
    assert!(store.materialize_with(&f.guard, 1, b"b", &Failed).is_err());
    assert!(store.materialize(&f.guard, 1, b"b").is_err());
    assert!(
        !f.dir
            .path()
            .join("state/coordination-native-v1/raw-uncertain/1.raw")
            .exists()
    );
    assert_eq!(
        fs::read_dir(
            f.dir
                .path()
                .join("state/coordination-native-v1/raw-uncertain")
        )
        .unwrap()
        .count(),
        1
    );
}

struct DriftingHost {
    selection: HostSelection,
    path: std::path::PathBuf,
    calls: std::cell::Cell<usize>,
    at: usize,
}
impl SourceHost for DriftingHost {
    fn select(&self, _: &Caller, _: u64) -> Result<HostSelection> {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        if n == self.at {
            fs::write(&self.path, b"drift").unwrap();
        }
        Ok(self.selection.clone())
    }
}
#[test]
fn drift_during_selection_and_currentness_callbacks_is_rejected() {
    for at in [2, 3] {
        let f = Fixture::new();
        let resolver = SourceResolver::provision(
            Box::new(DriftingHost {
                selection: f.host.borrow().clone(),
                path: f.dir.path().join("a"),
                calls: std::cell::Cell::new(0),
                at,
            }),
            100,
        )
        .unwrap();
        assert!(
            resolver
                .resolve(&caller(), 1, "Exact assignment", 100)
                .is_err()
        );
    }
    let f = Fixture::new();
    let selected = f.resolve().unwrap();
    let resolver = SourceResolver::provision(
        Box::new(DriftingHost {
            selection: f.host.borrow().clone(),
            path: f.dir.path().join("a"),
            calls: std::cell::Cell::new(0),
            at: 2,
        }),
        100,
    )
    .unwrap();
    assert!(resolver.check(&selected, 100).is_err());
}

#[test]
fn root_identity_change_with_same_selected_paths_and_bytes_blocks_original_check() {
    let f = Fixture::new();
    let selected = f.resolve().unwrap();
    let moved = tempfile::tempdir().unwrap();
    fs::rename(f.dir.path(), moved.path().join("original")).unwrap();
    fs::create_dir(f.dir.path()).unwrap();
    for name in ["a", "b", "c"] {
        fs::write(f.dir.path().join(name), name).unwrap();
    }
    assert!(f.resolver.check(&selected, 100).is_err());
}
#[test]
fn complete_frozen_composer_and_independent_verifier_inputs() {
    let f = Fixture::new();
    {
        let mut h = f.host.borrow_mut();
        h.purpose = Purpose::Compose;
        for s in &mut h.sources {
            s.audiences = vec![Purpose::Compose];
        }
        fs::write(f.dir.path().join("d"), b"contribution").unwrap();
        h.sources.push(Source {
            reference: raw_ref(b"contribution"),
            root_index: 0,
            path: "d".into(),
            bytes: 12,
            class: Class::Contribution,
            audiences: vec![Purpose::Compose],
            allowed: true,
            current: true,
            applicability: None,
        });
        h.role = RoleInputs::Compose {
            contributors: vec![raw_ref(b"contribution")],
        };
    }
    assert!(f.resolve().is_ok());
    f.host.borrow_mut().role = RoleInputs::Compose {
        contributors: vec![],
    };
    assert!(f.resolve().is_err());
    {
        let mut h = f.host.borrow_mut();
        h.purpose = Purpose::Verify;
        for s in &mut h.sources {
            s.audiences = vec![Purpose::Verify];
        }
        h.sources[3].class = Class::Candidate;
        for (name, class, body) in [
            ("e", Class::Dependency, b"dependency".as_slice()),
            ("f", Class::Evidence, b"independent".as_slice()),
        ] {
            fs::write(f.dir.path().join(name), body).unwrap();
            h.sources.push(Source {
                reference: raw_ref(body),
                root_index: 0,
                path: name.into(),
                bytes: body.len() as u64,
                class,
                audiences: vec![Purpose::Verify],
                allowed: true,
                current: true,
                applicability: None,
            });
        }
        h.role = RoleInputs::Verify {
            candidate: raw_ref(b"contribution"),
            producer_attempt_ids: vec!["producer".into()],
            fresh_context: true,
        };
    }
    assert!(f.resolve().is_ok());
    f.host.borrow_mut().role = RoleInputs::Verify {
        candidate: raw_ref(b"contribution"),
        producer_attempt_ids: vec!["attempt".into()],
        fresh_context: true,
    };
    assert!(f.resolve().is_err());
}
