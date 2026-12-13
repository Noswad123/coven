//! Controlled host ownership witnesses, outside K and never a production format.
//! Reopen reads these independently persisted records, not an old engine/budget.
use super::*;
use serde_json::Value;
use std::{cell::RefCell, io::Write};
#[cfg(target_os = "linux")]
#[path = "host_bootstrap_anchor.rs"]
mod host_bootstrap_anchor;
#[cfg(target_os = "linux")]
#[path = "host_pair_protocol.rs"]
mod host_pair_protocol;
mod imports;
#[path = "witness_backend.rs"]
mod witness_backend;
pub(crate) use witness_backend::selected_name as controlled_witness_backend;

#[path = "reporting_support.rs"]
mod reporting_support;
pub(crate) use reporting_support::{
    ReportingClock, with_reporting_fixture, with_reporting_temporal_fixture,
};

fn write_owned(path: &Path, v: &Value) {
    if path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.starts_with("runtime-") && s.ends_with(".json"))
    {
        imports::validate_runtime_publication(v).unwrap();
    }
    let raw = encode(v).unwrap();
    let temp = path.with_extension("writing");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .unwrap();
    file.write_all(&raw).unwrap();
    file.sync_all().unwrap();
    drop(file);
    fs::rename(temp, path).unwrap();
    crate::platform::sync_directory(path.parent().unwrap()).unwrap();
}
fn read_owned(path: &Path) -> crate::Result<Value> {
    crate::native_delivery::parse_json(&crate::read_fs::read_regular(path, MIB)?)
}
fn witness_error(error: crate::Error) -> std::io::Error {
    std::io::Error::other(error.code())
}
fn stamp(path: &Path) -> Value {
    crate::read_fs::observed::metadata(path, &fs::symlink_metadata(path).unwrap()).unwrap();
    json!(identity(&File::open(path).unwrap()).unwrap())
}
fn counts(a: BudgetInventory) -> Value {
    json!({"retained":a.retained,"reserved":a.reserved,"temps":a.temps,
    "frames":a.frames,"reserved_frames":a.reserved_frames,"selected":a.selected})
}
fn read_counts(v: &Value) -> BudgetInventory {
    BudgetInventory {
        retained: v["retained"].as_u64().unwrap() as usize,
        reserved: v["reserved"].as_u64().unwrap() as usize,
        temps: v["temps"].as_u64().unwrap() as usize,
        frames: v["frames"].as_u64().unwrap() as usize,
        reserved_frames: v["reserved_frames"].as_u64().unwrap() as usize,
        selected: (
            v["selected"][0].as_u64().unwrap() as usize,
            v["selected"][1].as_u64().unwrap() as usize,
        ),
    }
}
fn leaf(root: &Path, path: &Path, bytes: &[u8]) -> Value {
    json!({"relative":path.strip_prefix(root).unwrap().to_str().unwrap(),"identity":stamp(path),
        "bytes":bytes.len(),"sha256":codec::bytes_hash(bytes)})
}
fn check_leaf(root: &Path, v: &Value) -> crate::Result<Vec<u8>> {
    let rel = Path::new(v["relative"].as_str().ok_or(crate::Error("owner_path"))?);
    let path = crate::read_fs::managed(root, rel, false)?;
    require(
        json!(identity(&File::open(&path)?)?) == v["identity"],
        "owner_identity_changed",
    )?;
    let bytes = crate::read_fs::read_regular(&path, MIB)?;
    require(
        bytes.len() as u64 == v["bytes"] && codec::bytes_hash(&bytes) == v["sha256"],
        "owner_bytes_changed",
    )?;
    Ok(bytes)
}
#[derive(Clone)]
struct DiskInventory {
    root: PathBuf,
    directory: PathBuf,
    backend: Rc<witness_backend::Backend>,
}
impl DiskInventory {
    fn restore(root: &Path, directory: &Path) -> crate::Result<Self> {
        let catalog = read_owned(&directory.join("catalog.json"))?;
        Ok(Self {
            root: root.into(),
            directory: directory.into(),
            backend: witness_backend::Backend::restore(root, directory, &catalog)?,
        })
    }
    fn catalog(&self) -> crate::Result<Value> {
        read_owned(&self.directory.join("catalog.json"))
    }
    fn evidence(&self) -> crate::Result<Value> {
        self.backend
            .evidence(&self.root, &self.directory, &self.catalog()?)
    }
    fn save(&self, v: &Value) {
        self.save_checked(v).unwrap()
    }
    fn save_checked(&self, v: &Value) -> crate::Result<()> {
        self.backend
            .save(&self.root, &self.directory, &self.catalog()?, v)
    }
    fn verify(&self, r: &InventoryRequirement<'_>, a: BudgetInventory) -> crate::Result<Vec<u64>> {
        let catalog = self.catalog()?;
        let evidence = self.evidence()?;
        if crate::read_fs::observed::settlement_active() {
            let mut directories: std::collections::BTreeMap<PathBuf, Vec<std::ffi::OsString>> =
                std::collections::BTreeMap::new();
            let selections = catalog["raw_selections"]
                .as_array()
                .map(|a| a.iter().collect::<Vec<_>>())
                .unwrap_or_else(|| {
                    if catalog["raw_selection"].is_null() {
                        vec![]
                    } else {
                        vec![&catalog["raw_selection"]]
                    }
                });
            for selection in selections {
                let directory = self.root.join(
                    selection["directory"]
                        .as_str()
                        .ok_or(crate::Error("owner_raw_directory"))?,
                );
                let names = directories.entry(directory).or_default();
                let published = evidence["raw_publications"]
                    .as_array()
                    .is_some_and(|items| {
                        items
                            .iter()
                            .any(|item| item["leaf"]["relative"] == selection["leaf"])
                    })
                    || evidence["raw_publication"]["leaf"]["relative"] == selection["leaf"];
                if published {
                    names.push(
                        Path::new(selection["leaf"].as_str().unwrap())
                            .file_name()
                            .unwrap()
                            .into(),
                    );
                }
            }
            for artifact in catalog["artifacts"]
                .as_array()
                .ok_or(crate::Error("owner_artifacts"))?
            {
                let leaf = self.root.join(
                    artifact["relative"]
                        .as_str()
                        .ok_or(crate::Error("owner_path"))?,
                );
                directories
                    .entry(leaf.parent().unwrap().into())
                    .or_default()
                    .push(leaf.file_name().unwrap().into());
            }
            for (directory, mut expected) in directories {
                expected.sort();
                let mut names = fs::read_dir(&directory)?
                    .take(257)
                    .map(|entry| entry.map(|entry| entry.file_name()))
                    .collect::<std::io::Result<Vec<_>>>()?;
                names.sort();
                require(names == expected, "owner_settlement_raw_namespace")?;
                crate::read_fs::observed::namespace(&directory, Some(&names))?;
            }
        }
        require(
            r.root == self.root
                && catalog["root_identity"] == json!(r.root_identity)
                && catalog["workspace"] == json!(r.workspace)
                && catalog["authority_id"] == r.authority_id
                && evidence["catalog_sha256"] == codec::bytes_hash(&encode(&catalog)?)
                && evidence["budget"] == counts(a),
            "owner_binding_or_inventory_changed",
        )?;
        // The catalog is an independently selected, immutable owner inventory.
        // Omitting a known artifact from the mutable checkpoint cannot hide it.
        require(
            evidence["artifacts"] == catalog["artifacts"],
            "owner_artifact_omitted",
        )?;
        let artifacts = catalog["artifacts"]
            .as_array()
            .ok_or(crate::Error("owner_artifacts"))?;
        for artifact in artifacts {
            check_leaf(&self.root, artifact)?;
        }
        let (raw_bytes, raw_count, raw_selected_bytes) =
            imports::verify_raw(self, &catalog, &evidence)?;
        let frames = evidence["frames"]
            .as_array()
            .ok_or(crate::Error("owner_frames"))?;
        let mut tip = None;
        let mut frame_bytes = 0;
        let mut uncertain_bytes = 0;
        let mut unsettled = vec![];
        for (i, owned) in frames.iter().enumerate() {
            let raw = check_leaf(&self.root, &owned["leaf"])?;
            let f: Frame = decode(&raw)?;
            require(
                f.revision == i as u64 + 1 && f.previous_ref == tip,
                "owner_causal_gap",
            )?;
            tip = Some(reference(Domain::Frame, &f)?);
            frame_bytes += raw.len();
            if owned["durable"] != true {
                unsettled.push(f.revision);
                uncertain_bytes += raw.len();
            }
        }
        require(
            tip.as_ref() == r.history_tip
                && frames.len() == r.journal_frames
                && frame_bytes == r.journal_bytes
                && evidence["tip"] == json!(tip),
            "owner_history_tip_changed",
        )?;
        // This persists even when the temp was positively cleaned: a failed write
        // is not proof that no final entry/effect could have existed.
        require(
            evidence["unpublished_holds"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "owner_unpublished_unresolved",
        )?;
        let temps = evidence["temps"]
            .as_array()
            .ok_or(crate::Error("owner_temps"))?;
        let mut temp_charge = 0;
        for temp in temps {
            let path = crate::read_fs::managed(
                &self.root,
                Path::new(temp["relative"].as_str().unwrap()),
                false,
            )?;
            require(
                json!(identity(&File::open(&path)?)?) == temp["identity"]
                    && fs::metadata(path)?.len() <= temp["charge"].as_u64().unwrap(),
                "owner_temp_changed",
            )?;
            temp_charge += temp["charge"].as_u64().unwrap() as usize;
        }
        let artifact_bytes: usize = artifacts
            .iter()
            .map(|a| a["bytes"].as_u64().unwrap() as usize)
            .sum();
        let expected = BudgetInventory {
            retained: frame_bytes - uncertain_bytes + temp_charge + artifact_bytes + raw_bytes,
            reserved: r.reserved_bytes_floor + uncertain_bytes - raw_bytes,
            temps: temps.len(),
            frames: r.journal_frames + r.reserved_frames_floor,
            reserved_frames: r.reserved_frames_floor + unsettled.len(),
            selected: (
                artifacts.len() + raw_count,
                artifact_bytes + raw_selected_bytes,
            ),
        };
        require(
            a == expected && temps.len() >= r.inert_temps && temp_charge >= r.inert_temp_bytes,
            "owner_charge_mismatch",
        )?;
        Ok(unsettled)
    }
}
impl InventoryHost for DiskInventory {
    fn validate_settlement(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        require(
            crate::read_fs::observed::active(),
            "owner_settlement_capture_absent",
        )?;
        self.backend.settlement_namespace(&self.directory)?;
        self.verify(r, a)
    }
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        a: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.verify(r, a)
    }
}

/// An independent controlled transport witness. It records selected temp inode,
/// intended exact bytes BEFORE publication, explicit owned link publication, and
/// actual file/directory sync results. It never derives ownership by scanning K.
struct OwnedIo<'a, T> {
    disk: &'a DiskInventory,
    inner: &'a T,
    active: RefCell<Option<Value>>,
}
impl<T: EvidenceIo> EvidenceIo for OwnedIo<'_, T> {
    fn temporary(&self, parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        let t = self.inner.temporary(parent)?;
        let mut e = self.disk.evidence().map_err(witness_error)?;
        e["temps"].as_array_mut().unwrap().push(json!({"relative":t.path().strip_prefix(&self.disk.root).unwrap().to_str().unwrap(),"identity":stamp(t.path()),"charge":0}));
        self.disk.save_checked(&e).map_err(witness_error)?;
        Ok(t)
    }
    fn write(&self, f: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        let id = json!(identity(f).unwrap());
        let frame: Option<Frame> = decode(bytes).ok();
        let mut e = self.disk.evidence().map_err(witness_error)?;
        e["temps"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|t| t["identity"] == id)
            .unwrap()["charge"] = json!(bytes.len());
        e["unpublished_holds"]
            .as_array_mut()
            .unwrap()
            .push(json!({"frame":frame,"identity":id,"bytes":bytes.len(),"sha256":codec::bytes_hash(bytes)}));
        self.disk.save_checked(&e).map_err(witness_error)?;
        self.inner.write(f, bytes)
    }
    fn sync_file(&self, f: &File) -> std::io::Result<()> {
        let result = self.disk.backend.k_sync(false, || self.inner.sync_file(f));
        *self.active.borrow_mut() = if result.is_ok() {
            Some(json!(identity(f).unwrap()))
        } else {
            None
        };
        result
    }
    fn link(&self, a: &Path, b: &Path) -> std::io::Result<()> {
        let existed = b.exists();
        let result = self.inner.link(a, b);
        // An error-after-link is still our own publication only if this exact
        // previously selected temp inode was newly linked by the controlled I/O.
        if !existed && b.exists() && stamp(a) == stamp(b) {
            let mut e = self.disk.evidence().map_err(witness_error)?;
            let id = stamp(a);
            let i = e["unpublished_holds"]
                .as_array()
                .unwrap()
                .iter()
                .position(|v| v["identity"] == id)
                .unwrap();
            let intent = e["unpublished_holds"].as_array_mut().unwrap().remove(i);
            if intent["frame"].is_null() {
                let catalog = self.disk.catalog().unwrap();
                let selected = if let Some(selections) = catalog["raw_selections"].as_array() {
                    selections
                        .iter()
                        .find(|s| {
                            s["leaf"].as_str() == b.strip_prefix(&self.disk.root).unwrap().to_str()
                        })
                        .unwrap()
                } else {
                    &catalog["raw_selection"]
                };
                let bytes = fs::read(b).unwrap();
                assert_eq!(
                    b.strip_prefix(&self.disk.root).unwrap().to_str().unwrap(),
                    selected["leaf"]
                );
                assert_eq!(intent["bytes"], selected["bytes"]);
                assert_eq!(intent["sha256"], selected["reference"]["sha256"]);
                assert_eq!(stamp(b.parent().unwrap()), selected["directory_identity"]);
                let publication = json!({"leaf":leaf(&self.disk.root,b,&bytes),"durable":false});
                if let Some(publications) = e["raw_publications"].as_array_mut() {
                    publications.push(publication);
                } else {
                    e["raw_publication"] = publication;
                }
            } else {
                let frame: Frame = serde_json::from_value(intent["frame"].clone()).unwrap();
                let bytes = encode(&frame).unwrap();
                e["frames"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"leaf":leaf(&self.disk.root,b,&bytes),"durable":false}));
                e["tip"] = json!(reference(Domain::Frame, &frame).unwrap());
            }
            self.disk.save_checked(&e).map_err(witness_error)?;
        }
        result
    }
    fn sync_dir(&self, p: &Path) -> std::io::Result<()> {
        let result = self.disk.backend.k_sync(true, || self.inner.sync_dir(p));
        if result.is_ok()
            && let Some(id) = self.active.borrow().as_ref()
        {
            let mut e = self.disk.evidence().map_err(witness_error)?;
            let mut matched = false;
            let mut changed = false;
            let mut mark_durable = |publication: &mut Value| {
                if publication["leaf"]["identity"] == *id {
                    matched = true;
                    if publication["durable"].as_bool() != Some(true) {
                        publication["durable"] = json!(true);
                        changed = true;
                    }
                }
            };
            for frame in e["frames"].as_array_mut().unwrap() {
                mark_durable(frame);
            }
            if let Some(publication) = e.get_mut("raw_publication") {
                mark_durable(publication);
            }
            if let Some(publications) = e.get_mut("raw_publications").and_then(Value::as_array_mut)
            {
                for publication in publications {
                    mark_durable(publication);
                }
            }
            // Only this already-witnessed durable fact is redundant. Absence,
            // unknown flags and every actual state transition still save.
            if matched && !changed {
                self.disk.backend.redundant_matched_durable_save_skipped();
            } else {
                // Retained boundaries keep the prior snapshot shape as well.
                e.as_object_mut()
                    .unwrap()
                    .entry("raw_publications")
                    .or_insert(Value::Null);
                self.disk.save_checked(&e).map_err(witness_error)?;
            }
        }
        result
    }
    fn cleanup(&self, t: tempfile::NamedTempFile) -> std::io::Result<()> {
        let id = stamp(t.path());
        let result = self.inner.cleanup(t);
        if result.is_ok() {
            let mut e = self.disk.evidence().map_err(witness_error)?;
            e["temps"]
                .as_array_mut()
                .unwrap()
                .retain(|v| v["identity"] != id);
            self.disk.save_checked(&e).map_err(witness_error)?;
        }
        result
    }
}

struct DurableFixture {
    f: Fixture,
    disk: DiskInventory,
}
impl DurableFixture {
    fn new(artifact: bool) -> Self {
        let _ = controlled_witness_backend().unwrap();
        Self::new_with_mode(artifact, None)
    }
    fn new_with_mode(artifact: bool, mode: Option<witness_backend::Mode>) -> Self {
        Self::from_fixture(Fixture::new(), artifact, mode)
    }
    fn from_fixture(mut f: Fixture, artifact: bool, mode: Option<witness_backend::Mode>) -> Self {
        let directory = f.dir.path().join("owned-inventory-evidence");
        fs::create_dir(&directory).unwrap();
        let guard = WorkspaceGuard::existing(f.dir.path(), Duration::ZERO).unwrap();
        let mut artifacts = vec![];
        if artifact {
            use native_sources::artifacts::{ArtifactStore, SelectedRaw};
            storage::prepare_directory(&guard, Path::new("state/coordination-native-v1")).unwrap();
            let body = b"owned generic artifact; not native evidence";
            let mut store = ArtifactStore::provision_guarded(
                &guard,
                f.engine.caller().workspace.clone(),
                "inventory-proof",
                vec![SelectedRaw {
                    reference: rf(std::str::from_utf8(body).unwrap()),
                    bytes: body.len(),
                }],
                f.budget.clone(),
                f.selected_domain.pin().unwrap(),
            )
            .unwrap();
            let (raw, delivery) = store.materialize(&guard, 0, body).unwrap();
            assert_eq!(delivery, storage::Delivery::Committed);
            artifacts.push(leaf(
                f.dir.path(),
                &f.dir.path().join(raw.relative_path()),
                body,
            ));
        }
        let caller = f.engine.caller();
        let batches:Vec<_>=caller.batches.iter().map(|b|json!({"batch":b.batch,"vector":b.vector,"batch_ref":b.batch_ref,
            "pins":b.pins.iter().map(|p|json!({"owner_ref":p.owner_ref,"ticket_revision":p.ticket_revision,"scope_ref":p.scope_ref,"profile_ref":p.profile_ref})).collect::<Vec<_>>()})).collect();
        let mut catalog = json!({"root_identity":caller.root_identity,"workspace":caller.workspace,"authority_id":caller.authority,"batches":batches,"artifacts":artifacts});
        let backend = match mode {
            Some(mode) => {
                witness_backend::Backend::enroll_mode(f.dir.path(), &directory, &mut catalog, mode)
            }
            None => witness_backend::Backend::enroll(f.dir.path(), &directory, &mut catalog),
        }
        .unwrap();
        let disk = DiskInventory {
            root: f.dir.path().into(),
            directory,
            backend,
        };
        write_owned(&disk.directory.join("catalog.json"), &catalog);
        disk.save(&json!({"catalog_sha256":codec::bytes_hash(&encode(&catalog).unwrap()),"tip":null,"frames":[],"temps":[],
            "artifacts":artifacts,"unpublished_holds":[],"budget":counts(f.budget.inventory(&guard).unwrap())}));
        drop(guard);
        let mut caller = f.engine.into_caller();
        caller.inventory.replace_inner(Box::new(disk.clone()));
        f.engine = NativeCoordination::provision(caller);
        Self { f, disk }
    }
    fn apply_with(&mut self, r: &Request, io: &impl EvidenceIo) -> NativeResult<MutationReport> {
        let owned = OwnedIo {
            disk: &self.disk,
            inner: io,
            active: RefCell::new(None),
        };
        let result = self.f.engine.apply_with(&encode(r).unwrap(), &owned);
        let mut e = self
            .disk
            .evidence()
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        e["budget"] = counts(self.f.usage());
        self.disk
            .save_checked(&e)
            .map_err(|_| Error::new(Reason::StorageUncertain))?;
        result
    }
    fn apply(&mut self, r: &Request) -> MutationReport {
        self.apply_with(r, &storage::SystemEvidenceIo).unwrap()
    }
    fn initialize(&mut self) {
        let r = self.f.bind("bind", 0, 10);
        self.apply(&r);
    }
    fn reopen(self) -> Self {
        let Self { f, disk } = self;
        // Drop old engine, host, profile, lease and budget state. The independently
        // selected immutable domain owner is retained explicitly; root-local
        // inventory restoration cannot reconstruct its raw-store issuer.
        let Fixture {
            selected_domain,
            dir,
            engine,
            budget,
            ..
        } = f;
        drop(engine);
        drop(budget);
        let disk = DiskInventory::restore(&disk.root, &disk.directory).unwrap();
        let catalog = disk.catalog().unwrap();
        let evidence = disk.evidence().unwrap();
        let guard = WorkspaceGuard::existing(dir.path(), Duration::ZERO).unwrap();
        let budget =
            ArtifactBudget::provision_inventory(&guard, read_counts(&evidence["budget"])).unwrap();
        let batches: Vec<_> = catalog["batches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                let vector: AuthorizedVector = serde_json::from_value(b["vector"].clone()).unwrap();
                let pins: Vec<_> = vector
                    .roles
                    .iter()
                    .zip(b["pins"].as_array().unwrap())
                    .map(|(role, p)| RolePin {
                        role: role.clone(),
                        owner_ref: serde_json::from_value(p["owner_ref"].clone()).unwrap(),
                        ticket_revision: p["ticket_revision"].as_u64().unwrap(),
                        scope_ref: serde_json::from_value(p["scope_ref"].clone()).unwrap(),
                        profile_ref: serde_json::from_value(p["profile_ref"].clone()).unwrap(),
                    })
                    .collect();
                SelectedBatchAuthority::provision(
                    serde_json::from_value(b["batch"].clone()).unwrap(),
                    vector,
                    serde_json::from_value(b["batch_ref"].clone()).unwrap(),
                    pins.try_into().unwrap(),
                    &Approval,
                )
                .unwrap()
            })
            .collect();
        let batch = batches[0].clone();
        let pins = batch.pins.clone();
        let authorized = Rc::new(Cell::new(true));
        let choice = Rc::new(ProfileChoice::default());
        let host = Host {
            profiles: vec![],
            sources: vec![],
            authorized: authorized.clone(),
            twin: None,
            choice: choice.clone(),
        };
        let caller = TrustedCoordinationCaller::provision(
            &guard,
            selected_domain.member().unwrap(),
            "authority".into(),
            serde_json::from_value(catalog["workspace"].clone()).unwrap(),
            batches,
            Box::new(host),
            Box::new(disk.clone()),
            budget.clone(),
        )
        .unwrap();
        drop(guard);
        let f = Fixture {
            selected_domain,
            dir,
            engine: NativeCoordination::provision(caller),
            pins,
            batch,
            budget,
            authorized,
            choice,
            complete: Rc::new(Cell::new(false)),
            calls: Arc::new(AtomicUsize::new(0)),
            approved: Arc::new(AtomicBool::new(false)),
            twin_calls: Arc::new(AtomicUsize::new(0)),
        };
        Self { f, disk }
    }
}

#[test]
fn independent_durable_owner_reopens_pending_stage_and_keeps_artifact_and_reservations() {
    let mut d = DurableFixture::new(true);
    let r = d.f.bind("bind", 0, 10);
    let original = d
        .apply_with(
            &r,
            &SyncFault {
                at: 3,
                count: Cell::new(0),
            },
        )
        .unwrap();
    let mut d = d.reopen();
    let before = snapshot(d.f.dir.path());
    let counts = d.f.usage();
    assert_eq!(d.f.progress().attempts[0].publication, Publication::Pending);
    assert_eq!(snapshot(d.f.dir.path()), before);
    assert_eq!(d.f.usage(), counts);
    let other = d.f.bind("other", 1, 10);
    assert_eq!(
        d.apply_with(&other, &storage::SystemEvidenceIo)
            .unwrap_err()
            .reason,
        Reason::StorageUncertain
    );
    assert_eq!(d.apply(&r).receipt, original.receipt);
    assert_eq!(d.f.usage().reserved, 8 * MIB);
    assert_eq!(d.f.usage().selected.0, 1);
}

#[test]
fn independent_durable_owner_keeps_uncertain_confirm_and_linked_orphan_across_restart() {
    for orphan in [false, true] {
        let mut d = DurableFixture::new(false);
        let r = d.f.bind("bind", 0, 10);
        if orphan {
            assert!(
                d.apply_with(
                    &r,
                    &Fault {
                        stage: 4,
                        cleanup_fail: true,
                        create_count: Cell::new(0)
                    }
                )
                .is_err()
            );
        } else {
            assert_eq!(
                d.apply_with(
                    &r,
                    &SyncFault {
                        at: 4,
                        count: Cell::new(0)
                    }
                )
                .unwrap()
                .durability,
                Durability::DurabilityUncertain
            );
        }
        let mut d = d.reopen();
        let before = snapshot(d.f.dir.path());
        let usage = d.f.usage();
        assert_eq!(d.f.progress().attempts[0].publication, Publication::Pending);
        assert_eq!(snapshot(d.f.dir.path()), before);
        assert_eq!(d.f.usage(), usage);
        assert_eq!(d.apply(&r).durability, Durability::Committed);
        assert_eq!(d.f.usage().temps, usize::from(orphan));
        assert_eq!(d.f.usage().reserved, 8 * MIB);
    }
}

#[test]
fn independent_owner_refuses_whole_pair_truncation_changed_tip_and_omitted_artifact() {
    for attack in 0..3 {
        let mut d = DurableFixture::new(true);
        d.initialize();
        let r = d.f.declare("c", 2, 10);
        d.apply(&r);
        if attack == 0 {
            for rev in [3, 4] {
                fs::remove_file(
                    d.f.dir
                        .path()
                        .join(format!("state/coordination-native-v1/{rev:06}.json")),
                )
                .unwrap();
            }
        }
        if attack == 1 {
            let mut e = d.disk.evidence().unwrap();
            e["tip"] = json!(rf("foreign-tip"));
            d.disk.save(&e);
        }
        if attack == 2 {
            let mut e = d.disk.evidence().unwrap();
            e["artifacts"] = json!([]);
            d.disk.save(&e);
        }
        let mut d = d.reopen();
        let before = snapshot(d.f.dir.path());
        let usage = d.f.usage();
        let p = d.f.progress();
        assert_eq!(p.rows.len(), 4);
        assert!(!p.dispatch_authorized);
        let r = req(
            "fresh",
            p.revision,
            10,
            Control::MarkUnknown(MarkUnknown {
                caller: who("c"),
                assignment_revision: 1,
                reason: UnknownReason::StorageUncertain,
            }),
        );
        assert_eq!(
            d.apply_with(&r, &storage::SystemEvidenceIo)
                .unwrap_err()
                .reason,
            Reason::StorageUncertain
        );
        assert_eq!(snapshot(d.f.dir.path()), before);
        assert_eq!(d.f.usage(), usage);
    }
}

#[test]
fn independently_persisted_unpublished_holds_block_after_old_engine_is_gone() {
    let mut d = DurableFixture::new(false);
    d.initialize();
    let declare = d.f.declare("c", 2, 10);
    assert!(
        d.apply_with(
            &declare,
            &Fault {
                stage: 1,
                cleanup_fail: false,
                create_count: Cell::new(0)
            }
        )
        .is_err()
    );
    let mut d = d.reopen();
    assert!(
        !d.disk.evidence().unwrap()["unpublished_holds"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let before = snapshot(d.f.dir.path());
    let usage = d.f.usage();
    let p = d.f.progress();
    let r = d.f.bind("fresh", p.revision, 10);
    assert_eq!(
        d.apply_with(&r, &storage::SystemEvidenceIo)
            .unwrap_err()
            .reason,
        Reason::StorageUncertain
    );
    assert_eq!(snapshot(d.f.dir.path()), before);
    assert_eq!(d.f.usage(), usage);
}
