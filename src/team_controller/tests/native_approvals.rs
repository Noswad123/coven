//! Selected controlled-fixture DATA, never production approval issuance.
use super::*;
use serde::{Deserialize, Deserializer, Serialize};
fn required<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::deserialize(d)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Gate {
    Contributions,
    Review,
    Human,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Consume,
    Verify,
    HumanDecision,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Consume,
    Pass,
    Accept,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Rule {
    NamedContribution,
    SelectedCandidateVerifierVector,
    SelectedCandidateActualPass,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    gate: Gate,
    operation: Operation,
    verdict: Verdict,
    caller: Caller,
    key: String,
    rule: Rule,
    #[serde(deserialize_with = "required")]
    support_key: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lineage {
    old: ExactRef,
    new: ExactRef,
    old_vector: ExactRef,
    new_vector: ExactRef,
    predecessor: Caller,
    replacement: Caller,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    version: u64,
    label: String,
    workspace: c::wire::Workspace,
    authority: String,
    run: String,
    batches: Vec<ExactRef>,
    #[serde(deserialize_with = "required")]
    lineage: Option<Lineage>,
    original_from: u64,
    original_through: u64,
    commands: Vec<Command>,
}
impl Record {
    pub(super) fn validate_queued_policy(
        &self,
        delegation: &t::QueuedDelegation,
    ) -> crate::Result<()> {
        require(
            self.original_from == delegation.from
                && self.original_through == delegation.through
                && self.workspace == delegation.workspace
                && self.authority == delegation.authority,
            "dispatcher_original_policy_changed",
        )
    }
    fn selected(catalog: &Value) -> crate::Result<Self> {
        let batches = selected_batches(catalog);
        require(
            !batches.is_empty() && batches.len() <= 2,
            "controlled_approval_batches",
        )?;
        let selected = batches.last().unwrap();
        let caller = |purpose: &str, index: usize| -> crate::Result<Caller> {
            selected
                .pins
                .iter()
                .filter(|p| p.role.purpose == purpose)
                .nth(index)
                .map(|p| p.role.caller.clone())
                .ok_or(crate::Error("controlled_approval_roles"))
        };
        let lineage = if batches.len() == 2 {
            Some(Lineage {
                old: batches[0].batch_ref.clone(),
                new: selected.batch_ref.clone(),
                old_vector: batches[0].batch.authorized_batch_vector_ref.clone(),
                new_vector: selected.batch.authorized_batch_vector_ref.clone(),
                predecessor: batches[0].pins[3].role.caller.clone(),
                replacement: selected.pins[3].role.caller.clone(),
            })
        } else {
            None
        };
        Ok(Self {
            version: 1,
            label: "selected-scripted-approvals-v1".into(),
            workspace: serde_json::from_value(catalog["workspace"].clone())?,
            authority: catalog["authority_id"]
                .as_str()
                .ok_or(crate::Error("controlled_approval_authority"))?
                .into(),
            run: selected.batch.sender.run_id.clone(),
            batches: batches.iter().map(|b| b.batch_ref.clone()).collect(),
            lineage,
            // NEW explicit fixture enrollment input. Never derive from a run,
            // request timestamp/hash, or a newly opened controller allowance.
            original_from: 10,
            original_through: 240010,
            commands: vec![
                Command {
                    gate: Gate::Contributions,
                    operation: Operation::Consume,
                    verdict: Verdict::Consume,
                    caller: caller("contribute", 0)?,
                    key: "operator-consume-a".into(),
                    rule: Rule::NamedContribution,
                    support_key: None,
                },
                Command {
                    gate: Gate::Contributions,
                    operation: Operation::Consume,
                    verdict: Verdict::Consume,
                    caller: caller("contribute", 1)?,
                    key: "operator-consume-b".into(),
                    rule: Rule::NamedContribution,
                    support_key: None,
                },
                Command {
                    gate: Gate::Review,
                    operation: Operation::Verify,
                    verdict: Verdict::Pass,
                    caller: caller("verify", 0)?,
                    key: "operator-pass".into(),
                    rule: Rule::SelectedCandidateVerifierVector,
                    support_key: None,
                },
                Command {
                    gate: Gate::Human,
                    operation: Operation::HumanDecision,
                    verdict: Verdict::Accept,
                    caller: caller("compose", 0)?,
                    key: "operator-accept".into(),
                    rule: Rule::SelectedCandidateActualPass,
                    support_key: Some("operator-pass".into()),
                },
            ],
        })
    }
    pub(super) fn enroll(root: &Path, catalog: &Value) -> crate::Result<()> {
        let path = root.join("normal-semantic-approvals.json");
        require(!path.exists(), "controlled_approval_already_enrolled")?;
        write_owned(&path, &serde_json::to_value(Self::selected(catalog)?)?);
        Ok(())
    }
    pub(super) fn restore(root: &Path, catalog: &Value) -> crate::Result<Self> {
        let record: Self =
            serde_json::from_value(read_owned(&root.join("normal-semantic-approvals.json"))?)?;
        // Exact selected fixture policy rejects duplicate commands, wildcards,
        // alternate labels/rules/intervals and unrelated callers/batches/lineage.
        require(
            record == Self::selected(catalog)?,
            "controlled_approval_selection",
        )?;
        Ok(record)
    }
    pub(super) fn freeze(
        &self,
        gate: t::InputGate,
        request: &Request,
        state: &State,
        engine: &NativeCoordination,
        batch: &ExactRef,
        operator: &ExactRef,
        used: &mut std::collections::BTreeSet<String>,
        unit: &t::ControlUnit,
    ) -> crate::Result<Box<dyn SemanticAuthority>> {
        unit.check()?;
        request.validate()?;
        require(
            request.authority_id == self.authority
                && self.batches.contains(batch)
                && request.at_unix_ms >= self.original_from
                && request.at_unix_ms <= self.original_through,
            "controlled_approval_scope",
        )?;
        let command = self
            .commands
            .iter()
            .find(|c| c.key == request.request_id)
            .ok_or(crate::Error("controlled_approval_command"))?;
        require(
            !used.contains(&command.key),
            "controlled_approval_occurrence_spent",
        )?;
        match (&command.rule, gate, &request.control) {
            (Rule::NamedContribution, t::InputGate::Contributions, Control::Consume(p)) => {
                let b = service::binding(state, &command.caller)
                    .map_err(|_| crate::Error("controlled_approval_binding"))?;
                require(
                    p.caller == b.caller
                        && p.assignment_revision == b.assignment_revision
                        && p.seal_ref == b.seal_ref
                        && p.result_artifact_ref == b.result_artifact_ref
                        && p.source_manifest_ref == b.source_manifest_ref,
                    "controlled_approval_binding",
                )?;
            }
            (
                Rule::SelectedCandidateVerifierVector,
                t::InputGate::IndependentReview,
                Control::Verify(p),
            ) => {
                require(
                    p.decision == ReviewDecision::Pass
                        && state.candidate.as_ref() == Some(&p.candidate)
                        && service::binding(state, &command.caller).ok().as_ref()
                            == Some(&p.verifier),
                    "controlled_approval_binding",
                )?;
                require(
                    state
                        .slot(&p.candidate.caller)
                        .ok()
                        .and_then(|s| s.selection.as_ref())
                        .and_then(|s| s.composition_vector_ref.as_ref())
                        == Some(&p.composition_vector_ref),
                    "controlled_approval_vector",
                )?;
            }
            (
                Rule::SelectedCandidateActualPass,
                t::InputGate::HumanDecision,
                Control::HumanDecision(p),
            ) => {
                let history = store::load(engine.caller())
                    .map_err(|_| crate::Error("controlled_approval_support"))?;
                let latest_entry = history.entries.values().filter(|e| e.confirmed
                    && e.stage.receipt.as_ref().is_some_and(|r| r.outcome == Outcome::Recorded)
                    && e.stage.request.as_ref().is_some_and(|r| matches!(&r.control, Control::Verify(v) if v.candidate == p.candidate)))
                    .max_by_key(|e| e.stage.revision);
                require(latest_entry.and_then(|e| e.stage.request.as_ref()).is_some_and(|r| command.support_key.as_ref() == Some(&r.request_id)
                    && matches!(&r.control, Control::Verify(v) if v.decision == ReviewDecision::Pass)), "controlled_approval_support_occurrence")?;
                let pass = history
                    .entries
                    .get(command.support_key.as_ref().unwrap())
                    .filter(|e| e.confirmed)
                    .and_then(|e| e.stage.receipt.as_ref())
                    .and_then(|r| r.record_ref.as_ref());
                let latest = service::latest(state, &p.candidate, "verify").map(|(r, _, _)| r);
                require(
                    p.decision == HumanDecision::Accept
                        && p.candidate.caller == command.caller
                        && state.candidate.as_ref() == Some(&p.candidate)
                        && p.supporting_verification_ref.as_ref() == pass
                        && pass.is_some()
                        && pass == latest,
                    "controlled_approval_support",
                )?;
                require(
                    state
                        .slot(&command.caller)
                        .ok()
                        .and_then(|s| s.selection.as_ref())
                        .and_then(|s| s.composition_vector_ref.as_ref())
                        == Some(&p.composition_vector_ref),
                    "controlled_approval_vector",
                )?;
            }
            _ => return Err(crate::Error("controlled_approval_rule")),
        }
        let selection = engine
            .caller()
            .host
            .controller_semantic_selection_snapshot(
                crate::coordination::native::SemanticSelectionBinding {
                    request,
                    batch,
                    operator,
                },
            )?;
        let identity = crate::coordination::native::SemanticIdentity::new();
        let generation = crate::coordination::native::SemanticGeneration::new();
        let approval = crate::coordination::native::SemanticApproval::enroll(
            request,
            &identity,
            &generation,
            self.original_from,
            self.original_through,
            selection,
        )?;
        unit.check()?;
        used.insert(command.key.clone());
        Ok(Box::new(ScriptAuthority {
            request: request.clone(),
            identity,
            _generation: generation,
            approval,
        }))
    }
}

#[test]
fn selected_approval_record_is_closed_original_policy_data_not_a_recovered_grant() {
    let f = Flow::new();
    let root = f.d.f.dir.path();
    let catalog = f.d.disk.catalog().unwrap();
    assert!(
        Record::restore(root, &catalog).is_err(),
        "missing must not auto-enroll"
    );
    Record::enroll(root, &catalog).unwrap();
    assert!(Record::enroll(root, &catalog).is_err());
    let original = serde_json::to_value(Record::restore(root, &catalog).unwrap()).unwrap();
    for change in 0..14 {
        let mut value = original.clone();
        match change {
            0 => value["unknown"] = json!(true),
            1 => value["version"] = json!(2),
            2 => value["label"] = json!("not-the-selected-label"),
            3 => value["authority"] = json!("foreign"),
            4 => value["run"] = json!("foreign"),
            5 => value["batches"] = json!([]),
            6 => value["original_from"] = json!(11),
            7 => value["original_through"] = json!(240011),
            8 => {
                let duplicate = value["commands"][0].clone();
                value["commands"].as_array_mut().unwrap().push(duplicate);
            }
            9 => value["commands"][0]["rule"] = json!("wildcard"),
            10 => value["commands"][0]["caller"]["assignment_id"] = json!("*"),
            11 => value["commands"][0]["key"] = json!("*"),
            12 => {
                value.as_object_mut().unwrap().remove("lineage");
            }
            _ => value["commands"][3]["support_key"] = json!("not-the-actual-pass"),
        }
        write_owned(&root.join("normal-semantic-approvals.json"), &value);
        assert!(Record::restore(root, &catalog).is_err(), "change={change}");
    }
    let raw = String::from_utf8(encode(&original).unwrap()).unwrap();
    let duplicate = raw.replacen("\"version\":1", "\"version\":1,\"version\":1", 1);
    fs::write(root.join("normal-semantic-approvals.json"), duplicate).unwrap();
    assert!(Record::restore(root, &catalog).is_err());
    write_owned(&root.join("normal-semantic-approvals.json"), &original);
    assert!(Record::restore(root, &catalog).is_ok());
}
