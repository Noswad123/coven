use super::*;
use std::fs;

struct Authority(Value);
impl SelectionAuthority for Authority {
    fn select(&self, _: &Value, _: u64) -> Result<Value> {
        Ok(self.0.clone())
    }
}
struct Fixture {
    directory: tempfile::TempDir,
    request: Value,
    authority: Authority,
}
impl Fixture {
    fn new() -> Self {
        // The agent validation runner sets TMPDIR for this binary and its children
        // to a verified disk-backed, uniquely owned run. Normal callers retain the
        // standard tempfile behavior, without requiring an agent-specific HOME path.
        let directory = tempfile::Builder::new()
            .prefix("context-packets-")
            .tempdir()
            .unwrap();
        let caller = json!({"authority_id":"authority","run_id":"run","assignment_id":"assignment","attempt_id":"attempt-1"});
        let request = json!({"contract":CONTRACT,"caller":caller,"assignment_revision":1,
            "purpose":"contribute","question":"Implement only the assigned change.",
            "requested_actions":["read_file"],"selections":[]});
        let catalog = json!({"contract":CONTRACT,"caller":caller,"assignment_revision":1,
            "roots":[directory.path().to_str().unwrap()],"action_ceiling":["read_file","search_files"],
            "sources":[],"requirements":{"rules":[],"contracts":[],"criteria":[],"dependencies":[],"decisions":[],"evidence":[]},
            "candidate_ref":null,"contributor_refs":[],"exclusions":[],"independence":null});
        let mut f = Self {
            directory,
            request,
            authority: Authority(catalog),
        };
        f.add(
            "contract",
            "accepted_contract",
            b"Contract: exact selected bytes.\n",
        );
        f.add("rules", "rule", b"Rule: do not write or dispatch.\n");
        f.add(
            "ticket",
            "requirement",
            b"Question and original acceptance criteria.\n",
        );
        f
    }
    fn add(&mut self, id: &str, class: &str, bytes: &[u8]) -> Value {
        let path = format!("{id}.txt");
        fs::write(self.directory.path().join(&path), bytes).unwrap();
        let reference = json!({"id":id,"sha256":codec::bytes_hash(bytes)});
        let source = json!({"source_ref":reference,"root_index":0,"path":path,"bytes":bytes.len(),
            "classification":class,"applicability_ref":{"id":"applicability","sha256":"a".repeat(64)},
            "access":"allowed","state":"current","audiences":["compose","contribute","investigate","orchestrate","verify"]});
        let sources = self.authority.0["sources"].as_array_mut().unwrap();
        sources.push(source);
        sources.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        if let Some(kind) = requirement_kind(class) {
            let a = self.authority.0["requirements"][kind]
                .as_array_mut()
                .unwrap();
            a.push(reference.clone());
            a.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        }
        self.select_all();
        reference
    }
    fn select_all(&mut self) {
        self.request["selections"] = Value::Array(self.authority.0["sources"].as_array().unwrap().iter()
            .map(|s| json!({"source_ref":s["source_ref"],"ranges":[{"start":0,"end":s["bytes"]}]})).collect());
    }
    fn source(&mut self, id: &str) -> &mut Value {
        self.authority.0["sources"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|s| s["source_ref"]["id"] == id)
            .unwrap()
    }
    fn run(&self) -> Value {
        resolve(&serde_json::to_vec(&self.request).unwrap(), &self.authority)
    }
    fn blocked(&self, code: &str) {
        let report = self.run();
        assert_eq!(report["readiness"], "blocked", "{report}");
        assert!(report["packet"].is_null());
        assert_eq!(report["diagnostics"], json!([{"code":code}]));
        assert_eq!(report["execution_authorized"], false);
    }
    fn verifier(&mut self) {
        self.request["purpose"] = json!("verify");
        let candidate = self.add("candidate", "candidate", b"Exact candidate version.\n");
        self.add(
            "diff-risk",
            "dependency",
            b"Cited diff and risk baseline.\n",
        );
        self.add(
            "independent",
            "evidence",
            b"Independently inspectable check evidence.\n",
        );
        self.authority.0["candidate_ref"] = candidate;
        self.authority.0["independence"] =
            json!({"fresh_context":true,"producer_attempt_ids":["producer-1"]});
    }
}

#[test]
fn deterministic_exact_bytes_hashes_and_no_effects() {
    let f = Fixture::new();
    let before: Vec<_> = fs::read_dir(f.directory.path())
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (p.clone(), fs::read(&p).unwrap())
        })
        .collect();
    let one = f.run();
    assert_eq!(one["readiness"], "structurally_ready", "{one}");
    assert_eq!(one, f.run());
    let p = &one["packet"];
    let context = p["context_utf8"].as_str().unwrap();
    assert_eq!(p["context_sha256"], codec::bytes_hash(context.as_bytes()));
    let parsed = codec::decode(context.as_bytes()).unwrap();
    assert_eq!(context.as_bytes(), codec::canonical(&parsed).unwrap());
    assert_eq!(
        p["inputs_sha256"],
        codec::structured_hash("inputs", &p["inputs"]).unwrap()
    );
    assert_eq!(p["manifest"].as_array().unwrap().len(), 3);
    for (path, bytes) in before {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(fs::read_dir(f.directory.path()).unwrap().count(), 3);
    assert_eq!(one["execution_authorized"], false);
    assert_eq!(one["native_qualification"], "unestablished");
}

#[test]
fn shared_hash_vectors_unchanged() {
    let bytes = include_bytes!("../coordination/pilot-contract-v1-vectors.json");
    assert_eq!(
        codec::bytes_hash(bytes),
        "e009ffd209bdeebe6111f47e16f0e18903d8a582c448fd3c93b54ee9cac80e7e"
    );
    let vectors: Value = serde_json::from_slice(bytes).unwrap();
    for row in vectors["positive"].as_array().unwrap() {
        let value = codec::decode(row["input_utf8"].as_str().unwrap().as_bytes()).unwrap();
        assert_eq!(
            codec::structured_hash(row["kind"].as_str().unwrap(), &value).unwrap(),
            row["sha256"]
        );
    }
    for row in vectors["reject"].as_array().unwrap() {
        assert!(codec::decode(row["input_utf8"].as_str().unwrap().as_bytes()).is_err());
    }
}

#[test]
fn closed_request_and_nested_schemas() {
    let mut f = Fixture::new();
    f.request["grant"] = json!(true);
    f.blocked("context_packets_closed_schema");
    f.request.as_object_mut().unwrap().remove("grant");
    f.request["caller"]["accepted"] = json!(true);
    f.blocked("coordination_closed_schema");
    f.request["caller"]
        .as_object_mut()
        .unwrap()
        .remove("accepted");
    f.request["selections"][0]["ranges"][0]["extra"] = json!(0);
    f.blocked("context_packets_closed_schema");
}

#[test]
fn duplicate_missing_version_and_profile_rejections() {
    let f = Fixture::new();
    let raw = serde_json::to_string(&f.request).unwrap();
    let duplicate = raw.replacen('{', "{\"contract\":\"duplicate\",", 1);
    assert_eq!(
        resolve(duplicate.as_bytes(), &f.authority)["readiness"],
        "blocked"
    );
    for bad in [
        "{} {}",
        "{\"a\":-0}",
        "{\"a\":1e0}",
        "{\"a\":9007199254740992}",
    ] {
        assert!(resolve(bad.as_bytes(), &f.authority)["packet"].is_null());
    }
    let mut request = f.request.clone();
    request["contract"] = json!("coven.context-packets.v2");
    assert_eq!(
        resolve(&serde_json::to_vec(&request).unwrap(), &f.authority)["diagnostics"][0]["code"],
        "context_packets_contract"
    );
    request.as_object_mut().unwrap().remove("contract");
    assert_eq!(
        resolve(&serde_json::to_vec(&request).unwrap(), &f.authority)["diagnostics"][0]["code"],
        "context_packets_closed_schema"
    );
}

#[test]
fn closed_catalog_and_nested_schemas() {
    for location in [
        "root",
        "source",
        "requirements",
        "ref",
        "independence",
        "exclusion",
    ] {
        let mut f = Fixture::new();
        match location {
            "root" => f.authority.0["extra"] = json!(false),
            "source" => f.source("rules")["extra"] = json!(false),
            "requirements" => f.authority.0["requirements"]["extra"] = json!([]),
            "ref" => f.source("rules")["source_ref"]["extra"] = json!(false),
            "independence" => {
                f.authority.0["independence"] =
                    json!({"fresh_context":true,"producer_attempt_ids":["p"],"extra":false})
            }
            _ => {
                f.authority.0["exclusions"] = json!([{"source_ref":{"id":"excluded","sha256":"a".repeat(64)},"reason":"not required","extra":false}])
            }
        }
        f.blocked("context_packets_closed_schema");
    }
}

#[test]
fn missing_or_sliced_mandatory_instructions_block() {
    let mut f = Fixture::new();
    f.request["selections"].as_array_mut().unwrap().remove(1);
    f.blocked("context_packets_missing_required_source");
    f.select_all();
    f.request["selections"][1]["ranges"][0]["start"] = json!(1);
    f.blocked("context_packets_required_source_sliced");
    f.select_all();
    f.authority.0["requirements"]["rules"] = json!([]);
    f.blocked("context_packets_incomplete_mandatory_set");
}

#[test]
fn catalog_cannot_omit_additional_applicable_rule() {
    let mut f = Fixture::new();
    f.add("other-rule", "rule", b"Another applicable rule.");
    f.authority.0["requirements"]["rules"] = json!([f.source("rules")["source_ref"].clone()]);
    f.request["selections"]
        .as_array_mut()
        .unwrap()
        .retain(|s| s["source_ref"]["id"] != "other-rule");
    f.blocked("context_packets_incomplete_mandatory_set");
}

#[test]
fn stale_hash_dependency_candidate_and_assignment_fail() {
    for name in ["rules", "diff-risk", "candidate"] {
        let mut f = Fixture::new();
        f.verifier();
        fs::write(f.directory.path().join(format!("{name}.txt")), b"changed").unwrap();
        f.blocked("context_packets_source_drift");
    }
    let mut f = Fixture::new();
    f.request["assignment_revision"] = json!(2);
    f.blocked("context_packets_assignment_drift");
    f.request["assignment_revision"] = json!(1);
    f.request["selections"][0]["source_ref"]["sha256"] = json!("0".repeat(64));
    f.blocked("context_packets_unknown_or_stale_ref");
}

#[test]
fn unavailable_states_and_applicability_fail_closed() {
    for state in ["stale", "superseded", "unknown"] {
        let mut f = Fixture::new();
        f.source("rules")["state"] = json!(state);
        f.blocked("context_packets_source_stale_or_unknown");
    }
    for access in ["denied", "unknown"] {
        let mut f = Fixture::new();
        f.source("contract")["access"] = json!(access);
        f.blocked("context_packets_source_denied_or_unknown");
    }
    let mut f = Fixture::new();
    f.source("rules")["applicability_ref"] = Value::Null;
    f.blocked("context_packets_missing_applicability");
}

#[test]
fn roles_are_deterministic_isolated_and_not_grants() {
    let mut f = Fixture::new();
    let contribute = f.run()["packet"]["context_sha256"].clone();
    for role in ["investigate", "orchestrate"] {
        f.request["purpose"] = json!(role);
        let report = f.run();
        assert_eq!(report["readiness"], "structurally_ready");
        assert_ne!(report["packet"]["context_sha256"], contribute);
        assert_eq!(report["execution_authorized"], false);
    }
    f.request["purpose"] = json!("contribute");
    f.add("foreign", "background", b"FOREIGN ROLE BODY");
    f.source("foreign")["audiences"] = json!(["compose"]);
    f.blocked("context_packets_role_isolation");
    f.request["selections"]
        .as_array_mut()
        .unwrap()
        .retain(|s| s["source_ref"]["id"] != "foreign");
    assert!(
        !f.run()["packet"]["context_utf8"]
            .as_str()
            .unwrap()
            .contains("FOREIGN ROLE BODY")
    );
    f.request["requested_actions"] = json!(["shell"]);
    f.blocked("context_packets_enum");
    f.request["requested_actions"] = json!(["search_files"]);
    f.authority.0["action_ceiling"] = json!(["read_file"]);
    f.blocked("context_packets_action_ceiling");
}

#[test]
fn verifier_requires_exact_candidate_independent_evidence_and_separation() {
    let mut f = Fixture::new();
    f.verifier();
    assert_eq!(f.run()["readiness"], "structurally_ready");
    f.authority.0["independence"]["producer_attempt_ids"] = json!(["attempt-1"]);
    f.blocked("context_packets_verifier_separation");
    f.authority.0["independence"]["producer_attempt_ids"] = json!(["producer-1"]);
    f.authority.0["candidate_ref"] = Value::Null;
    f.blocked("context_packets_verifier_inputs");
}

#[test]
fn verifier_cannot_use_missing_evidence_or_candidate_copy() {
    let mut fresh = Fixture::new();
    fresh.verifier();
    fresh.authority.0["requirements"]["evidence"] = json!([]);
    fresh.request["selections"]
        .as_array_mut()
        .unwrap()
        .retain(|s| s["source_ref"]["id"] != "independent");
    fresh.blocked("context_packets_verifier_inputs");
    let mut fresh = Fixture::new();
    fresh.verifier();
    let bytes = fs::read(fresh.directory.path().join("candidate.txt")).unwrap();
    fs::write(fresh.directory.path().join("independent.txt"), &bytes).unwrap();
    let hash = codec::bytes_hash(&bytes);
    let r = json!({"id":"independent","sha256":hash});
    fresh.source("independent")["source_ref"] = r.clone();
    fresh.source("independent")["bytes"] = json!(bytes.len());
    fresh.authority.0["requirements"]["evidence"] = json!([r]);
    fresh.select_all();
    fresh.blocked("context_packets_verifier_evidence");
}

#[test]
fn composer_retains_frozen_contributions_and_exclusions() {
    let mut f = Fixture::new();
    f.request["purpose"] = json!("compose");
    f.blocked("context_packets_composer_inputs");
    let reference = f.add(
        "contributor",
        "contribution",
        b"Frozen contributor evidence.",
    );
    f.authority.0["contributor_refs"] = json!([reference]);
    f.authority.0["exclusions"] = json!([{"source_ref":{"id":"failed-input","sha256":"b".repeat(64)},"reason":"Explicit controller exclusion; unchanged criteria remain."}]);
    let report = f.run();
    assert_eq!(report["readiness"], "structurally_ready", "{report}");
    assert_eq!(report["packet"]["exclusions"], f.authority.0["exclusions"]);
    f.request["selections"]
        .as_array_mut()
        .unwrap()
        .retain(|s| s["source_ref"]["id"] != "contributor");
    f.blocked("context_packets_missing_required_source");
    f.select_all();
    f.authority.0["contributor_refs"][0]["sha256"] = json!("0".repeat(64));
    f.blocked("context_packets_unknown_or_stale_ref");
}

fn composer_with_two_catalog_contributions() -> Fixture {
    let mut f = Fixture::new();
    f.request["purpose"] = json!("compose");
    let a = f.add(
        "contributor-a",
        "contribution",
        b"A: required frozen contribution.\n",
    );
    f.add(
        "contributor-b",
        "contribution",
        b"B: findings and unresolved risks.\n",
    );
    f.source("contributor-a")["audiences"] = json!(["compose"]);
    f.source("contributor-b")["audiences"] = json!(["compose"]);
    f.authority.0["contributor_refs"] = json!([a]);
    f
}

#[test]
fn composer_rejects_unfrozen_contribution_whole_or_sliced_without_packet() {
    for sliced in [false, true] {
        let mut f = composer_with_two_catalog_contributions();
        if sliced {
            let selection = f.request["selections"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|s| s["source_ref"]["id"] == "contributor-b")
                .unwrap();
            selection["ranges"] = json!([{"start":0,"end":10}]);
        }
        let request_before = f.request.clone();
        let catalog_before = f.authority.0.clone();
        let b_path = f.directory.path().join("contributor-b.txt");
        let b_before = fs::read(&b_path).unwrap();
        f.blocked("context_packets_unfrozen_contribution");
        assert_eq!(f.request, request_before);
        assert_eq!(f.authority.0, catalog_before);
        assert_eq!(fs::read(&b_path).unwrap(), b_before);
        assert_eq!(fs::read_dir(f.directory.path()).unwrap().count(), 5);
    }
}

#[test]
fn composer_unselected_unfrozen_catalog_contribution_is_harmless() {
    let mut f = composer_with_two_catalog_contributions();
    f.request["selections"]
        .as_array_mut()
        .unwrap()
        .retain(|s| s["source_ref"]["id"] != "contributor-b");
    let report = f.run();
    assert_eq!(report["readiness"], "structurally_ready", "{report}");
    let packet = &report["packet"];
    assert_eq!(
        packet["contributor_refs"],
        f.authority.0["contributor_refs"]
    );
    assert!(
        !packet["context_utf8"]
            .as_str()
            .unwrap()
            .contains("contributor-b")
    );
    assert!(
        !packet["context_utf8"]
            .as_str()
            .unwrap()
            .contains("B: findings")
    );
    assert_eq!(packet["inputs"]["files"].as_array().unwrap().len(), 4);
    assert_eq!(report["execution_authorized"], false);
}

#[test]
fn composer_explicitly_freezing_both_requires_both_selected_whole() {
    let mut f = composer_with_two_catalog_contributions();
    let b = f.source("contributor-b")["source_ref"].clone();
    f.authority.0["contributor_refs"]
        .as_array_mut()
        .unwrap()
        .push(b);
    let report = f.run();
    assert_eq!(report["readiness"], "structurally_ready", "{report}");
    assert_eq!(
        report["packet"]["contributor_refs"],
        f.authority.0["contributor_refs"]
    );
    assert_eq!(
        report["packet"]["inputs"]["files"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    for id in ["contributor-a", "contributor-b"] {
        f.select_all();
        f.request["selections"]
            .as_array_mut()
            .unwrap()
            .retain(|s| s["source_ref"]["id"] != id);
        f.blocked("context_packets_missing_required_source");
        f.select_all();
        let selection = f.request["selections"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|s| s["source_ref"]["id"] == id)
            .unwrap();
        selection["ranges"] = json!([{"start":0,"end":10}]);
        f.blocked("context_packets_required_source_sliced");
    }
    f.select_all();
    assert_eq!(f.run()["readiness"], "structurally_ready");
}

#[test]
fn exclusions_cannot_hide_required_sources_or_permit_reads() {
    let mut f = Fixture::new();
    let r = f.source("rules")["source_ref"].clone();
    f.authority.0["exclusions"] =
        json!([{"source_ref":r,"reason":"not authorized to remove instructions"}]);
    f.blocked("context_packets_excluded_requirement");
    f.authority.0["exclusions"] = json!([]);
    let r = f.add("background", "background", b"excluded");
    f.authority.0["exclusions"] = json!([{"source_ref":r,"reason":"outside scope"}]);
    f.blocked("context_packets_excluded_source");
}

#[test]
fn duplicate_reversed_unknown_and_alias_selection_rejections() {
    let mut f = Fixture::new();
    let s = f.request["selections"][0].clone();
    f.request["selections"].as_array_mut().unwrap().insert(0, s);
    f.blocked("context_packets_selection_order");
    f.select_all();
    f.request["selections"].as_array_mut().unwrap().reverse();
    f.blocked("context_packets_selection_order");
    f.select_all();
    f.request["selections"][0]["source_ref"]["id"] = json!("unknown");
    f.blocked("context_packets_unknown_or_stale_ref");
    for path in [
        "/absolute",
        "../escape",
        "./alias",
        "a//b",
        "a/../b",
        "a\\b",
        "a/",
        "a\u{85}b",
    ] {
        let mut f = Fixture::new();
        f.source("rules")["path"] = json!(path);
        f.blocked("context_packets_path");
    }
}

#[test]
fn ranges_preserve_exact_utf8_bytes_and_reject_overlap_or_truncation() {
    let mut f = Fixture::new();
    f.add("unicode", "background", "αβ\r\n".as_bytes());
    let last = f.request["selections"].as_array().unwrap().len() - 1;
    f.request["selections"][last]["ranges"] = json!([{"start":2,"end":4}]);
    let r = f.run();
    assert_eq!(r["readiness"], "structurally_ready");
    let c: Value = serde_json::from_str(r["packet"]["context_utf8"].as_str().unwrap()).unwrap();
    assert_eq!(c["sources"][last]["ranges"][0]["utf8"], "β");
    assert_eq!(
        c["sources"][last]["ranges"][0]["sha256"],
        codec::bytes_hash("β".as_bytes())
    );
    assert_eq!(r["packet"]["inputs"]["files"][last]["bytes"], 6);
    f.request["selections"][last]["ranges"] = json!([{"start":1,"end":4}]);
    f.blocked("context_packets_utf8_range");
    f.request["selections"][last]["ranges"] = json!([{"start":0,"end":4},{"start":2,"end":6}]);
    f.blocked("context_packets_range");
    f.request["selections"][last]["ranges"] = json!([{"start":0,"end":7}]);
    f.blocked("context_packets_range");
}

#[test]
fn empty_optional_source_is_exact_not_silently_dropped() {
    let mut f = Fixture::new();
    f.add("zero", "background", b"");
    assert_eq!(f.run()["readiness"], "structurally_ready");
}

#[cfg(unix)]
#[test]
fn nofollow_leaf_ancestor_root_hardlink_fifo_and_missing_sources() {
    use std::os::unix::fs::symlink;
    for mode in [
        "leaf",
        "ancestor",
        "root",
        "hardlink",
        "fifo",
        "directory",
        "missing",
    ] {
        let mut f = Fixture::new();
        let target = f.directory.path().join("rules.txt");
        match mode {
            "leaf" => {
                fs::remove_file(&target).unwrap();
                symlink("contract.txt", &target).unwrap();
            }
            "ancestor" => {
                fs::create_dir(f.directory.path().join("real")).unwrap();
                fs::rename(&target, f.directory.path().join("real/rules.txt")).unwrap();
                symlink("real", f.directory.path().join("alias")).unwrap();
                f.source("rules")["path"] = json!("alias/rules.txt");
            }
            "root" => {
                symlink(f.directory.path(), f.directory.path().join("alias")).unwrap();
                f.authority.0["roots"] =
                    json!([f.directory.path().join("alias").to_str().unwrap()]);
            }
            "hardlink" => {
                fs::hard_link(&target, f.directory.path().join("duplicate")).unwrap();
            }
            "fifo" => {
                fs::remove_file(&target).unwrap();
                let path = std::ffi::CString::new(target.to_str().unwrap()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }
            "directory" => {
                fs::remove_file(&target).unwrap();
                fs::create_dir(&target).unwrap();
            }
            _ => {
                fs::remove_file(&target).unwrap();
            }
        }
        if mode == "ancestor" {
            // Preserve mandated manifest ordering after path change.
            f.authority.0["sources"]
                .as_array_mut()
                .unwrap()
                .sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
            f.select_all();
        }
        let expected = if ["hardlink", "fifo", "directory"].contains(&mode) {
            "context_packets_nonregular_or_hardlink"
        } else {
            "context_packets_source_unavailable_or_link"
        };
        f.blocked(expected);
    }
}

#[test]
fn limits_reject_not_truncate() {
    let mut f = Fixture::new();
    f.add("large", "background", &vec![b'x'; 65536]);
    f.blocked("context_packets_context_limit");
    let mut f = Fixture::new();
    f.source("rules")["bytes"] = json!(1_048_577);
    f.blocked("coordination_file_limit");
    let mut f = Fixture::new();
    for n in 0..9 {
        f.add(&format!("big{n}"), "background", b"x");
        f.source(&format!("big{n}"))["bytes"] = json!(1_048_576);
    }
    f.blocked("coordination_source_limit");
    let f = Fixture::new();
    assert_eq!(
        resolve(&vec![b' '; 1_048_577], &f.authority)["diagnostics"][0]["code"],
        "coordination_size_limit"
    );
    let mut f = Fixture::new();
    f.request["selections"] = Value::Array(vec![f.request["selections"][0].clone(); 257]);
    f.blocked("context_packets_files_limit");
}

#[test]
fn drift_between_initial_read_and_final_publication_blocks() {
    let f = Fixture::new();
    let raw = serde_json::to_vec(&f.request).unwrap();
    let result = build_with_recheck(&raw, &f.authority, || {
        fs::write(
            f.directory.path().join("ticket.txt"),
            b"Changed during resolve.",
        )?;
        Ok(())
    });
    assert_eq!(
        result.unwrap_err().code(),
        "context_packets_source_changed_during_resolve"
    );
}

#[test]
fn root_replacement_between_reads_blocks() {
    let f = Fixture::new();
    let selected_root = f.directory.path().join("selected");
    fs::create_dir(&selected_root).unwrap();
    let mut catalog = f.authority.0.clone();
    for source in catalog["sources"].as_array().unwrap() {
        let path = source["path"].as_str().unwrap();
        fs::copy(f.directory.path().join(path), selected_root.join(path)).unwrap();
    }
    catalog["roots"] = json!([selected_root.to_str().unwrap()]);
    let authority = Authority(catalog);
    let raw = serde_json::to_vec(&f.request).unwrap();
    let result = build_with_recheck(&raw, &authority, || {
        fs::rename(&selected_root, f.directory.path().join("old"))?;
        fs::create_dir(&selected_root)?;
        for source in authority.0["sources"].as_array().unwrap() {
            let path = source["path"].as_str().unwrap();
            fs::copy(
                f.directory.path().join("old").join(path),
                selected_root.join(path),
            )?;
        }
        Ok(())
    });
    assert_eq!(
        result.unwrap_err().code(),
        "context_packets_source_changed_during_resolve"
    );
}

#[test]
fn bounded_command_adapter_is_read_only_and_no_default_authority() {
    let f = Fixture::new();
    let request = serde_json::to_vec(&f.request).unwrap();
    fs::write(f.directory.path().join("request.json"), &request).unwrap();
    let args = vec![
        "resolve".into(),
        "--request-root".into(),
        f.directory.path().to_str().unwrap().into(),
        "--request-path".into(),
        "request.json".into(),
    ];
    let (report, status) = command(&args, &f.authority).unwrap();
    assert_eq!(status, 0);
    assert_eq!(report["execution_authorized"], false);
    assert_eq!(
        fs::read(f.directory.path().join("request.json")).unwrap(),
        request
    );
    assert_eq!(fs::read_dir(f.directory.path()).unwrap().count(), 4);
    assert!(command(&[], &f.authority).is_err());
    fs::write(f.directory.path().join("request.json"), b"{}").unwrap();
    assert_eq!(command(&args, &f.authority).unwrap().1, 1);
}

#[test]
fn changed_control_snapshot_or_unavailable_authority_cannot_publish() {
    use std::cell::Cell;
    struct Drifting {
        catalog: Value,
        reads: Cell<u8>,
    }
    impl SelectionAuthority for Drifting {
        fn select(&self, _: &Value, _: u64) -> Result<Value> {
            let mut current = self.catalog.clone();
            if self.reads.get() > 0 {
                current["assignment_revision"] = json!(2);
            }
            self.reads.set(self.reads.get() + 1);
            Ok(current)
        }
    }
    struct Unavailable;
    impl SelectionAuthority for Unavailable {
        fn select(&self, _: &Value, _: u64) -> Result<Value> {
            Err(crate::Error("context_packets_control_unavailable"))
        }
    }
    let f = Fixture::new();
    let raw = serde_json::to_vec(&f.request).unwrap();
    let drifting = Drifting {
        catalog: f.authority.0.clone(),
        reads: Cell::new(0),
    };
    assert_eq!(
        resolve(&raw, &drifting)["diagnostics"][0]["code"],
        "context_packets_catalog_changed_during_resolve"
    );
    assert_eq!(
        resolve(&raw, &Unavailable)["diagnostics"][0]["code"],
        "context_packets_control_unavailable"
    );
}

#[test]
fn missing_file_no_effects_and_catalog_order_class_limits() {
    let f = Fixture::new();
    fs::remove_file(f.directory.path().join("rules.txt")).unwrap();
    let mut before: Vec<_> = fs::read_dir(f.directory.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    f.blocked("context_packets_source_unavailable_or_link");
    let mut after: Vec<_> = fs::read_dir(f.directory.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    before.sort();
    after.sort();
    assert_eq!(before, after);
    for mutation in ["order", "duplicate", "class", "roots", "ranges", "depth"] {
        let mut f = Fixture::new();
        match mutation {
            "order" => {
                f.authority.0["sources"].as_array_mut().unwrap().reverse();
                f.blocked("coordination_manifest_order");
            }
            "duplicate" => {
                let s = f.authority.0["sources"][0].clone();
                f.authority.0["sources"].as_array_mut().unwrap().push(s);
                f.blocked("context_packets_duplicate_source_id");
            }
            "class" => {
                f.source("rules")["classification"] = json!("transcript");
                f.blocked("context_packets_enum");
            }
            "roots" => {
                f.authority.0["roots"] = json!(["/"]);
                f.blocked("coordination_invalid_root");
            }
            "ranges" => {
                f.request["selections"][0]["ranges"] =
                    Value::Array(vec![json!({"start":0,"end":1}); 257]);
                f.blocked("context_packets_range_limit");
            }
            _ => {
                let mut nested = json!(null);
                for _ in 0..17 {
                    nested = json!([nested]);
                }
                f.request["extra"] = nested;
                f.blocked("json_nesting_limit");
            }
        }
    }
}

#[test]
fn selected_link_text_is_data_not_recursive_expansion() {
    let mut f = Fixture::new();
    f.add(
        "linked",
        "background",
        b"[unselected](not-selected-secret.txt)\n",
    );
    // Even a missing linked target is not resolved. No discovery API is involved.
    let report = f.run();
    assert_eq!(report["readiness"], "structurally_ready");
    assert_eq!(
        report["packet"]["inputs"]["files"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(fs::read_dir(f.directory.path()).unwrap().count(), 4);
}
