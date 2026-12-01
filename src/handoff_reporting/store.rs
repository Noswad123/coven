use super::*;
use crate::{
    coordination::codec,
    storage::{self, Delivery, EvidenceIo},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

const DIRECTORY: &str = "state/handoff-reporting-v1";
const MAX_HISTORY: usize = 16 * schema::MAX;
const MAX_ENTRIES: usize = 144;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Record {
    Rejected,
    Batch(Batch),
    Handoff {
        publication: Box<Publication>,
        evidence: Vec<ArtifactResolution>,
        source: SourceResolution,
        artifacts: Vec<RetainedArtifact>,
    },
    Report {
        report: Box<Report>,
        artifacts: Vec<RetainedArtifact>,
    },
    ReportAlias {
        report_ref: ExactRef,
    },
    Intent(DeliveryBinding),
    IntentAlias {
        intent_ref: ExactRef,
    },
}
impl Record {
    pub fn reference(&self) -> Result<Option<ExactRef>> {
        Ok(match self {
            Self::Rejected => None,
            Self::Batch(b) => Some(schema::reference("batch", b)?),
            Self::Handoff { publication, .. } => Some(schema::reference("handoff", publication)?),
            Self::Report { report, .. } => Some(schema::reference("report", report)?),
            Self::ReportAlias { report_ref } => Some(report_ref.clone()),
            Self::Intent(b) => Some(schema::reference("frame", b)?),
            Self::IntentAlias { intent_ref } => Some(intent_ref.clone()),
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Entry {
    Mutation {
        request: Value,
        receipt: MutationReceipt,
        record: Box<Record>,
    },
    Claim {
        intent_ref: ExactRef,
        secret_sha256: String,
    },
    Outcome {
        intent_ref: ExactRef,
        claim_ref: ExactRef,
        outcome: Outcome,
    },
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    contract: String,
    authority_id: String,
    revision: usize,
    at_unix_ms: u64,
    previous: Value,
    entry: Entry,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    payload: Payload,
    sha256: String,
}

pub(super) struct Intent {
    pub reference: ExactRef,
    pub binding: DeliveryBinding,
    pub claim_ref: Option<ExactRef>,
    pub secret_sha256: Option<String>,
    pub outcome: Option<Outcome>,
    // Positive facts are promoted only by a causal identical successor. Merely
    // seeing the last outcome frame cannot confirm its directory-sync ACK.
    confirmed_outcome: Option<Outcome>,
}
impl Intent {
    pub fn row(&self) -> Value {
        let visible = self
            .confirmed_outcome
            .as_ref()
            .or_else(|| self.outcome.as_ref().filter(|o| o.receipt.is_none()));
        let receipt = visible.and_then(|o| o.receipt.as_ref());
        let summary = receipt
            .and_then(|r| r.user_summary_ref.as_ref())
            .filter(|r| {
                visible
                    .as_ref()
                    .unwrap()
                    .artifacts
                    .iter()
                    .any(|a| &a.reference == *r)
            });
        json!({"intent_ref":self.reference,"report_ref":self.binding.report_ref,"delivery_key":self.binding.delivery_key,
            "delivery_state":visible.map(|o|o.state.clone()).unwrap_or(if self.claim_ref.is_some(){DeliveryState::Unknown}else{DeliveryState::NotAttempted}),
            "message_acceptance":if receipt.is_some(){"accepted"}else{"unestablished"},
            "parent_wakeup":receipt.map(|r|r.parent_wakeup.clone()).unwrap_or(Wakeup::Unestablished),
            "user_summary":if summary.is_some(){"published"}else{"unestablished"},
            "evidence_class":if receipt.is_some(){"fixture"}else{"unestablished"},
            "receipt_ref":receipt.and_then(|r|schema::reference("frame",r).ok()),"summary_ref":summary})
    }
}
pub(super) struct History {
    pub authority: String,
    pub frames: Vec<(PathBuf, Vec<u8>)>,
    previous: Value,
    pub time: u64,
    pub receipts: BTreeMap<String, (Value, MutationReceipt)>,
    pub batches: BTreeMap<ExactRef, Batch>,
    pub publications: BTreeMap<ExactRef, Publication>,
    heads: BTreeMap<(ExactRef, Caller), ExactRef>,
    pub reports: BTreeMap<ExactRef, Report>,
    pub report_order: Vec<ExactRef>,
    pub intents: BTreeMap<ExactRef, Intent>,
}
impl History {
    pub fn revision(&self) -> usize {
        self.frames.len()
    }
    pub fn check_clock(&self, time: u64) -> Result<()> {
        require(
            time >= self.time && time <= 9_007_199_254_740_991,
            "reporting_clock_regression",
        )
    }
    pub fn batch(&self, r: &ExactRef) -> Result<&Batch> {
        self.batches
            .get(r)
            .ok_or(crate::Error("reporting_batch_unknown"))
    }
    pub fn report(&self, r: &ExactRef) -> Result<&Report> {
        self.reports
            .get(r)
            .ok_or(crate::Error("reporting_report_unknown"))
    }
    pub fn head(&self, batch: &ExactRef, caller: &Caller) -> Option<(ExactRef, &Publication)> {
        let r = self.heads.get(&(batch.clone(), caller.clone()))?;
        Some((r.clone(), &self.publications[r]))
    }
    pub fn report_by_key(&self, key: &str) -> Option<(ExactRef, &Report)> {
        self.reports
            .iter()
            .find(|(_, r)| r.logical_summary_key == key)
            .map(|(r, v)| (r.clone(), v))
    }
    pub fn replay(&self, request: &Value) -> Result<Option<MutationReceipt>> {
        if let Some((prior, receipt)) = self.receipts.get(schema::text(&request["request_id"])?) {
            require(prior == request, "reporting_request_conflict")?;
            Ok(Some(receipt.clone()))
        } else {
            Ok(None)
        }
    }
    pub fn confirm(&self, guard: &WorkspaceGuard, io: &impl EvidenceIo) -> Result<Delivery> {
        let mut result = Delivery::Committed;
        for (p, b) in &self.frames {
            if storage::confirm_existing_with(guard, p, b, io)? == Delivery::DurabilityUncertain {
                result = Delivery::DurabilityUncertain;
            }
        }
        Ok(result)
    }
    pub fn append(
        &mut self,
        guard: &WorkspaceGuard,
        entry: Entry,
        time: u64,
        io: &impl EvidenceIo,
    ) -> Result<Delivery> {
        self.check_clock(time)?;
        require(self.revision() < 128, "reporting_frame_limit")?;
        let mut next = self.clone_state();
        next.accept(&entry, self.revision() + 1)?;
        let payload = Payload {
            contract: CONTRACT.into(),
            authority_id: self.authority.clone(),
            revision: self.revision() + 1,
            at_unix_ms: time,
            previous: self.previous.clone(),
            entry,
        };
        let frame = Frame {
            sha256: schema::hash("frame", &payload)?,
            payload,
        };
        let raw = schema::bounded(&frame)?;
        guard.validate_for(guard.root())?;
        let directory = read_fs::managed(guard.root(), Path::new(DIRECTORY), true)?;
        let mut bytes = 0;
        match std::fs::read_dir(directory) {
            Ok(entries) => {
                for (i, entry) in entries.enumerate() {
                    // Reserve both the frame and a temp whose cleanup may fail.
                    // Rescan on every append, including an outcome's successor.
                    require(i < MAX_ENTRIES - 2, "reporting_history_entries")?;
                    let relative = Path::new(DIRECTORY).join(entry?.file_name());
                    let path = read_fs::managed(guard.root(), &relative, false)?;
                    let retained = read_fs::read_regular(&path, schema::MAX)?;
                    require(
                        retained.len() <= MAX_HISTORY - bytes,
                        "reporting_history_limit",
                    )?;
                    bytes += retained.len();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        // Division avoids overflow while reserving a full frame AND temp copy.
        require(
            raw.len() <= (MAX_HISTORY - bytes) / 2,
            "reporting_history_limit",
        )?;
        require(
            self.confirm(guard, io)? == Delivery::Committed,
            "reporting_prior_durability_unknown",
        )?;
        storage::prepare_directory_with(guard, Path::new(DIRECTORY), io)?;
        let path = frame_path(self.revision() + 1);
        let delivery = storage::publish_new_with(guard, &path, &raw, io)?;
        // Visible bytes are never rolled back after an uncertain publication.
        self.accept(&frame.payload.entry, self.revision() + 1)?;
        self.previous = json!(frame.sha256);
        self.time = time;
        self.frames.push((path, raw));
        Ok(delivery)
    }
    pub fn publish_outcome(
        &mut self,
        guard: &WorkspaceGuard,
        entry: Entry,
        time: u64,
        io: &impl EvidenceIo,
    ) -> Result<ServiceReport> {
        let positive = matches!(
            &entry,
            Entry::Outcome {
                outcome: Outcome {
                    receipt: Some(_),
                    ..
                },
                ..
            }
        );
        let record_ref = schema::reference("frame", &entry)?;
        let mut durability = self.append(guard, entry.clone(), time, io)?;
        if positive && durability == Delivery::Committed {
            // A visible identical successor is causal proof that the preceding
            // exact outcome was confirmed BEFORE the successor was published.
            durability = self.append(guard, entry, time, io)?;
        }
        Ok(ServiceReport {
            record_ref,
            durability,
        })
    }
    fn clone_state(&self) -> Self {
        Self {
            authority: self.authority.clone(),
            frames: Vec::new(),
            previous: self.previous.clone(),
            time: self.time,
            receipts: self.receipts.clone(),
            batches: self.batches.clone(),
            publications: self.publications.clone(),
            heads: self.heads.clone(),
            reports: self.reports.clone(),
            report_order: self.report_order.clone(),
            intents: self
                .intents
                .iter()
                .map(|(r, i)| {
                    (
                        r.clone(),
                        Intent {
                            reference: i.reference.clone(),
                            binding: i.binding.clone(),
                            claim_ref: i.claim_ref.clone(),
                            secret_sha256: i.secret_sha256.clone(),
                            outcome: i.outcome.clone(),
                            confirmed_outcome: i.confirmed_outcome.clone(),
                        },
                    )
                })
                .collect(),
        }
    }
    fn accept(&mut self, entry: &Entry, revision: usize) -> Result<()> {
        match entry {
            Entry::Mutation {
                request,
                receipt,
                record,
            } => {
                schema::request(&schema::bounded(request)?)?;
                let key = schema::text(&request["request_id"])?;
                require(
                    !self.receipts.contains_key(key)
                        && request["expected_revision"] == revision - 1
                        && request["authority_id"] == self.authority,
                    "reporting_history_request",
                )?;
                require(
                    receipt.contract == CONTRACT
                        && receipt.authority_id == self.authority
                        && receipt.request_id == key
                        && receipt.revision == revision
                        && receipt.request_sha256 == schema::hash("frame", request)?
                        && receipt.record_ref == record.reference()?,
                    "reporting_history_receipt",
                )?;
                require(
                    (matches!(**record, Record::Rejected)
                        && receipt.outcome == "rejected"
                        && receipt
                            .reason
                            .as_ref()
                            .is_some_and(|r| r.starts_with("reporting_reject_") && r.len() <= 128))
                        || (!matches!(**record, Record::Rejected)
                            && receipt.outcome == "recorded"
                            && receipt.reason.is_none()),
                    "reporting_history_outcome",
                )?;
                require(
                    revision != 1 || matches!(**record, Record::Batch(_)),
                    "reporting_initial_batch_required",
                )?;
                self.accept_record(record, request)?;
                self.receipts
                    .insert(key.into(), (request.clone(), receipt.clone()));
            }
            Entry::Claim {
                intent_ref,
                secret_sha256,
            } => {
                schema::digest(secret_sha256)?;
                let claim_ref = schema::reference("frame", entry)?;
                let intent = self
                    .intents
                    .get_mut(intent_ref)
                    .ok_or(crate::Error("reporting_intent_unknown"))?;
                require(
                    intent.claim_ref.is_none() && intent.outcome.is_none(),
                    "reporting_already_claimed",
                )?;
                intent.claim_ref = Some(claim_ref);
                intent.secret_sha256 = Some(secret_sha256.clone());
            }
            Entry::Outcome {
                intent_ref,
                claim_ref,
                outcome,
            } => {
                let intent = self
                    .intents
                    .get_mut(intent_ref)
                    .ok_or(crate::Error("reporting_intent_unknown"))?;
                require(
                    intent.claim_ref.as_ref() == Some(claim_ref),
                    "reporting_claim_binding",
                )?;
                schema::artifacts(&outcome.artifacts)?;
                if let Some(r) = &outcome.receipt {
                    schema::receipt(r, &intent.binding)?;
                    require(
                        outcome.state == DeliveryState::Delivered,
                        "reporting_fixture_state",
                    )?;
                    require(
                        outcome
                            .artifacts
                            .iter()
                            .all(|a| Some(&a.reference) == r.user_summary_ref.as_ref()),
                        "reporting_summary_binding",
                    )?;
                } else {
                    require(
                        outcome.state != DeliveryState::Delivered
                            && outcome.state != DeliveryState::NotAttempted
                            && outcome.artifacts.is_empty(),
                        "reporting_delivery_evidence",
                    )?;
                }
                if let Some(prior) = &intent.outcome {
                    // Reconciliation only adds a verified fixture receipt/summary/wakeup.
                    require(outcome.receipt.is_some(), "reporting_outcome_regression")?;
                    if let Some(p) = &prior.receipt {
                        let n = outcome.receipt.as_ref().unwrap();
                        require(
                            p.delivery_key == n.delivery_key
                                && p.report_ref == n.report_ref
                                && p.destination_ref == n.destination_ref
                                && p.receipt_id == n.receipt_id
                                && p.message_ref == n.message_ref
                                && p.user_summary_ref
                                    .as_ref()
                                    .is_none_or(|s| n.user_summary_ref.as_ref() == Some(s)),
                            "reporting_receipt_regression",
                        )?;
                        require(
                            wakeup_rank(&n.parent_wakeup) >= wakeup_rank(&p.parent_wakeup),
                            "reporting_wakeup_regression",
                        )?;
                        for a in &prior.artifacts {
                            require(
                                outcome.artifacts.contains(a),
                                "reporting_summary_regression",
                            )?;
                        }
                        if prior == outcome {
                            intent.confirmed_outcome = Some(outcome.clone());
                        }
                    }
                }
                intent.outcome = Some(outcome.clone());
            }
        }
        Ok(())
    }
    fn accept_record(&mut self, record: &Record, request: &Value) -> Result<()> {
        let p = &request["payload"];
        let op = schema::text(&request["operation"])?;
        match record {
            Record::Rejected => (),
            Record::Batch(b) => {
                require(
                    op == "bind_batch" && serde_json::to_value(b)? == *p,
                    "reporting_record_request",
                )?;
                schema::batch(b)?;
                require(
                    !self
                        .batches
                        .values()
                        .any(|prior| prior.batch_id == b.batch_id),
                    "reporting_batch_exists",
                )?;
                if let Some(prior) = self.batches.values().next() {
                    require(
                        prior.workspace_binding == b.workspace_binding
                            && prior.coordination_authority_id == b.coordination_authority_id,
                        "reporting_authority_binding",
                    )?;
                }
                self.batches
                    .insert(schema::reference("batch", b)?, b.clone());
            }
            Record::Handoff {
                publication,
                evidence,
                source,
                artifacts,
            } => {
                require(
                    op == "publish_handoff" && serde_json::to_value(publication)? == *p,
                    "reporting_record_request",
                )?;
                schema::publication(publication)?;
                let batch = self.batch(&publication.batch_ref)?;
                require(
                    batch.selections.iter().any(|s| {
                        s.caller == publication.caller
                            && s.assignment_revision == publication.assignment_revision
                            && s.source_manifest_ref == publication.source_manifest_ref
                    }),
                    "reporting_publication_binding",
                )?;
                require(
                    self.head(&publication.batch_ref, &publication.caller)
                        .as_ref()
                        .map(|(r, _)| r)
                        == publication.supersedes_ref.as_ref(),
                    "reporting_publication_fork",
                )?;
                require(
                    !self
                        .publications
                        .values()
                        .any(|p| p.publication_id == publication.publication_id),
                    "reporting_publication_id",
                )?;
                schema::artifacts(artifacts)?;
                validate_facts(publication, evidence, source, artifacts)?;
                let r = schema::reference("handoff", publication)?;
                self.heads.insert(
                    (publication.batch_ref.clone(), publication.caller.clone()),
                    r.clone(),
                );
                self.publications.insert(r, (**publication).clone());
            }
            Record::Report { report, artifacts } => {
                schema::report(report)?;
                schema::artifacts(artifacts)?;
                require(
                    op == "publish_report"
                        && p["batch_ref"] == serde_json::to_value(&report.batch_ref)?
                        && p["expected_basis_sha256"] == report.basis_sha256,
                    "reporting_record_request",
                )?;
                let batch = self.batch(&report.batch_ref)?;
                require(
                    report.basis.summary_policy == batch.summary_policy
                        && report
                            .basis
                            .rows
                            .iter()
                            .map(|r| &r.selection)
                            .eq(batch.selections.iter()),
                    "reporting_report_selection",
                )?;
                for row in &report.basis.rows {
                    if let Some(publication) = &row.publication {
                        require(
                            publication.batch_ref == report.batch_ref
                                && publication.caller == row.selection.caller
                                && self
                                    .head(&report.batch_ref, &row.selection.caller)
                                    .as_ref()
                                    .map(|(r, _)| r)
                                    == row.publication_ref.as_ref(),
                            "reporting_report_publication_binding",
                        )?;
                        validate_facts(publication, &row.evidence, &row.source, artifacts)?;
                    }
                }
                require(
                    self.report_by_key(&report.logical_summary_key).is_none(),
                    "reporting_duplicate_report",
                )?;
                let r = schema::reference("report", report)?;
                self.report_order.push(r.clone());
                self.reports.insert(r, (**report).clone());
            }
            Record::ReportAlias { report_ref } => {
                let r = self.report(report_ref)?;
                require(
                    op == "publish_report"
                        && p["batch_ref"] == serde_json::to_value(&r.batch_ref)?
                        && p["expected_basis_sha256"] == r.basis_sha256,
                    "reporting_record_request",
                )?;
            }
            Record::Intent(b) => {
                let report = self.report(&b.report_ref)?;
                let batch = self.batch(&b.batch_ref)?;
                require(
                    op == "prepare_delivery"
                        && p["batch_ref"] == serde_json::to_value(&b.batch_ref)?
                        && p["report_ref"] == serde_json::to_value(&b.report_ref)?
                        && report.batch_ref == b.batch_ref,
                    "reporting_record_request",
                )?;
                require(
                    b.destination_ref == schema::reference("batch", &batch.destination)?
                        && b.delivery_key
                            == schema::hash(
                                "delivery-key",
                                &json!({"logical_summary_key":report.logical_summary_key,"destination_ref":b.destination_ref}),
                            )?,
                    "reporting_delivery_key",
                )?;
                require(
                    !self
                        .intents
                        .values()
                        .any(|i| i.binding.delivery_key == b.delivery_key),
                    "reporting_duplicate_intent",
                )?;
                let reference = schema::reference("frame", b)?;
                self.intents.insert(
                    reference.clone(),
                    Intent {
                        reference,
                        binding: b.clone(),
                        claim_ref: None,
                        secret_sha256: None,
                        outcome: None,
                        confirmed_outcome: None,
                    },
                );
            }
            Record::IntentAlias { intent_ref } => {
                let i = self
                    .intents
                    .get(intent_ref)
                    .ok_or(crate::Error("reporting_intent_unknown"))?;
                require(
                    op == "prepare_delivery"
                        && p["batch_ref"] == serde_json::to_value(&i.binding.batch_ref)?
                        && p["report_ref"] == serde_json::to_value(&i.binding.report_ref)?,
                    "reporting_record_request",
                )?;
            }
        }
        Ok(())
    }
}
fn validate_facts(
    p: &Publication,
    evidence: &[ArtifactResolution],
    source: &SourceResolution,
    artifacts: &[RetainedArtifact],
) -> Result<()> {
    require(
        source.source_manifest_ref == p.source_manifest_ref,
        "reporting_source_binding",
    )?;
    let mut refs = p.evidence_refs.clone();
    for c in &p.body.reported_checks {
        refs.extend(c.evidence_refs.clone());
    }
    refs.sort();
    refs.dedup();
    require(
        evidence.iter().map(|e| &e.reference).eq(refs.iter()),
        "reporting_evidence_binding",
    )?;
    for e in evidence {
        require(
            (e.outcome == ResolutionOutcome::Resolved)
                == artifacts.iter().any(|a| a.reference == e.reference),
            "reporting_evidence_artifact",
        )?;
    }
    Ok(())
}
fn wakeup_rank(w: &Wakeup) -> u8 {
    match w {
        Wakeup::Unestablished => 0,
        Wakeup::Scheduled => 1,
        Wakeup::Observed => 2,
    }
}
fn frame_path(revision: usize) -> PathBuf {
    Path::new(DIRECTORY).join(format!("{revision:06}.json"))
}

pub(super) fn load(root: &Path, guard: &WorkspaceGuard, authority: &str) -> Result<History> {
    guard.validate_for(root)?;
    let result = load_inner(root, guard, authority);
    result.map_err(|e| match e.code() {
        "input_or_storage_unavailable"
        | "reporting_authority_mismatch"
        | "reporting_workspace_binding_changed" => e,
        _ => crate::Error("reporting_history_corrupt_or_unsupported"),
    })
}
fn load_inner(root: &Path, guard: &WorkspaceGuard, authority: &str) -> Result<History> {
    let directory = read_fs::managed(root, Path::new(DIRECTORY), true)?;
    let mut names = Vec::new();
    let mut bytes = 0;
    match std::fs::read_dir(directory) {
        Ok(entries) => {
            for (i, entry) in entries.enumerate() {
                require(i < MAX_ENTRIES, "reporting_history_entries")?;
                let name = entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| crate::Error("reporting_history_name"))?;
                let path = read_fs::managed(root, &Path::new(DIRECTORY).join(&name), false)?;
                let raw = read_fs::read_regular(&path, schema::MAX)?;
                bytes += raw.len();
                require(bytes <= MAX_HISTORY, "reporting_history_limit")?;
                if name.starts_with(".handoff-") && name.ends_with(".tmp") {
                    continue;
                }
                names.push((name, raw));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    names.sort_by(|a, b| a.0.cmp(&b.0));
    require(names.len() <= 128, "reporting_frame_limit")?;
    let mut h = History {
        authority: authority.into(),
        frames: Vec::new(),
        previous: Value::Null,
        time: 0,
        receipts: BTreeMap::new(),
        batches: BTreeMap::new(),
        publications: BTreeMap::new(),
        heads: BTreeMap::new(),
        reports: BTreeMap::new(),
        report_order: Vec::new(),
        intents: BTreeMap::new(),
    };
    for (name, raw) in names {
        let revision = h.revision() + 1;
        let path = frame_path(revision);
        require(
            path.file_name().unwrap() == name.as_str(),
            "reporting_history_gap",
        )?;
        let frame: Frame = serde_json::from_value(codec::decode(&raw)?)?;
        require(
            schema::bounded(&frame)? == raw
                && frame.payload.contract == CONTRACT
                && frame.payload.revision == revision
                && frame.payload.previous == h.previous
                && schema::hash("frame", &frame.payload)? == frame.sha256,
            "reporting_history_digest",
        )?;
        require(
            frame.payload.authority_id == authority,
            "reporting_authority_mismatch",
        )?;
        h.check_clock(frame.payload.at_unix_ms)?;
        if let Entry::Mutation { request, .. } = &frame.payload.entry {
            require(
                request["at_unix_ms"] == frame.payload.at_unix_ms,
                "reporting_history_clock_binding",
            )?;
        }
        h.accept(&frame.payload.entry, revision)?;
        h.time = frame.payload.at_unix_ms;
        h.previous = json!(frame.sha256);
        h.frames.push((path, raw));
    }
    for batch in h.batches.values() {
        projection::progress(root, guard, batch, h.time)?;
    }
    Ok(h)
}
