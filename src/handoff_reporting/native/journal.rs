//! Durable causal metadata. Inventory enrollment is private and default-deny.
use super::*;
use crate::{
    read_fs,
    storage::{self, EvidenceIo, WorkspaceGuard},
};
use n::wire::{ExactRef, Workspace};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 16 * MIB;
const MAX_FRAMES: usize = 256;
const MAX_INTENTS: usize = 64;
const READ_LIMIT: usize = MIB;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    device: u64,
    inode: u64,
}
fn identity(path: &Path) -> Result<Identity> {
    let m = fs::symlink_metadata(path)?;
    require(!m.file_type().is_symlink(), "authority_corrupt")?;
    Ok(Identity {
        device: m.dev(),
        inode: m.ino(),
    })
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    root: PathBuf,
    root_identity: Identity,
    directory_identity: Identity,
    workspace: Workspace,
    authority: String,
    ownership_identity: Identity,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Leaf {
    name: String,
    identity: Identity,
    bytes: usize,
    sha256: String,
    durable: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    name: String,
    bytes: usize,
    sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    intent: ExactRef,
    bytes: usize,
    frames: usize,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    catalog_sha256: String,
    tip: Option<ExactRef>,
    leaves: Vec<Leaf>,
    temps: Vec<Leaf>,
    holds: Vec<Hold>,
    reservations: Vec<Reservation>,
    publication_reserve: usize,
}

/// The selected host owns this independently persisted catalog/checkpoint. It is
/// never inferred from the journal, its filename, or saved process-local counts.
pub(super) struct KnownOwnership {
    directory: PathBuf,
    catalog: Catalog,
    uncertain: Cell<bool>,
}
fn disk_read<T: DeserializeOwned>(path: &Path, limit: usize) -> Result<T> {
    let raw = read_fs::read_regular(path, limit)?;
    // Inventory is local metadata, not a new wire namespace. Individual frames
    // still pass the strict J/N parser and the canonical byte equality check.
    Ok(serde_json::from_value(crate::strict_json::decode(&raw)?)?)
}
fn phase<T>(
    budget: Option<&super::transport::CallBudget>,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if let Some(budget) = budget {
        budget.check()?;
    }
    let result = action();
    if let Some(budget) = budget {
        budget.check()?;
    }
    result
}

struct ConfirmationIo<'a, I> {
    io: &'a I,
    budget: Option<&'a super::transport::CallBudget>,
}
impl<I: EvidenceIo> ConfirmationIo<'_, I> {
    fn call<T>(&self, action: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
        phase(self.budget, || Ok(action()?)).map_err(|e| std::io::Error::other(e.code()))
    }
}
impl<I: EvidenceIo> EvidenceIo for ConfirmationIo<'_, I> {
    fn read_for_sync(&self, path: &Path, limit: usize) -> Result<Vec<u8>> {
        phase(self.budget, || self.io.read_for_sync(path, limit))
    }
    fn open_for_sync(&self, path: &Path) -> std::io::Result<fs::File> {
        self.call(|| self.io.open_for_sync(path))
    }
    fn regular_for_sync(&self, file: &fs::File) -> std::io::Result<bool> {
        self.call(|| self.io.regular_for_sync(file))
    }
    fn sync_file(&self, file: &fs::File) -> std::io::Result<()> {
        self.call(|| self.io.sync_file(file))
    }
    fn sync_dir(&self, path: &Path) -> std::io::Result<()> {
        self.call(|| self.io.sync_dir(path))
    }
}

fn save(
    path: &Path,
    value: &impl Serialize,
    io: &impl EvidenceIo,
    budget: Option<&super::transport::CallBudget>,
    uncertain: &Cell<bool>,
) -> Result<()> {
    phase(budget, || Ok(()))?;
    let bytes = serde_json::to_vec(value)?;
    let parent = path.parent().ok_or(crate::Error("authority_unknown"))?;
    phase(budget, || Ok(()))?;
    let created = io.temporary(parent);
    let mut temp = match created {
        Ok(temp) => Some(temp),
        Err(error) => return phase(budget, || Err(error.into())),
    };
    let result = (|| {
        phase(budget, || {
            Ok(io.write(temp.as_mut().unwrap().as_file_mut(), &bytes)?)
        })?;
        phase(budget, || {
            Ok(io.sync_file(temp.as_ref().unwrap().as_file())?)
        })?;
        phase(budget, || {
            // Replacement may be visible without its directory barrier. Do not
            // let this live owner infer durability from those visible bytes.
            uncertain.set(true);
            let file = temp.take().unwrap().persist(path).map_err(|e| e.error)?;
            drop(file);
            Ok(())
        })?;
        phase(budget, || Ok(()))?;
        let synced = io.sync_dir(parent);
        if synced.is_ok() {
            uncertain.set(false);
        }
        phase(budget, || Ok(synced?))?;
        Ok(())
    })();
    // Resource cleanup is mandatory, but never follows stop with another sync.
    if let Some(temp) = temp {
        let cleaned = io.cleanup(temp);
        return result.and_then(|()| phase(budget, || Ok(cleaned?)));
    }
    result
}
impl KnownOwnership {
    fn inventory(&self) -> Result<Inventory> {
        require(!self.uncertain.get(), "storage_uncertain")?;
        require(
            identity(&self.directory)? == self.catalog.ownership_identity,
            "authority_corrupt",
        )?;
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            require(
                matches!(entry.file_name().to_str(), Some("catalog" | "inventory")),
                "authority_corrupt",
            )?;
        }
        let actual: Catalog = disk_read(&self.directory.join("catalog"), MIB)?;
        require(actual == self.catalog, "authority_corrupt")?;
        let i: Inventory = disk_read(&self.directory.join("inventory"), MAX_BYTES)?;
        require(
            i.catalog_sha256 == n::raw_sha256(&serde_json::to_vec(&actual)?),
            "authority_corrupt",
        )?;
        Ok(i)
    }
    #[cfg(test)]
    fn save(&self, inventory: &Inventory) -> Result<()> {
        self.save_with_budget(inventory, &storage::SystemEvidenceIo, None)
    }
    fn save_with_budget(
        &self,
        inventory: &Inventory,
        io: &impl EvidenceIo,
        budget: Option<&super::transport::CallBudget>,
    ) -> Result<()> {
        require(!self.uncertain.get(), "storage_uncertain")?;
        if budget.is_some() {
            save(
                &self.directory.join("inventory"),
                inventory,
                io,
                budget,
                &self.uncertain,
            )
        } else {
            save(
                &self.directory.join("inventory"),
                inventory,
                &storage::SystemEvidenceIo,
                None,
                &self.uncertain,
            )
        }
    }
    /// Explicit controlled-host enrollment, never called by open/read/mutate.
    #[cfg(test)]
    pub(super) fn controlled(
        guard: &WorkspaceGuard,
        directory: PathBuf,
        authority: &str,
        workspace: Workspace,
    ) -> Result<Self> {
        guard.validate_for(guard.root())?;
        schema::id(authority)?;
        require(!directory.starts_with(guard.root()), "authority_corrupt")?;
        storage::prepare_directory(guard, Path::new(DIRECTORY))?;
        let catalog = Catalog {
            root: guard.root().into(),
            root_identity: identity(guard.root())?,
            directory_identity: identity(&guard.root().join(DIRECTORY))?,
            workspace,
            authority: authority.into(),
            ownership_identity: identity(&directory)?,
        };
        require(
            !directory.join("catalog").exists() && !directory.join("inventory").exists(),
            "authority_corrupt",
        )?;
        save(
            &directory.join("catalog"),
            &catalog,
            &storage::SystemEvidenceIo,
            None,
            &Cell::new(false),
        )?;
        let this = Self {
            directory,
            catalog,
            uncertain: Cell::new(false),
        };
        this.save(&Inventory {
            catalog_sha256: n::raw_sha256(&serde_json::to_vec(&this.catalog)?),
            tip: None,
            leaves: vec![],
            temps: vec![],
            holds: vec![],
            reservations: vec![],
            publication_reserve: 0,
        })?;
        Ok(this)
    }
}

pub(super) struct Journal {
    ownership: KnownOwnership,
}
pub(super) struct ReconcileSnapshot {
    inventory: Inventory,
    pub(super) intent: Intent,
}
struct History {
    inventory: Inventory,
    frames: Vec<Frame>,
    intents: BTreeMap<String, Intent>,
    requests: BTreeMap<String, (Frame, bool)>,
    pending: Option<Frame>,
}
impl History {
    fn revision(&self) -> u64 {
        self.frames.len() as u64
    }
    fn tip(&self) -> Result<Option<ExactRef>> {
        self.frames
            .last()
            .map(|f| reference(Domain::Frame, f))
            .transpose()
    }
    fn time(&self) -> u64 {
        self.frames.last().map_or(0, |f| f.at_unix_ms)
    }
}
impl Journal {
    pub(super) fn reconcile_snapshot(
        &self,
        request: &Request,
        guard: &WorkspaceGuard,
    ) -> Result<ReconcileSnapshot> {
        schema::request(request)?;
        require(
            request.authority_id == self.ownership.catalog.authority,
            "unauthorized",
        )?;
        let Operation::Reconcile(selected) = &request.operation else {
            return Err(crate::Error("schema_invalid"));
        };
        let h = self.load(guard)?;
        require(h.pending.is_none(), "storage_uncertain")?;
        require(
            request.expected_revision == h.revision(),
            "revision_conflict",
        )?;
        require(request.at_unix_ms >= h.time(), "clock_regression")?;
        Ok(ReconcileSnapshot {
            intent: find(&h.intents, &selected.intent_ref)?.clone(),
            inventory: h.inventory,
        })
    }

    pub(super) fn reconcile_commit(
        &self,
        request: &Request,
        snapshot: ReconcileSnapshot,
        verified: Option<&super::service::VerifiedDeliveryEvidence>,
        guard: &WorkspaceGuard,
        io: &impl EvidenceIo,
        budget: &super::transport::CallBudget,
    ) -> Result<MutationResult> {
        budget.check()?;
        let current = self.reconcile_snapshot(request, guard)?;
        require(
            current.inventory == snapshot.inventory && current.intent == snapshot.intent,
            "binding_mismatch",
        )?;
        let evidence = verified.map(super::service::VerifiedDeliveryEvidence::data);
        let mut intent = snapshot.intent;
        if let Some(evidence) = evidence {
            intent.state = State::Received;
            let r = reference(Domain::Evidence, evidence)?;
            if !intent.evidence_refs.contains(&r) {
                intent.evidence_refs.push(r);
                intent.evidence_refs.sort();
            }
        }
        let record = Record {
            request: request.clone(),
            intent: intent.clone(),
            evidence: evidence.cloned(),
        };
        let h = self.load(guard)?;
        validate_transition(&h.intents, &record)?;
        validate_evidence_history(&h.frames, &record)?;
        budget.check()?;
        Ok(self
            .apply_with_budget(request, Some(intent), evidence, guard, io, Some(budget))?
            .0)
    }

    pub(super) fn head(&self, guard: &WorkspaceGuard) -> Result<(u64, u64)> {
        let history = self.load(guard)?;
        Ok((history.revision(), history.time()))
    }
    pub(super) fn new(ownership: KnownOwnership) -> Self {
        Self { ownership }
    }
    fn root(&self) -> &Path {
        &self.ownership.catalog.root
    }
    fn load(&self, guard: &WorkspaceGuard) -> Result<History> {
        guard.validate_for(self.root())?;
        let c = &self.ownership.catalog;
        let workspace =
            crate::ledger::read(self.root())?.ok_or(crate::Error("authority_unknown"))?;
        require(
            workspace.workspace_id() == c.workspace.workspace_id
                && workspace.epoch_id() == c.workspace.epoch_id,
            "binding_mismatch",
        )?;
        require(
            identity(self.root())? == c.root_identity
                && identity(&self.root().join(DIRECTORY))? == c.directory_identity,
            "authority_corrupt",
        )?;
        let inventory = self.ownership.inventory()?;
        schema::digest(&inventory.catalog_sha256)?;
        for reservation in &inventory.reservations {
            schema::digest(&reservation.intent.sha256)?;
            require(
                reservation.intent.id == reservation.intent.sha256,
                "authority_corrupt",
            )?;
        }
        require(
            inventory.reservations.len() <= MAX_INTENTS
                && inventory.reservations.iter().enumerate().all(|(index, r)| {
                    r.bytes <= 10 * MIB
                        && r.frames <= 10
                        && inventory.reservations[..index]
                            .iter()
                            .all(|old| old.intent != r.intent)
                }),
            "authority_corrupt",
        )?;
        require(
            inventory.leaves.len() <= MAX_FRAMES && inventory.temps.len() <= 16,
            "authority_corrupt",
        )?;
        // An unpublished attempted write is unknown, not evidence of absence.
        require(inventory.holds.is_empty(), "storage_uncertain")?;
        let mut expected = BTreeMap::new();
        let mut bytes = serde_json::to_vec(&inventory)?.len() + serde_json::to_vec(c)?.len();
        for leaf in inventory.leaves.iter().chain(&inventory.temps) {
            require(leaf.bytes <= MIB, "authority_corrupt")?;
            schema::digest(&leaf.sha256)?;
            require(
                Path::new(&leaf.name).file_name().and_then(|s| s.to_str()) == Some(&leaf.name),
                "authority_corrupt",
            )?;
            require(
                expected.insert(leaf.name.clone(), ()).is_none(),
                "authority_corrupt",
            )?;
            let path = self.root().join(DIRECTORY).join(&leaf.name);
            let raw = read_fs::read_regular(&path, MIB)?;
            require(
                identity(&path)? == leaf.identity
                    && raw.len() == leaf.bytes
                    && n::raw_sha256(&raw) == leaf.sha256,
                "authority_corrupt",
            )?;
            bytes = bytes
                .checked_add(raw.len())
                .ok_or(crate::Error("storage_limit"))?;
        }
        for entry in fs::read_dir(self.root().join(DIRECTORY))? {
            let entry = entry?;
            require(
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|s| expected.contains_key(s)),
                "authority_corrupt",
            )?;
        }
        require(
            inventory.publication_reserve <= 2 * MIB,
            "authority_corrupt",
        )?;
        let reserved: usize = inventory
            .reservations
            .iter()
            .map(|r| r.bytes)
            .sum::<usize>()
            + inventory.publication_reserve;
        let frames: usize = inventory.reservations.iter().map(|r| r.frames).sum();
        require(
            bytes + reserved <= MAX_BYTES && inventory.leaves.len() + frames <= MAX_FRAMES,
            "authority_corrupt",
        )?;
        let mut h = History {
            inventory,
            frames: vec![],
            intents: BTreeMap::new(),
            requests: BTreeMap::new(),
            pending: None,
        };
        for leaf in h.inventory.leaves.clone() {
            let raw = read_fs::read_regular(&self.root().join(DIRECTORY).join(&leaf.name), MIB)?;
            let f = Frame::decode(&raw)?;
            require(
                f.canonical_bytes()? == raw
                    && f.authority_id == c.authority
                    && f.revision == h.revision() + 1
                    && f.previous_ref == h.tip()?
                    && f.at_unix_ms >= h.time(),
                "authority_corrupt",
            )?;
            match f.phase {
                Phase::Stage => {
                    require(h.pending.is_none(), "authority_corrupt")?;
                    let record = f.record.as_ref().unwrap();
                    require(
                        !h.requests.contains_key(&record.request.request_id),
                        "authority_corrupt",
                    )?;
                    if f.receipt.as_ref().unwrap().outcome == Outcome::Recorded {
                        validate_transition(&h.intents, record)?;
                        validate_evidence_history(&h.frames, record)?;
                    }
                    h.pending = Some(f.clone());
                    h.requests
                        .insert(record.request.request_id.clone(), (f.clone(), false));
                }
                Phase::Confirm => {
                    let stage = h.pending.take().ok_or(crate::Error("authority_corrupt"))?;
                    require(
                        f.stage_ref == Some(reference(Domain::Frame, &stage)?)
                            && f.request_ref == stage.request_ref
                            && h.inventory.leaves[(stage.revision - 1) as usize].durable,
                        "authority_corrupt",
                    )?;
                    let record = stage.record.as_ref().unwrap();
                    if f.receipt.is_none() && leaf.durable {
                        if stage.receipt.as_ref().unwrap().outcome == Outcome::Recorded {
                            h.intents.insert(
                                record.intent.report.logical_summary_key.clone(),
                                record.intent.clone(),
                            );
                        }
                        h.requests.get_mut(&record.request.request_id).unwrap().1 = true;
                    } else {
                        // A visible uncertain confirmation is still a fence.
                        h.pending = Some(stage);
                    }
                }
            }
            h.frames.push(f);
        }
        require(
            h.tip()? == h.inventory.tip && h.intents.len() <= MAX_INTENTS,
            "authority_corrupt",
        )?;
        Ok(h)
    }

    pub(super) fn lookup(&self, request_id: &str, guard: &WorkspaceGuard) -> Result<Lookup> {
        let h = self.load(guard)?;
        let answer = match h.requests.get(request_id) {
            None => Lookup {
                contract: CONTRACT.into(),
                outcome: "not_found".into(),
                receipt: None,
                publication: Publication::Absent,
                intent: None,
            },
            Some((f, confirmed)) => {
                let record = f.record.as_ref().unwrap();
                Lookup {
                    contract: CONTRACT.into(),
                    outcome: "found".into(),
                    receipt: f.receipt.clone(),
                    publication: if *confirmed {
                        Publication::Confirmed
                    } else {
                        Publication::Pending
                    },
                    intent: Some(
                        h.intents
                            .get(&record.intent.report.logical_summary_key)
                            .unwrap_or(&record.intent)
                            .clone(),
                    ),
                }
            }
        };
        require(encode(&answer)?.len() <= READ_LIMIT, "authority_corrupt")?;
        Ok(answer)
    }
    pub(super) fn status(&self, intent: &ExactRef, guard: &WorkspaceGuard) -> Result<StatusView> {
        let h = self.load(guard)?;
        let i = find(&h.intents, intent)?.clone();
        let view = StatusView {
            contract: CONTRACT.into(),
            intent: i,
            read_only: true,
        };
        require(encode(&view)?.len() <= READ_LIMIT, "authority_corrupt")?;
        Ok(view)
    }
    pub(super) fn pending_request(
        &self,
        intent: &ExactRef,
        guard: &WorkspaceGuard,
    ) -> Result<Option<Request>> {
        let h = self.load(guard)?;
        h.pending
            .as_ref()
            .map(|f| {
                let r = f.record.as_ref().unwrap();
                require(r.intent.reference()? == *intent, "unauthorized")?;
                Ok(r.request.clone())
            })
            .transpose()
    }

    /// Returns data only. The caller holding a fresh secret decides whether a
    /// newly confirmed claim can issue a permit; replay can never do so.
    pub(super) fn apply(
        &self,
        request: &Request,
        proposed: Option<Intent>,
        evidence: Option<&Evidence>,
        guard: &WorkspaceGuard,
        io: &impl EvidenceIo,
    ) -> Result<(MutationResult, bool)> {
        self.apply_with_budget(request, proposed, evidence, guard, io, None)
    }
    pub(super) fn apply_with_budget(
        &self,
        request: &Request,
        proposed: Option<Intent>,
        evidence: Option<&Evidence>,
        guard: &WorkspaceGuard,
        io: &impl EvidenceIo,
        budget: Option<&super::transport::CallBudget>,
    ) -> Result<(MutationResult, bool)> {
        if let Some(budget) = budget {
            budget.check()?;
        }
        schema::request(request)?;
        require(
            request.authority_id == self.ownership.catalog.authority,
            "unauthorized",
        )?;
        let mut h = self.load(guard)?;
        let req_ref = reference(Domain::Request, request)?;
        if let Some((stage, confirmed)) = h.requests.get(&request.request_id).cloned() {
            require(
                stage.request_ref == req_ref && stage.record.as_ref().unwrap().request == *request,
                "key_conflict",
            )?;
            if confirmed {
                if let Some(budget) = budget {
                    budget.check()?;
                }
                return Ok((
                    MutationResult {
                        receipt: stage.receipt.unwrap(),
                        durability: Durability::Committed,
                    },
                    false,
                ));
            }
            let result = self.confirm(&mut h, stage, guard, io, budget)?;
            if let Some(budget) = budget {
                budget.check()?;
            }
            return Ok((result, false));
        }
        require(h.pending.is_none(), "storage_uncertain")?;
        let intent = proposed.ok_or(crate::Error("unauthorized"))?;
        let record = Record {
            request: request.clone(),
            intent,
            evidence: evidence.cloned(),
        };
        let rejection = if request.expected_revision != h.revision() {
            Some(Reason::RevisionConflict)
        } else if request.at_unix_ms < h.time() {
            Some(Reason::ClockRegression)
        } else {
            validate_transition(&h.intents, &record)
                .and_then(|()| validate_evidence_history(&h.frames, &record))
                .err()
                .map(|e| {
                    if e.code() == "key_conflict" {
                        Reason::KeyConflict
                    } else {
                        Reason::BindingMismatch
                    }
                })
        };
        let receipt = Receipt {
            contract: CONTRACT.into(),
            authority_id: request.authority_id.clone(),
            request_id: request.request_id.clone(),
            request_sha256: req_ref.sha256.clone(),
            revision: h.revision() + 1,
            outcome: if rejection.is_some() {
                Outcome::Rejected
            } else {
                Outcome::Recorded
            },
            reason: rejection,
            record_ref: if rejection.is_none() {
                Some(reference(Domain::Record, &record)?)
            } else {
                None
            },
        };
        let stage = Frame {
            contract: CONTRACT.into(),
            authority_id: request.authority_id.clone(),
            revision: receipt.revision,
            previous_ref: h.tip()?,
            phase: Phase::Stage,
            request_ref: req_ref,
            record: Some(record),
            receipt: Some(receipt),
            stage_ref: None,
            at_unix_ms: request.at_unix_ms.max(h.time()),
        };
        self.preflight(&mut h, &stage)?;
        if let Some(budget) = budget {
            budget.check()?;
        }
        let staged = self.append(&mut h, &stage, guard, io, budget)?;
        if let Some(budget) = budget {
            budget.check()?;
        }
        if !staged {
            return Ok((
                MutationResult {
                    receipt: stage.receipt.clone().unwrap(),
                    durability: Durability::DurabilityUncertain,
                },
                false,
            ));
        }
        let result = self.confirm(&mut h, stage, guard, io, budget)?;
        if let Some(budget) = budget {
            budget.check()?;
        }
        let fresh = result.durability == Durability::Committed
            && result.receipt.outcome == Outcome::Recorded;
        Ok((result, fresh))
    }

    fn preflight(&self, h: &mut History, stage: &Frame) -> Result<()> {
        let record = stage.record.as_ref().unwrap();
        let bytes = stage.canonical_bytes()?.len();
        let recorded = stage.receipt.as_ref().unwrap().outcome == Outcome::Recorded;
        if recorded
            && matches!(
                record.request.operation,
                Operation::Prepare(_) | Operation::Claim(_)
            )
        {
            require(super::bounds::outcome_frame(stage)? <= MIB, "storage_limit")?;
        }
        let mut view = record.intent.clone();
        // All accepted Intent states remain readable: only hashed refs grow.
        view.evidence_refs = (0..256)
            .map(|i| ExactRef {
                id: format!("{i:064x}"),
                sha256: format!("{i:064x}"),
            })
            .collect();
        require(
            encode(&Lookup {
                contract: CONTRACT.into(),
                outcome: "found".into(),
                receipt: stage.receipt.clone(),
                publication: Publication::Confirmed,
                intent: Some(view),
            })?
            .len()
                <= READ_LIMIT,
            "storage_limit",
        )?;
        let intent_ref = record.intent.reference()?;
        let is_new = !h
            .intents
            .contains_key(&record.intent.report.logical_summary_key);
        require(!is_new || h.intents.len() < MAX_INTENTS, "storage_limit")?;
        // Claim's pair plus four outcome pairs, each with full frame envelopes.
        // Thus eight future frames remain protected immediately after claim.
        let reservation = Reservation {
            intent: intent_ref.clone(),
            bytes: 10 * MIB,
            frames: 10,
        };
        let mut next = h.inventory.clone();
        if !recorded {
            // Rejections cannot spend an outstanding effect's protected outcome
            // reservation or create a new logical intent.
        } else if let Some(r) = next
            .reservations
            .iter_mut()
            .find(|r| r.intent == intent_ref)
        {
            require(r.bytes >= bytes + MIB && r.frames >= 2, "storage_limit")?;
            r.bytes -= bytes + MIB;
            r.frames -= 2;
        } else {
            require(
                matches!(record.request.operation, Operation::Prepare(_)),
                "storage_limit",
            )?;
            next.reservations.push(reservation);
        }
        next.publication_reserve = 2 * MIB;
        let retained: usize = next.leaves.iter().chain(&next.temps).map(|l| l.bytes).sum();
        let reserved: usize =
            next.reservations.iter().map(|r| r.bytes).sum::<usize>() + next.publication_reserve;
        let reserved_frames: usize = next.reservations.iter().map(|r| r.frames).sum();
        // Include inventory growth, exact stage, a full confirm envelope, and
        // temporary duplication before creating any journal file.
        let metadata = inventory_encoding_bound(&next)? * 2
            + serde_json::to_vec(&self.ownership.catalog)?.len();
        require(
            next.temps.len() < 16
                && retained + reserved + bytes * 2 + MIB + metadata <= MAX_BYTES
                && next.leaves.len() + reserved_frames + 2 <= MAX_FRAMES,
            "storage_limit",
        )?;
        h.inventory = next;
        Ok(())
    }

    fn append(
        &self,
        h: &mut History,
        frame: &Frame,
        guard: &WorkspaceGuard,
        io: &impl EvidenceIo,
        budget: Option<&super::transport::CallBudget>,
    ) -> Result<bool> {
        phase(budget, || Ok(()))?;
        let bytes = frame.canonical_bytes()?;
        let name = format!("{:04}.json", frame.revision);
        let directory = self.root().join(DIRECTORY);
        require(h.inventory.temps.len() < 16, "storage_limit")?;
        let before = phase(budget, || self.ownership.inventory())?;
        h.inventory.holds.push(Hold {
            name: name.clone(),
            bytes: bytes.len(),
            sha256: n::raw_sha256(&bytes),
        });
        self.ownership.save_with_budget(&h.inventory, io, budget)?;
        phase(budget, || Ok(()))?;
        let mut temp = match io.temporary(&directory) {
            Ok(temp) => temp,
            Err(_) => {
                self.ownership.save_with_budget(&before, io, budget)?;
                return Err(crate::Error("storage_limit"));
            }
        };
        let mut stamp = None;
        let publication = (|| -> Result<bool> {
            phase(budget, || Ok(()))?;
            let temp_name = temp
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .ok_or(crate::Error("authority_corrupt"))?
                .to_owned();
            let identity = phase(budget, || identity(temp.path()))?;
            stamp = Some(identity.clone());
            // Persist the temp charge before writing. An uncertain cleanup retains it.
            h.inventory.temps.push(Leaf {
                name: temp_name.clone(),
                identity,
                bytes: bytes.len(),
                sha256: n::raw_sha256(&bytes),
                durable: false,
            });
            self.ownership.save_with_budget(&h.inventory, io, budget)?;
            phase(budget, || Ok(io.write(temp.as_file_mut(), &bytes)?))?;
            phase(budget, || Ok(io.sync_file(temp.as_file())?))?;
            phase(budget, || guard.validate_for(self.root()))?;
            phase(budget, || Ok(io.link(temp.path(), &directory.join(&name))?))?;
            phase(budget, || Ok(io.sync_dir(&directory).is_ok()))
        })();
        // Always close/unlink our temporary, including after any failed check.
        let temp_name = temp
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let cleaned = io.cleanup(temp).is_ok();
        phase(budget, || Ok(()))?;
        let created = phase(budget, || Ok(directory.join(&name).exists()))?;
        let stamp = stamp.ok_or(crate::Error("storage_uncertain"))?;
        if created {
            require(
                phase(budget, || identity(&directory.join(&name)))? == stamp
                    && phase(budget, || {
                        read_fs::read_regular(&directory.join(&name), MIB)
                    })? == bytes,
                "authority_corrupt",
            )?;
        }
        if !created {
            if cleaned {
                self.ownership.save_with_budget(&before, io, budget)?;
            }
            return Err(crate::Error("storage_uncertain"));
        }
        let durable = publication.unwrap_or(false);
        h.inventory.leaves.push(Leaf {
            name,
            identity: stamp,
            bytes: bytes.len(),
            sha256: n::raw_sha256(&bytes),
            durable,
        });
        if cleaned {
            h.inventory.temps.retain(|l| l.name != temp_name);
        }
        h.inventory.holds.clear();
        h.inventory.tip = Some(reference(Domain::Frame, frame)?);
        if frame.phase == Phase::Confirm && durable {
            h.inventory.publication_reserve = 0;
        }
        self.ownership.save_with_budget(&h.inventory, io, budget)?;
        h.frames.push(frame.clone());
        Ok(durable)
    }
    fn confirm(
        &self,
        h: &mut History,
        stage: Frame,
        guard: &WorkspaceGuard,
        io: &impl EvidenceIo,
        budget: Option<&super::transport::CallBudget>,
    ) -> Result<MutationResult> {
        if let Some(budget) = budget {
            budget.check()?;
        }
        let receipt = stage.receipt.clone().unwrap();
        let uncertain = || MutationResult {
            receipt: receipt.clone(),
            durability: Durability::DurabilityUncertain,
        };
        // Explicit exact-key confirmation only. Pure reads never enter here.
        for index in (stage.revision - 1) as usize..h.inventory.leaves.len() {
            if let Some(budget) = budget {
                budget.check()?;
            }
            let leaf = &h.inventory.leaves[index];
            let relative = Path::new(DIRECTORY).join(&leaf.name);
            let raw = phase(budget, || {
                read_fs::read_regular(&self.root().join(&relative), MIB)
            })?;
            let confirmation = storage::confirm_existing_with(
                guard,
                &relative,
                &raw,
                &ConfirmationIo { io, budget },
            );
            phase(budget, || Ok(()))?;
            if confirmation? != storage::Delivery::Committed {
                return Ok(uncertain());
            }
            h.inventory.leaves[index].durable = true;
            self.ownership.save_with_budget(&h.inventory, io, budget)?;
        }
        if let Some(budget) = budget {
            budget.check()?;
        }
        if h.frames.last().is_some_and(|f| f.phase == Phase::Confirm) {
            h.inventory.publication_reserve = 0;
            self.ownership.save_with_budget(&h.inventory, io, budget)?;
            return Ok(MutationResult {
                receipt,
                durability: Durability::Committed,
            });
        }
        let stage_ref = reference(Domain::Frame, &stage)?;
        let confirm = Frame {
            contract: CONTRACT.into(),
            authority_id: stage.authority_id.clone(),
            revision: stage.revision + 1,
            previous_ref: Some(stage_ref.clone()),
            phase: Phase::Confirm,
            request_ref: stage.request_ref,
            record: None,
            receipt: None,
            stage_ref: Some(stage_ref),
            at_unix_ms: stage.at_unix_ms,
        };
        let committed = self.append(h, &confirm, guard, io, budget)?;
        Ok(MutationResult {
            receipt,
            durability: if committed {
                Durability::Committed
            } else {
                Durability::DurabilityUncertain
            },
        })
    }
}

fn inventory_encoding_bound(inventory: &Inventory) -> Result<usize> {
    let leaf = Leaf {
        name: "\\".repeat(255),
        identity: Identity {
            device: u64::MAX,
            inode: u64::MAX,
        },
        bytes: MIB,
        sha256: "f".repeat(64),
        durable: false,
    };
    let hashed = ExactRef {
        id: "f".repeat(64),
        sha256: "f".repeat(64),
    };
    let mut maximum = inventory.clone();
    maximum.tip = Some(hashed.clone());
    maximum.leaves = vec![leaf.clone(); MAX_FRAMES];
    maximum.temps = vec![leaf; 16];
    maximum.holds = vec![Hold {
        name: "\\".repeat(255),
        bytes: MIB,
        sha256: "f".repeat(64),
    }];
    maximum.reservations = vec![
        Reservation {
            intent: hashed,
            bytes: 10 * MIB,
            frames: 10
        };
        MAX_INTENTS
    ];
    maximum.publication_reserve = 2 * MIB;
    Ok(serde_json::to_vec(&maximum)?.len())
}

fn find<'a>(intents: &'a BTreeMap<String, Intent>, reference: &ExactRef) -> Result<&'a Intent> {
    for i in intents.values() {
        if i.reference()? == *reference {
            return Ok(i);
        }
    }
    Err(crate::Error("authority_unknown"))
}
fn validate_transition(intents: &BTreeMap<String, Intent>, record: &Record) -> Result<()> {
    schema::intent(&record.intent)?;
    let next = &record.intent;
    match &record.request.operation {
        Operation::Prepare(p) => {
            require(
                next.report == p.report
                    && next.receive == p.receive
                    && next.state == State::Prepared
                    && next.claim.is_none()
                    && next.evidence_refs.is_empty()
                    && record.evidence.is_none(),
                "binding_mismatch",
            )?;
            require(
                !intents.contains_key(&next.report.logical_summary_key),
                "key_conflict",
            )?;
        }
        Operation::Claim(s) => {
            let old = find(intents, &s.intent_ref)?;
            let mut expected = old.clone();
            expected.state = State::Claimed;
            expected.claim = next.claim.clone();
            require(
                old.state == State::Prepared
                    && old.claim.is_none()
                    && next.claim.is_some()
                    && *next == expected
                    && record.evidence.is_none(),
                "key_conflict",
            )?;
        }
        Operation::Record(p) => {
            let old = find(intents, &p.intent_ref)?;
            let mut expected = old.clone();
            expected.state = match p.state {
                RecordState::Withheld => State::Withheld,
                RecordState::Rejected => State::Rejected,
                RecordState::Unknown => State::Unknown,
                RecordState::Received => State::Received,
            };
            require(
                old.claim.is_some()
                    && (old.state != State::Received || expected.state == State::Received),
                "binding_mismatch",
            )?;
            if let Some(e) = &record.evidence {
                schema::evidence(e, &old.receive)?;
                let r = reference(Domain::Evidence, e)?;
                require(p.evidence_ref == Some(r.clone()), "binding_mismatch")?;
                if !expected.evidence_refs.contains(&r) {
                    expected.evidence_refs.push(r);
                    expected.evidence_refs.sort();
                }
            } else {
                require(p.evidence_ref.is_none(), "binding_mismatch")?;
            }
            require(*next == expected, "binding_mismatch")?;
        }
        Operation::Reconcile(s) => {
            let old = find(intents, &s.intent_ref)?;
            let mut expected = old.clone();
            if let Some(evidence) = &record.evidence {
                require(old.claim.is_some(), "binding_mismatch")?;
                schema::evidence(evidence, &old.receive)?;
                expected.state = State::Received;
                let r = reference(Domain::Evidence, evidence)?;
                if !expected.evidence_refs.contains(&r) {
                    expected.evidence_refs.push(r);
                    expected.evidence_refs.sort();
                }
            }
            require(expected == *next, "binding_mismatch")?;
        }
    }
    Ok(())
}

fn validate_evidence_history(frames: &[Frame], record: &Record) -> Result<()> {
    let Some(next) = &record.evidence else {
        return Ok(());
    };
    for old in frames
        .iter()
        .filter(|f| {
            f.receipt
                .as_ref()
                .is_some_and(|r| r.outcome == Outcome::Recorded)
        })
        .filter_map(|f| f.record.as_ref())
        .filter(|r| r.intent.report.logical_summary_key == record.intent.report.logical_summary_key)
        .filter_map(|r| r.evidence.as_ref())
    {
        require(old.receipt == next.receipt, "binding_mismatch")?;
        if let Some(prior) = &old.status {
            // A receipt-only read adds no status assertion and does not erase
            // any older evidence Ref or its scheduling/observation latches.
            let Some(current) = next.status.as_ref() else {
                continue;
            };
            require(current.revision >= prior.revision, "binding_mismatch")?;
            if current.revision == prior.revision {
                require(
                    current.scheduling.claim_id == prior.scheduling.claim_id
                        && current.scheduling.runtime_id == prior.scheduling.runtime_id
                        && current.turn.turn_id == prior.turn.turn_id
                        && current.turn.assistant_message_id == prior.turn.assistant_message_id,
                    "binding_mismatch",
                )?;
                let mut equivalent = current.clone();
                equivalent.message_presence = prior.message_presence.clone();
                if current.scheduling.state == "unknown"
                    && current.scheduling.reason.as_deref() == Some("owner_lost")
                {
                    equivalent.scheduling = prior.scheduling.clone();
                }
                if current.turn.state == "unknown"
                    && current.turn.reason.as_deref() == Some("owner_lost")
                {
                    equivalent.turn = prior.turn.clone();
                }
                require(equivalent == *prior, "binding_mismatch")?;
            }
            let terminal = matches!(
                current.turn.state.as_str(),
                "finished" | "failed" | "cancelled"
            );
            let scheduling_forward = match prior.scheduling.state.as_str() {
                "intent" => true,
                "waiting_idle" => current.scheduling.state != "intent",
                "claimed" => {
                    !matches!(current.scheduling.state.as_str(), "intent" | "waiting_idle")
                }
                "scheduled" => matches!(
                    current.scheduling.state.as_str(),
                    "scheduled" | "blocked" | "unknown"
                ),
                "blocked" => matches!(current.scheduling.state.as_str(), "blocked" | "unknown"),
                "unknown" => {
                    matches!(current.scheduling.state.as_str(), "unknown" | "blocked") || terminal
                }
                _ => false,
            };
            require(scheduling_forward, "binding_mismatch")?;
            if matches!(prior.turn.state.as_str(), "observed" | "unknown") {
                require(current.turn.state != "not_observed", "binding_mismatch")?;
            }
            if let Some(publication) = &prior.summary.publication {
                require(
                    current.summary.publication.as_ref() == Some(publication)
                        && current.summary.publication_ref == prior.summary.publication_ref
                        && current.turn == prior.turn,
                    "binding_mismatch",
                )?;
            }
            if matches!(
                prior.turn.state.as_str(),
                "finished" | "failed" | "cancelled"
            ) {
                require(current.turn == prior.turn, "binding_mismatch")?;
            }
            if prior.scheduling.claim_id.is_some() {
                require(
                    current.scheduling.claim_id == prior.scheduling.claim_id
                        && current.scheduling.runtime_id == prior.scheduling.runtime_id
                        && current.turn.turn_id == prior.turn.turn_id
                        && current.turn.assistant_message_id == prior.turn.assistant_message_id,
                    "binding_mismatch",
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
