//! Actual ygg.worktree.v1 CLI shapes and binding checks, not receipt authority.
use super::{store, valid_uuid};
use crate::error::{Error, Result};
use crate::jobs::managed::coordinator_executable;
use crate::jobs::managed_process::{InvocationResult, Supervisor, YggCall};
use crate::jobs::workspace_changes::digest;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) const PLAN_CAP: usize = 128 * 1024;
pub(super) const YGG_PLAN_CAP: usize = 64 * 1024;

// Ygg hashes Plan.Evidence as json.RawMessage. Preserve its declared field order;
// serializing this nested object through serde_json::Value would reorder it.
#[derive(serde::Serialize)]
struct CreateChoices<'a> {
    branch_mode: &'a Value,
    branch: &'a Value,
    base: &'a Value,
    path: &'a Value,
}
#[derive(serde::Serialize)]
struct CreateEvidence<'a> {
    version: &'a Value,
    internal_digest: &'a Value,
    create: CreateChoices<'a>,
}
#[derive(serde::Serialize)]
struct SavedCreatePlan<'a> {
    version: &'a Value,
    action: &'a Value,
    operation_id: &'a Value,
    original_intent_digest: &'a Value,
    repo_id: &'a Value,
    source_dir: &'a Value,
    inventory_revision: &'a Value,
    path: &'a Value,
    branch_mode: &'a Value,
    branch: &'a Value,
    base_commit: &'a Value,
    parent_path: &'a Value,
    parent_identity: &'a Value,
    warnings: &'a Value,
    digest: &'a Value,
    evidence: CreateEvidence<'a>,
}

pub(super) fn saved_plan_bytes(plan: &Value) -> Result<Vec<u8>> {
    let evidence = &plan["evidence"];
    let create = &evidence["create"];
    Ok(serde_json::to_vec(&SavedCreatePlan {
        version: &plan["version"],
        action: &plan["action"],
        operation_id: &plan["operation_id"],
        original_intent_digest: &plan["original_intent_digest"],
        repo_id: &plan["repo_id"],
        source_dir: &plan["source_dir"],
        inventory_revision: &plan["inventory_revision"],
        path: &plan["path"],
        branch_mode: &plan["branch_mode"],
        branch: &plan["branch"],
        base_commit: &plan["base_commit"],
        parent_path: &plan["parent_path"],
        parent_identity: &plan["parent_identity"],
        warnings: &plan["warnings"],
        digest: &plan["digest"],
        evidence: CreateEvidence {
            version: &evidence["version"],
            internal_digest: &evidence["internal_digest"],
            create: CreateChoices {
                branch_mode: &create["branch_mode"],
                branch: &create["branch"],
                base: &create["base"],
                path: &create["path"],
            },
        },
    })?)
}

pub(super) fn invalid() -> Error {
    Error("attempt_plan_invalid")
}
pub(super) fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
        .ok_or_else(invalid)
}
pub(super) fn hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(super) fn commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}
pub(super) fn branch(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.starts_with('-')
        && !value.ends_with('.')
        && value != "@"
        && !value.contains("..")
        && !value.contains("@{")
        && !value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
        && value
            .split('/')
            .all(|s| !s.is_empty() && !s.starts_with('.') && !s.ends_with(".lock"))
}
pub(super) fn closed(value: &Value, required: &[&str], optional: &[&str]) -> bool {
    value.as_object().is_some_and(|o| {
        required.iter().all(|k| o.contains_key(*k))
            && o.keys()
                .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
    })
}
pub(super) fn warnings() -> Value {
    json!({"source":"Only the explicit committed base is checked out; dirty source files are not copied.",
        "attachments":"Normal Yggdrasil configured private-file attachments at apply time are approved, using ygg_configured_at_apply.",
        "consent":"Yggdrasil owns consent and validation of its current configured private-file attachment policy at apply time.",
        "hooks_filters":"Git/Ygg may execute configured hooks and filters during provisioning.",
        "not_sandbox":"Neither provisioning nor agent execution is a credential or filesystem sandbox.",
        "not_frozen_file_list":"This plan does not freeze attachment configuration or a per-file attachment list.",
        "unknown_outcome":"Interrupted, partial or historical apply evidence never authorizes dispatch, replay, recovery or deletion.",
        "deadline":"One absolute deadline bounds dispatch; bounded cleanup and filesystem persistence may finish later. Kernel filesystem operations have no universal time bound.",
        "verification":"Process completion and review findings do not prove task correctness or acceptance."})
}

pub(super) struct Executable {
    pub path: PathBuf,
    pub identity: Value,
}
impl Executable {
    pub(super) fn resolve(name: &str, override_path: Option<&Path>) -> Result<Self> {
        let resolved = if let Some(path) = override_path {
            coordinator_executable(path).ok()
        } else {
            std::env::var_os("PATH").and_then(|path| {
                std::env::split_paths(&path).find_map(|directory| {
                    let candidate = directory.join(name);
                    let absolute = if candidate.is_absolute() {
                        candidate
                    } else {
                        std::env::current_dir().ok()?.join(candidate)
                    };
                    coordinator_executable(&absolute).ok()
                })
            })
        };
        let (path, mut identity) = resolved.ok_or(Error("attempt_executable_unavailable"))?;
        identity["path"] = json!(path);
        Ok(Self { path, identity })
    }
    pub(super) fn recheck(&self) -> Result<()> {
        let (path, mut identity) =
            coordinator_executable(&self.path).map_err(|_| Error("attempt_executable_changed"))?;
        identity["path"] = json!(path);
        if identity != self.identity {
            return Err(Error("attempt_executable_changed"));
        }
        Ok(())
    }
    pub(super) fn call(
        &self,
        supervisor: &mut Supervisor,
        cwd: &Path,
        call: YggCall<'_>,
        runtime: &mut dyn FnMut(bool) -> bool,
    ) -> Result<InvocationResult> {
        self.recheck()?;
        supervisor.ygg_call(&self.path, cwd, call, runtime)
    }
}

pub(super) fn owned_complete(result: &InvocationResult) -> bool {
    result.started
        && result.status == "exited"
        && result.capture_complete
        && result.child_reaped
        && result.local_group_absent
}
pub(super) fn owned_success(result: &InvocationResult) -> bool {
    owned_complete(result) && result.exit_code == Some(0)
}
pub(super) fn decode(result: &InvocationResult) -> Result<Value> {
    std::str::from_utf8(&result.stdout).map_err(|_| Error("attempt_ygg_incompatible"))?;
    crate::strict_json::decode(&result.stdout).map_err(|_| Error("attempt_ygg_incompatible"))
}
pub(super) fn response(value: &Value) -> bool {
    closed(
        value,
        &["contract", "version", "request_id", "disposition"],
        &[
            "operation_id",
            "attempt_id",
            "owner_epoch",
            "repository",
            "capabilities",
            "page",
            "checkout",
            "plan",
            "phases",
            "receipt",
            "presentation_receipt",
            "recovery_origin_receipt",
            "historical",
            "error",
            "next_actions",
        ],
    ) && value["contract"] == "ygg.worktree.v1"
        && value["version"] == 1
        && value["request_id"] == "cli"
        && value.get("historical").is_none_or(|v| v == false)
}
pub(super) fn capabilities(result: &InvocationResult) -> Result<Value> {
    let value = decode(result)?;
    let c = &value["capabilities"];
    let has = |key: &str, item: &str| {
        c[key]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == item))
    };
    if !owned_success(result)
        || !response(&value)
        || value["disposition"] != "succeeded"
        || !value["error"].is_null()
        || !value["operation_id"].is_null()
        || !value["attempt_id"].is_null()
        || !value["owner_epoch"].is_null()
        || !value["receipt"].is_null()
        || !value["plan"].is_null()
        || c["checkpoint"] != "reviewed_public_workflow"
        || !has("actions", "capabilities")
        || !has("actions", "open")
        || !has("actions", "create")
        || !has("preview_actions", "create")
        || !has("apply_actions", "create")
        || !has("platforms", "linux")
        || !c["presentation_adapters"].is_array()
        || c["limits"]["request_bytes"] != 65536
        || c["limits"]["response_bytes"] != 1048576
        || c["limits"]["read_budget_ms"] != 10000
        || c["limits"]["mutation_budget_ms"] != 120000
    {
        return Err(Error("attempt_ygg_incompatible"));
    }
    Ok(value)
}

pub(super) struct Approved {
    pub envelope: Value,
    pub source: PathBuf,
    pub target: PathBuf,
    pub base: String,
    pub branch: String,
    pub operation: String,
    pub public_plan: Value,
    pub internal_plan: Value,
}

impl Approved {
    pub(super) fn parse(envelope: Value) -> Result<Self> {
        if !closed(
            &envelope,
            &[
                "contract",
                "version",
                "operation_id",
                "source_directory",
                "target_directory",
                "base_commit",
                "branch",
                "workflow",
                "source_policy",
                "attachment_policy",
                "warnings",
                "ygg_executable_identity",
                "ygg_preview",
                "ygg_plan_sha256",
            ],
            &[],
        ) || envelope["contract"] != "coven.attempt-plan.v1"
            || envelope["version"] != 1
            || envelope["workflow"] != "implement-review"
            || envelope["source_policy"] != "committed_base_only"
            || envelope["attachment_policy"] != "ygg_configured_at_apply"
            || envelope["warnings"] != warnings()
            || serde_json::to_vec(&envelope)?.len() > PLAN_CAP
            || serde_json::to_vec_pretty(&envelope)?.len() + 1 > PLAN_CAP
        {
            return Err(invalid());
        }
        let source = PathBuf::from(text(&envelope, "source_directory")?);
        let target = PathBuf::from(text(&envelope, "target_directory")?);
        let base = text(&envelope, "base_commit")?.to_owned();
        let branch_name = text(&envelope, "branch")?.to_owned();
        let operation = text(&envelope, "operation_id")?.to_owned();
        if !store::absolute(&source)
            || !store::absolute(&target)
            || !commit(&base)
            || !branch(&branch_name)
            || !valid_uuid(&operation)
        {
            return Err(invalid());
        }
        let preview = &envelope["ygg_preview"];
        if !response(preview)
            || preview["disposition"] != "preview"
            || !preview["error"].is_null()
            || preview["operation_id"] != operation
            || !preview["owner_epoch"].is_null()
            || !preview["attempt_id"].is_null()
            || !preview["receipt"].is_null()
            || !preview["checkout"].is_null()
            || preview["phases"]["git"]["state"] != "not_attempted"
            || preview["phases"]["attachment"]["state"] != "not_attempted"
            || preview["phases"]["setup"]["state"] != "not_requested"
            || preview["phases"]["presentation"]["state"] != "not_attempted"
        {
            return Err(invalid());
        }
        let public = preview["plan"].clone();
        if !closed(
            &public,
            &[
                "version",
                "action",
                "operation_id",
                "original_intent_digest",
                "repo_id",
                "source_dir",
                "inventory_revision",
                "path",
                "branch_mode",
                "branch",
                "base_commit",
                "parent_path",
                "parent_identity",
                "warnings",
                "digest",
                "evidence",
            ],
            &[],
        ) || public["version"] != 1
            || public["action"] != "create"
            || public["operation_id"] != operation
            || public["source_dir"] != source.to_string_lossy().as_ref()
            || public["path"] != target.to_string_lossy().as_ref()
            || public["branch_mode"] != "new"
            || public["branch"] != branch_name
            || public["base_commit"] != base
            || !hash(text(&public, "digest")?)
            || !hash(text(&public, "original_intent_digest")?)
            || text(&public, "repo_id")?.len() > 256
            || text(&public, "inventory_revision")?.len() > 256
            || public["parent_path"].as_str() != target.parent().and_then(Path::to_str)
            || text(&public, "parent_identity")?.len() > 512
            || !public["warnings"]
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
            || saved_plan_bytes(&public)?.len() > YGG_PLAN_CAP
            || envelope["ygg_plan_sha256"] != digest(&saved_plan_bytes(&public)?)
        {
            return Err(invalid());
        }
        let evidence = &public["evidence"];
        let choices = json!({"branch_mode":"new","branch":branch_name,"base":base,"path":target});
        if !closed(evidence, &["version", "internal_digest", "create"], &[])
            || evidence["version"] != 1
            || !hash(text(evidence, "internal_digest")?)
            || evidence["internal_digest"] == public["digest"]
            || evidence["create"] != choices
        {
            return Err(invalid());
        }
        let mut internal = public.clone();
        internal
            .as_object_mut()
            .ok_or_else(invalid)?
            .remove("evidence");
        internal["digest"] = evidence["internal_digest"].clone();
        Ok(Self {
            envelope,
            source,
            target,
            base,
            branch: branch_name,
            operation,
            public_plan: public,
            internal_plan: internal,
        })
    }
}

fn phases(value: &Value) -> bool {
    closed(value, &["git", "attachment", "setup", "presentation"], &[])
        && ["git", "attachment", "setup", "presentation"]
            .iter()
            .all(|key| closed(&value[*key], &["state"], &[]))
        && value["git"]["state"] == "succeeded"
        && matches!(
            value["attachment"]["state"].as_str(),
            Some("unconfigured" | "succeeded" | "already_attached")
        )
        && value["setup"]["state"] == "not_requested"
        && value["presentation"]["state"] == "not_attempted"
}

fn token(value: &Value, max: usize) -> bool {
    value.as_str().is_some_and(|s| {
        !s.is_empty() && s.len() <= max && !s.chars().any(|c| c.is_control() || c.is_whitespace())
    })
}

fn receipt_hash(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn consent_shape(value: &Value) -> bool {
    if !closed(
        value,
        &[
            "version",
            "initialized",
            "scope_digest",
            "common_identity",
            "ancestor_digest",
            "mapping_count",
        ],
        &[
            "data_root_identity",
            "store_identity",
            "private_identity",
            "files_identity",
            "git_identity",
            "config_identity",
            "config_digest",
        ],
    ) || value["version"] != 1
        || !value["initialized"].is_boolean()
        || !receipt_hash(&value["scope_digest"])
        || !receipt_hash(&value["ancestor_digest"])
        || !token(&value["common_identity"], 256)
        || value["mapping_count"].as_u64().is_none_or(|n| n > 128)
    {
        return false;
    }
    let initialized = value["initialized"] == true;
    if !value
        .get("data_root_identity")
        .is_none_or(|v| v == "" || token(v, 256))
    {
        return false;
    }
    for key in [
        "store_identity",
        "private_identity",
        "files_identity",
        "git_identity",
        "config_identity",
    ] {
        if initialized && !token(&value[key], 256)
            || !initialized && !value.get(key).is_none_or(|v| v == "")
        {
            return false;
        }
    }
    if initialized {
        token(&value["data_root_identity"], 256) && receipt_hash(&value["config_digest"])
    } else {
        value["mapping_count"] == 0 && value.get("config_digest").is_none_or(|v| v == "")
    }
}

fn settled_shape(value: &Value, receipt: &Value) -> bool {
    closed(
        value,
        &[
            "version",
            "worker_epoch",
            "receipt_scope_digest",
            "checkout_ref",
            "root_identity_digest",
            "admin_identity_digest",
            "started",
            "exited_ok",
            "cleanup_known",
        ],
        &[],
    ) && value["version"] == 1
        && value["worker_epoch"] == receipt["worker_epoch"]
        && value["worker_epoch"].as_str().is_some_and(valid_uuid)
        && [
            "receipt_scope_digest",
            "checkout_ref",
            "root_identity_digest",
            "admin_identity_digest",
        ]
        .iter()
        .all(|key| receipt_hash(&value[*key]))
        && value["checkout_ref"] == receipt["checkout_ref"]
        && ["started", "exited_ok", "cleanup_known"]
            .iter()
            .all(|key| value[*key] == true)
        && serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= 1024)
}

fn checkout_matches(c: &Value, approved: &Approved, checkout: &str, reference: &str) -> bool {
    closed(
        c,
        &[
            "checkout_id",
            "checkout_ref",
            "path",
            "branch",
            "head",
            "main",
            "bare",
            "detached",
            "prunable",
            "locked",
            "available",
            "attachment",
            "host",
        ],
        &[],
    ) && c["checkout_id"] == checkout
        && c["checkout_ref"] == reference
        && c["path"] == approved.public_plan["path"]
        && c["branch"] == approved.branch
        && c["head"] == approved.base
        && c["available"] == true
        && ["main", "bare", "detached", "prunable", "locked"]
            .iter()
            .all(|key| c[*key] == false)
        && c["attachment"].is_string()
        && c["host"].is_string()
}

pub(super) fn fresh_receipt(
    value: &Value,
    approved: &Approved,
    ygg_storage: &Value,
) -> Result<(String, String)> {
    let receipt = &value["receipt"];
    let intent = &receipt["intent"];
    if !response(value)
        || value["disposition"] != "succeeded"
        || !value["error"].is_null()
        || value["operation_id"] != approved.operation
        || !value["attempt_id"].is_null()
        || !value["presentation_receipt"].is_null()
        || !value["recovery_origin_receipt"].is_null()
        // Only the fresh-create variant is supported. In particular this rejects
        // hosted_open_evidence and prepared/recovery variants, including aliases.
        || !closed(receipt, &["version", "namespace_id", "repo_id", "operation_id", "intent", "intent_digest", "plan",
            "revision", "status", "owner_epoch", "worker_epoch", "phases", "registry_id", "proposed_checkout_id",
            "checkout_id", "checkout_ref"],
            &["pending_phase", "error_code", "attachment_consent", "attachment_effects", "managed_hook_digest", "settled_create"])
        || !closed(intent, &["action", "source_dir", "params", "data_root", "state_root"], &[])
        || receipt["version"] != 1
        || receipt["status"] != "complete"
        || !receipt["namespace_id"].as_str().is_some_and(valid_uuid)
        || !receipt["worker_epoch"].as_str().is_some_and(valid_uuid)
        || !receipt.get("pending_phase").is_none_or(|v| v == "")
        || receipt["operation_id"] != approved.operation
        || receipt["repo_id"] != approved.public_plan["repo_id"]
        || receipt["intent_digest"] != approved.public_plan["original_intent_digest"]
        || receipt["plan"] != approved.internal_plan
        || value["plan"] != approved.internal_plan
        || !receipt["owner_epoch"].as_str().is_some_and(valid_uuid)
        || value["owner_epoch"] != receipt["owner_epoch"]
        || receipt["revision"].as_u64().is_none_or(|v| v == 0)
        || !receipt.get("error_code").is_none_or(|v| v == "")
        || !receipt.get("managed_hook_digest").is_none_or(|v| v == ""
            || v.as_str().is_some_and(|s| s.len() == 64) && token(v, 64))
        || !phases(&receipt["phases"])
        || value["phases"] != receipt["phases"]
        || intent["action"] != "create"
        || intent["source_dir"] != approved.public_plan["source_dir"]
        || intent["params"] != approved.public_plan["evidence"]["create"]
        || intent["data_root"] != ygg_storage["data_root"]
        || intent["state_root"] != ygg_storage["state_root"]
    {
        return Err(Error("attempt_provisioning_unknown"));
    }
    let checkout =
        text(receipt, "checkout_id").map_err(|_| Error("attempt_provisioning_unknown"))?;
    let reference =
        text(receipt, "checkout_ref").map_err(|_| Error("attempt_provisioning_unknown"))?;
    if !valid_uuid(checkout)
        || !receipt["registry_id"].as_str().is_some_and(valid_uuid)
        || receipt["proposed_checkout_id"] != checkout
        || !token(&receipt["checkout_ref"], 256)
        || !value["checkout"].is_null()
            && !checkout_matches(&value["checkout"], approved, checkout, reference)
    {
        return Err(Error("attempt_provisioning_unknown"));
    }
    let configured = receipt["phases"]["attachment"]["state"] != "unconfigured";
    if !receipt.get("attachment_consent").is_none_or(consent_shape)
        || !receipt
            .get("settled_create")
            .is_none_or(|v| settled_shape(v, receipt))
    {
        return Err(Error("attempt_provisioning_unknown"));
    }
    if let Some(effects) = receipt.get("attachment_effects") {
        if !closed(
            effects,
            &["changed", "links_created", "release_healthy"],
            &[],
        ) || !effects["changed"].is_boolean()
            || !effects["release_healthy"].is_boolean()
            || effects["links_created"].as_u64().is_none_or(|n| n > 128)
            || effects["changed"] == false && effects["links_created"] != 0
            || configured && effects["release_healthy"] != true
            || receipt["phases"]["attachment"]["state"] == "already_attached"
                && effects["changed"] != false
        {
            return Err(Error("attempt_provisioning_unknown"));
        }
    }
    if configured
        && (receipt["attachment_consent"]["initialized"] != true
            || !receipt["attachment_effects"].is_object())
    {
        return Err(Error("attempt_provisioning_unknown"));
    }
    Ok((checkout.to_owned(), reference.to_owned()))
}

pub(super) fn refused(value: &Value, operation: &str) -> bool {
    response(value)
        && value["operation_id"] == operation
        && value["disposition"] == "refused"
        && value["receipt"].is_null()
        && value["checkout"].is_null()
        && value["owner_epoch"].is_null()
        && value["error"]["code"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
}

pub(super) fn opened(
    value: &Value,
    approved: &Approved,
    common: &Path,
    checkout: &str,
    reference: &str,
) -> Result<()> {
    let repository = &value["repository"];
    if !response(value)
        || value["disposition"] != "succeeded"
        || !value["error"].is_null()
        || !value["operation_id"].is_null()
        || !value["attempt_id"].is_null()
        || !value["owner_epoch"].is_null()
        || !value["receipt"].is_null()
        || !value["plan"].is_null()
        || repository["repo_id"] != approved.public_plan["repo_id"]
        || repository["source_dir"] != approved.public_plan["source_dir"]
        || repository["common_dir"].as_str() != common.to_str()
        || !checkout_matches(&value["checkout"], approved, checkout, reference)
    {
        return Err(Error("attempt_checkout_mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approved() -> Approved {
        let operation = "12345678-1234-4234-8234-123456789abc";
        let choices = json!({"branch_mode":"new","branch":"attempt/test","base":"a".repeat(40),"path":"/targets/new"});
        let plan = json!({"version":1,"action":"create","operation_id":operation,
            "original_intent_digest":"b".repeat(64),"repo_id":"repo-id","source_dir":"/source",
            "inventory_revision":"inventory-revision","path":"/targets/new","branch_mode":"new",
            "branch":"attempt/test","base_commit":"a".repeat(40),"parent_path":"/targets","parent_identity":"parent-id",
            "warnings":["normal configured attachment consent is validated at apply"],"digest":"c".repeat(64),
            "evidence":{"version":1,"internal_digest":"d".repeat(64),"create":choices}});
        let envelope = json!({"contract":"coven.attempt-plan.v1","version":1,"operation_id":operation,
            "source_directory":"/source","target_directory":"/targets/new",
            "base_commit":"a".repeat(40),"branch":"attempt/test","workflow":"implement-review",
            "source_policy":"committed_base_only","attachment_policy":"ygg_configured_at_apply","warnings":warnings(),
            "ygg_executable_identity":{"path":"/fixture/ygg"},
            "ygg_plan_sha256":digest(&saved_plan_bytes(&plan).unwrap()),
            "ygg_preview":{"contract":"ygg.worktree.v1","version":1,"request_id":"cli","operation_id":operation,
                "attempt_id":null,"owner_epoch":null,"disposition":"preview","plan":plan,
                "phases":{"git":{"state":"not_attempted"},"attachment":{"state":"not_attempted"},
                    "setup":{"state":"not_requested"},"presentation":{"state":"not_attempted"}}}});
        Approved::parse(envelope).unwrap()
    }

    fn fresh(approved: &Approved) -> Value {
        let epoch = "22345678-1234-4234-8234-123456789abc";
        let checkout = "32345678-1234-4234-8234-123456789abc";
        let phases = json!({"git":{"state":"succeeded"},"attachment":{"state":"succeeded"},
            "setup":{"state":"not_requested"},"presentation":{"state":"not_attempted"}});
        json!({"contract":"ygg.worktree.v1","version":1,"request_id":"cli","operation_id":approved.operation,
            "owner_epoch":epoch,"disposition":"succeeded","plan":approved.internal_plan,"phases":phases,
            "receipt":{"version":1,"namespace_id":"52345678-1234-4234-8234-123456789abc","repo_id":"repo-id","operation_id":approved.operation,
                "intent":{"action":"create","source_dir":"/source","params":approved.public_plan["evidence"]["create"],
                    "data_root":"/data/ygg","state_root":"/state/ygg"},
                "intent_digest":approved.public_plan["original_intent_digest"],"plan":approved.internal_plan,
                "revision":1,"status":"complete","owner_epoch":epoch,"worker_epoch":epoch,"phases":phases,
                "registry_id":"42345678-1234-4234-8234-123456789abc","proposed_checkout_id":checkout,
                "checkout_id":checkout,"checkout_ref":"f".repeat(64),
                "attachment_consent":{"version":1,"initialized":true,"scope_digest":"a".repeat(64),
                    "common_identity":"common-id","ancestor_digest":"b".repeat(64),"mapping_count":3,
                    "data_root_identity":"data-id","store_identity":"store-id","private_identity":"private-id",
                    "files_identity":"files-id","git_identity":"git-id","config_identity":"config-id","config_digest":"c".repeat(64)},
                "attachment_effects":{"changed":true,"links_created":3,"release_healthy":true},
                "settled_create":{"version":1,"worker_epoch":epoch,"receipt_scope_digest":"e".repeat(64),
                    "checkout_ref":"f".repeat(64),"root_identity_digest":"f".repeat(64),
                    "admin_identity_digest":"a".repeat(64),"started":true,"exited_ok":true,"cleanup_known":true}}})
    }

    #[test]
    fn saved_create_plan_preserves_ygg_raw_evidence_field_order() {
        let approved = approved();
        let bytes = saved_plan_bytes(&approved.public_plan).unwrap();
        let raw = std::str::from_utf8(&bytes).unwrap();
        assert!(raw.contains("\"evidence\":{\"version\":1,\"internal_digest\":"));
        assert!(
            raw.contains(
                "\"create\":{\"branch_mode\":\"new\",\"branch\":\"attempt/test\",\"base\":"
            )
        );
        assert_eq!(
            crate::strict_json::decode(&bytes).unwrap(),
            approved.public_plan
        );
        assert_eq!(approved.envelope["ygg_plan_sha256"], digest(&bytes));
    }

    #[test]
    fn fresh_configured_attachment_receipt_binds_internal_not_public_digest() {
        let approved = approved();
        let roots = json!({"data_root":"/data/ygg","state_root":"/state/ygg"});
        let mut value = fresh(&approved);
        assert!(fresh_receipt(&value, &approved, &roots).is_ok());
        value["plan"] = approved.public_plan.clone();
        assert!(fresh_receipt(&value, &approved, &roots).is_err());
        value = fresh(&approved);
        value["historical"] = json!(true);
        assert!(fresh_receipt(&value, &approved, &roots).is_err());
        value = fresh(&approved);
        value["receipt"]["attachment_effects"]["release_healthy"] = json!(false);
        assert!(fresh_receipt(&value, &approved, &roots).is_err());
        value = fresh(&approved);
        value["receipt"]["intent"]["params"]["branch"] = json!("other");
        assert!(fresh_receipt(&value, &approved, &roots).is_err());
    }

    #[test]
    fn complete_create_requires_all_receipt_keys_and_valid_execution_identity() {
        let approved = approved();
        let roots = json!({"data_root":"/data/ygg","state_root":"/state/ygg"});
        for key in [
            "version",
            "namespace_id",
            "repo_id",
            "operation_id",
            "intent",
            "intent_digest",
            "plan",
            "revision",
            "status",
            "owner_epoch",
            "worker_epoch",
            "phases",
            "registry_id",
            "proposed_checkout_id",
            "checkout_id",
            "checkout_ref",
        ] {
            let mut value = fresh(&approved);
            value["receipt"].as_object_mut().unwrap().remove(key);
            assert_eq!(
                fresh_receipt(&value, &approved, &roots).unwrap_err().code(),
                "attempt_provisioning_unknown",
                "{key}"
            );
        }
        for key in [
            "namespace_id",
            "owner_epoch",
            "worker_epoch",
            "registry_id",
            "proposed_checkout_id",
            "checkout_id",
        ] {
            for invalid in [
                Value::Null,
                json!(false),
                json!(1),
                json!(""),
                json!("not-a-uuid"),
            ] {
                let mut value = fresh(&approved);
                value["receipt"][key] = invalid;
                assert_eq!(
                    fresh_receipt(&value, &approved, &roots).unwrap_err().code(),
                    "attempt_provisioning_unknown",
                    "{key}"
                );
            }
        }
        for pending in [
            json!("git"),
            json!("attachment"),
            Value::Null,
            json!(false),
            json!(1),
        ] {
            let mut value = fresh(&approved);
            value["receipt"]["pending_phase"] = pending;
            assert_eq!(
                fresh_receipt(&value, &approved, &roots).unwrap_err().code(),
                "attempt_provisioning_unknown"
            );
        }
        let mut value = fresh(&approved);
        value["receipt"]["pending_phase"] = json!("");
        assert!(fresh_receipt(&value, &approved, &roots).is_ok());
    }

    #[test]
    fn fresh_create_rejects_actual_host_recovery_fields_and_unknown_aliases() {
        let approved = approved();
        let roots = json!({"data_root":"/data/ygg","state_root":"/state/ygg"});
        for key in [
            "hosted_open_evidence",
            "hosted_open",
            "prepared_abandonment",
            "existing_registration",
            "existing_registration_evidence",
            "removal",
            "leftover_recovery",
            "latest_reconciliation",
            "unexpected",
        ] {
            for evidence in [json!({}), Value::Null] {
                let mut value = fresh(&approved);
                value["receipt"][key] = evidence;
                assert_eq!(
                    fresh_receipt(&value, &approved, &roots).unwrap_err().code(),
                    "attempt_provisioning_unknown",
                    "{key}"
                );
            }
        }
    }

    #[test]
    fn settled_create_and_attachment_shapes_reject_contradictions() {
        let approved = approved();
        let roots = json!({"data_root":"/data/ygg","state_root":"/state/ygg"});
        for (key, invalid) in [
            ("version", json!(0)),
            (
                "worker_epoch",
                json!("62345678-1234-4234-8234-123456789abc"),
            ),
            ("receipt_scope_digest", json!("bad")),
            ("checkout_ref", json!("0".repeat(64))),
            ("root_identity_digest", Value::Null),
            ("admin_identity_digest", json!(false)),
            ("started", json!(false)),
            ("exited_ok", json!(false)),
            ("cleanup_known", json!(false)),
        ] {
            let mut value = fresh(&approved);
            value["receipt"]["settled_create"][key] = invalid;
            assert_eq!(
                fresh_receipt(&value, &approved, &roots).unwrap_err().code(),
                "attempt_provisioning_unknown",
                "{key}"
            );
        }
        for key in ["changed", "links_created", "release_healthy"] {
            let mut value = fresh(&approved);
            value["receipt"]["attachment_effects"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(fresh_receipt(&value, &approved, &roots).is_err());
        }
        for (key, invalid) in [
            ("changed", json!(false)),
            ("links_created", json!(129)),
            ("links_created", json!(-1)),
            ("release_healthy", Value::Null),
        ] {
            let mut value = fresh(&approved);
            value["receipt"]["attachment_effects"][key] = invalid;
            assert!(fresh_receipt(&value, &approved, &roots).is_err());
        }
        for key in [
            "version",
            "initialized",
            "scope_digest",
            "common_identity",
            "ancestor_digest",
            "mapping_count",
            "data_root_identity",
            "store_identity",
            "private_identity",
            "files_identity",
            "git_identity",
            "config_identity",
            "config_digest",
        ] {
            let mut value = fresh(&approved);
            value["receipt"]["attachment_consent"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(fresh_receipt(&value, &approved, &roots).is_err(), "{key}");
        }
        let mut value = fresh(&approved);
        value["receipt"]["phases"]["git"]["extra"] = json!(true);
        value["phases"] = value["receipt"]["phases"].clone();
        assert!(fresh_receipt(&value, &approved, &roots).is_err());
    }

    #[test]
    fn normal_already_attached_and_unconfigured_complete_variants_remain_supported() {
        let approved = approved();
        let roots = json!({"data_root":"/data/ygg","state_root":"/state/ygg"});
        let mut value = fresh(&approved);
        value["receipt"]["phases"]["attachment"]["state"] = json!("already_attached");
        value["phases"] = value["receipt"]["phases"].clone();
        value["receipt"]["attachment_effects"] =
            json!({"changed":false,"links_created":0,"release_healthy":true});
        assert!(fresh_receipt(&value, &approved, &roots).is_ok());
        value["receipt"]["phases"]["attachment"]["state"] = json!("unconfigured");
        value["phases"] = value["receipt"]["phases"].clone();
        value["receipt"]
            .as_object_mut()
            .unwrap()
            .remove("attachment_effects");
        value["receipt"]["attachment_consent"] = json!({"version":1,"initialized":false,
            "scope_digest":"a".repeat(64),"common_identity":"common-id","ancestor_digest":"b".repeat(64),"mapping_count":0});
        assert!(fresh_receipt(&value, &approved, &roots).is_ok());
    }

    #[test]
    fn old_attachment_policy_is_rejected_instead_of_upgraded() {
        let approved = approved();
        let mut envelope = approved.envelope;
        envelope["attachment_policy"] = json!("no_attachments");
        assert!(Approved::parse(envelope).is_err());
    }
    #[test]
    fn historical_and_wrong_request_responses_never_prove_freshness() {
        let mut value = json!({"contract":"ygg.worktree.v1","version":1,"request_id":"cli","disposition":"succeeded"});
        assert!(response(&value));
        value["historical"] = json!(true);
        assert!(!response(&value));
        value["historical"] = json!(false);
        value["request_id"] = json!("other");
        assert!(!response(&value));
    }

    #[test]
    fn completion_requires_owned_capture_reaping_and_group_absence() {
        for missing in 0..6 {
            let mut result = InvocationResult {
                status: "exited",
                started: true,
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
                capture_complete: true,
                child_reaped: true,
                local_group_absent: true,
                forced: false,
            };
            assert!(owned_success(&result));
            match missing {
                0 => result.started = false,
                1 => result.capture_complete = false,
                2 => result.child_reaped = false,
                3 => result.local_group_absent = false,
                4 => result.exit_code = Some(1),
                _ => result.status = "cancelled",
            }
            assert!(!owned_success(&result));
        }
    }
    #[test]
    fn committed_base_and_branch_validation_do_not_admit_flags_or_refs() {
        assert!(commit(&"a".repeat(40)) && commit(&"b".repeat(64)));
        assert!(!commit("HEAD") && !commit("--flag"));
        assert!(branch("attempt/fix-123"));
        for value in ["-bad", "a..b", "a.lock", "a//b", "a@{b", "space name"] {
            assert!(!branch(value));
        }
    }
    #[test]
    fn configured_attachments_are_explicitly_approved_not_frozen() {
        let value = warnings();
        assert!(value["attachments"].as_str().unwrap().contains("approved"));
        assert!(
            value["attachments"]
                .as_str()
                .unwrap()
                .contains("private-file attachments at apply time")
        );
        assert!(
            value["consent"]
                .as_str()
                .unwrap()
                .contains("Yggdrasil owns consent and validation")
        );
        assert!(
            value["not_frozen_file_list"]
                .as_str()
                .unwrap()
                .contains("does not freeze")
        );
    }
}
