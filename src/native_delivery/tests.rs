use super::{
    codec::{MAX_C, MAX_N, SAFE},
    wire::*,
    *,
};
use serde_json::{Value, json};

const FIXTURE: &[u8] = include_bytes!("native-delivery-contract-v1-vectors.json");
const FIXTURE_SHA: &str = "d7e1ac2b030676dd6c029f997037d07928336e694d6cf080e2f4603dcc44ca40";
fn fixtures() -> Value {
    assert_eq!(raw_sha256(FIXTURE), FIXTURE_SHA);
    parse_json(FIXTURE).unwrap()
}
fn node(name: &str) -> Value {
    fixtures()["structured"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == name)
        .unwrap()["payload"]
        .clone()
}
fn data<T: WireData>(v: &Value) -> T {
    decode(&canonical_json(v).unwrap()).unwrap()
}
fn roundtrip<T: WireData>(v: &Value) {
    let raw = canonical_json(v).unwrap();
    let typed: T = decode(&raw).unwrap();
    assert_eq!(encode(&typed).unwrap(), raw);
}
fn rejects<T: WireData>(v: &Value) {
    assert!(
        decode::<T>(&canonical_json(v).unwrap()).is_err(),
        "accepted {v}"
    );
}
fn domain(namespace: &str, kind: &str) -> Domain {
    if namespace == DELIVERY {
        Domain::Delivery(match kind {
            "configuration" => DeliveryDomain::Configuration,
            "connection" => DeliveryDomain::Connection,
            "policy" => DeliveryDomain::Policy,
            "destination" => DeliveryDomain::Destination,
            "consent" => DeliveryDomain::Consent,
            "read-authority" => DeliveryDomain::ReadAuthority,
            "binding" => DeliveryDomain::Binding,
            "delivery-key" => DeliveryDomain::DeliveryKey,
            "message" => DeliveryDomain::Message,
            "receipt" => DeliveryDomain::Receipt,
            "summary" => DeliveryDomain::Summary,
            other => panic!("unexpected frozen N domain {other}"),
        })
    } else {
        assert_eq!(namespace, REPORTING);
        Domain::Reporting(match kind {
            "authorized-vector" => ReportingDomain::AuthorizedVector,
            "batch" => ReportingDomain::Batch,
            "basis" => ReportingDomain::Basis,
            "report" => ReportingDomain::Report,
            "summary-key" => ReportingDomain::SummaryKey,
            "composition-vector" => ReportingDomain::CompositionVector,
            other => panic!("unexpected frozen C domain {other}"),
        })
    }
}
fn domain_roundtrip(d: Domain, v: &Value) {
    macro_rules! rt {
        ($t:ty) => {
            roundtrip::<$t>(v)
        };
    }
    match d {
        Domain::Delivery(k) => match k {
            DeliveryDomain::Configuration => rt!(Configuration),
            DeliveryDomain::Connection => rt!(ConnectionDescriptor),
            DeliveryDomain::Policy => rt!(Policy),
            DeliveryDomain::Destination => rt!(Destination),
            DeliveryDomain::Consent => rt!(ConsentRecord),
            DeliveryDomain::ReadAuthority => rt!(ReadAuthority),
            DeliveryDomain::Binding => rt!(Receive),
            DeliveryDomain::DeliveryKey => rt!(DeliveryKey),
            DeliveryDomain::Message => rt!(NativeMessage),
            DeliveryDomain::Receipt => rt!(Receipt),
            DeliveryDomain::Summary => rt!(Publication),
        },
        Domain::Reporting(k) => match k {
            ReportingDomain::AuthorizedVector => rt!(AuthorizedVector),
            ReportingDomain::Batch => rt!(Batch),
            ReportingDomain::Basis => rt!(Basis),
            ReportingDomain::Report => rt!(Report),
            ReportingDomain::SummaryKey => rt!(SummaryKey),
            ReportingDomain::CompositionVector => rt!(CompositionVector),
        },
    }
}

#[test]
fn frozen_fixture_and_all_codec_raw_and_structured_rows_use_actual_consumer() {
    let f = fixtures();
    assert_eq!(FIXTURE.len(), 33085);
    assert_eq!(f["codec"].as_array().unwrap().len(), 2);
    for row in f["codec"].as_array().unwrap() {
        let raw = canonical_json(&row["payload"]).unwrap();
        assert_eq!(raw, row["canonical_utf8"].as_str().unwrap().as_bytes());
        assert_eq!(raw.len(), row["bytes"].as_u64().unwrap() as usize);
        assert_eq!(raw_sha256(&raw), row["sha256"]);
        assert_eq!(parse_json(&raw).unwrap(), row["payload"]);
    }
    assert_eq!(f["raw_artifacts"].as_array().unwrap().len(), 6);
    for row in f["raw_artifacts"].as_array().unwrap() {
        let raw = row["utf8"].as_str().unwrap().as_bytes();
        assert_eq!(raw.len(), row["bytes"].as_u64().unwrap() as usize);
        assert_eq!(raw_sha256(raw), row["sha256"]);
    }
    assert_eq!(f["structured"].as_array().unwrap().len(), 17);
    for row in f["structured"].as_array().unwrap() {
        let d = domain(
            row["namespace"].as_str().unwrap(),
            row["kind"].as_str().unwrap(),
        );
        assert_eq!(
            structured_hash(d, &row["payload"]).unwrap(),
            row["sha256"],
            "{}",
            row["name"]
        );
        domain_roundtrip(d, &row["payload"]);
        let id = match d {
            Domain::Delivery(DeliveryDomain::Destination) => row["sha256"].as_str().unwrap(),
            Domain::Delivery(DeliveryDomain::Consent) => {
                row["payload"]["consent_id"].as_str().unwrap()
            }
            Domain::Delivery(DeliveryDomain::ReadAuthority) => {
                row["payload"]["read_id"].as_str().unwrap()
            }
            Domain::Delivery(DeliveryDomain::Receipt) => {
                row["payload"]["receipt_id"].as_str().unwrap()
            }
            Domain::Delivery(DeliveryDomain::Summary) => {
                row["payload"]["publication_id"].as_str().unwrap()
            }
            Domain::Reporting(ReportingDomain::Report) => {
                row["payload"]["logical_summary_key"].as_str().unwrap()
            }
            _ => "fixture-node",
        };
        assert_eq!(
            reference(d, &row["payload"], id).unwrap().sha256,
            row["sha256"]
        );
    }
    // Semantic catalog is deliberately not a behavior runner or qualification proof.
    assert_eq!(f["semantic_catalog"].as_array().unwrap().len(), 13);
}

fn request_and_reply() -> (Request, Reply) {
    let f = fixtures();
    let q = &f["chain"]["receive_request"];
    let request = json!({"version":q["version"],"id":q["id"],"method":q["method"],
        "params":node(q["params_node"].as_str().unwrap())});
    let r = &f["chain"]["receive_reply"];
    let reply = json!({"version":r["version"],"id":r["id"],"runtime_id":r["runtime_id"],"error":r["error"],
        "result":{"type":r["result_type"],"receipt_ref":r["receipt_ref"],
            "receipt":node(r["receipt_node"].as_str().unwrap()),"status":f["chain"]["statuses"][r["status_name"].as_str().unwrap()]}});
    roundtrip::<Request>(&request);
    roundtrip::<Reply>(&reply);
    (data(&request), data(&reply))
}

#[test]
fn expanded_chain_all_statuses_replies_and_supplied_data_bindings() {
    let f = fixtures();
    let (q, r) = request_and_reply();
    check_exchange(&q, &r).unwrap();
    let receive: Receive = data(&node("receive"));
    let report: Report = data(&node("report"));
    let batch: Batch = data(&node("batch"));
    let vector: AuthorizedVector = data(&node("authorized_vector"));
    let consent: ConsentRecord = data(&node("consent"));
    let config: Configuration = data(&node("configuration"));
    let connection: ConnectionDescriptor = data(&node("connection"));
    let request: NativeRequestMessage = data(&node("request_message"));
    let receipt: Receipt = data(&node("receipt"));
    let summary: NativeSummaryMessage = data(&node("summary_message"));
    let publication: Publication = data(&node("publication"));
    check_report_inputs(&report, &batch, &vector).unwrap();
    check_receive_inputs(&receive, &report, &consent, &config, &connection, &request).unwrap();
    check_receipt_inputs(&receive, &receipt, &request).unwrap();
    check_publication_inputs(
        &publication,
        &summary,
        &receive.destination,
        &config,
        &receipt,
    )
    .unwrap();
    let selector: Selector = data(&f["chain"]["lookup_selector"]);
    check_read_binding(&selector, &data(&node("read_authority")), &receipt).unwrap();
    let lookup = &f["chain"]["lookup_result"];
    let lookup = json!({"type":lookup["type"],"outcome":lookup["outcome"],"receipt_ref":lookup["receipt_ref"],
        "receipt":node(lookup["receipt_node"].as_str().unwrap())});
    roundtrip::<Success>(&lookup);
    let mut lookup_q = q.clone();
    lookup_q.method = "handoff_lookup".into();
    lookup_q.params = Parameters::Selector(selector.clone());
    let mut lookup_r = r.clone();
    lookup_r.result = Some(Box::new(data(&lookup)));
    check_exchange(&lookup_q, &lookup_r).unwrap();
    let statuses = f["chain"]["statuses"].as_object().unwrap();
    assert!(!statuses.is_empty());
    for (name, status) in statuses {
        roundtrip::<Status>(status);
        let s: Status = data(status);
        let mut status_q = lookup_q.clone();
        status_q.method = "handoff_status".into();
        let mut status_r = r.clone();
        status_r.result = Some(Box::new(Success::Status {
            outcome: "found".into(),
            status: Some(Box::new(s)),
        }));
        check_exchange(&status_q, &status_r).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    for success in [
        json!({"type":"native_report_lookup","outcome":"not_found","receipt_ref":null,"receipt":null}),
        json!({"type":"native_report_status","outcome":"not_found","status":null}),
    ] {
        roundtrip::<Success>(&success);
    }
    roundtrip::<Request>(&parse_json(&encode_frame(&q).unwrap()).unwrap());
    assert_eq!(
        decode_frame::<Request>(&encode_frame(&q).unwrap()).unwrap(),
        q
    );
    assert_eq!(
        decode_frame::<Reply>(&encode_frame(&r).unwrap()).unwrap(),
        r
    );
    // Fixture-only indirections are never alternate runtime DTOs.
    rejects::<Request>(&f["chain"]["receive_request"]);
    rejects::<Reply>(&f["chain"]["receive_reply"]);
    rejects::<Success>(&f["chain"]["lookup_result"]);
}

#[test]
fn all_shared_invalid_profile_and_complete_receive_cases_reject() {
    let f = fixtures();
    assert_eq!(f["invalid"].as_array().unwrap().len(), 7);
    for row in f["invalid"].as_array().unwrap() {
        assert!(
            parse_json(row["raw_utf8"].as_str().unwrap().as_bytes()).is_err(),
            "{}",
            row["name"]
        );
    }
    assert_eq!(f["invalid_receive"].as_array().unwrap().len(), 2);
    for row in f["invalid_receive"].as_array().unwrap() {
        let raw = row["raw_utf8"].as_str().unwrap().as_bytes();
        assert!(parse_json(raw).is_ok());
        assert!(decode::<Receive>(raw).is_err(), "{}", row["name"]);
    }
}

#[test]
fn all_fifteen_five_location_scalar_boundaries_use_full_consumers() {
    let f = fixtures();
    let b = &f["scalar_boundaries"];
    assert_eq!(b["locations"].as_array().unwrap().len(), 5);
    assert_eq!(b["recipes"].as_array().unwrap().len(), 3);
    let mut checked = 0;
    for recipe in b["recipes"].as_array().unwrap() {
        let text = recipe["repeat"]["utf8"]
            .as_str()
            .unwrap()
            .repeat(recipe["repeat"]["count"].as_u64().unwrap() as usize);
        assert_eq!(text.len(), recipe["bytes"].as_u64().unwrap() as usize);
        assert_eq!(raw_sha256(text.as_bytes()), recipe["sha256"]);
        let accepted = recipe["scalar_outcome"] == "accept";
        for location in b["locations"].as_array().unwrap() {
            let ok = match location.as_str().unwrap() {
                "Report.summary_utf8" => {
                    let mut v = node("report");
                    v["summary_utf8"] = text.clone().into();
                    decode::<Report>(&canonical_json(&v).unwrap()).is_ok()
                }
                "Receive.report_utf8" => {
                    let mut v = node("receive");
                    v["report_utf8"] = text.clone().into();
                    v["report_bytes"] = text.len().into();
                    v["report_sha256"] = recipe["sha256"].clone();
                    decode::<Receive>(&canonical_json(&v).unwrap()).is_ok()
                }
                "NativeRequestTextPart.text" => {
                    let mut v = node("request_message")["parts"][0].clone();
                    v["text"] = text.clone().into();
                    decode::<NativeRequestTextPart>(&canonical_json(&v).unwrap()).is_ok()
                }
                "NativeSummaryTextPart.text" => {
                    let mut v = node("summary_message")["parts"][0].clone();
                    v["text"] = text.clone().into();
                    decode::<NativeSummaryTextPart>(&canonical_json(&v).unwrap()).is_ok()
                }
                "Publication.summary_utf8" => {
                    let mut v = node("publication");
                    v["summary_utf8"] = text.clone().into();
                    v["summary_bytes"] = text.len().into();
                    v["summary_sha256"] = recipe["sha256"].clone();
                    decode::<Publication>(&canonical_json(&v).unwrap()).is_ok()
                }
                other => panic!("unconsumed scalar location {other}"),
            };
            assert_eq!(ok, accepted, "{location} / {}", text.len());
            checked += 1;
        }
        rejects::<Receive>(recipe);
    }
    assert_eq!(checked, 15);
}

fn paths(v: &Value, path: &str, objects: &mut Vec<String>, nulls: &mut Vec<(String, String)>) {
    match v {
        Value::Object(o) => {
            objects.push(path.into());
            for (k, v) in o {
                if v.is_null() {
                    nulls.push((path.into(), k.clone()));
                }
                paths(
                    v,
                    &format!("{path}/{}", k.replace('~', "~0").replace('/', "~1")),
                    objects,
                    nulls,
                );
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                paths(v, &format!("{path}/{i}"), objects, nulls);
            }
        }
        _ => {}
    }
}
fn closed_everywhere<T: WireData>(v: &Value) {
    roundtrip::<T>(v);
    let (mut objects, mut nulls) = (Vec::new(), Vec::new());
    paths(v, "", &mut objects, &mut nulls);
    for path in objects {
        let mut bad = v.clone();
        bad.pointer_mut(&path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("unapproved_extra".into(), true.into());
        rejects::<T>(&bad);
    }
    for (path, key) in nulls {
        let mut bad = v.clone();
        bad.pointer_mut(&path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(&key);
        rejects::<T>(&bad);
    }
}

#[test]
fn every_nested_object_closed_and_nullable_omission_rejected() {
    closed_everywhere::<AuthorizedVector>(&node("authorized_vector"));
    closed_everywhere::<Report>(&node("report"));
    closed_everywhere::<Receive>(&node("receive"));
    closed_everywhere::<ConsentRecord>(&node("consent"));
    closed_everywhere::<ReadAuthority>(&node("read_authority"));
    closed_everywhere::<NativeRequestMessage>(&node("request_message"));
    closed_everywhere::<NativeSummaryMessage>(&node("summary_message"));
    closed_everywhere::<Receipt>(&node("receipt"));
    for status in fixtures()["chain"]["statuses"]
        .as_object()
        .unwrap()
        .values()
    {
        closed_everywhere::<Status>(status);
    }
    let (q, r) = request_and_reply();
    closed_everywhere::<Request>(&serde_json::to_value(q).unwrap());
    closed_everywhere::<Reply>(&serde_json::to_value(r).unwrap());
}

#[test]
fn lossless_u64s_paths_endpoint_ids_and_profile_limits() {
    let d = node("destination");
    assert_eq!(
        data::<Destination>(&d).directory_inode,
        "18446744073709551615"
    );
    for value in [
        json!("0"),
        json!("9007199254740993"),
        json!("18446744073709551615"),
    ] {
        let mut v = d.clone();
        v["directory_inode"] = value;
        roundtrip::<Destination>(&v);
    }
    for value in [
        json!("18446744073709551616"),
        json!("01"),
        json!("+1"),
        json!("-1"),
        json!("1e3"),
        json!(""),
        json!("1.0"),
        json!(1),
        json!(" 1"),
    ] {
        let mut v = d.clone();
        v["directory_inode"] = value;
        rejects::<Destination>(&v);
    }
    for path in ["relative", "/a/../b", "/a/./b", "/a//b", "/a/", "/a\\b"] {
        let mut v = d.clone();
        v["directory"] = path.into();
        rejects::<Destination>(&v);
    }
    let mut v = d.clone();
    v["socket"] = format!("/{}", "x".repeat(100)).into();
    rejects::<Destination>(&v);
    for endpoint in [
        "http://fixture.invalid",
        "https://user@fixture.invalid",
        "https://@fixture.invalid",
        "https://fixture.invalid?x",
        "https://fixture.invalid#x",
        "https://fixture.invalid/\n",
    ] {
        let mut v = node("connection");
        v["endpoint"] = endpoint.into();
        rejects::<ConnectionDescriptor>(&v);
    }
    for value in ["", "with space", "has\ncontrol", "é", &"x".repeat(129)] {
        rejects::<ExactRef>(&json!({"id":value,"sha256":"0".repeat(64)}));
    }
    for raw in [
        b"{\"x\":-0}".as_slice(),
        b"{\"x\":0e0}",
        b"{\"x\":1.0}",
        b"{\"x\":+1}",
        b"{\"x\":01}",
        b"{\"x\":9007199254740992}",
        b"\xef\xbb\xbf{}",
        b"{\"x\":\"\xff\"}",
        br#"{"x":"\udc00"}"#,
        br#"{"x":1,"\u0078":2}"#,
    ] {
        assert!(parse_json(raw).is_err());
    }
    assert!(parse_json(br#"{"x":"\ud83d\ude00","n":9007199254740991}"#).is_ok());
    assert!(canonical_json(&json!({"n":1.0})).is_err());
    assert!(canonical_json(&json!({"é":1})).is_err());
    let mut deep = json!(0);
    for _ in 0..16 {
        deep = json!([deep]);
    }
    assert!(parse_json(&canonical_json(&deep).unwrap()).is_ok());
    deep = json!([deep]);
    assert!(canonical_json(&deep).is_err());
    assert!(parse_json(format!("{}0{}", "[".repeat(17), "]".repeat(17)).as_bytes()).is_err());
}

#[test]
fn raw_and_canonical_size_limits_and_frame_lf_are_not_truncation() {
    let selector = fixtures()["chain"]["lookup_selector"].clone();
    let mut n = canonical_json(&selector).unwrap();
    n.resize(MAX_N - 1, b' ');
    n.push(b'\n');
    assert!(decode::<Selector>(&n).is_ok());
    n.insert(0, b' ');
    assert!(decode::<Selector>(&n).is_err());
    let mut c =
        canonical_json(&json!({"workspace_id":"0".repeat(32),"epoch_id":"1".repeat(32)})).unwrap();
    c.resize(MAX_C, b' ');
    assert!(decode::<Workspace>(&c).is_ok());
    c.push(b' ');
    assert!(decode::<Workspace>(&c).is_err());
    let (q, _) = request_and_reply();
    let frame = encode_frame(&q).unwrap();
    assert!(decode_frame::<Request>(&frame[..frame.len() - 1]).is_err());
    let mut two = frame.clone();
    two.push(b'\n');
    assert!(decode_frame::<Request>(&two).is_err());
    let mut basis = data::<Basis>(&node("basis"));
    for r in &mut basis.rows {
        r.blockers = vec!["x".repeat(16384); 64];
    }
    assert!(encode(&basis).is_err());
    let mut claim: Claim = data(&node("basis")["rows"][0]["claim"]);
    claim.summary = "x".repeat(16384);
    assert!(encode(&claim).is_ok());
    claim.summary.push('x');
    assert_eq!(
        encode(&claim).unwrap_err().code(),
        "native_delivery_text_limit"
    );
    claim.summary = "x".into();
    claim.blockers = vec!["x".into(); 65];
    assert!(encode(&claim).is_err());
    let mut part: NativeRequestTextPart = data(&node("request_message")["parts"][0]);
    part.text = "é".repeat(32768);
    assert!(encode(&part).is_ok());
    part.text.push('x');
    assert!(encode(&part).is_err());
}

#[test]
fn self_contained_hash_count_key_and_status_relations_reject_forgery() {
    for key in ["basis_sha256", "logical_summary_key"] {
        let mut v = node("report");
        v[key] = "0".repeat(64).into();
        rejects::<Report>(&v);
    }
    for key in ["delivery_key", "logical_summary_key", "report_sha256"] {
        let mut v = node("receive");
        v[key] = "0".repeat(64).into();
        rejects::<Receive>(&v);
    }
    let mut v = node("receive");
    v["report_bytes"] = 1.into();
    rejects::<Receive>(&v);
    v = node("receive");
    v["destination_ref"]["id"] = "0".repeat(64).into();
    rejects::<Receive>(&v);
    v = node("publication");
    v["summary_bytes"] = 1.into();
    rejects::<Publication>(&v);
    v = node("receipt");
    v["event_range"]["last_seq"] = 14.into();
    rejects::<Receipt>(&v);
    v = node("receipt");
    v["event_range"]["first_seq"] = SAFE.into();
    v["event_range"]["last_seq"] = SAFE.into();
    rejects::<Receipt>(&v);
    v = node("request_message");
    v["parts"][0]["ignored"] = false.into();
    rejects::<NativeRequestMessage>(&v);
    v = node("summary_message");
    v["info"]["tokens"]["cache"]["write"] = 1.into();
    rejects::<NativeSummaryMessage>(&v);
    v = node("summary_message");
    v["parts"][0]["messageID"] = "msg_foreign".into();
    rejects::<NativeSummaryMessage>(&v);
    v = node("consent");
    v["generation"] = 0.into();
    rejects::<ConsentRecord>(&v);
    v = node("consent");
    v["grant"]["expires_at_unix_ms"] = 0.into();
    rejects::<ConsentRecord>(&v);
    let statuses = fixtures()["chain"]["statuses"].clone();
    for original in statuses.as_object().unwrap().values() {
        let mut s = original.clone();
        s["revision"] = 0.into();
        rejects::<Status>(&s);
        s = original.clone();
        s["scheduling"]["claim_id"] = "00000000-0000-4000-8000-000000000099".into();
        s["scheduling"]["runtime_id"] = Value::Null;
        rejects::<Status>(&s);
    }
    for raw in [
        json!({"code":"commit_unknown","delivery":"rejected","receipt_ref":null}),
        json!({"code":"invalid_request","delivery":"unknown","receipt_ref":null}),
        json!({"code":"key_conflict","delivery":"rejected","receipt_ref":null}),
    ] {
        rejects::<WireError>(&raw);
    }
    for raw in [
        json!({"code":"commit_unknown","delivery":"unknown","receipt_ref":null}),
        json!({"code":"invalid_request","delivery":"rejected","receipt_ref":null}),
    ] {
        roundtrip::<WireError>(&raw);
    }
}

#[test]
fn supplied_input_mismatches_are_data_errors_not_currentness_or_origin_checks() {
    let report: Report = data(&node("report"));
    let batch: Batch = data(&node("batch"));
    let mut vector: AuthorizedVector = data(&node("authorized_vector"));
    vector.roles[0].task_ref.sha256 = "0".repeat(64);
    assert!(check_report_inputs(&report, &batch, &vector).is_err());
    let receive: Receive = data(&node("receive"));
    let mut receipt: Receipt = data(&node("receipt"));
    let message: NativeRequestMessage = data(&node("request_message"));
    receipt.binding_sha256 = "0".repeat(64);
    assert!(check_receipt_inputs(&receive, &receipt, &message).is_err());
    let mut authority: ReadAuthority = data(&node("read_authority"));
    authority.binding_sha256 = "0".repeat(64);
    assert!(
        check_read_binding(
            &data(&fixtures()["chain"]["lookup_selector"]),
            &authority,
            &data(&node("receipt"))
        )
        .is_err()
    );
    let (q, mut r) = request_and_reply();
    r.id = Some("00000000-0000-4000-8000-000000000099".into());
    assert!(check_exchange(&q, &r).is_err());
    // Standalone unresolved refs remain valid identifiers, not resolved native facts.
    let mut b = batch;
    b.authorized_batch_vector_ref.sha256 = "0".repeat(64);
    assert!(encode(&b).is_ok());
}

#[test]
fn adjacent_local_types_and_composition_domain_are_closed_untrusted_data() {
    let vector: AuthorizedVector = data(&node("authorized_vector"));
    let r = vector.roles[0].task_ref.clone();
    let composition = CompositionVector {
        contract: REPORTING.into(),
        run_id: vector.sender.run_id.clone(),
        composer_caller: vector.roles[2].caller.clone(),
        composer_revision: 1,
        contributions: vec![Contribution {
            caller: vector.roles[0].caller.clone(),
            assignment_revision: 1,
            seal_ref: r.clone(),
            result_artifact_ref: r.clone(),
            source_manifest_ref: r.clone(),
            consumption_ref: r.clone(),
        }],
        exclusions: vec![],
    };
    let value = serde_json::to_value(&composition).unwrap();
    roundtrip::<CompositionVector>(&value);
    let d = Domain::Reporting(ReportingDomain::CompositionVector);
    let mut raw = format!("{REPORTING}/composition-vector\n").into_bytes();
    raw.extend(canonical_json(&value).unwrap());
    assert_eq!(structured_hash(d, &value).unwrap(), raw_sha256(&raw));
    let caps = json!({"contract":DELIVERY,"receiver_id":node("destination")["receiver_id"],"receive":false,"lookup":true,"status":true,"automatic_report":false,"max_report_bytes":65536});
    closed_everywhere::<Capabilities>(&caps);
    closed_everywhere::<Revocation>(
        &json!({"consent_ref":{"id":node("consent")["consent_id"],"sha256":"0".repeat(64)},"revoked_at_unix_ms":SAFE}),
    );
    assert!(
        reference(
            Domain::Delivery(DeliveryDomain::Receipt),
            &node("receipt"),
            "not-the-receipt-id"
        )
        .is_err()
    );
    assert!(structured_hash(Domain::Delivery(DeliveryDomain::Receipt), &node("report")).is_err());
}

#[test]
fn supplied_sender_receiver_and_claimed_runtime_bindings_cannot_cross() {
    let mut receive: Receive = data(&node("receive"));
    let report: Report = data(&node("report"));
    let mut consent: ConsentRecord = data(&node("consent"));
    let config: Configuration = data(&node("configuration"));
    let connection: ConnectionDescriptor = data(&node("connection"));
    let request: NativeRequestMessage = data(&node("request_message"));
    receive.sender.controller_authority_id = "other-authority".into();
    consent.grant.sender = receive.sender.clone();
    receive.consent_ref = reference(
        Domain::Delivery(DeliveryDomain::Consent),
        &serde_json::to_value(&consent).unwrap(),
        &consent.consent_id,
    )
    .unwrap();
    // Each object is valid standalone, but the report belongs to another sender.
    assert!(encode(&receive).is_ok());
    assert!(
        check_receive_inputs(&receive, &report, &consent, &config, &connection, &request).is_err()
    );

    let mut receipt: Receipt = data(&node("receipt"));
    receipt.receiver_id = "00000000-0000-4000-8000-000000000099".into();
    assert!(
        check_publication_inputs(
            &data(&node("publication")),
            &data(&node("summary_message")),
            &data(&node("destination")),
            &config,
            &receipt
        )
        .is_err()
    );
    let (q, mut r) = request_and_reply();
    let Success::Received { status, .. } = r.result.as_deref_mut().unwrap() else {
        panic!("receive fixture");
    };
    *status = Box::new(data(&fixtures()["chain"]["statuses"]["finished"]));
    status.scheduling.runtime_id = Some("00000000-0000-4000-8000-000000000099".into());
    assert!(encode(&r).is_ok());
    assert!(check_exchange(&q, &r).is_err());
}

#[test]
fn frozen_fixture_packaging_is_explicit_in_parent_manifest_metadata() {
    // Compile-time repository metadata only; no package build or runtime I/O.
    let manifest: toml::Value = toml::from_str(include_str!("../../Cargo.toml")).unwrap();
    let include = manifest["package"]["include"].as_array().unwrap();
    assert!(include.iter().any(
        |p| p.as_str() == Some("/src/native_delivery/native-delivery-contract-v1-vectors.json")
    ));
    assert_eq!(raw_sha256(FIXTURE), FIXTURE_SHA);
}

fn assert_receipt_rejected_at_each_entry_point(value: &Value) {
    let raw = canonical_json(value).unwrap();
    assert!(
        decode::<Receipt>(&raw).is_err(),
        "standalone decode accepted {value}"
    );
    // Deliberately construct unvalidated wire data, then exercise checked encode.
    let constructed: Receipt = serde_json::from_value(value.clone()).unwrap();
    assert!(constructed.validate().is_err());
    assert!(encode(&constructed).is_err());
    let domain = Domain::Delivery(DeliveryDomain::Receipt);
    assert!(structured_hash(domain, value).is_err());
    assert!(reference(domain, value, &constructed.receipt_id).is_err());
}

fn fixture_only_unchecked_hash(kind: &str, value: &Value) -> String {
    // Test-only arithmetic: forge matching outer hashes so rejection must come
    // from the inner Receipt invariant, not a stale receipt Ref or lookup binding.
    let mut bytes = format!("{DELIVERY}/{kind}\n").into_bytes();
    bytes.extend(canonical_json(value).unwrap());
    raw_sha256(&bytes)
}

#[test]
fn receipt_standalone_changed_key_and_its_inputs_reject_all_checked_entry_points() {
    for changed in ["delivery_key", "report_ref_id", "destination_ref"] {
        let mut receipt = node("receipt");
        match changed {
            "delivery_key" => receipt["delivery_key"] = "0".repeat(64).into(),
            "report_ref_id" => receipt["report_ref"]["id"] = "0".repeat(64).into(),
            "destination_ref" => {
                receipt["destination_ref"] = json!({"id":"1".repeat(64),"sha256":"1".repeat(64)});
            }
            _ => unreachable!(),
        }
        assert_receipt_rejected_at_each_entry_point(&receipt);
    }
}

#[test]
fn receipt_standalone_report_id_requires_digest_even_with_recomputed_key() {
    for report_id in [
        "not-a-digest".into(),
        "F".repeat(64),
        "g".repeat(64),
        "0".repeat(63),
        "0".repeat(65),
    ] {
        let mut receipt = node("receipt");
        receipt["report_ref"]["id"] = report_id.clone().into();
        receipt["delivery_key"] = fixture_only_unchecked_hash(
            "delivery-key",
            &json!({
                "logical_summary_key":report_id,"destination_ref":receipt["destination_ref"]
            }),
        )
        .into();
        assert_receipt_rejected_at_each_entry_point(&receipt);
    }
}

#[test]
fn receipt_standalone_invariant_rejects_nested_lookup_with_fresh_matching_ref() {
    for malformed_id in [false, true] {
        let mut receipt = node("receipt");
        if malformed_id {
            receipt["report_ref"]["id"] = "not-a-digest".into();
            receipt["delivery_key"] = fixture_only_unchecked_hash("delivery-key", &json!({
                "logical_summary_key":receipt["report_ref"]["id"],"destination_ref":receipt["destination_ref"]
            })).into();
        } else {
            receipt["delivery_key"] = "0".repeat(64).into();
        }
        let receipt_ref = json!({"id":receipt["receipt_id"],"sha256":fixture_only_unchecked_hash("receipt", &receipt)});
        let lookup = json!({"type":"native_report_lookup","outcome":"found","receipt_ref":receipt_ref,"receipt":receipt});
        rejects::<Success>(&lookup);
        let constructed: Success = serde_json::from_value(lookup.clone()).unwrap();
        assert!(encode(&constructed).is_err());
        let (_, mut reply) = request_and_reply();
        reply.result = Some(Box::new(constructed));
        assert!(encode(&reply).is_err());
        let raw_reply = canonical_json(&serde_json::to_value(&reply).unwrap()).unwrap();
        assert!(decode::<Reply>(&raw_reply).is_err());
    }
}

#[test]
fn receipt_standalone_frozen_hash_and_roundtrip_remain_exact() {
    let value = node("receipt");
    roundtrip::<Receipt>(&value);
    let domain = Domain::Delivery(DeliveryDomain::Receipt);
    assert_eq!(
        structured_hash(domain, &value).unwrap(),
        "a3360990011b86963ad935ba83f7a7448856f65ccf4306830864a3bfc5f24ae6"
    );
    assert_eq!(value["delivery_key"], structured_hash(Domain::Delivery(DeliveryDomain::DeliveryKey), &json!({
        "logical_summary_key":value["report_ref"]["id"],"destination_ref":value["destination_ref"]
    })).unwrap());
}
