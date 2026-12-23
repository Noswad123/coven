//! Validate the complete native JSON profile, then project only consumed fields.
use super::*;
use crate::values::Value as Native;

fn schema() -> Failure {
    Failure::new("integration_view_schema_error")
}
fn field<'a>(value: &'a Native, key: &str) -> WireResult<&'a Native> {
    value
        .as_object()
        .and_then(|o| o.get(key))
        .ok_or_else(schema)
}
fn project(value: &Native, keys: &[&str]) -> WireResult<Value> {
    let mut out = json!({});
    for key in keys {
        out[*key] = crate::observation_wire::to_json(field(value, key)?).map_err(|_| schema())?;
    }
    Ok(out)
}
fn result(bytes: &[u8], id: &str, kind: &str) -> WireResult<Native> {
    result_policy(bytes, id, kind, None)
}

fn result_policy(bytes: &[u8], id: &str, kind: &str, retry: Option<&str>) -> WireResult<Native> {
    let root = crate::observation_wire::decode_native(bytes).map_err(|e| Failure::new(e.code()))?;
    if field(&root, "id")?.as_str() != Some(id) {
        return Err(schema());
    }
    let object = root.as_object().ok_or_else(schema)?;
    if object.get("result").is_some() == object.get("error").is_some() {
        return Err(schema());
    }
    if let Some(error) = object.get("error") {
        let code = field(error, "code")?.as_str().ok_or_else(schema)?;
        field(error, "message")?.as_str().ok_or_else(schema)?;
        if code.is_empty()
            || code.len() > 64
            || !code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            return Err(schema());
        }
        // Do not expose peer-supplied messages or codes in user output.
        return Err(Failure {
            code: if retry == Some(code) {
                match code {
                    "integration_view_busy" => "view_busy",
                    "integration_view_lease_invalid_or_expired" => "view_lease_expired",
                    _ => "view_rejected",
                }
            } else {
                "view_rejected"
            }
            .into(),
            delivery: Delivery::Rejected,
            interrupted: false,
        });
    }
    let result = field(&root, "result")?;
    if field(result, "type")?.as_str() != Some(kind) {
        return Err(schema());
    }
    Ok(result.clone())
}
fn token(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        !s.is_empty() && s.len() <= 128 && s.chars().all(|c| !c.is_control() && !c.is_whitespace())
    })
}
pub(crate) fn snapshot(reply: &socket::Reply, source: &str) -> WireResult<()> {
    descriptor(reply, source).map(|_| ())
}

/// Only the normal agent presenter opts in; other publishers remain pure v1.
pub(crate) fn presentation_version(reply: &socket::Reply, source: &str) -> WireResult<u64> {
    let descriptor = descriptor(reply, source)?;
    let Some(versions) = descriptor
        .as_object()
        .and_then(|o| o.get("supported_versions"))
    else {
        return Ok(1);
    };
    let versions = versions.as_array().ok_or_else(schema)?;
    if versions.is_empty() || versions.len() > 8 {
        return Err(schema());
    }
    let mut seen = std::collections::BTreeSet::new();
    for version in versions {
        // Keep future integer versions exact, without coercion or narrowing.
        let Native::Number(crate::values::Number::Integer(integer)) = version else {
            return Err(schema());
        };
        if integer.as_str().starts_with('-')
            || integer.as_str() == "0"
            || !seen.insert(integer.as_str())
        {
            return Err(schema());
        }
    }
    if !seen.contains("1") {
        return Err(Failure::new("integration_view_unsupported"));
    }
    Ok(if seen.contains("4") {
        4
    } else if seen.contains("3") {
        3
    } else if seen.contains("2") {
        2
    } else {
        1
    })
}

/// Normal reconnects never take over an occupied source, even after an uncertain
/// open. Validate the whole descriptor/version advertisement before this gate.
pub(crate) fn normal_presentation_version(reply: &socket::Reply, source: &str) -> WireResult<u64> {
    let version = presentation_version(reply, source)?;
    let descriptor = descriptor(reply, source)?;
    for entry in field(&descriptor, "sources")?
        .as_array()
        .ok_or_else(schema)?
    {
        if field(entry, "id")?.as_str() == Some(source)
            && !matches!(field(entry, "epoch")?, Native::Null)
        {
            return Err(Failure::new("view_busy"));
        }
    }
    Ok(version)
}

pub(crate) fn normal_opened(bytes: &[u8], id: &str) -> WireResult<Value> {
    result_policy(bytes, id, "view_opened", Some("integration_view_busy"))?;
    opened(bytes, id)
}

pub(crate) fn normal_replaced(
    bytes: &[u8],
    id: &str,
    epoch: &str,
    revision: u64,
) -> WireResult<Value> {
    result_policy(
        bytes,
        id,
        "view_replaced",
        Some("integration_view_lease_invalid_or_expired"),
    )?;
    replaced(bytes, id, epoch, revision)
}

pub(crate) fn normal_polled(
    bytes: &[u8],
    id: &str,
    epoch: &str,
    revision: u64,
) -> WireResult<Value> {
    result_policy(
        bytes,
        id,
        "view_intents",
        Some("integration_view_lease_invalid_or_expired"),
    )?;
    polled(bytes, id, epoch, revision)
}

pub(crate) fn normal_closed(bytes: &[u8], id: &str) -> WireResult<Value> {
    result_policy(
        bytes,
        id,
        "view_closed",
        Some("integration_view_lease_invalid_or_expired"),
    )?;
    closed(bytes, id)
}

fn descriptor(reply: &socket::Reply, source: &str) -> WireResult<Native> {
    let result = result(&reply.payload, &reply.request_id, "session_snapshot")?;
    let snapshot = field(&result, "snapshot")?;
    field(snapshot, "version")?.as_str().ok_or_else(schema)?;
    let protocol = project(snapshot, &["protocol"])?;
    if protocol["protocol"].as_u64() != Some(18) {
        return Err(Failure::new("unsupported_protocol"));
    }
    let descriptor = snapshot
        .as_object()
        .and_then(|o| o.get("integration_views"))
        .filter(|v| !matches!(v, Native::Null))
        .ok_or_else(|| Failure::new("integration_view_unsupported"))?;
    if project(descriptor, &["version"])?["version"].as_u64() != Some(1) {
        return Err(Failure::new("integration_view_unsupported"));
    }
    let sources = field(descriptor, "sources")?
        .as_array()
        .ok_or_else(schema)?;
    if sources.len() > 8 {
        return Err(schema());
    }
    let mut ids = Vec::new();
    for entry in sources {
        let id = field(entry, "id")?.as_str().ok_or_else(schema)?;
        let epoch = project(entry, &["epoch"])?;
        let epoch = &epoch["epoch"];
        if crate::groups::source(id).is_err()
            || ids.contains(&id)
            || (!epoch.is_null() && !token(epoch))
        {
            return Err(schema());
        }
        ids.push(id);
    }
    // Validate every provider before selecting, including those after our entry.
    if !ids.contains(&source) {
        return Err(Failure::new("integration_view_source_disabled"));
    }
    Ok(descriptor.clone())
}
pub(crate) fn opened(bytes: &[u8], id: &str) -> WireResult<Value> {
    let value = project(
        &result(bytes, id, "view_opened")?,
        &["lease", "epoch", "revision", "ttl_ms"],
    )?;
    if !token(&value["lease"])
        || !token(&value["epoch"])
        || value["revision"].as_u64() != Some(0)
        || value["ttl_ms"].as_u64() != Some(5000)
    {
        return Err(schema());
    }
    Ok(value)
}
pub(crate) fn replaced(bytes: &[u8], id: &str, epoch: &str, revision: u64) -> WireResult<Value> {
    let value = project(&result(bytes, id, "view_replaced")?, &["epoch", "revision"])?;
    if value["epoch"].as_str() != Some(epoch) || value["revision"].as_u64() != Some(revision) {
        return Err(schema());
    }
    Ok(value)
}
pub(crate) fn polled(bytes: &[u8], id: &str, epoch: &str, revision: u64) -> WireResult<Value> {
    let result = result(bytes, id, "view_intents")?;
    let mut value = project(&result, &["epoch", "revision", "ttl_ms"])?;
    if value["epoch"].as_str() != Some(epoch)
        || value["revision"].as_u64() != Some(revision)
        || value["ttl_ms"].as_u64() != Some(5000)
    {
        return Err(schema());
    }
    let intents = field(&result, "intents")?.as_array().ok_or_else(schema)?;
    if intents.len() > 32 {
        return Err(schema());
    }
    let mut projected = Vec::new();
    for intent in intents {
        let intent = project(intent, &["epoch", "revision", "item_id"])?;
        if !token(&intent["epoch"])
            || intent["revision"].as_u64().is_none()
            || !token(&intent["item_id"])
        {
            return Err(schema());
        }
        projected.push(intent);
    }
    value["intents"] = json!(projected);
    Ok(value)
}
pub(crate) fn closed(bytes: &[u8], id: &str) -> WireResult<Value> {
    result(bytes, id, "view_closed")?;
    Ok(json!({"type":"view_closed"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_negotiates_only_explicit_exact_versions_after_whole_descriptor_validation() {
        let base = json!({"id":"request","result":{"type":"session_snapshot","snapshot":{
            "version":"fixture","protocol":18,"integration_views":{"version":1,
            "sources":[{"id":"agents","epoch":null},{"id":"build","epoch":"epoch"}]}}}});
        let check = |value: &Value| {
            let reply = socket::Reply {
                payload: serde_json::to_vec(value).unwrap(),
                request_id: "request".into(),
                endpoint: socket::Endpoint {
                    selected: "/unused".into(),
                    resolved: "/unused".into(),
                    device: 0,
                    inode: 0,
                },
            };
            // Pure-v1 publishers ignore the advertisement and keep their old
            // validation contract even when the peer also supports v2.
            assert!(snapshot(&reply, "agents").is_ok());
            presentation_version(&reply, "agents")
        };
        assert_eq!(check(&base).unwrap(), 1);
        for (versions, chosen) in [
            (json!([1]), 1),
            (json!([2, 1]), 2),
            (json!([1, 3]), 3),
            (json!([3, 2, 1]), 3),
            (json!([1, 2, 99, 3]), 3),
            (json!([99, 2, 1]), 2),
            (json!([1, 4]), 4),
            (json!([4, 3, 2, 1]), 4),
            (json!([99, 1, 4, 3]), 4),
        ] {
            let mut value = base.clone();
            value["result"]["snapshot"]["integration_views"]["supported_versions"] = versions;
            assert_eq!(check(&value).unwrap(), chosen);
        }
        for versions in [
            Value::Null,
            json!([]),
            json!([2]),
            json!([1, 1]),
            json!([1, 2, 2]),
            json!([1, 0]),
            json!([1, -2]),
            json!([1, 2.0]),
            json!([1, true]),
            json!([1, "2"]),
            json!({"1":2}),
            json!([1, 2, 3, 4, 5, 6, 7, 8, 9]),
        ] {
            let mut value = base.clone();
            value["result"]["snapshot"]["integration_views"]["supported_versions"] = versions;
            assert!(check(&value).is_err(), "{value}");
        }
        for bad in [
            json!({"id":"build","epoch":"bad epoch"}),
            json!({"id":"agents","epoch":null}),
            json!({"id":"bad source","epoch":null}),
        ] {
            let mut value = base.clone();
            value["result"]["snapshot"]["integration_views"]["supported_versions"] = json!([1, 2]);
            value["result"]["snapshot"]["integration_views"]["sources"][1] = bad;
            let reply = socket::Reply {
                payload: serde_json::to_vec(&value).unwrap(),
                request_id: "request".into(),
                endpoint: socket::Endpoint {
                    selected: "/unused".into(),
                    resolved: "/unused".into(),
                    device: 0,
                    inode: 0,
                },
            };
            assert!(snapshot(&reply, "agents").is_err());
            assert!(presentation_version(&reply, "agents").is_err());
        }
    }

    #[test]
    fn legacy_view_methods_are_not_allowed() {
        let endpoint = socket::Endpoint {
            selected: "/not/a/socket".into(),
            resolved: "/not/a/socket".into(),
            device: 0,
            inode: 0,
        };
        for method in ["view.open", "view.replace", "view.poll", "view.close"] {
            let error = socket::view_call(
                &endpoint,
                method,
                &json!({}),
                Instant::now() + Duration::from_secs(1),
                &socket::NoCancel,
                &|_, _| panic!("legacy method reached response validation"),
            )
            .unwrap_err();
            assert_eq!(error.code, "invalid_view_method");
            assert_eq!(error.delivery, Delivery::Unsent);
        }
    }
}
