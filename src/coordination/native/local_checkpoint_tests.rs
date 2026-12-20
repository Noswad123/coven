//! Prospective fixed-profile proof manifest. No live Fixture/Rc aggregate crosses
//! the actor boundary; only OriginalSeed owns original selections before budget.
use super::*;
use crate::coordination::native::{
    authority_domain::TrustedBootstrapSelection,
    captured_sources::{self as captured, ContributorASourceBundle, OriginalSourceOwners},
    local_checkpoint as k,
};
use crate::team_controller::{self as team, local_checkpoint as t};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::AtomicUsize;
#[path = "group_completion_tests.rs"]
mod group_completion_tests;

struct BatchApproval {
    workspace: Workspace,
    pins: [RolePin; 4],
}
impl BatchHost for BatchApproval {
    fn approve(&self, b: &Batch, v: &AuthorizedVector, pins: &[RolePin; 4]) -> crate::Result<()> {
        require(
            *pins == self.pins
                && v.workspace_binding == self.workspace
                && b.sender == v.sender
                && b.authorized_batch_vector_ref.sha256
                    == c_hash(c::ReportingDomain::AuthorizedVector, v)?,
            "local_checkpoint_original_batch",
        )
    }
}
struct PendingHost {
    source: Option<ActorSource>,
    profiles: Vec<NativeProfile>,
    batch: SelectedBatchAuthority,
    sources: Arc<AtomicUsize>,
    slot: usize,
}
struct ActorSource {
    bundle: Arc<ContributorASourceBundle>,
    resolver: crate::native_sources::SourceResolver,
}
impl CoordinationHost for PendingHost {
    fn authorize_control(&self, r: &Request, op: &Control) -> crate::Result<()> {
        require(
            r.authority_id == self.batch.batch.sender.controller_authority_id,
            "local_checkpoint_authority",
        )?;
        match op {
            Control::BindBatch(b) => require(
                r.expected_revision == 0
                    && b.batch_ref == self.batch.batch_ref
                    && b.authorized_batch_vector_ref
                        == self.batch.batch.authorized_batch_vector_ref
                    && b.previous_batch_ref.is_none(),
                "local_checkpoint_bind_policy",
            ),
            Control::DeclareSlot(d) => {
                let pin = &self.batch.pins[self.slot];
                let selection = self
                    .source
                    .as_ref()
                    .map(|s| s.bundle.selection())
                    .transpose()?;
                require(
                    r.expected_revision == 2
                        && d.caller == pin.role.caller
                        && d.purpose
                            == (if self.source.is_some() {
                                types::Purpose::Contribute
                            } else if self.slot == 3 {
                                types::Purpose::Verify
                            } else {
                                types::Purpose::Compose
                            })
                        && d.owner_ref == pin.owner_ref
                        && d.ticket_ref == pin.role.task_ref
                        && d.ticket_revision == pin.ticket_revision
                        && d.scope_ref == pin.scope_ref
                        && d.profile_ref == pin.profile_ref
                        && d.previous_attempt_id.is_none()
                        && d.selection == selection,
                    "local_checkpoint_verify_policy",
                )
            }
            _ => Err(crate::Error("local_checkpoint_unsupported_control")),
        }
    }
    fn authorize_read(&self, a: &str) -> crate::Result<()> {
        require(
            a == self.batch.batch.sender.controller_authority_id,
            "local_checkpoint_read_policy",
        )
    }
    fn profile(&self, r: &ExactRef) -> crate::Result<&NativeProfile> {
        self.profiles
            .iter()
            .find(|p| p.profile_ref() == &json!(r))
            .ok_or(crate::Error("local_checkpoint_profile"))
    }
    fn sources(&self, c: &Caller, revision: u64, _: u64) -> crate::Result<SelectedSources<'_>> {
        self.sources.fetch_add(1, Ordering::AcqRel);
        if let Some(source) = &self.source {
            require(
                *c == source.bundle.captured.authority.caller
                    && revision == 1
                    && !source.bundle.missing.load(Ordering::Acquire),
                "source_checkpoint_missing",
            )?;
            return Ok(source.bundle.selected(&source.resolver));
        }
        Err(crate::Error(
            "local_checkpoint_source_callbacks_unsupported",
        ))
    }
}
#[derive(Clone, Copy)]
enum InvalidOwnerInput {
    Oversize,
    Directory,
    Symlink,
}
struct OriginalSeed {
    source: Option<Arc<ContributorASourceBundle>>,
    canonical_missing: bool,
    policy_rejected: Option<Arc<AtomicBool>>,
    root: PathBuf,
    owner: PathBuf,
    selection: TrustedBootstrapSelection,
    batch: SelectedBatchAuthority,
    profiles: Vec<NativeProfile>,
    sources: Arc<AtomicUsize>,
    constructions: Arc<AtomicUsize>,
    only_bind: bool,
    slot: usize,
    protected_ids: Vec<(u64, u64)>,
    foreign_origin: bool,
    invalid_owner: Option<(bool, InvalidOwnerInput)>,
}
impl k::ActorFactory for OriginalSeed {
    fn authorize_target(&self, target: &t::Target) -> crate::Result<()> {
        self.selection.pin()?.admit()?;
        require(
            self.root.as_path() == target.root()
                && &self.batch.vector.workspace_binding == target.workspace(),
            "local_checkpoint_seed_target",
        )
        .and_then(|()| {
            require(
                match (&self.source, target.profile().source()) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    _ => false,
                },
                "source_checkpoint_seed_bundle",
            )
        })
    }
    fn construct(self, units: &Arc<k::Units>) -> crate::Result<k::ActorState> {
        let guard = units.k.guard(&self.root)?;
        require(
            self.constructions.fetch_add(1, Ordering::AcqRel) == 0,
            "local_checkpoint_second_allocator",
        )?;
        let budget = ArtifactBudget::provision(&guard, 0, 0, 0, 0, (0, 0))?;
        drop(budget.reserve_metadata(&guard, 8 * MIB, 16)?);
        let workspace = self.batch.vector.workspace_binding.clone();
        let mut catalog = json!({"root_identity":root_identity(&self.root)?,"workspace":workspace,"authority_id":"authority",
            "batches":[{"batch":self.batch.batch,"vector":self.batch.vector,"batch_ref":self.batch.batch_ref,
                "pins":self.batch.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,
                    "scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()}],"artifacts":[]});
        let backend = witness_backend::Backend::enroll_mode(
            &self.root,
            &self.owner,
            &mut catalog,
            witness_backend::Mode::Replace,
        )?;
        let disk = DiskInventory {
            root: self.root.clone(),
            directory: self.owner.clone(),
            backend,
        };
        write_owned(&self.owner.join("catalog.json"), &catalog);
        disk.save_checked(&json!({"catalog_sha256":codec::bytes_hash(&encode(&catalog)?),"tip":null,"frames":[],"temps":[],
            "artifacts":[],"unpublished_holds":[],"budget":counts(budget.inventory(&guard)?)}))?;
        let caller = TrustedCoordinationCaller::provision(
            &guard,
            self.selection.member()?,
            "authority".into(),
            workspace,
            vec![self.batch.clone()],
            Box::new(PendingHost {
                source: self
                    .source
                    .as_ref()
                    .map(|bundle| {
                        Ok::<_, crate::Error>(ActorSource {
                            bundle: bundle.clone(),
                            resolver: bundle.resolver()?,
                        })
                    })
                    .transpose()?,
                profiles: self.profiles,
                batch: self.batch.clone(),
                sources: self.sources,
                slot: self.slot,
            }),
            Box::new(disk.clone()),
            budget.clone(),
        )?;
        drop(guard);
        let mut engine = NativeCoordination::provision(caller);
        let bind = req(
            "local-bind",
            0,
            10,
            Control::BindBatch(BindBatch {
                batch_ref: self.batch.batch_ref.clone(),
                authorized_batch_vector_ref: self.batch.batch.authorized_batch_vector_ref.clone(),
                previous_batch_ref: None,
                freshness_ms: 240000,
            }),
        );
        let pin = &self.batch.pins[self.slot];
        let declare = req(
            "local-verify",
            2,
            10,
            Control::DeclareSlot(Box::new(DeclareSlot {
                caller: pin.role.caller.clone(),
                purpose: if self.source.is_some() {
                    types::Purpose::Contribute
                } else if self.slot == 3 {
                    types::Purpose::Verify
                } else {
                    types::Purpose::Compose
                },
                owner_ref: pin.owner_ref.clone(),
                ticket_ref: pin.role.task_ref.clone(),
                ticket_revision: pin.ticket_revision,
                scope_ref: pin.scope_ref.clone(),
                profile_ref: pin.profile_ref.clone(),
                previous_attempt_id: None,
                selection: self.source.as_ref().map(|s| s.selection()).transpose()?,
            })),
        );
        let requests = if self.only_bind {
            vec![bind]
        } else {
            vec![bind, declare]
        };
        for request in requests {
            let _timing =
                crate::coordination::native::historical_read_context::ControlledUnitTiming::start(
                    "checkpoint_setup",
                    &request.request_id,
                );
            let io = OwnedIo {
                disk: &disk,
                inner: &storage::SystemEvidenceIo,
                active: RefCell::new(None),
            };
            let report = engine
                .controller_apply_with(&encode(&request)?, &units.k, &io)
                .map_err(|_| crate::Error("local_checkpoint_setup_apply"))?;
            if let Some(reached) = &self.policy_rejected {
                if matches!(&request.control, Control::DeclareSlot(_))
                    && report.receipt.reason == Some(types::Reason::BindingMismatch)
                {
                    reached.store(true, Ordering::Release);
                }
            }
            require(
                report.receipt.outcome == Outcome::Recorded
                    && report.durability == Durability::Committed,
                "local_checkpoint_setup_commit",
            )?;
            let guard = units.k.guard(&self.root)?;
            let mut evidence = disk.evidence()?;
            evidence["budget"] = counts(budget.inventory(&guard)?);
            disk.save_checked(&evidence)?;
            drop(guard);
            units.k.check()?;
        }
        let enrolled = engine.enroll_journal_directory(&units.k)?;
        engine.attach_journal_directory(enrolled, &units.k)?;
        if self.canonical_missing {
            self.source
                .as_ref()
                .ok_or(crate::Error("source_checkpoint_profile"))?
                .missing
                .store(true, Ordering::Release);
        }
        let budget = if self.foreign_origin {
            let guard = units.k.guard(&self.root)?;
            self.constructions.fetch_add(1, Ordering::AcqRel);
            // Deliberate actual-origin negative only, never the working caller's allocator.
            ArtifactBudget::provision_inventory(&guard, budget.inventory(&guard)?)?
        } else {
            budget
        };
        if let Some((catalog, kind)) = self.invalid_owner {
            // Only after genuine K4 publication/accounting and directory enrollment.
            let path = self.owner.join(if catalog {
                "catalog.json"
            } else {
                "evidence.json"
            });
            let backup = path.with_extension("original");
            fs::rename(&path, &backup)?;
            match kind {
                InvalidOwnerInput::Oversize => {
                    let sparse = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&path)?;
                    sparse.set_len(k::OWNER_RECORD_LIMIT as u64 + 1)?;
                }
                InvalidOwnerInput::Directory => fs::create_dir(&path)?,
                InvalidOwnerInput::Symlink => std::os::unix::fs::symlink(&backup, &path)?,
            }
        }
        Ok(k::ActorState {
            engine,
            budget,
            stores: vec![],
            owner_directory: self.owner,
            selection: self.selection,
            protected_ids: self.protected_ids,
        })
    }
}
struct Case {
    parent: t::ParentTarget,
    seed: Option<OriginalSeed>,
    sources: Arc<AtomicUsize>,
    constructions: Arc<AtomicUsize>,
    root: tempfile::TempDir,
    _inventory: tempfile::TempDir,
}
struct Prepared {
    root: tempfile::TempDir,
    inventory: tempfile::TempDir,
    seed: OriginalSeed,
    plan: team::Plan,
    source: Option<(Arc<ContributorASourceBundle>, OriginalSourceOwners)>,
}
impl Case {
    fn new() -> Self {
        Self::with_source(None)
    }
    fn with_source(source_age: Option<u64>) -> Self {
        let Prepared {
            root,
            inventory,
            seed,
            plan,
            source,
        } = Self::prepare(source_age);
        let sources = seed.sources.clone();
        let constructions = seed.constructions.clone();
        let parent = match source {
            Some((bundle, owners)) => t::ParentTarget::create_source(
                root.path(),
                inventory.path(),
                &seed.owner,
                plan,
                bundle,
                owners,
            )
            .unwrap(),
            None => {
                t::ParentTarget::create(root.path(), inventory.path(), &seed.owner, plan).unwrap()
            }
        };
        Self {
            parent,
            seed: Some(seed),
            sources,
            constructions,
            root,
            _inventory: inventory,
        }
    }
    fn prepare(source_age: Option<u64>) -> Prepared {
        let root = tempfile::tempdir().unwrap();
        let inventory = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("coven.json"),
            br#"{"name":"local-checkpoint","agents":["owner"]}"#,
        )
        .unwrap();
        fs::create_dir(root.path().join("state")).unwrap();
        fs::write(root.path().join("state/tasks.json"), b"[]").unwrap();
        let guard = WorkspaceGuard::acquire(root.path(), Duration::ZERO).unwrap();
        let revision = crate::tasks::capture_snapshot(root.path())
            .unwrap()
            .revision()
            .to_owned();
        let imported = crate::ledger::import_tasks(root.path(), &revision, &guard).unwrap();
        let workspace = Workspace {
            workspace_id: imported.view().workspace_id().into(),
            epoch_id: imported.view().epoch_id().into(),
        };
        let selection =
            TrustedBootstrapSelection::create_fixture(&guard, workspace.clone(), "authority", true)
                .unwrap();
        drop(guard);
        let source = source_age.map(|age| {
            use crate::native_sources::selection::{Action, HostSelection, Purpose, RoleInputs};
            let path = root.path().join("sources-a");
            fs::create_dir(&path).unwrap();
            let mandatory = captured::mandatory_sources(Purpose::Contribute, 20);
            for (name, body) in [
                ("contract", b"contract".as_slice()),
                ("criterion", b"criterion".as_slice()),
                ("rule", b"rule".as_slice()),
            ] {
                fs::write(path.join(name), body).unwrap();
                File::open(path.join(name)).unwrap().sync_all().unwrap();
            }
            crate::platform::sync_directory(&path).unwrap();
            let owners = OriginalSourceOwners::original();
            let selection = HostSelection {
                basis: rf("source-basis"),
                generation: rf("original-source-generation"),
                purpose: Purpose::Contribute,
                roots: vec![path.to_str().unwrap().into()],
                private_trees: ["a", "b", "c", "d"]
                    .iter()
                    .map(|n| {
                        root.path()
                            .join(format!("store-{n}"))
                            .to_str()
                            .unwrap()
                            .into()
                    })
                    .collect(),
                sources: mandatory,
                actions: vec![Action::ReadFile],
                role: RoleInputs::Ordinary,
                exclusions: vec![],
                applicability: vec![],
                decisions: vec![],
            };
            let mut bundle = owners.capture(who("a"), selection).unwrap();
            Arc::get_mut(&mut bundle).unwrap().query_age = age;
            (bundle, owners)
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let approved = Arc::new(AtomicBool::new(true));
        let mut profiles = Vec::new();
        let selected_metadata = fs::metadata(selection.selected_path()).unwrap();
        let mut protected_ids = vec![(selected_metadata.dev(), selected_metadata.ino())];
        for (name, purpose) in [
            ("a", "contribute"),
            ("b", "contribute"),
            ("c", "compose"),
            ("d", "verify"),
        ] {
            let storepath = root.path().join(format!("store-{name}"));
            fs::create_dir(&storepath).unwrap();
            let store_root = File::open(&storepath).unwrap();
            let m = store_root.metadata().unwrap();
            protected_ids.push((m.dev(), m.ino()));
            let store = StoreBinding {
                store_ref: rf(name),
                authority_id: "authority".into(),
                workspace_binding: workspace.clone(),
                root_identity: identity(&store_root).unwrap(),
            };
            let executables = ["coven", "djinn"].map(|binary| {
                let path = root.path().join(format!("{binary}-{name}"));
                fs::write(&path, binary).unwrap();
                let file = File::open(path).unwrap();
                SelectedExecutable {
                    identity: identity(&file).unwrap(),
                    file,
                    source_ref: rf(&format!("{binary}-source")),
                    build_ref: rf(binary),
                }
            });
            let data = ProfileData {
                mode: Mode::Controlled,
                contract_refs: vec![rf("contract")],
                vector_refs: vec![rf("vectors")],
                coven_source_ref: executables[0].source_ref.clone(),
                coven_build_ref: executables[0].build_ref.clone(),
                djinn_source_ref: executables[1].source_ref.clone(),
                djinn_build_ref: executables[1].build_ref.clone(),
                adapter_ref: rf(name),
                store_binding_ref: ExactRef {
                    id: "store-binding".into(),
                    sha256: codec::bytes_hash(&encode(&store).unwrap()),
                },
                conformance_ref: rf("conformance"),
            };
            for selected in &executables {
                let m = selected.file.metadata().unwrap();
                protected_ids.push((m.dev(), m.ino()));
            }
            let attempt = AttemptSelection {
                reserve: json!({"contract":codec::CONTRACT,"operation":"reserve","caller":who(name),
                "request_id":format!("reserve-{name}"),"payload":{"purpose":purpose,"pool":"pool","units":1}}),
                admit: None,
                cancellations: vec![],
                source_manifest_ref: if name == "a" {
                    source
                        .as_ref()
                        .map(|(b, _)| b.captured.resolved.manifest_ref().clone())
                } else {
                    None
                },
            };
            profiles.push(
                NativeProfile::provision(
                    data,
                    store.clone(),
                    store_root,
                    executables,
                    controlled_producer().wrap(Box::new(Reader {
                        workspace: root.path().into(),
                        store,
                        calls: calls.clone(),
                        approved: approved.clone(),
                    })),
                    attempt,
                    Box::new(Approval),
                )
                .unwrap(),
            );
        }
        let pins: [RolePin; 4] = ["a", "b", "c", "d"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| RolePin {
                role: AuthorizedRole {
                    caller: who(name),
                    purpose: if i < 2 {
                        "contribute"
                    } else if i == 2 {
                        "compose"
                    } else {
                        "verify"
                    }
                    .into(),
                    task_ref: rf(name),
                    source_constraints_ref: if i == 0 {
                        source.as_ref().map_or_else(
                            || rf("basis"),
                            |(b, _)| b.captured.authority.selection.basis.clone(),
                        )
                    } else {
                        rf("basis")
                    },
                    action_ceiling: "read_only".into(),
                },
                owner_ref: rf("owner"),
                ticket_revision: 1,
                scope_ref: if i == 0 {
                    source.as_ref().map_or_else(
                        || rf("pending-scope"),
                        |(b, _)| ExactRef {
                            id: "scope-a".into(),
                            sha256: b.captured.resolved.manifest()["policy_sha256"]
                                .as_str()
                                .unwrap()
                                .into(),
                        },
                    )
                } else {
                    rf("pending-scope")
                },
                profile_ref: serde_json::from_value(profiles[i].profile_ref().clone()).unwrap(),
            })
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let vector = AuthorizedVector {
            contract: c::REPORTING.into(),
            sender: c::wire::Sender {
                controller_authority_id: "authority".into(),
                run_id: "run".into(),
            },
            workspace_binding: workspace.clone(),
            roles: pins.iter().map(|p| p.role.clone()).collect(),
        };
        let batch = Batch {
            contract: c::REPORTING.into(),
            sender: vector.sender.clone(),
            authorized_batch_vector_ref: ExactRef {
                id: "vector".into(),
                sha256: c_hash(c::ReportingDomain::AuthorizedVector, &vector).unwrap(),
            },
        };
        let batch_ref = ExactRef {
            id: "batch".into(),
            sha256: c_hash(c::ReportingDomain::Batch, &batch).unwrap(),
        };
        let selected = SelectedBatchAuthority::provision(
            batch,
            vector,
            batch_ref,
            pins.clone(),
            &BatchApproval {
                workspace: workspace.clone(),
                pins: pins.clone(),
            },
        )
        .unwrap();
        let plan = team::Plan {
            authority_id: "controller".into(),
            run_id: "run".into(),
            workspace_binding: workspace,
            coordination_authority_id: "authority".into(),
            owner_ref: rf("owner"),
            batch_ref: selected.batch_ref.clone(),
            authorized_batch_vector_ref: selected.batch.authorized_batch_vector_ref.clone(),
            selection_authority_ref: rf("selection"),
            profile_ref: rf("profile"),
            report_selection_ref: rf("report"),
            roles: pins
                .iter()
                .enumerate()
                .map(|(i, p)| team::Role {
                    caller: p.role.caller.clone(),
                    purpose: if i < 2 {
                        team::Purpose::Contribute
                    } else if i == 2 {
                        team::Purpose::Compose
                    } else {
                        team::Purpose::Verify
                    },
                    ticket_ref: p.role.task_ref.clone(),
                    ticket_revision: p.ticket_revision,
                    scope_ref: p.scope_ref.clone(),
                    task_ref: p.role.task_ref.clone(),
                    source_basis_ref: p.role.source_constraints_ref.clone(),
                    store_binding_ref: profiles[i].data().store_binding_ref.clone(),
                    provider: team::Provider {
                        provider_id: "controlled".into(),
                        model_id: "inert".into(),
                        credential_ref: None,
                    },
                    execution_authority_ref: rf("execution"),
                    keys: team::RoleKeys {
                        reserve: format!("reserve-{i}"),
                        admit: format!("admit-{i}"),
                        cancel: format!("cancel-{i}"),
                    },
                })
                .collect(),
            limits: team::Limits {
                batch_ms: 240000,
                control_call_ms: 3000,
                admit_wait_ms: 75000,
                stop_wait_ms: 5000,
                start_wait_ms: 3000,
                max_parallel_contributors: 2,
                max_admissions: 4,
            },
        };
        let owner = root.path().join("owned-inventory-evidence");
        fs::create_dir(&owner).unwrap();
        let bundle = source.as_ref().map(|(b, _)| b.clone());
        let sources = Arc::new(AtomicUsize::new(0));
        let constructions = Arc::new(AtomicUsize::new(0));
        let seed = OriginalSeed {
            source: bundle.clone(),
            canonical_missing: false,
            policy_rejected: None,
            root: root.path().into(),
            owner,
            selection,
            batch: selected,
            profiles,
            sources: sources.clone(),
            constructions: constructions.clone(),
            only_bind: false,
            slot: if bundle.is_some() { 0 } else { 3 },
            protected_ids,
            foreign_origin: false,
            invalid_owner: None,
        };
        Prepared {
            root,
            inventory,
            seed,
            plan,
            source,
        }
    }
    fn lease(&mut self, panic_actor: bool) -> (k::Lease, Arc<k::Probe>) {
        let probe = Arc::new(k::Probe::default());
        let lease = if self.parent.target().profile().source().is_some() {
            k::spawn_source(
                self.seed.take().unwrap(),
                &self.parent,
                None,
                panic_actor,
                probe.clone(),
            )
        } else {
            k::spawn(
                self.seed.take().unwrap(),
                self.parent.target().clone(),
                panic_actor,
                probe.clone(),
            )
        }
        .unwrap();
        assert_eq!(self.constructions.load(Ordering::Acquire), 1);
        if self.parent.target().profile().source().is_none() {
            assert_eq!(self.sources.load(Ordering::Acquire), 0);
        }
        if panic_actor {
            while !probe.actor_panicked.load(Ordering::Acquire) {
                self.parent.target().unit().check().unwrap();
                std::thread::yield_now();
            }
        }
        (lease, probe)
    }
    fn k_bytes(&self) -> Vec<Vec<u8>> {
        let mut bytes: Vec<_> = (1..=4)
            .map(|r| fs::read(self.root.path().join(store::path(r))).unwrap())
            .collect();
        for name in ["catalog.json", "evidence.json"] {
            bytes.push(
                fs::read(self.root.path().join("owned-inventory-evidence").join(name)).unwrap(),
            );
        }
        let epoch = self
            .root
            .path()
            .join(crate::ledger::DIRECTORY)
            .join(&self.parent.target().workspace().epoch_id);
        for path in [
            self.root.path().join(crate::ledger::MARKER),
            epoch.join("manifest.json"),
            epoch.join("baseline.tasks.bytes"),
        ] {
            bytes.push(fs::read(path).unwrap());
        }
        let mut frames = fs::read_dir(epoch.join("frames"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        frames.sort();
        assert_eq!(frames.len(), 1);
        for frame in frames {
            bytes.push(fs::read(frame).unwrap());
        }
        bytes
    }
}

#[path = "linked_history_context_tests.rs"]
mod linked_history_context_tests;
#[path = "source_checkpoint_tests.rs"]
mod source_checkpoint_tests;
fn retired(probe: &k::Probe) {
    assert!(probe.retired.load(Ordering::Acquire));
    assert!(probe.joined.load(Ordering::Acquire));
    assert!(probe.released.load(Ordering::Acquire));
    assert!(!probe.early_release.load(Ordering::Acquire));
}
#[test]
fn local_checkpoint_actual_k4_t4_starting_verify1_retains_owner_future_and_stop() {
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    let before = f.k_bytes();
    let audit = f.parent.run(lease, t::Fault::None).unwrap().json();
    assert_eq!(audit["outcome"], "CommittedAndQualified");
    assert_eq!(audit["progress"]["ownership_syncs"], 3);
    assert_eq!(audit["progress"]["frame_file_syncs"], 2);
    assert_eq!(audit["progress"]["frame_dir_syncs"], 2);
    assert_eq!(audit["roster"]["k_files"], 6);
    assert_eq!(audit["roster"]["ledger_files"], 4);
    assert_eq!(audit["roster"]["protected_aliases"], 13);
    assert_eq!(audit["roster"]["t_file_pins"], 5);
    assert_eq!(audit["roster"]["t_directory_pins"], 2);
    assert!(audit["roster"]["k_bytes"].as_u64().unwrap() > 0);
    assert!(audit["roster"]["ledger_bytes"].as_u64().unwrap() > 0);
    assert_eq!(audit["actual_mutation_result"]["receipt"]["revision"], 3);
    let actual = f.parent.inspect().unwrap();
    assert_eq!(actual["frames"], 4);
    assert_eq!(actual["ownership_envelopes"], 7);
    let cp = &actual["checkpoint"];
    assert_eq!(cp["revision"], 3);
    assert_eq!(cp["phase"], "starting");
    assert!(cp["owner_ref"].is_null());
    assert_eq!(cp["stop_requested"], false);
    assert_eq!(
        cp["roles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["assignment_revision"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![0, 0, 0, 1]
    );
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
    assert!(actual["inventory"]["future_bytes"].as_u64().unwrap() > 0);
    assert_eq!(actual["inventory"]["future_frames"], 2);
    assert_eq!(actual["inventory"]["stop_bytes"], 2 * MIB);
    assert_eq!(actual["inventory"]["stop_frames"], 16);
    assert_eq!(before, f.k_bytes());
    assert_eq!(f.sources.load(Ordering::Acquire), 0);
    assert!(probe.consumed.load(Ordering::Acquire));
    assert!(probe.replay_rejected.load(Ordering::Acquire));
    retired(&probe);
}
#[test]
fn local_checkpoint_original_query_unit_purpose_and_origin_cannot_be_replaced() {
    for tamper in [
        k::Tamper::Query,
        k::Tamper::Unit,
        k::Tamper::Purpose,
        k::Tamper::Origin,
    ] {
        let mut f = Case::new();
        let (mut lease, probe) = f.lease(false);
        lease.tamper(tamper).unwrap();
        let audit = f.parent.run(lease, t::Fault::None).unwrap().json();
        assert_eq!(audit["outcome"], "RefusedBeforePublication");
        assert_eq!(audit["progress"]["publication_attempted"], false);
        assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
        assert!(!probe.consumed.load(Ordering::Acquire));
        retired(&probe);
    }
}
#[test]
fn local_checkpoint_unsupported_history_refuses_before_capsule_or_source_callbacks() {
    for only_bind in [true, false] {
        let mut f = Case::new();
        let mut seed = f.seed.take().unwrap();
        seed.only_bind = only_bind;
        if !only_bind {
            seed.slot = 2;
        } // Real pending Compose, not a fabricated Missing source.
        let probe = Arc::new(k::Probe::default());
        assert!(k::spawn(seed, f.parent.target().clone(), false, probe.clone()).is_err());
        assert!(!probe.granted.load(Ordering::Acquire));
        assert_eq!(f.constructions.load(Ordering::Acquire), 1);
        assert_eq!(f.sources.load(Ordering::Acquire), 0);
        assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
        let evidence =
            read_owned(&f.root.path().join("owned-inventory-evidence/evidence.json")).unwrap();
        assert_eq!(
            evidence["frames"].as_array().unwrap().len(),
            if only_bind { 2 } else { 4 }
        );
        assert!(
            evidence["frames"]
                .as_array()
                .unwrap()
                .iter()
                .all(|f| f["durable"] == true)
        );
    }
}
fn drift(at: t::Boundary, action: t::Action) -> Value {
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    let audit = f
        .parent
        .run(lease, t::Fault::Drift(at, action))
        .unwrap()
        .json();
    assert_eq!(audit["progress"]["fault_reached"], true);
    if action == t::Action::WriteAlias {
        let marker = File::open(f.root.path().join(crate::ledger::MARKER)).unwrap();
        let log = File::open(f._inventory.path().join("ownership.log")).unwrap();
        assert_eq!(identity(&marker).unwrap(), identity(&log).unwrap());
    }
    let expected = match at {
        t::Boundary::BeforeStage => "RefusedBeforePublication",
        t::Boundary::BeforeConfirm => "PublicationUncertain",
        t::Boundary::AfterOrdinary => "CommittedButUnqualified",
    };
    assert_eq!(audit["outcome"], expected);
    if at == t::Boundary::BeforeConfirm {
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
fn local_checkpoint_native_bytes_inode_and_namespace_drift_at_all_three_boundaries() {
    for at in [
        t::Boundary::BeforeStage,
        t::Boundary::BeforeConfirm,
        t::Boundary::AfterOrdinary,
    ] {
        for action in [
            t::Action::NativeBytes,
            t::Action::NativeInode,
            t::Action::NativeNamespace,
        ] {
            drift(at, action);
        }
    }
}
#[test]
fn local_checkpoint_original_witness_and_ledger_set_drift_is_not_rebaselined() {
    for at in [
        t::Boundary::BeforeStage,
        t::Boundary::BeforeConfirm,
        t::Boundary::AfterOrdinary,
    ] {
        for action in [
            t::Action::WitnessBytes,
            t::Action::LedgerBytes,
            t::Action::LedgerInode,
            t::Action::LedgerNamespace,
            t::Action::LedgerManifestBytes,
            t::Action::LedgerBaselineInode,
            t::Action::LedgerFrameBytes,
            t::Action::LedgerFrameInode,
        ] {
            drift(at, action);
        }
    }
}
#[test]
fn local_checkpoint_retired_domain_or_phase_cannot_qualify_publication() {
    for at in [t::Boundary::BeforeStage, t::Boundary::AfterOrdinary] {
        for action in [t::Action::DomainLoss, t::Action::RetirePhase] {
            drift(at, action);
        }
    }
}
#[test]
fn local_checkpoint_begin_advance_finish_and_frame_ack_failures_report_real_progress() {
    for fault in [
        t::IoFault::Begin,
        t::IoFault::Advance,
        t::IoFault::Finish,
        t::IoFault::StageFile,
        t::IoFault::StageDir,
        t::IoFault::ConfirmFile,
        t::IoFault::ConfirmDir,
    ] {
        let mut f = Case::new();
        let (lease, probe) = f.lease(false);
        let audit = f.parent.run(lease, t::Fault::Io(fault)).unwrap().json();
        assert_eq!(audit["outcome"], "PublicationUncertain");
        assert_eq!(audit["progress"]["fault_reached"], true);
        assert_eq!(audit["progress"]["ordinary_committed"], false);
        assert!(audit["actual_mutation_result"].is_null());
        if matches!(
            fault,
            t::IoFault::Advance
                | t::IoFault::Finish
                | t::IoFault::ConfirmFile
                | t::IoFault::ConfirmDir
        ) {
            assert_eq!(audit["progress"]["stage_acknowledged"], true);
        }
        retired(&probe);
    }
}
#[test]
fn local_checkpoint_finish_verified_then_ordinary_error_never_manufactures_committed() {
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    let audit = f
        .parent
        .run(lease, t::Fault::Io(t::IoFault::FinishVerified))
        .unwrap()
        .json();
    assert_eq!(audit["outcome"], "PublicationUncertain");
    assert_eq!(audit["progress"]["finish_verified"], true);
    assert_eq!(audit["progress"]["fault_reached"], true);
    assert_eq!(audit["progress"]["ordinary_committed"], false);
    assert!(audit["actual_mutation_result"].is_null());
    retired(&probe);
}
#[test]
fn local_checkpoint_late_k_refusal_preserves_actual_committed_without_poisoning_t_log() {
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    let audit = f
        .parent
        .run(
            lease,
            t::Fault::Drift(t::Boundary::AfterOrdinary, t::Action::RetirePhase),
        )
        .unwrap()
        .json();
    assert_eq!(audit["outcome"], "CommittedButUnqualified");
    assert_eq!(audit["actual_mutation_result"]["durability"], "committed");
    assert_eq!(f.parent.inspect().unwrap()["frames"], 4); // Actual same Journal, no cold repair/reopen.
    retired(&probe);
}
#[test]
fn local_checkpoint_shared_stop_at_stage_confirm_and_post_commit_preserves_truth() {
    for at in [
        t::Boundary::BeforeStage,
        t::Boundary::BeforeConfirm,
        t::Boundary::AfterOrdinary,
    ] {
        drift(at, t::Action::Stop);
    }
}
#[test]
fn local_checkpoint_actual_original_expiry_after_commit_has_no_renewal() {
    drift(t::Boundary::AfterOrdinary, t::Action::Expire);
}
#[test]
fn local_checkpoint_dropped_or_late_completion_cannot_release_as_qualified() {
    for fault in [t::Fault::DropCompletion, t::Fault::LateCompletion] {
        let mut f = Case::new();
        let (lease, probe) = f.lease(false);
        let audit = f.parent.run(lease, fault).unwrap().json();
        assert_eq!(audit["outcome"], "CommittedButUnqualified");
        assert_eq!(audit["progress"]["ordinary_committed"], true);
        assert_eq!(audit["progress"]["qualified_close"], true);
        assert_eq!(audit["progress"]["fault_reached"], true);
        assert!(!probe.consumed.load(Ordering::Acquire));
        retired(&probe);
    }
}
#[test]
fn local_checkpoint_actor_panic_after_grant_keeps_freezes_until_parent_retirement() {
    let mut f = Case::new();
    let (lease, probe) = f.lease(true);
    let audit = f.parent.run(lease, t::Fault::None).unwrap().json();
    assert!(probe.actor_panicked.load(Ordering::Acquire));
    assert_eq!(audit["outcome"], "RefusedBeforePublication");
    assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
    assert!(!probe.consumed.load(Ordering::Acquire));
    retired(&probe);
}
#[test]
fn local_checkpoint_parent_unwind_drops_guard_proof_and_capsule_before_actor_release() {
    for at in [
        t::Boundary::BeforeStage,
        t::Boundary::BeforeConfirm,
        t::Boundary::AfterOrdinary,
    ] {
        let mut f = Case::new();
        let (lease, probe) = f.lease(false);
        let audit = f
            .parent
            .run(lease, t::Fault::Drift(at, t::Action::Panic))
            .unwrap()
            .json();
        assert_eq!(audit["error"], "local_checkpoint_parent_panicked");
        assert_eq!(audit["progress"]["fault_reached"], true);
        let (outcome, frames) = match at {
            t::Boundary::BeforeStage => ("RefusedBeforePublication", 2),
            t::Boundary::BeforeConfirm => ("PublicationUncertain", 3),
            t::Boundary::AfterOrdinary => ("CommittedButUnqualified", 4),
        };
        assert_eq!(audit["outcome"], outcome);
        if at == t::Boundary::AfterOrdinary {
            assert_eq!(audit["progress"]["ordinary_committed"], true);
            assert_eq!(audit["actual_mutation_result"]["durability"], "committed");
        }
        assert_eq!(f.parent.inspect().unwrap()["frames"], frames);
        retired(&probe);
        assert!(!probe.consumed.load(Ordering::Acquire));
        drop(WorkspaceGuard::existing(f.root.path(), Duration::ZERO).unwrap());
    }
}
#[test]
fn local_checkpoint_direct_start_replay_is_preserved_and_does_not_remint_permit() {
    let mut f = Case::new();
    let replay = f.parent.direct_replay_start().unwrap();
    assert_eq!(replay["durability"], "committed");
    let (lease, probe) = f.lease(false);
    assert_eq!(
        f.parent.run(lease, t::Fault::None).unwrap().json()["outcome"],
        "CommittedAndQualified"
    );
    retired(&probe);
}
#[test]
fn local_checkpoint_timeout_parser_is_bounded_without_global_environment_mutation() {
    assert_eq!(t::timeout(None).unwrap(), Duration::from_secs(30));
    for valid in ["1", "30000", "120000"] {
        assert!(t::timeout(Some(valid)).is_ok());
    }
    for bad in ["0", "120001", "-1", "infinite", ""] {
        assert!(t::timeout(Some(bad)).is_err());
    }
}

#[test]
fn local_checkpoint_wrong_key_revision_plan_handle_and_prior_refuse_before_effects() {
    for binding in [
        t::BindingFault::Key,
        t::BindingFault::Revision,
        t::BindingFault::Plan,
        t::BindingFault::Handle,
        t::BindingFault::Prior,
    ] {
        let mut f = Case::new();
        let (lease, probe) = f.lease(false);
        let audit = f
            .parent
            .run(lease, t::Fault::Binding(binding))
            .unwrap()
            .json();
        assert_eq!(audit["outcome"], "RefusedBeforePublication");
        assert_eq!(
            audit["progress"]["fault_reached"], true,
            "must reach the actual guarded fresh seal site"
        );
        assert_eq!(audit["progress"]["publication_attempted"], false);
        assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
        retired(&probe);
    }
}

#[test]
fn local_checkpoint_fresh_route_rejects_actual_existing_key_before_direct_replay() {
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    let audit = f.parent.run(lease, t::Fault::ExistingKey).unwrap().json();
    assert_eq!(audit["outcome"], "RefusedBeforePublication");
    assert_eq!(audit["error"], "local_checkpoint_fresh_only");
    assert_eq!(audit["progress"]["publication_attempted"], false);
    assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
    assert_eq!(
        f.parent.direct_replay_start().unwrap()["durability"],
        "committed"
    );
    retired(&probe);
}

#[test]
fn local_checkpoint_actual_t_ownership_log_alias_to_ledger_is_rejected_before_write() {
    let audit = drift(t::Boundary::BeforeStage, t::Action::WriteAlias);
    assert_eq!(audit["progress"]["publication_attempted"], false);
}

#[test]
fn local_checkpoint_direct_pending_confirmation_recovery_remains_a_separate_route() {
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    let audit = f
        .parent
        .run(
            lease,
            t::Fault::Drift(t::Boundary::BeforeConfirm, t::Action::RetirePhase),
        )
        .unwrap()
        .json();
    assert_eq!(audit["outcome"], "PublicationUncertain");
    assert_eq!(audit["progress"]["stage_acknowledged"], true);
    assert_eq!(audit["progress"]["fault_reached"], true);
    assert_eq!(f.parent.inspect().unwrap()["frames"], 3);
    // Explicit legacy regression ONLY. The qualified operation never retries,
    // adopts recovery, refunds, or turns this later Direct result into its own.
    assert_eq!(
        f.parent.direct_recover_checkpoint().unwrap()["durability"],
        "committed"
    );
    assert_eq!(f.parent.inspect().unwrap()["frames"], 4);
    assert!(!probe.consumed.load(Ordering::Acquire));
    retired(&probe);
}

#[test]
fn local_checkpoint_capsule_is_not_authority_for_another_original_parent_journal() {
    let mut first = Case::new();
    let second = Case::new();
    let (lease, probe) = first.lease(false);
    let audit = second.parent.run(lease, t::Fault::None).unwrap().json();
    assert_eq!(audit["outcome"], "RefusedBeforePublication");
    assert_eq!(audit["error"], "local_checkpoint_target");
    assert_eq!(audit["progress"]["publication_attempted"], false);
    assert_eq!(first.parent.inspect().unwrap()["frames"], 2);
    assert_eq!(second.parent.inspect().unwrap()["frames"], 2);
    assert_eq!(second.constructions.load(Ordering::Acquire), 0);
    retired(&probe);
}

#[test]
fn local_checkpoint_owned_seed_and_observations_are_send_but_not_wire_grants() {
    fn send<T: Send>() {}
    send::<OriginalSeed>();
    k::type_properties();
}

#[test]
fn local_checkpoint_outer_parent_unwind_uses_owned_lease_retirement_and_join() {
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _owned_lease = lease;
            panic!("controlled outer parent unwind with unused live capsule");
        }))
        .is_err()
    );
    retired(&probe);
    assert!(!probe.consumed.load(Ordering::Acquire));
    assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
}

#[test]
fn local_checkpoint_factory_rejects_foreign_target_before_any_allocator_construction() {
    let mut first = Case::new();
    let second = Case::new();
    let probe = Arc::new(k::Probe::default());
    let error = k::spawn(
        first.seed.take().unwrap(),
        second.parent.target().clone(),
        false,
        probe.clone(),
    )
    .err()
    .unwrap();
    assert_eq!(error.code(), "local_checkpoint_seed_target");
    assert_eq!(first.constructions.load(Ordering::Acquire), 0);
    assert!(!probe.granted.load(Ordering::Acquire));
    assert!(!first.root.path().join(store::path(1)).exists());
    assert_eq!(first.parent.inspect().unwrap()["frames"], 2);
    assert_eq!(second.parent.inspect().unwrap()["frames"], 2);
}

#[test]
fn local_checkpoint_factory_rejects_retired_original_selection_before_budget_or_grant() {
    let mut f = Case::new();
    let seed = f.seed.take().unwrap();
    let original = seed.selection.selected_path().to_owned();
    fs::rename(&original, original.with_extension("retired")).unwrap();
    let probe = Arc::new(k::Probe::default());
    assert!(k::spawn(seed, f.parent.target().clone(), false, probe.clone()).is_err());
    assert_eq!(f.constructions.load(Ordering::Acquire), 0);
    assert!(!probe.granted.load(Ordering::Acquire));
    assert!(!f.root.path().join(store::path(1)).exists());
    assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
}

#[test]
fn local_checkpoint_factory_actual_foreign_allocator_is_not_matching_inventory_authority() {
    let mut f = Case::new();
    let mut seed = f.seed.take().unwrap();
    seed.foreign_origin = true;
    let probe = Arc::new(k::Probe::default());
    let error = k::spawn(seed, f.parent.target().clone(), false, probe.clone())
        .err()
        .unwrap();
    assert_eq!(error.code(), "local_checkpoint_actual_allocator");
    assert_eq!(
        f.constructions.load(Ordering::Acquire),
        2,
        "one original plus the deliberate foreign-origin negative"
    );
    assert!(!probe.granted.load(Ordering::Acquire));
    assert!(
        f.root.path().join(store::path(4)).is_file(),
        "must reach actual committed K4 before rejecting the foreign allocator"
    );
    assert_eq!(f.sources.load(Ordering::Acquire), 0);
    assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
}

#[test]
fn local_checkpoint_owner_records_are_bounded_regular_original_pins_before_grant() {
    use crate::coordination::native::historical_read_context::{PinnedFile, ReplaceSelection};
    for catalog in [true, false] {
        for kind in [
            InvalidOwnerInput::Oversize,
            InvalidOwnerInput::Directory,
            InvalidOwnerInput::Symlink,
        ] {
            let mut f = Case::new();
            let mut seed = f.seed.take().unwrap();
            seed.invalid_owner = Some((catalog, kind));
            let path = seed.owner.join(if catalog {
                "catalog.json"
            } else {
                "evidence.json"
            });
            let backup = path.with_extension("original");
            let probe = Arc::new(k::Probe::default());
            let error = k::spawn(seed, f.parent.target().clone(), false, probe.clone())
                .err()
                .unwrap();
            assert_eq!(error.code(), "local_checkpoint_owner_record");
            assert!(
                probe.owner_capture_started.load(Ordering::Acquire),
                "must reach bounded first owner capture after freeze"
            );
            assert!(!probe.owner_records_captured.load(Ordering::Acquire));
            assert!(!probe.projection_started.load(Ordering::Acquire));
            assert!(!probe.granted.load(Ordering::Acquire));
            assert_eq!(f.constructions.load(Ordering::Acquire), 1);
            assert_eq!(f.sources.load(Ordering::Acquire), 0);
            assert!(
                f.root.path().join(store::path(4)).is_file(),
                "genuine K4 setup must finish before this injection"
            );
            let invalid = fs::symlink_metadata(&path).unwrap();
            match kind {
                InvalidOwnerInput::Oversize => {
                    assert!(invalid.is_file());
                    assert_eq!(invalid.len(), k::OWNER_RECORD_LIMIT as u64 + 1);
                }
                InvalidOwnerInput::Directory => assert!(invalid.is_dir()),
                InvalidOwnerInput::Symlink => assert!(invalid.file_type().is_symlink()),
            }
            // Spawn joined the actor before returning this error. Remove only
            // this owned replacement and restore its original. TempDir also
            // tears down the complete subcase on assertion failure/unwind.
            if invalid.is_dir() {
                fs::remove_dir(&path).unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
            fs::rename(&backup, &path).unwrap();
            assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
        }
    }

    // Equal JSON in a newly opened inode must not replace FIRST owner custody.
    let mut f = Case::new();
    let (lease, probe) = f.lease(false);
    let owner = f.parent.target().k_owner();
    let catalog_path = owner.join("catalog.json");
    let catalog_pin =
        PinnedFile::capture_limited(catalog_path.clone(), None, k::OWNER_RECORD_LIMIT).unwrap();
    let evidence_pin =
        PinnedFile::capture_limited(owner.join("evidence.json"), None, k::OWNER_RECORD_LIMIT)
            .unwrap();
    let catalog = catalog_pin.json().unwrap();
    let evidence = evidence_pin.json().unwrap();
    let original = catalog_pin.identity().unwrap();
    let replacement = encode(&catalog).unwrap();
    assert!(replacement.len() <= k::OWNER_RECORD_LIMIT);
    let backup = catalog_path.with_extension("original");
    fs::rename(&catalog_path, &backup).unwrap();
    fs::write(&catalog_path, &replacement).unwrap();
    let changed = fs::metadata(&catalog_path).unwrap();
    assert_ne!(original, (changed.dev(), changed.ino()));
    let error = ReplaceSelection::capture_pinned(
        f.root.path(),
        owner,
        catalog,
        evidence,
        [catalog_pin, evidence_pin],
    )
    .err()
    .unwrap();
    assert_eq!(error.code(), "c1_selected_file_drift");
    drop(lease);
    retired(&probe);
    fs::remove_file(&catalog_path).unwrap();
    fs::rename(backup, catalog_path).unwrap();
    assert_eq!(f.parent.inspect().unwrap()["frames"], 2);
}
