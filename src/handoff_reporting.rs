//! Bounded manual/fixture v1 publication. Its behavior is unchanged by `native`.
//! The separate native extension never grants execution or human acceptance.
mod delivery;
pub mod native;
mod projection;
mod schema;
mod store;
mod types;

pub use delivery::{Adapter, AdapterOutcome, DispatchPermit, ManualAdapter};
pub use types::*;

use crate::{Result, error::require, read_fs, storage::WorkspaceGuard};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

pub const CONTRACT: &str = "coven.handoff-reporting.v1";
const WAIT: Duration = Duration::from_secs(3);

/// Injected by the trusted cooperating controller, never constructed from JSON.
pub trait TrustedController {
    fn authorize(&self, operation: &str, input: &Value) -> Result<()>;
}

/// Must resolve only explicit selected refs; never discover paths or call transport.
pub trait SelectedArtifactResolver {
    fn resolve(&self, reference: &ExactRef) -> Result<ArtifactOutcome>;
}
pub trait SourceFacts {
    fn currentness(&self, selection: &Selection) -> Result<SourceResolution>;
}
pub struct UnestablishedSources;
impl SourceFacts for UnestablishedSources {
    fn currentness(&self, selection: &Selection) -> Result<SourceResolution> {
        Ok(SourceResolution {
            source_manifest_ref: selection.source_manifest_ref.clone(),
            outcome: SourceOutcome::Unestablished,
            evidence_class: SourceClass::ControllerAsserted,
        })
    }
}
/// Controlled fixture receiver only. Lookup must be exact-key, durable and effect-free.
pub trait FixtureReceiver {
    fn lookup(&self, binding: &DeliveryBinding) -> Result<Option<FixtureReceipt>>;
}

pub struct Controller<'a> {
    root: &'a Path,
    caller: &'a dyn TrustedController,
    artifacts: &'a dyn SelectedArtifactResolver,
    sources: &'a dyn SourceFacts,
}
impl<'a> Controller<'a> {
    pub fn new(
        root: &'a Path,
        caller: &'a dyn TrustedController,
        artifacts: &'a dyn SelectedArtifactResolver,
        sources: &'a dyn SourceFacts,
    ) -> Self {
        Self {
            root,
            caller,
            artifacts,
            sources,
        }
    }

    pub fn apply(&self, raw: &[u8]) -> Result<MutationReport> {
        self.apply_with(raw, &crate::storage::SystemEvidenceIo)
    }

    fn apply_with(
        &self,
        raw: &[u8],
        io: &impl crate::storage::EvidenceIo,
    ) -> Result<MutationReport> {
        let request = schema::request(raw)?;
        self.caller
            .authorize(schema::text(&request["operation"])?, &request)?;
        let root = read_fs::workspace(self.root)?;
        // Never create coordination/ledger/lock as a side effect of reporting.
        let guard = WorkspaceGuard::existing(&root, WAIT)?;
        let mut history = store::load(&root, &guard, schema::text(&request["authority_id"])?)?;
        if let Some(receipt) = history.replay(&request)? {
            let durability = history.confirm(&guard, io)?;
            return Ok(MutationReport {
                receipt,
                durability,
            });
        }
        history.check_clock(request["at_unix_ms"].as_u64().unwrap())?;
        require(
            request["expected_revision"] == history.revision(),
            "reporting_revision_conflict",
        )?;
        let prepared = self.prepare(&root, &guard, &history, &request);
        let (record, reason) = match prepared {
            Ok(record) => (record, None),
            Err(error) if error.code().starts_with("reporting_reject_") => {
                (store::Record::Rejected, Some(error.code().to_owned()))
            }
            Err(error) => return Err(error),
        };
        let record_ref = record.reference()?;
        let receipt = MutationReceipt {
            contract: CONTRACT.into(),
            authority_id: history.authority.clone(),
            request_id: schema::text(&request["request_id"])?.into(),
            request_sha256: schema::hash("frame", &request)?,
            revision: history.revision() + 1,
            outcome: if reason.is_some() {
                "rejected"
            } else {
                "recorded"
            }
            .into(),
            reason,
            record_ref,
        };
        let durability = history.append(
            &guard,
            store::Entry::Mutation {
                request: request.clone(),
                receipt: receipt.clone(),
                record: Box::new(record),
            },
            request["at_unix_ms"].as_u64().unwrap(),
            io,
        )?;
        Ok(MutationReport {
            receipt,
            durability,
        })
    }

    fn prepare(
        &self,
        root: &Path,
        guard: &WorkspaceGuard,
        h: &store::History,
        req: &Value,
    ) -> Result<store::Record> {
        let p = &req["payload"];
        match schema::text(&req["operation"])? {
            "bind_batch" => {
                let batch: Batch = serde_json::from_value(p.clone())?;
                require(
                    !h.batches.values().any(|b| b.batch_id == batch.batch_id),
                    "reporting_reject_batch_exists",
                )?;
                let progress =
                    projection::progress(root, guard, &batch, req["at_unix_ms"].as_u64().unwrap())?;
                require(
                    progress["binding"] == serde_json::to_value(&batch.workspace_binding)?,
                    "reporting_reject_workspace_binding",
                )?;
                require(
                    progress["runs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r["run"]["run_id"] == batch.run_id),
                    "reporting_reject_run_missing",
                )?;
                for selection in &batch.selections {
                    require(
                        projection::binding(selection, &progress).0 == Binding::Matching,
                        "reporting_reject_selection_binding",
                    )?;
                }
                Ok(store::Record::Batch(batch))
            }
            "publish_handoff" => {
                let publication: Publication = serde_json::from_value(p.clone())?;
                let batch = h.batch(&publication.batch_ref)?;
                let selection = batch
                    .selections
                    .iter()
                    .find(|s| s.caller == publication.caller)
                    .ok_or(crate::Error("reporting_reject_unselected_caller"))?;
                require(
                    selection.assignment_revision == publication.assignment_revision
                        && selection.source_manifest_ref == publication.source_manifest_ref,
                    "reporting_reject_publication_binding",
                )?;
                let progress =
                    projection::progress(root, guard, batch, req["at_unix_ms"].as_u64().unwrap())?;
                require(
                    projection::binding(selection, &progress).0 == Binding::Matching,
                    "reporting_reject_selection_binding",
                )?;
                let head = h.head(&publication.batch_ref, &publication.caller);
                require(
                    head.as_ref().map(|(r, _)| r) == publication.supersedes_ref.as_ref(),
                    "reporting_reject_publication_fork",
                )?;
                require(
                    !h.publications
                        .values()
                        .any(|p| p.publication_id == publication.publication_id),
                    "reporting_reject_publication_id",
                )?;
                let first = projection::resolve_publication(self, selection, &publication)?;
                let second = projection::resolve_publication(self, selection, &publication)?;
                require(first == second, "reporting_external_drift")?;
                Ok(store::Record::Handoff {
                    publication: Box::new(publication),
                    evidence: first.0,
                    source: first.1,
                    artifacts: first.2,
                })
            }
            "publish_report" => {
                let reference = serde_json::from_value(p["batch_ref"].clone())?;
                let preview = projection::derive(
                    self,
                    root,
                    guard,
                    h,
                    &reference,
                    req["at_unix_ms"].as_u64().unwrap(),
                )?;
                require(
                    preview.basis_sha256 == schema::text(&p["expected_basis_sha256"])?,
                    "reporting_reject_basis_changed",
                )?;
                let again = projection::derive(
                    self,
                    root,
                    guard,
                    h,
                    &reference,
                    req["at_unix_ms"].as_u64().unwrap(),
                )?;
                require(preview == again, "reporting_external_drift")?;
                if let Some((reference, _)) = h.report_by_key(&preview.logical_summary_key) {
                    Ok(store::Record::ReportAlias {
                        report_ref: reference,
                    })
                } else {
                    Ok(store::Record::Report {
                        report: Box::new(preview.report),
                        artifacts: preview.artifacts,
                    })
                }
            }
            "prepare_delivery" => {
                let batch_ref: ExactRef = serde_json::from_value(p["batch_ref"].clone())?;
                let report_ref: ExactRef = serde_json::from_value(p["report_ref"].clone())?;
                let batch = h.batch(&batch_ref)?;
                let report = h.report(&report_ref)?;
                require(
                    report.batch_ref == batch_ref,
                    "reporting_reject_report_binding",
                )?;
                let destination_ref = schema::reference("batch", &batch.destination)?;
                let delivery_key = schema::hash(
                    "delivery-key",
                    &json!({"logical_summary_key":report.logical_summary_key,"destination_ref":destination_ref}),
                )?;
                if let Some(intent) = h
                    .intents
                    .values()
                    .find(|i| i.binding.delivery_key == delivery_key)
                {
                    return Ok(store::Record::IntentAlias {
                        intent_ref: intent.reference.clone(),
                    });
                }
                Ok(store::Record::Intent(DeliveryBinding {
                    batch_ref,
                    report_ref,
                    destination_ref,
                    delivery_key,
                }))
            }
            _ => unreachable!("request schema is closed"),
        }
    }

    pub fn preview(&self, raw: &[u8]) -> Result<Preview> {
        let selector = schema::batch_selector(raw)?;
        let root = read_fs::workspace(self.root)?;
        let guard = WorkspaceGuard::existing(&root, WAIT)?;
        let h = store::load(&root, &guard, schema::text(&selector["authority_id"])?)?;
        projection::derive(
            self,
            &root,
            &guard,
            &h,
            &serde_json::from_value(selector["batch_ref"].clone())?,
            selector["now_unix_ms"].as_u64().unwrap(),
        )
    }
    pub fn lookup(&self, raw: &[u8]) -> Result<Value> {
        lookup(self.root, raw)
    }
    pub fn status(&self, raw: &[u8]) -> Result<Value> {
        status(self.root, raw)
    }
}

pub fn lookup(root: &Path, raw: &[u8]) -> Result<Value> {
    let q = schema::lookup_selector(raw)?;
    let root = read_fs::workspace(root)?;
    let guard = WorkspaceGuard::existing(&root, WAIT)?;
    let h = store::load(&root, &guard, schema::text(&q["authority_id"])?)?;
    require(!h.frames.is_empty(), "reporting_authority_unknown")?;
    let receipt = h
        .receipts
        .get(schema::text(&q["request_id"])?)
        .map(|(_, r)| r);
    Ok(
        json!({"contract":CONTRACT,"outcome":if receipt.is_some(){"found"}else{"not_found"},"receipt":receipt}),
    )
}
pub fn status(root: &Path, raw: &[u8]) -> Result<Value> {
    let q = schema::batch_selector(raw)?;
    let root = read_fs::workspace(root)?;
    let guard = WorkspaceGuard::existing(&root, WAIT)?;
    let h = store::load(&root, &guard, schema::text(&q["authority_id"])?)?;
    let reference: ExactRef = serde_json::from_value(q["batch_ref"].clone())?;
    let batch = h.batch(&reference)?;
    let heads: Vec<_> = batch
        .selections
        .iter()
        .filter_map(|s| {
            h.head(&reference, &s.caller)
                .map(|(r, _)| json!({"caller":s.caller,"publication_ref":r}))
        })
        .collect();
    let latest = h
        .report_order
        .iter()
        .rev()
        .find(|r| h.reports[*r].batch_ref == reference);
    let deliveries: Vec<_> = h
        .intents
        .values()
        .filter(|i| i.binding.batch_ref == reference)
        .map(|i| i.row())
        .collect();
    let value = json!({"contract":CONTRACT,"authority_id":h.authority,"revision":h.revision(),"batch_ref":reference,"publication_heads":heads,"latest_report_ref":latest,"deliveries":deliveries,"native_qualified":false,"automatic_delivery_supported":false,"read_only":true});
    schema::bounded(&value)?;
    Ok(value)
}

#[cfg(test)]
mod tests;
