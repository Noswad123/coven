//! Protocol-18 projection and best-effort snapshot brackets. No lifecycle authority.
use super::model::{Agent, Inventory, Output, digest, truncate};
use crate::{
    Error, Result,
    observation_socket::{self as socket, NoCancel, ReadBudget, ReadMethod},
    values::Value as N,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Inventory {},
    ProfileInventory { policy: super::privacy::Policy },
    Output { terminal_id: String },
}

fn field<'a>(v: &'a N, key: &str) -> Result<&'a N> {
    v.as_object()
        .and_then(|o| o.get(key))
        .ok_or(Error("schema_error"))
}
fn string<'a>(v: &'a N, key: &str) -> Result<&'a str> {
    field(v, key)?.as_str().ok_or(Error("schema_error"))
}
fn optional(v: &N, key: &str) -> Result<Option<String>> {
    match v.as_object().and_then(|o| o.get(key)) {
        None | Some(N::Null) => Ok(None),
        Some(N::String(s)) => {
            let mut text: String = s.chars().filter(|c| !c.is_control()).collect();
            text = text.trim().to_owned();
            let mut end = text.len().min(512);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            Ok((!text.is_empty()).then_some(text))
        }
        _ => Err(Error("schema_error")),
    }
}
fn locator(v: &N, key: &str) -> Result<String> {
    let s = string(v, key)?;
    if s.is_empty() || s.len() > 256 || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Error("schema_error"));
    }
    Ok(s.into())
}
fn title(v: &N, key: &str) -> Option<String> {
    // Bound source bytes before cleanup; the global wire character cap still applies.
    match v.as_object().and_then(|o| o.get(key)) {
        None | Some(N::Null) => None,
        Some(N::String(s)) if s.len() <= super::model::TITLE_LIMIT => {
            // Preserve the existing display cleanup, but never slice a title.
            let text: String = s.chars().filter(|c| !c.is_control()).collect();
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        }
        Some(N::String(_)) => Some("Title unavailable (too long)".into()),
        _ => Some("Title unavailable (invalid)".into()),
    }
}
fn pane_name(pane: &N) -> Option<String> {
    // A malformed optional label must not discard otherwise valid fleet metadata.
    let label = pane.as_object()?.get("label")?.as_str()?;
    crate::agent_management_presentation::safe_display_text(label, 160).then(|| label.to_owned())
}
fn result(root: &N, id: &str, kind: &str) -> Result<N> {
    if string(root, "id")? != id {
        return Err(Error("schema_error"));
    }
    let object = root.as_object().ok_or(Error("schema_error"))?;
    if object.get("error").is_some() {
        return Err(Error(if object.get("result").is_some() {
            "schema_error"
        } else {
            "upstream_rejected"
        }));
    }
    let result = field(root, "result")?;
    if string(result, "type")? != kind {
        return Err(Error("schema_error"));
    }
    Ok(result.clone())
}
fn read(
    path: &str,
    method: ReadMethod,
    params: &Value,
    deadline: Instant,
    budget: &mut ReadBudget,
) -> Result<socket::Reply> {
    socket::read(path, method, params, deadline, budget, &NoCancel)
        .map_err(|e| Error(safe_code(&e.code)))
}
pub(super) fn safe_code(code: &str) -> &'static str {
    match code {
        "timeout" => "timeout",
        "response_limit" => "response_limit",
        "unsupported_protocol" => "unsupported_protocol",
        "endpoint_replaced" | "terminal_replaced" => "terminal_replaced",
        "schema_error" | "invalid_json" | "duplicate_key" | "invalid_utf8" | "nesting_limit" => {
            "schema_error"
        }
        "endpoint_busy" => "endpoint_busy",
        "stale_reference" => "stale_reference",
        "process_discovery_unavailable" => "process_discovery_unavailable",
        "pane_mapping_changed" | "server_changed" | "process_observation_changed" => {
            "terminal_replaced"
        }
        _ => "upstream_unavailable",
    }
}

fn snapshot(path: &str, deadline: Instant, budget: &mut ReadBudget) -> Result<Inventory> {
    let reply = read(path, ReadMethod::Snapshot, &json!({}), deadline, budget)?;
    project_snapshot(&reply).map(|(inventory, _)| inventory)
}

fn project_snapshot(reply: &socket::Reply) -> Result<(Inventory, N)> {
    project_snapshot_for(reply, false)
}

fn project_snapshot_for(reply: &socket::Reply, profiled: bool) -> Result<(Inventory, N)> {
    let root = crate::observation_wire::decode_native(&reply.payload)
        .map_err(|_| Error("schema_error"))?;
    let result = result(&root, &reply.request_id, "session_snapshot")?;
    let snapshot = field(&result, "snapshot")?;
    if crate::observation_wire::to_json(field(snapshot, "protocol")?)? != json!(18) {
        return Err(Error("unsupported_protocol"));
    }
    let version = string(snapshot, "version")?;
    let generation = digest(&[
        &reply.endpoint.resolved,
        &reply.endpoint.device.to_string(),
        &reply.endpoint.inode.to_string(),
        version,
        "18",
    ]);
    let panes = field(snapshot, "panes")?
        .as_array()
        .ok_or(Error("schema_error"))?;
    let raw = field(snapshot, "agents")?
        .as_array()
        .ok_or(Error("schema_error"))?;
    if raw.len() > 128 || panes.len() > 1024 {
        return Err(Error("response_limit"));
    }
    let (mut all_terminals, mut all_panes) = (HashSet::new(), HashSet::new());
    for pane in panes {
        if !all_terminals.insert(locator(pane, "terminal_id")?)
            || !all_panes.insert(locator(pane, "pane_id")?)
        {
            return Err(Error("schema_error"));
        }
        locator(pane, "workspace_id")?;
        locator(pane, "tab_id")?;
    }
    let mut agents = Vec::new();
    let (mut terminals, mut pane_ids) = (HashSet::new(), HashSet::new());
    for a in raw {
        let terminal_id = locator(a, "terminal_id")?;
        let pane_id = locator(a, "pane_id")?;
        if !terminals.insert(terminal_id.clone()) || !pane_ids.insert(pane_id.clone()) {
            return Err(Error("schema_error"));
        }
        let workspace_id = locator(a, "workspace_id")?;
        let tab_id = locator(a, "tab_id")?;
        let matching: Vec<_> = panes
            .iter()
            .filter(|p| {
                ["terminal_id", "pane_id", "workspace_id", "tab_id"]
                    .iter()
                    .all(|k| string(p, k).ok() == string(a, k).ok())
            })
            .collect();
        if matching.len() != 1 {
            return Err(Error("schema_error"));
        }
        let pane = matching[0];
        let status = string(a, "agent_status")?;
        let skipped = match a
            .as_object()
            .and_then(|o| o.get("screen_detection_skipped"))
        {
            None | Some(N::Bool(false)) => false,
            Some(N::Bool(true)) => true,
            _ => return Err(Error("schema_error")),
        };
        let activity = if !skipped && matches!(status, "working" | "idle" | "blocked") {
            status
        } else {
            "unknown"
        };
        let provider = optional(a, "agent")?;
        let title = title(a, "name")
            .or_else(|| title(a, "terminal_title"))
            .or_else(|| title(a, "title"))
            .or_else(|| title(pane, "name"))
            .or_else(|| title(pane, "terminal_title"))
            .or_else(|| title(pane, "title"))
            .or_else(|| provider.clone())
            .unwrap_or_else(|| "Agent".into());
        agents.push(Agent {
            terminal_id,
            pane_id,
            workspace_id,
            tab_id,
            title,
            pane_name: pane_name(pane),
            provider_candidates: provider
                .iter()
                .filter(|s| super::model::provider_token(s))
                .cloned()
                .collect(),
            provider,
            project: if profiled {
                optional(a, "cwd")
                    .ok()
                    .flatten()
                    .or(optional(pane, "cwd").ok().flatten())
            } else {
                optional(a, "cwd")?.or(optional(pane, "cwd")?)
            },
            activity: activity.into(),
            evidence: "kitsune_snapshot".into(),
        });
    }
    let unclassified_panes = panes.len().saturating_sub(agents.len());
    Ok((
        Inventory {
            generation,
            agents,
            discovery_status: "unsupported".into(),
            unclassified_panes,
        },
        snapshot.clone(),
    ))
}

/// Card-only closed reads. The publisher's socket is compared, never selected.
pub(super) fn verify_card(
    path: &str,
    generation: &str,
    agent: &Agent,
    target: &crate::shared_native::CardTarget,
    deadline: Instant,
) -> Result<()> {
    let invalid = || Error("stale_reference");
    socket::check(deadline, &NoCancel).map_err(|_| invalid())?;
    let endpoint = socket::select(path).map_err(|_| invalid())?;
    if endpoint.resolved != target.socket
        || endpoint.device != target.device
        || endpoint.inode != target.inode
        || agent.terminal_id != target.terminal_id
    {
        return Err(invalid());
    }
    let mut budget = ReadBudget::new(4 * 1024 * 1024);
    let reply = socket::naming_snapshot(&endpoint, deadline, &mut budget, &NoCancel)
        .map_err(|_| invalid())?;
    let (inventory, snapshot) = project_snapshot(&reply)?;
    if inventory.generation != generation
        || crate::observation_wire::to_json(field(&snapshot, "terminal_navigation")?)?["version"]
            != 1
    {
        return Err(invalid());
    }
    let panes = field(&snapshot, "panes")?.as_array().ok_or_else(invalid)?;
    if !panes.iter().any(|p| {
        [
            ("terminal_id", &agent.terminal_id),
            ("pane_id", &agent.pane_id),
            ("workspace_id", &agent.workspace_id),
            ("tab_id", &agent.tab_id),
        ]
        .iter()
        .all(|(key, value)| string(p, key).ok() == Some(value.as_str()))
    }) {
        return Err(invalid());
    }
    let reply = socket::naming_inspect(
        &endpoint,
        &agent.terminal_id,
        deadline,
        &mut budget,
        &NoCancel,
    )
    .map_err(|_| invalid())?;
    let root = crate::observation_wire::decode_native(&reply.payload).map_err(|_| invalid())?;
    let inspected = result(&root, &reply.request_id, "terminal_inspected")?;
    let inspected = crate::observation_wire::to_json(&inspected)?;
    if inspected.as_object().is_none_or(|o| o.len() != 7)
        || inspected["availability"] != "live"
        || inspected["terminal_id"] != agent.terminal_id
        || inspected["pane_id"] != agent.pane_id
        || inspected["workspace_id"] != agent.workspace_id
        || inspected["tab_id"] != agent.tab_id
        || inspected["runtime_generation"] != target.runtime_generation
        || socket::select(path).ok().as_ref() != Some(&endpoint)
    {
        return Err(invalid());
    }
    socket::check(deadline, &NoCancel).map_err(|_| invalid())
}

fn inventory(
    path: &str,
    deadline: Instant,
    budget: &mut ReadBudget,
    policy: Option<&super::privacy::Policy>,
) -> Result<Value> {
    let acquisition = crate::agent_discovery::acquire(
        crate::agent_discovery::AcquisitionRequest {
            socket: path,
            pane: None,
            expected_terminal: None,
            scan_id: "",
            allow_unsupported: true,
            retain_directory_evidence: policy.is_some(),
            pane_limit: 1024,
        },
        deadline,
        &NoCancel,
        budget,
        &mut json!({"endpoint":{}}),
    )
    .map_err(|failure| {
        Error(match failure.code.as_str() {
            "endpoint_replaced"
            | "pane_mapping_changed"
            | "server_changed"
            | "process_observation_changed" => "terminal_replaced",
            "unsupported_protocol" => "unsupported_protocol",
            "timeout" => "timeout",
            "response_limit" => "response_limit",
            "schema_error" => "schema_error",
            _ => "process_discovery_unavailable",
        })
    })?;
    let (mut inventory, snapshot) = project_snapshot_for(&acquisition.snapshot, policy.is_some())?;
    let mut directory_evidence = std::collections::HashMap::new();
    if policy.is_some() {
        let (_, after) = project_snapshot_for(
            acquisition
                .after_snapshot
                .as_ref()
                .ok_or(Error("schema_error"))?,
            true,
        )?;
        for pane in field(&snapshot, "panes")?
            .as_array()
            .ok_or(Error("schema_error"))?
        {
            let terminal = locator(pane, "terminal_id")?;
            let mut evidence = super::privacy::Evidence::default();
            let mut brackets = Vec::new();
            for bracket in [&snapshot, &after] {
                let mut hints = Vec::new();
                let matching = |row: &&N| {
                    ["terminal_id", "pane_id", "workspace_id", "tab_id"]
                        .iter()
                        .all(|key| string(row, key).ok() == string(pane, key).ok())
                };
                let panes = field(bracket, "panes")?
                    .as_array()
                    .ok_or(Error("schema_error"))?;
                if panes.iter().filter(matching).count() != 1 {
                    evidence.changed = true;
                }
                for kind in ["panes", "agents"] {
                    for row in field(bracket, kind)?
                        .as_array()
                        .ok_or(Error("schema_error"))?
                        .iter()
                        .filter(matching)
                    {
                        for key in ["cwd", "foreground_cwd"] {
                            match row.as_object().and_then(|o| o.get(key)) {
                                None | Some(N::Null) => {}
                                Some(N::String(s)) => hints.push(Some(s.clone())),
                                _ => {
                                    evidence.invalid = true;
                                    hints.push(None);
                                }
                            }
                        }
                    }
                }
                brackets.push(hints);
            }
            evidence.changed |= brackets[0] != brackets[1];
            evidence.hints = brackets.into_iter().flatten().collect();
            for (_, reply) in acquisition
                .process_samples
                .iter()
                .filter(|(id, _)| string(pane, "pane_id").ok() == Some(id.as_str()))
            {
                let root = crate::observation_wire::decode_native(&reply.payload)?;
                let info = field(field(&root, "result")?, "process_info")?;
                if let Some(rows) = info
                    .as_object()
                    .and_then(|o| o.get("foreground_processes"))
                    .and_then(N::as_array)
                {
                    for row in rows {
                        match row.as_object().and_then(|o| o.get("cwd")) {
                            None | Some(N::Null) => evidence.runtime.push(None),
                            Some(N::String(s)) => evidence.runtime.push(Some(s.clone())),
                            _ => {
                                evidence.invalid = true;
                                evidence.runtime.push(None);
                            }
                        }
                    }
                }
            }
            directory_evidence.insert(terminal, evidence);
        }
    }
    if acquisition.supported {
        inventory.discovery_status = "observed".into();
        let panes = field(&snapshot, "panes")?
            .as_array()
            .ok_or(Error("schema_error"))?;
        for target in acquisition.targets {
            let candidates: Vec<String> =
                serde_json::from_value(target["provider_candidates"].clone())
                    .map_err(|_| Error("schema_error"))?;
            if candidates.is_empty() {
                continue;
            }
            let pane = panes
                .iter()
                .find(|pane| {
                    ["terminal_id", "pane_id", "workspace_id", "tab_id"]
                        .iter()
                        .all(|key| string(pane, key).ok() == target[*key].as_str())
                })
                .ok_or(Error("terminal_replaced"))?;
            let terminal_id = locator(pane, "terminal_id")?;
            if inventory
                .agents
                .iter()
                .any(|agent| agent.terminal_id == terminal_id)
            {
                continue;
            }
            let provider = if candidates.len() == 1 {
                candidates.first().cloned()
            } else {
                None
            };
            let title = title(pane, "name")
                .or_else(|| title(pane, "terminal_title"))
                .or_else(|| title(pane, "title"))
                .or_else(|| provider.clone())
                .unwrap_or_else(|| "Agent".into());
            inventory.agents.push(Agent {
                terminal_id,
                pane_id: locator(pane, "pane_id")?,
                workspace_id: locator(pane, "workspace_id")?,
                tab_id: locator(pane, "tab_id")?,
                title,
                pane_name: pane_name(pane),
                provider,
                project: if policy.is_some() {
                    optional(pane, "cwd").ok().flatten()
                } else {
                    optional(pane, "cwd")?
                },
                activity: "unknown".into(),
                evidence: "coven_process_discovery".into(),
                provider_candidates: candidates,
            });
        }
        inventory.unclassified_panes = panes.len().saturating_sub(inventory.agents.len());
    }
    if let Some(policy) = policy {
        let projected = super::privacy::project(inventory, policy, &directory_evidence, deadline)?;
        let value = serde_json::to_value(projected).map_err(|_| Error("schema_error"))?;
        super::privacy::parse(value.clone(), policy)?;
        socket::check(deadline, &NoCancel).map_err(|e| Error(safe_code(&e.code)))?;
        return Ok(value);
    }
    let inventory = super::parse_inventory(
        serde_json::to_value(inventory).map_err(|_| Error("schema_error"))?,
    )?;
    socket::check(deadline, &NoCancel).map_err(|e| Error(safe_code(&e.code)))?;
    serde_json::to_value(inventory).map_err(|_| Error("schema_error"))
}

pub(super) fn execute(path: &str, request: &Request, deadline: Instant) -> Result<Value> {
    socket::validate_path(path)?;
    if matches!(request, Request::Output { terminal_id } if terminal_id.is_empty()
            || terminal_id.len() > 256
            || terminal_id
                .chars()
                .any(|c| c.is_control() || c.is_whitespace()))
    {
        return Err(Error("invalid_reference"));
    }
    let mut budget = ReadBudget::new(4 * 1024 * 1024);
    let Request::Output { terminal_id } = request else {
        let policy = match request {
            Request::ProfileInventory { policy } => {
                policy.normalized()?;
                Some(policy)
            }
            _ => None,
        };
        return inventory(path, deadline, &mut budget, policy);
    };
    let before = snapshot(path, deadline, &mut budget)?;
    let expected = before
        .agents
        .iter()
        .find(|a| a.terminal_id == *terminal_id)
        .ok_or(Error("terminal_replaced"))?;
    let reply = read(
        path,
        ReadMethod::PaneRead,
        &json!({"pane_id":expected.pane_id,"source":"recent_unwrapped","format":"text","lines":256,"strip_ansi":true}),
        deadline,
        &mut budget,
    )?;
    let root = crate::observation_wire::decode_terminal_output(&reply.payload)
        .map_err(|_| Error("schema_error"))?;
    let result = result(&root, &reply.request_id, "pane_read")?;
    let read = field(&result, "read")?;
    if string(read, "pane_id")? != expected.pane_id
        || string(read, "workspace_id")? != expected.workspace_id
        || string(read, "tab_id")? != expected.tab_id
        || string(read, "source")? != "recent_unwrapped"
        || string(read, "format")? != "text"
    {
        return Err(Error("terminal_replaced"));
    }
    let mut text = string(read, "text")?.to_owned();
    let upstream_truncated = match field(read, "truncated")? {
        N::Bool(b) => *b,
        _ => return Err(Error("schema_error")),
    };
    let truncated = truncate(&mut text) || upstream_truncated;
    let after = snapshot(path, deadline, &mut budget)?;
    let reply_generation = digest(&[
        &reply.endpoint.resolved,
        &reply.endpoint.device.to_string(),
        &reply.endpoint.inode.to_string(),
        // snapshot generation also includes the source version; compare socket identity separately below.
        "output",
    ]);
    let selected = socket::select(path).map_err(|e| Error(safe_code(&e.code)))?;
    let selected_generation = digest(&[
        &selected.resolved,
        &selected.device.to_string(),
        &selected.inode.to_string(),
        "output",
    ]);
    if before.generation != after.generation
        || reply_generation != selected_generation
        || !after.agents.iter().any(|a| expected.same_terminal(a))
    {
        return Err(Error("terminal_replaced"));
    }
    socket::check(deadline, &NoCancel).map_err(|e| Error(safe_code(&e.code)))?;
    serde_json::to_value(Output {
        generation: before.generation,
        terminal_id: terminal_id.clone(),
        text,
        truncated,
    })
    .map_err(|_| Error("schema_error"))
}
