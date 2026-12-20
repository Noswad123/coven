use super::*;
use crate::{
    context_packets::{self, SelectedFile},
    native_delivery::wire::Caller,
};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    Contribute,
    Compose,
    Verify,
    Investigate,
    Orchestrate,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Class {
    Rule,
    AcceptedContract,
    Requirement,
    Dependency,
    Decision,
    Evidence,
    Candidate,
    Contribution,
    Background,
    Proposal,
}
impl Class {
    fn requirement(&self) -> Option<&'static str> {
        match self {
            Self::Rule => Some("rules"),
            Self::AcceptedContract => Some("contracts"),
            Self::Requirement => Some("criteria"),
            Self::Dependency => Some("dependencies"),
            Self::Decision => Some("decisions"),
            Self::Evidence => Some("evidence"),
            _ => None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    ReadFile,
    SearchFiles,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Applicability {
    pub reference: ExactRef,
    pub valid_from: u64,
    pub valid_until: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub reference: ExactRef,
    pub root_index: usize,
    pub path: String,
    pub bytes: u64,
    pub class: Class,
    pub audiences: Vec<Purpose>,
    pub allowed: bool,
    pub current: bool,
    pub applicability: Option<Applicability>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RoleInputs {
    Ordinary,
    Compose {
        contributors: Vec<ExactRef>,
    },
    Verify {
        candidate: ExactRef,
        producer_attempt_ids: Vec<String>,
        fresh_context: bool,
    },
}
/// Complete host-selected assignment, not deserializable worker data. The host
/// must resolve all applicable instructions and deny every private tree explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostSelection {
    pub basis: ExactRef,
    pub generation: ExactRef,
    pub purpose: Purpose,
    pub roots: Vec<String>,
    pub private_trees: Vec<String>,
    pub sources: Vec<Source>,
    pub actions: Vec<Action>,
    pub role: RoleInputs,
    pub exclusions: Vec<(ExactRef, String)>,
    pub applicability: Vec<Applicability>,
    pub decisions: Vec<Applicability>,
}
/// This seam is trusted host code, never a public plugin or JSON allow-catalog.
/// Must perform local policy selection only, including current decision horizons.
pub(crate) trait SourceHost {
    fn select(&self, caller: &Caller, revision: u64) -> Result<HostSelection>;
}
pub struct SourceResolver {
    host: Box<dyn SourceHost>,
    freshness: u64,
    #[cfg(test)]
    current_reads: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
}
pub struct ResolvedSources {
    packet: Value,
    manifest: Value,
    manifest_ref: ExactRef,
    selection: HostSelection,
    reads: Vec<SelectedFile>,
}
/// Only actual anchored checks construct this capability. Retained JSON is data.
pub struct SourceCheck {
    data: Value,
    reference: ExactRef,
}
impl SourceCheck {
    pub fn data(&self) -> &Value {
        &self.data
    }
    pub fn reference(&self) -> &ExactRef {
        &self.reference
    }
}
impl ResolvedSources {
    pub fn packet(&self) -> &Value {
        &self.packet
    }
    pub fn manifest(&self) -> &Value {
        &self.manifest
    }
    pub fn manifest_ref(&self) -> &ExactRef {
        &self.manifest_ref
    }
}
struct Catalog(Value);
impl context_packets::SelectionAuthority for Catalog {
    fn select(&self, _: &Value, _: u64) -> Result<Value> {
        Ok(self.0.clone())
    }
}
impl SourceResolver {
    pub(crate) fn provision(host: Box<dyn SourceHost>, freshness: u64) -> Result<Self> {
        require(
            (1..=300_000).contains(&freshness),
            "native_sources_freshness",
        )?;
        Ok(Self {
            host,
            freshness,
            #[cfg(test)]
            current_reads: None,
        })
    }
    #[cfg(test)]
    pub(crate) fn controlled_reads(
        mut self,
        counter: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        self.current_reads = Some(counter);
        self
    }
    pub fn resolve(
        &self,
        caller: &Caller,
        revision: u64,
        question: &str,
        now: u64,
    ) -> Result<(ResolvedSources, SourceCheck)> {
        require(now <= SAFE, "native_sources_time")?;
        require(revision <= SAFE, "native_sources_revision")?;
        crate::coordination::wire::caller(&json!(caller))?;
        let selection = self.host.select(caller, revision)?;
        let (catalog, request) = selection.packet_inputs(caller, revision, question)?;
        // The original stamps span packet construction, not merely its last read.
        let reads = selection.read()?;
        let report = context_packets::resolve(&codec::canonical(&request)?, &Catalog(catalog));
        require(!report["packet"].is_null(), "native_sources_packet_blocked")?;
        let packet = report["packet"].clone();
        let files: Vec<_> = selection.sources.iter().zip(&reads).map(|(s, f)| json!({
            "root_index":s.root_index,"path":s.path,"bytes":f.bytes.len(),
            "sha256":codec::bytes_hash(&f.bytes),"root_identity":f.root_identity,"file_identity":f.file_identity
        })).collect();
        let packet_ref = raw_ref(&codec::canonical(&packet)?);
        let manifest = json!({"caller":caller,"assignment_revision":revision,
            "selection_basis_ref":selection.basis,"packet_ref":packet_ref,"roots":selection.roots,
            "files":files,"policy_sha256":codec::structured_hash("policy", &selection.policy())?,
            "context_sha256":packet["context_sha256"],"inputs_sha256":packet["inputs_sha256"]});
        require(
            codec::canonical(&manifest)?.len() <= 256 * 1024,
            "native_sources_manifest_limit",
        )?;
        let resolved = ResolvedSources {
            manifest_ref: reference("source-manifest", &manifest)?,
            manifest,
            packet,
            selection,
            reads,
        };
        let check = self.check(&resolved, now)?;
        Ok((resolved, check))
    }
    fn current(&self, selected: &ResolvedSources) -> Result<()> {
        let caller: Caller = serde_json::from_value(selected.manifest["caller"].clone())?;
        let revision = selected.manifest["assignment_revision"].as_u64().unwrap();
        require(
            self.host.select(&caller, revision)? == selected.selection,
            "native_sources_generation_changed",
        )?;
        #[cfg(test)]
        if let Some(counter) = &self.current_reads {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        require(
            selected.selection.read()? == selected.reads,
            "native_sources_drift",
        )?;
        require(
            self.host.select(&caller, revision)? == selected.selection,
            "native_sources_generation_changed",
        )?;
        #[cfg(test)]
        if let Some(counter) = &self.current_reads {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        require(
            selected.selection.read()? == selected.reads,
            "native_sources_drift",
        )
    }
    pub fn check(&self, selected: &ResolvedSources, now: u64) -> Result<SourceCheck> {
        require(now <= SAFE, "native_sources_time")?;
        self.current(selected)?;
        let mut until = now.saturating_add(self.freshness).min(SAFE);
        let mut applicability = Vec::new();
        let mut decisions = Vec::new();
        for s in &selected.selection.sources {
            if let Some(a) = &s.applicability {
                require(
                    a.valid_from <= now && now <= a.valid_until && a.valid_until <= SAFE,
                    "native_sources_expired_or_future",
                )?;
                until = until.min(a.valid_until);
                applicability.push(a.reference.clone());
            }
            if s.class == Class::Decision {
                decisions.push(s.reference.clone());
            }
        }
        for (facts, refs) in [
            (&selected.selection.applicability, &mut applicability),
            (&selected.selection.decisions, &mut decisions),
        ] {
            for a in facts {
                require(
                    a.valid_from <= now && now <= a.valid_until && a.valid_until <= SAFE,
                    "native_sources_expired_or_future",
                )?;
                until = until.min(a.valid_until);
                refs.push(a.reference.clone());
            }
        }
        applicability.sort();
        applicability.dedup();
        decisions.sort();
        decisions.dedup();
        require(
            applicability.len() <= 256 && decisions.len() <= 256,
            "native_sources_ref_limit",
        )?;
        let data = json!({"caller":selected.manifest["caller"],"assignment_revision":selected.manifest["assignment_revision"],
            "source_manifest_ref":selected.manifest_ref,"checked_at_unix_ms":now,"valid_until_unix_ms":until,
            "currentness":"current","applicability_generation":selected.selection.generation,
            "applicability_refs":applicability,"decision_refs":decisions});
        Ok(SourceCheck {
            reference: reference("source-check", &data)?,
            data,
        })
    }
    /// Revalidates live bytes/generation without extending the ORIGINAL horizon.
    pub fn validate(
        &self,
        selected: &ResolvedSources,
        check: &SourceCheck,
        now: u64,
    ) -> Result<()> {
        require(
            now <= SAFE
                && check.data["source_manifest_ref"] == json!(selected.manifest_ref)
                && check.data["caller"] == selected.manifest["caller"]
                && check.data["assignment_revision"] == selected.manifest["assignment_revision"]
                && check.data["applicability_generation"] == json!(selected.selection.generation)
                && check.data["checked_at_unix_ms"]
                    .as_u64()
                    .is_some_and(|n| n <= now)
                && check.data["valid_until_unix_ms"]
                    .as_u64()
                    .is_some_and(|n| now <= n),
            "native_sources_check_expired_or_foreign",
        )?;
        self.current(selected)
    }
}
impl HostSelection {
    fn policy(&self) -> Value {
        json!({"profile":"readonly-linux.v1","read_roots":self.roots,"write_roots":[],"tools":self.actions,
            "child_execution":"deny","inherited_grants":"deny","permission_escalation":"deny","shell":"deny",
            "worker_network":"deny","retain_secret_guardrails":true,
            "limits":{"attempt_ms":60000,"context_bytes":65536,"files":256,"source_file_bytes":1048576,
                "source_total_bytes":8388608,"tool_output_bytes":65536,"tool_rounds":8}})
    }
    fn packet_inputs(
        &self,
        caller: &Caller,
        revision: u64,
        question: &str,
    ) -> Result<(Value, Value)> {
        exact(&self.basis)?;
        exact(&self.generation)?;
        crate::coordination::wire::policy(&self.policy())?;
        require(
            self.applicability.len() <= 256 && self.decisions.len() <= 256,
            "native_sources_limit",
        )?;
        for a in self.applicability.iter().chain(&self.decisions) {
            exact(&a.reference)?;
        }
        require(
            self.sources.len() <= 256 && self.private_trees.len() <= 256,
            "native_sources_limit",
        )?;
        let mut requirements = json!({"rules":[],"contracts":[],"criteria":[],"dependencies":[],"decisions":[],"evidence":[]});
        let mut sources = Vec::new();
        for s in &self.sources {
            exact(&s.reference)?;
            require(
                s.audiences.contains(&self.purpose),
                "native_sources_role_isolation",
            )?;
            if let Some(a) = &s.applicability {
                exact(&a.reference)?;
            }
            if matches!(
                s.class,
                Class::Rule | Class::AcceptedContract | Class::Requirement | Class::Decision
            ) {
                require(
                    s.applicability.is_some(),
                    "native_sources_applicability_missing",
                )?;
            }
            if let Some(kind) = s.class.requirement() {
                requirements[kind]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(s.reference));
            }
            sources.push(json!({"source_ref":s.reference,"root_index":s.root_index,"path":s.path,"bytes":s.bytes,
                "classification":s.class,"applicability_ref":s.applicability.as_ref().map(|a| &a.reference),
                "access":if s.allowed {"allowed"} else {"denied"},"state":if s.current {"current"} else {"stale"},"audiences":s.audiences}));
        }
        for list in requirements.as_object_mut().unwrap().values_mut() {
            list.as_array_mut()
                .unwrap()
                .sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        }
        let (candidate, contributors, independence) = match (&self.purpose, &self.role) {
            (Purpose::Compose, RoleInputs::Compose { contributors }) => {
                (Value::Null, json!(contributors), Value::Null)
            }
            (
                Purpose::Verify,
                RoleInputs::Verify {
                    candidate,
                    producer_attempt_ids,
                    fresh_context,
                },
            ) => (
                json!(candidate),
                json!([]),
                json!({"producer_attempt_ids":producer_attempt_ids,"fresh_context":fresh_context}),
            ),
            (
                Purpose::Contribute | Purpose::Investigate | Purpose::Orchestrate,
                RoleInputs::Ordinary,
            ) => (Value::Null, json!([]), Value::Null),
            _ => return Err(crate::Error("native_sources_role_inputs")),
        };
        let exclusions: Vec<_> = self
            .exclusions
            .iter()
            .map(|(r, reason)| json!({"source_ref":r,"reason":reason}))
            .collect();
        let catalog = json!({"contract":context_packets::CONTRACT,"caller":caller,"assignment_revision":revision,
            "roots":self.roots,"sources":sources,"requirements":requirements,"action_ceiling":self.actions,
            "candidate_ref":candidate,"contributor_refs":contributors,"exclusions":exclusions,"independence":independence});
        let selections: Vec<_> = self
            .sources
            .iter()
            .map(|s| json!({"source_ref":s.reference,"ranges":[{"start":0,"end":s.bytes}]}))
            .collect();
        let request = json!({"contract":context_packets::CONTRACT,"caller":caller,"assignment_revision":revision,
            "purpose":self.purpose,"question":question,"requested_actions":self.actions,"selections":selections});
        Ok((catalog, request))
    }
    fn read(&self) -> Result<Vec<SelectedFile>> {
        crate::coordination::wire::roots(&json!(self.roots))?;
        let mut reads = Vec::new();
        let mut total = 0usize;
        let mut prior = None;
        for tree in &self.private_trees {
            crate::coordination::wire::roots(&json!([tree]))?;
        }
        for s in &self.sources {
            require(
                s.allowed && s.current,
                "native_sources_denied_or_unestablished",
            )?;
            let root = self
                .roots
                .get(s.root_index)
                .ok_or(crate::Error("native_sources_root"))?;
            let path = format!("{root}/{}", s.path);
            require(
                !self.private_trees.iter().any(|p| {
                    path == *p
                        || path
                            .strip_prefix(p)
                            .is_some_and(|rest| rest.starts_with('/'))
                }),
                "native_sources_private_tree",
            )?;
            require(
                !self.exclusions.iter().any(|(r, _)| *r == s.reference),
                "native_sources_excluded",
            )?;
            let key = (s.root_index, s.path.as_str());
            require(prior.is_none_or(|p| p < key), "native_sources_order")?;
            prior = Some(key);
            let f = context_packets::read_selected(root, &s.path, MIB)?;
            total += f.bytes.len();
            require(
                total <= 8 * MIB
                    && f.bytes.len() as u64 == s.bytes
                    && codec::bytes_hash(&f.bytes) == s.reference.sha256,
                "native_sources_drift_or_limit",
            )?;
            reads.push(f);
        }
        Ok(reads)
    }
}
