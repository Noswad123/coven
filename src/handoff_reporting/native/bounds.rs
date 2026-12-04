//! Closed-schema maximum encodings, never source facts or evidence capabilities.
use super::*;
use serde_json::{Value, json};

pub(super) fn outcome_frame(stage: &Frame) -> Result<usize> {
    let mut value = serde_json::to_value(stage)?;
    let id = "\\".repeat(128); // Printable ASCII's maximum canonical escaping.
    let digest = "f".repeat(64);
    let uuid = "ffffffff-ffff-ffff-ffff-ffffffffffff";
    let rf = json!({"id":id,"sha256":digest});
    let hashed = json!({"id":digest,"sha256":digest});
    let record = &mut value["record"];
    let intent_ref = record["intent"].clone();
    let intent: Intent = serde_json::from_value(intent_ref)?;
    let frozen = intent.reference()?;
    record["request"]["request_id"] = json!(id);
    record["request"]["expected_revision"] = json!(SAFE);
    record["request"]["at_unix_ms"] = json!(SAFE);
    record["request"]["operation"] = json!("record");
    record["request"]["payload"] =
        json!({"intent_ref":frozen,"evidence_ref":hashed,"state":"received"});
    record["intent"]["state"] = json!("received");
    record["intent"]["claim"] =
        json!({"intent_ref":frozen,"owner_generation":id,"secret_sha256":digest});
    record["intent"]["evidence_refs"] = json!(vec![hashed.clone(); 256]);
    let r = &intent.receive;
    let receipt = json!({
        "contract":n::DELIVERY,"receipt_id":uuid,"receiver_id":uuid,
        "delivery_key":digest,"binding_sha256":digest,"report_ref":r.report_ref,
        "report_sha256":digest,"report_bytes":SAFE,"batch_ref":r.batch_ref,
        "authorized_batch_vector_ref":r.authorized_batch_vector_ref,
        "destination_ref":r.destination_ref,"consent_ref":r.consent_ref,
        "policy_sha256":digest,"acceptance_owner_generation":uuid,
        "message":{"session_id":id,"message_id":id,"part_ids":[id],"message_sha256":digest},
        "event_range":{"aggregate_id":id,"first_seq":SAFE,"last_seq":SAFE},
        "accepted_at_unix_ms":SAFE
    });
    let publication = json!({
        "contract":n::DELIVERY,"publication_id":uuid,"delivery_key":digest,"turn_id":uuid,
        "session_id":id,"assistant_message_id":id,"parent_message_id":id,
        "summary_utf8":"\u{1}".repeat(65536),"summary_bytes":SAFE,
        "summary_sha256":digest,"message_sha256":digest,"published_at_unix_ms":SAFE
    });
    let status = json!({
        "contract":n::DELIVERY,"receiver_id":uuid,"delivery_key":digest,"binding_sha256":digest,
        "revision":SAFE,"receipt_ref":rf,"message_presence":"mismatch",
        "scheduling":{"state":"waiting_idle","acceptance_owner_generation":uuid,"claim_id":uuid,"runtime_id":uuid,"reason":"ownership_unavailable"},
        "turn":{"state":"not_observed","turn_id":uuid,"assistant_message_id":id,"reason":"ownership_unavailable"},
        "summary":{"state":"unestablished","publication_ref":rf,"publication":publication}
    });
    record["evidence"] = json!({
        "selector":{"contract":n::DELIVERY,"receiver_id":uuid,"delivery_key":digest,"expected_binding_sha256":digest,"read_authorization_ref":rf},
        "receipt":receipt,"status":status,"profile_ref":rf,"verified_at_unix_ms":SAFE
    });
    value["revision"] = json!(SAFE);
    value["at_unix_ms"] = json!(SAFE);
    value["receipt"]["request_id"] = json!(id);
    value["receipt"]["revision"] = json!(SAFE);
    value["receipt"]["record_ref"] = hashed.clone();
    value["previous_ref"] = hashed;
    // This deliberately overbounds mutually exclusive choices. It is an
    // encoding-size proof, not a valid native status or a verifier bypass.
    Ok(encode::<Value>(&value)?.len())
}
