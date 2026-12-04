use super::{trust::*, *};
use crate::{
    coordination::{codec, wire},
    native_delivery::wire::{ExactRef, Workspace},
};
use serde_json::json;
use std::{
    fs::{self, File},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../coordination/pilot-contract-v1-vectors.json"
    ))
    .unwrap()
}
fn r(id: &str) -> ExactRef {
    ExactRef {
        id: id.into(),
        sha256: codec::bytes_hash(id.as_bytes()),
    }
}
fn proof(kind: &str, chain: &Value) -> ProofSelector {
    let v = if kind == "receipt" {
        json!({"kind":kind,"request":chain["admit_request"]})
    } else {
        json!({"kind":kind,"selector":{"contract":codec::CONTRACT,"caller":chain["reserve_request"]["caller"],"reservation_ref":chain["reservation_ref"]}})
    };
    ProofSelector::decode(&codec::canonical(&v).unwrap()).unwrap()
}

struct Host {
    approved: Arc<AtomicBool>,
    native: bool,
}
impl ProfileHost for Host {
    fn approve_components(
        &self,
        _: &ProfileData,
        _: &StoreBinding,
        _: &SelectedExecutable,
        _: &SelectedExecutable,
    ) -> Result<()> {
        require(
            self.approved.load(Ordering::SeqCst),
            "test_conformance_revoked",
        )
    }
    fn approve_native_components(&self, _: &ProfileData) -> Result<()> {
        require(self.native, "native_profile_conformance_absent")
    }
}

struct Fake {
    chain: Value,
    body: Vec<u8>,
    unavailable: bool,
    binding: StoreBinding,
    tamper: &'static str,
    reads: Vec<ReadOperation>,
    sealed: bool,
    revoke_after_result_read: Option<Arc<AtomicBool>>,
}
struct Reader(Arc<Mutex<Fake>>);
impl SelectedRead for Reader {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }
    fn check_binding(&self, _: &File, expected: &StoreBinding) -> Result<()> {
        let s = self.0.lock().unwrap();
        require(!s.unavailable, "test_authority_unavailable")?;
        require(s.binding == *expected, "test_foreign_binding")
    }
    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> Result<Vec<u8>> {
        let mut s = self.0.lock().unwrap();
        s.reads.push(operation);
        let selector = codec::decode(request)?;
        let c = &s.chain;
        let observation = c["lookup_completed"]["current"].clone();
        let mut response = match operation {
            ReadOperation::Lookup => {
                let name = match selector["target_operation"].as_str().unwrap() {
                    "reserve" => "reserve_receipt",
                    "admit" => "admit_receipt",
                    _ => "cancel_receipt",
                };
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found",
                    "receipt_ref":wire::receipt_ref(&c[name])?,"receipt":c[name],
                    "current":if c[name]["outcome"] == "rejected" && c[name]["facts"]["reservation_ref"].is_null() { Value::Null } else { observation }})
            }
            ReadOperation::Inspect => {
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found","observation":observation})
            }
            ReadOperation::Result if !s.sealed => {
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"not_available",
                "observation":observation,"seal_ref":null,"seal":null})
            }
            ReadOperation::Result => {
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"available",
                "observation":observation,"seal_ref":wire::seal_ref(&c["result_seal"])?,"seal":c["result_seal"]})
            }
            ReadOperation::ResultRead => {
                // A controlled stand-in for the native ownership/transcript verifier.
                // It never exposes transcript bodies. Corruption refuses before bytes.
                require(
                    !matches!(s.tamper, "owner" | "transcript"),
                    "test_artifact_corrupt",
                )?;
                require(
                    selector["seal_ref"] == wire::seal_ref(&c["result_seal"])?
                        && selector["artifact_ref"]["id"] == c["result_seal"]["result"]["id"],
                    "test_foreign_artifact",
                )?;
                let start = selector["offset"].as_u64().unwrap() as usize;
                let end = (start + 16384).min(s.body.len());
                json!({"contract":RESULT_READ,"selector":selector,"outcome":"available","total_bytes":s.body.len(),
                    "bytes":s.body[start..end],"next_offset":end,"complete":end == s.body.len()})
            }
        };
        match s.tamper {
            "selector" => response["selector"]["caller"]["attempt_id"] = "foreign".into(),
            "raw" if operation == ReadOperation::ResultRead => response["bytes"][0] = 0.into(),
            "offset" if operation == ReadOperation::ResultRead => {
                response["next_offset"] = 0.into()
            }
            "octet" if operation == ReadOperation::ResultRead => response["bytes"][0] = 256.into(),
            "extra" if operation == ReadOperation::ResultRead => {
                response["transcript"] = "do not export".into()
            }
            "not_available" if operation == ReadOperation::ResultRead => {
                response["outcome"] = "not_available".into()
            }
            "short" if operation == ReadOperation::ResultRead => {
                response["bytes"] = json!([247]);
                response["next_offset"] = (selector["offset"].as_u64().unwrap() + 1).into();
                response["complete"] = false.into();
            }
            "receipt" if operation == ReadOperation::Lookup => {
                response["receipt"]["request_sha256"] = "0".repeat(64).into()
            }
            _ => {}
        }
        let raw = codec::canonical(&response)?;
        if operation == ReadOperation::ResultRead {
            if let Some(approved) = s.revoke_after_result_read.take() {
                approved.store(false, Ordering::SeqCst);
            }
        }
        Ok(raw)
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    profile: NativeProfile,
    state: Arc<Mutex<Fake>>,
    approved: Arc<AtomicBool>,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store");
        fs::create_dir(&store_path).unwrap();
        let root = File::open(&store_path).unwrap();
        let store = StoreBinding {
            store_ref: r("selected-store"),
            authority_id: "fixture-authority".into(),
            workspace_binding: Workspace {
                workspace_id: "workspace".into(),
                epoch_id: "epoch".into(),
            },
            root_identity: identity(&root).unwrap(),
        };
        let executables = ["coven", "djinn"].map(|name| {
            let path = dir.path().join(name);
            fs::write(&path, name.as_bytes()).unwrap();
            let file = File::open(path).unwrap();
            SelectedExecutable {
                identity: identity(&file).unwrap(),
                file,
                source_ref: r(&format!("{name}-inventory")),
                build_ref: r(name),
            }
        });
        let mut store_ref = r("store-binding");
        store_ref.sha256 =
            codec::bytes_hash(&codec::canonical(&serde_json::to_value(&store).unwrap()).unwrap());
        let data = ProfileData {
            mode: Mode::Controlled,
            contract_refs: vec![r("contract")],
            vector_refs: vec![r("vectors")],
            coven_source_ref: executables[0].source_ref.clone(),
            coven_build_ref: executables[0].build_ref.clone(),
            djinn_source_ref: executables[1].source_ref.clone(),
            djinn_build_ref: executables[1].build_ref.clone(),
            adapter_ref: r("controlled-adapter"),
            store_binding_ref: store_ref,
            conformance_ref: r("component-conformance"),
        };
        let v = vectors();
        let chain = &v["chain"];
        let attempt = AttemptSelection {
            reserve: chain["reserve_request"].clone(),
            admit: Some(chain["admit_request"].clone()),
            cancellations: vec![chain["cancel_request"].clone()],
            source_manifest_ref: Some(r("source-manifest")),
        };
        let state = Arc::new(Mutex::new(Fake {
            chain: chain.clone(),
            body: b"Fixture finding.\n".to_vec(),
            unavailable: false,
            binding: store.clone(),
            tamper: "",
            reads: vec![],
            sealed: true,
            revoke_after_result_read: None,
        }));
        let approved = Arc::new(AtomicBool::new(true));
        let profile = NativeProfile::provision(
            data,
            store,
            root,
            executables,
            Box::new(Reader(state.clone())),
            attempt,
            Box::new(Host {
                approved: approved.clone(),
                native: false,
            }),
        )
        .unwrap();
        Self {
            _dir: dir,
            profile,
            state,
            approved,
        }
    }
    fn verify(&self, kind: &str, at: u64) -> Result<VerifiedNativeEvidence> {
        let chain = self.state.lock().unwrap().chain.clone();
        NativeVerifier.verify(&self.profile, proof(kind, &chain), at)
    }
}

#[test]
fn controlled_receipt_observation_result_and_stable_reverification() {
    for kind in ["receipt", "observation", "result"] {
        let f = Fixture::new();
        let first = f.verify(kind, 2000).unwrap();
        assert_eq!(first.record()["origin"], "controlled_producer");
        assert_eq!(first.record()["verified_at_unix_ms"], 2000);
        assert_eq!(
            first.result_bytes(),
            if kind == "result" {
                Some(&b"Fixture finding.\n"[..])
            } else {
                None
            }
        );
        let second = NativeVerifier.reverify(&f.profile, &first, 3000).unwrap();
        assert_eq!(first.proof_key_ref(), second.proof_key_ref());
        assert_eq!(first.record()["verified_at_unix_ms"], 2000);
        assert_eq!(second.record()["verified_at_unix_ms"], 3000);
        assert!(
            !codec::canonical(first.record())
                .unwrap()
                .windows(11)
                .any(|w| w == b"\"event\":1,")
        );
        assert!(
            f.state
                .lock()
                .unwrap()
                .reads
                .contains(&ReadOperation::ResultRead)
        );
    }
}

#[test]
fn raw_multi_chunk_empty_and_non_utf8_results() {
    for body in [vec![], vec![0, 255, 10], vec![247; 32769], vec![1; 1048576]] {
        let f = Fixture::new();
        {
            let mut s = f.state.lock().unwrap();
            s.body = body.clone();
            s.chain["result_seal"]["result"]["bytes"] = body.len().into();
            s.chain["result_seal"]["result"]["sha256"] = codec::bytes_hash(&body).into();
            s.chain["lookup_completed"]["current"]["result_ref"] =
                wire::seal_ref(&s.chain["result_seal"]).unwrap();
        }
        let e = f.verify("result", 2000).unwrap();
        assert_eq!(e.result_bytes().unwrap(), body);
        let count = f
            .state
            .lock()
            .unwrap()
            .reads
            .iter()
            .filter(|op| **op == ReadOperation::ResultRead)
            .count();
        assert_eq!(count, body.len().div_ceil(16384).max(1));
    }
}

#[test]
fn tamper_foreign_unavailable_and_malformed_chunks_mint_no_proof() {
    for tamper in [
        "selector",
        "raw",
        "offset",
        "octet",
        "extra",
        "receipt",
        "owner",
        "transcript",
        "not_available",
    ] {
        let f = Fixture::new();
        f.state.lock().unwrap().tamper = tamper;
        assert!(f.verify("result", 2000).is_err(), "{tamper}");
        assert!(f.profile.history.lock().unwrap().receipts.is_empty());
    }
    let f = Fixture::new();
    f.state.lock().unwrap().unavailable = true;
    assert!(f.verify("receipt", 2000).is_err());
    assert!(f.state.lock().unwrap().reads.is_empty());
    let f = Fixture::new();
    f.state.lock().unwrap().binding.workspace_binding.epoch_id = "foreign-epoch".into();
    assert!(f.verify("result", 2000).is_err());
}

#[test]
fn exact_request_r_b_policy_provider_and_native_identity_bindings() {
    for change in ["nonce", "provider", "revision", "context", "caller"] {
        let f = Fixture::new();
        let mut chain = f.state.lock().unwrap().chain.clone();
        match change {
            "nonce" => chain["admit_request"]["request_id"] = "new-key".into(),
            "provider" => {
                chain["admit_request"]["payload"]["provider"]["model_id"] = "other-model".into()
            }
            "revision" => chain["admit_request"]["payload"]["assignment_revision"] = 2.into(),
            "caller" => chain["admit_request"]["caller"]["attempt_id"] = "foreign".into(),
            _ => {
                chain["admit_request"]["payload"]["context_utf8"] = "changed".into();
                chain["admit_request"]["payload"]["context_sha256"] =
                    codec::bytes_hash(b"changed").into();
            }
        }
        assert!(
            NativeVerifier
                .verify(&f.profile, proof("receipt", &chain), 2000)
                .is_err(),
            "{change}"
        );
        assert!(f.state.lock().unwrap().reads.is_empty());
    }
    for field in [
        "request_sha256",
        "policy_sha256",
        "context_sha256",
        "inputs_sha256",
        "native_session_id",
        "native_task_id",
        "execution_id",
    ] {
        let f = Fixture::new();
        let mut s = f.state.lock().unwrap();
        s.chain["result_seal"][field] = if field.ends_with("sha256") {
            "0".repeat(64).into()
        } else {
            "foreign".into()
        };
        s.chain["lookup_completed"]["current"]["result_ref"] =
            wire::seal_ref(&s.chain["result_seal"]).unwrap();
        drop(s);
        assert!(f.verify("result", 2000).is_err(), "{field}");
    }
    let f = Fixture::new();
    let mut s = f.state.lock().unwrap();
    s.chain["result_seal"]["request_sha256"] = s.chain["reserve_receipt"]["request_sha256"].clone();
    s.chain["lookup_completed"]["current"]["result_ref"] =
        wire::seal_ref(&s.chain["result_seal"]).unwrap();
    drop(s);
    assert!(f.verify("result", 2000).is_err());
}

#[test]
fn floors_terminal_immutability_and_failed_reads_preserve_prior_evidence() {
    let f = Fixture::new();
    let original = f.verify("result", 2000).unwrap();
    for change in ["revision", "time", "terminal", "same_revision"] {
        let saved = f.state.lock().unwrap().chain.clone();
        {
            let mut s = f.state.lock().unwrap();
            let o = &mut s.chain["lookup_completed"]["current"];
            match change {
                "revision" => o["authority_revision"] = 2.into(),
                "time" => o["observed_at_unix_ms"] = 1.into(),
                "terminal" => {
                    o["terminal_cause"] = "failed".into();
                    o["authority_revision"] = 6.into();
                }
                _ => o["cancellation_ref"] = Value::Null,
            }
        }
        assert!(f.verify("observation", 3000).is_err(), "{change}");
        f.state.lock().unwrap().chain = saved;
    }
    assert_eq!(
        NativeVerifier
            .reverify(&f.profile, &original, 4000)
            .unwrap()
            .proof_key_ref(),
        original.proof_key_ref()
    );
}

#[test]
fn executable_store_and_component_conformance_rechecked_without_native_promotion() {
    let f = Fixture::new();
    f.approved.store(false, Ordering::SeqCst);
    assert!(f.verify("result", 2000).is_err());
    assert!(f.state.lock().unwrap().reads.is_empty());
    let f = Fixture::new();
    fs::write(f._dir.path().join("djinn"), b"other").unwrap();
    assert!(f.verify("result", 2000).is_err());
    assert!(f.state.lock().unwrap().reads.is_empty());
    let mut f = Fixture::new();
    f.profile.data.mode = Mode::OperatorNative;
    assert_eq!(
        f.verify("result", 2000).err().unwrap().code(),
        "native_profile_producer_mode"
    );
    let h = Host {
        approved: Arc::new(AtomicBool::new(true)),
        native: false,
    };
    assert_eq!(
        h.approve_native_components(f.profile.data())
            .unwrap_err()
            .code(),
        "native_profile_conformance_absent"
    );
}

#[test]
fn conformance_revoked_during_successful_read_withholds_proof_and_preserves_history() {
    for kind in ["receipt", "observation", "result"] {
        for seeded in [false, true] {
            let f = Fixture::new();
            let original = seeded.then(|| f.verify(kind, 2000).unwrap());
            let history = f.profile.history.lock().unwrap().clone();
            {
                let mut s = f.state.lock().unwrap();
                s.reads.clear();
                s.revoke_after_result_read = Some(f.approved.clone());
            }
            assert_eq!(
                f.verify(kind, 3000).err().unwrap().code(),
                "test_conformance_revoked"
            );
            assert!(!f.approved.load(Ordering::SeqCst));
            assert_eq!(
                f.state.lock().unwrap().reads.last(),
                Some(&ReadOperation::ResultRead)
            );
            assert_eq!(
                *f.profile.history.lock().unwrap(),
                history,
                "{kind}/{seeded}"
            );
            // The identical response succeeds once conformance is restored: the
            // refusal came from the final profile check, not malformed read data.
            f.approved.store(true, Ordering::SeqCst);
            let restored = f.verify(kind, 4000).unwrap();
            if let Some(original) = original {
                assert_eq!(restored.proof_key_ref(), original.proof_key_ref());
            }
        }
    }
}

#[test]
fn selectors_are_closed_untrusted_data_not_proof() {
    for raw in [
        b"{\"kind\":\"result\",\"kind\":\"receipt\"}".as_slice(),
        b"{\"kind\":\"fixture\"}",
        b"{\"kind\":\"result\",\"selector\":{},\"native\":true}",
    ] {
        assert!(ProofSelector::decode(raw).is_err());
    }
    let f = Fixture::new();
    let mut chain = f.state.lock().unwrap().chain.clone();
    chain["reservation_ref"]["id"] = "foreign".into();
    assert!(
        NativeVerifier
            .verify(&f.profile, proof("result", &chain), 2000)
            .is_err()
    );
    assert!(f.state.lock().unwrap().reads.is_empty());
}

#[test]
fn pending_reservation_and_frozen_rejection_are_not_admission_or_result() {
    let mut f = Fixture::new();
    f.profile.attempt.admit = None;
    f.profile.attempt.cancellations.clear();
    f.profile.attempt.source_manifest_ref = None;
    {
        let mut s = f.state.lock().unwrap();
        s.sealed = false;
        let o = &mut s.chain["lookup_completed"]["current"];
        for k in [
            "admission_ref",
            "execution_id",
            "result_ref",
            "cancellation_ref",
            "terminal_cause",
        ] {
            o[k] = Value::Null;
        }
        o["state"] = "reserved".into();
        o["authority_revision"] = 1.into();
        o["local_termination"] = "not_observed".into();
    }
    let observed = f.verify("observation", 2000).unwrap();
    assert_eq!(
        observed.record()["observation"]["admission_ref"],
        Value::Null
    );
    assert_eq!(observed.record()["source_manifest_ref"], Value::Null);
    assert!(f.verify("result", 2000).is_err());

    let mut f = Fixture::new();
    f.profile.attempt.admit = None;
    f.profile.attempt.cancellations.clear();
    f.profile.attempt.source_manifest_ref = None;
    let chain = {
        let mut s = f.state.lock().unwrap();
        s.chain["reserve_receipt"]["outcome"] = "rejected".into();
        s.chain["reserve_receipt"]["reason"] = "capacity_limit".into();
        s.chain["reserve_receipt"]["facts"] =
            json!({"execution_authorized":false,"execution_id":null,"reservation_ref":null});
        s.chain.clone()
    };
    let selector = json!({"kind":"receipt","request":chain["reserve_request"]});
    let proof = ProofSelector::decode(&codec::canonical(&selector).unwrap()).unwrap();
    let rejected = NativeVerifier.verify(&f.profile, proof, 2000).unwrap();
    assert_eq!(rejected.record()["receipt"]["outcome"], "rejected");
    assert_eq!(rejected.record()["observation"], Value::Null);
    assert!(rejected.result_bytes().is_none());
    assert_eq!(f.state.lock().unwrap().reads, vec![ReadOperation::Lookup]);
}

#[test]
fn stable_keys_exclude_audit_time_but_not_material_observation_facts() {
    let f = Fixture::new();
    let receipt = f.verify("receipt", 2000).unwrap();
    let observation = f.verify("observation", 2000).unwrap();
    let result = f.verify("result", 2000).unwrap();
    {
        let mut s = f.state.lock().unwrap();
        s.chain["lookup_completed"]["current"]["observed_at_unix_ms"] = 2001.into();
    }
    for original in [&receipt, &observation, &result] {
        assert_eq!(
            NativeVerifier
                .reverify(&f.profile, original, 3000)
                .unwrap()
                .proof_key_ref(),
            original.proof_key_ref()
        );
    }
    {
        let mut s = f.state.lock().unwrap();
        s.chain["lookup_completed"]["current"]["authority_revision"] = 6.into();
    }
    assert_eq!(
        NativeVerifier
            .reverify(&f.profile, &observation, 3000)
            .err()
            .unwrap()
            .code(),
        "native_profile_proof_changed"
    );
    assert_eq!(
        NativeVerifier
            .reverify(&f.profile, &result, 3000)
            .unwrap()
            .proof_key_ref(),
        result.proof_key_ref()
    );
    assert_eq!(
        NativeVerifier
            .reverify(&f.profile, &receipt, 3000)
            .unwrap()
            .proof_key_ref(),
        receipt.proof_key_ref()
    );
}

#[test]
fn terminal_observation_before_seal_is_checked_in_both_orders() {
    for contradict in [false, true] {
        let f = Fixture::new();
        let original = f.state.lock().unwrap().chain.clone();
        {
            let mut s = f.state.lock().unwrap();
            s.sealed = false;
            let o = &mut s.chain["lookup_completed"]["current"];
            o["state"] = "terminated".into();
            o["result_ref"] = Value::Null;
            if contradict {
                o["terminal_cause"] = "failed".into();
            }
        }
        f.verify("observation", 2000).unwrap();
        {
            let mut s = f.state.lock().unwrap();
            s.sealed = true;
            s.chain = original;
            s.chain["lookup_completed"]["current"]["authority_revision"] = 6.into();
            s.chain["lookup_completed"]["current"]["observed_at_unix_ms"] = 1003.into();
        }
        assert_eq!(f.verify("result", 2000).is_err(), contradict);
    }
}

#[test]
fn keyed_rejection_floor_and_unselected_cancellation_fail_closed() {
    let mut f = Fixture::new();
    f.profile.attempt.cancellations.clear();
    assert_eq!(
        f.verify("result", 2000).err().unwrap().code(),
        "native_profile_unselected_cancellation"
    );
    for revision in [5, 6] {
        let f = Fixture::new();
        {
            let mut s = f.state.lock().unwrap();
            s.chain["cancel_receipt"]["outcome"] = "rejected".into();
            s.chain["cancel_receipt"]["reason"] = "already_terminal".into();
            s.chain["cancel_receipt"]["authority_revision"] = 6.into();
            s.chain["cancel_receipt"]["facts"] = json!({"execution_authorized":false,"execution_id":null,"reservation_ref":s.chain["reservation_ref"]});
            s.chain["lookup_completed"]["current"]["cancellation_ref"] = Value::Null;
            s.chain["lookup_completed"]["current"]["authority_revision"] = revision.into();
        }
        assert_eq!(f.verify("result", 2000).is_ok(), revision == 6);
    }
}

#[test]
fn short_progress_is_bounded_and_no_read_mutates_selected_files() {
    let f = Fixture::new();
    let before: Vec<_> = fs::read_dir(f._dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    f.verify("result", 2000).unwrap();
    let after: Vec<_> = fs::read_dir(f._dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before, after);
    assert_eq!(fs::read(f._dir.path().join("coven")).unwrap(), b"coven");
    assert_eq!(
        fs::read_dir(f._dir.path().join("store")).unwrap().count(),
        0
    );
    {
        let mut s = f.state.lock().unwrap();
        s.tamper = "short";
        s.body = vec![247; 32769];
        s.chain["result_seal"]["result"]["bytes"] = s.body.len().into();
        s.chain["result_seal"]["result"]["sha256"] = codec::bytes_hash(&s.body).into();
        s.chain["lookup_completed"]["current"]["result_ref"] =
            wire::seal_ref(&s.chain["result_seal"]).unwrap();
    }
    // A fresh capability's floors are empty; the selected read budget, not an old
    // seal mismatch, must stop this producer after exactly 64 one-byte chunks.
    *f.profile.history.lock().unwrap() = verifier::History::default();
    let prior = f.state.lock().unwrap().reads.len();
    assert_eq!(
        f.verify("result", 2000).err().unwrap().code(),
        "native_profile_result_read_budget"
    );
    let s = f.state.lock().unwrap();
    assert_eq!(
        s.reads[prior..]
            .iter()
            .filter(|op| **op == ReadOperation::ResultRead)
            .count(),
        64
    );
}

#[test]
fn terminal_successors_preserve_state_and_floors_on_refusal() {
    for (prior, next, allowed) in [
        ("result_available", "failed", false),
        ("result_available", "terminated", false),
        ("failed", "terminated", false),
        ("terminated", "failed", false),
        ("result_available", "result_available", true),
        ("failed", "failed", true),
        ("terminated", "terminated", true),
        ("failed", "result_available", true),
        ("terminated", "result_available", true),
    ] {
        let f = Fixture::new();
        {
            let mut s = f.state.lock().unwrap();
            s.sealed = prior == "result_available";
            s.chain["lookup_completed"]["current"]["state"] = prior.into();
            if !s.sealed {
                s.chain["lookup_completed"]["current"]["result_ref"] = Value::Null;
            }
        }
        f.verify("observation", 2000).unwrap();
        let floors = f.profile.history.lock().unwrap().clone();
        {
            let mut s = f.state.lock().unwrap();
            s.chain["lookup_completed"]["current"]["state"] = next.into();
            s.chain["lookup_completed"]["current"]["authority_revision"] = 6.into();
            if next == "result_available" {
                s.sealed = true;
                s.chain["lookup_completed"]["current"]["result_ref"] =
                    wire::seal_ref(&s.chain["result_seal"]).unwrap();
            }
        }
        let result = f.verify("observation", 3000);
        if allowed {
            result.unwrap();
        } else {
            assert_eq!(
                result.err().unwrap().code(),
                "native_profile_terminal_changed",
                "{prior}->{next}"
            );
            assert_eq!(
                *f.profile.history.lock().unwrap(),
                floors,
                "{prior}->{next}"
            );
        }
    }
}

#[test]
fn observed_termination_is_immutable_even_before_a_terminal_state() {
    for termination in ["observed", "observed_no_execution"] {
        let mut f = Fixture::new();
        if termination == "observed_no_execution" {
            f.profile.attempt.admit = None;
            f.profile.attempt.cancellations.clear();
        }
        {
            let mut s = f.state.lock().unwrap();
            s.sealed = false;
            let o = &mut s.chain["lookup_completed"]["current"];
            o["result_ref"] = Value::Null;
            o["terminal_cause"] = Value::Null;
            o["local_termination"] = termination.into();
            o["state"] = "running".into();
            if termination == "observed_no_execution" {
                o["state"] = "reserved".into();
                for key in ["admission_ref", "execution_id", "cancellation_ref"] {
                    o[key] = Value::Null;
                }
            }
        }
        f.verify("observation", 2000).unwrap();
        let floors = f.profile.history.lock().unwrap().clone();
        {
            let mut s = f.state.lock().unwrap();
            s.chain["lookup_completed"]["current"]["authority_revision"] = 6.into();
            s.chain["lookup_completed"]["current"]["local_termination"] = "not_observed".into();
        }
        assert_eq!(
            f.verify("observation", 3000).err().unwrap().code(),
            "native_profile_terminal_changed"
        );
        assert_eq!(*f.profile.history.lock().unwrap(), floors);
    }
    // A terminal state with no prior stop observation may converge additively.
    let f = Fixture::new();
    {
        let mut s = f.state.lock().unwrap();
        s.sealed = false;
        let o = &mut s.chain["lookup_completed"]["current"];
        o["state"] = "failed".into();
        o["result_ref"] = Value::Null;
        o["local_termination"] = "not_observed".into();
    }
    f.verify("observation", 2000).unwrap();
    {
        let mut s = f.state.lock().unwrap();
        s.chain["lookup_completed"]["current"]["authority_revision"] = 6.into();
        s.chain["lookup_completed"]["current"]["local_termination"] = "observed".into();
    }
    f.verify("observation", 3000).unwrap();
}

// Recompute every dependent Ref/digest so causality tests cannot pass merely
// because an old hash or admission B no longer matches a modified receipt.
fn rebind_chain(c: &mut Value) {
    let reservation = wire::receipt_ref(&c["reserve_receipt"]).unwrap();
    c["reservation_ref"] = reservation.clone();
    c["admit_request"]["payload"]["reservation_ref"] = reservation.clone();
    c["admit_receipt"]["facts"]["reservation_ref"] = reservation.clone();
    c["admit_receipt"]["request_sha256"] = codec::structured_hash("admit", &c["admit_request"])
        .unwrap()
        .into();
    let admission = wire::receipt_ref(&c["admit_receipt"]).unwrap();
    c["admission_ref"] = admission.clone();
    c["cancel_request"]["payload"]["reservation_ref"] = reservation.clone();
    c["cancel_receipt"]["facts"]["reservation_ref"] = reservation.clone();
    c["cancel_receipt"]["request_sha256"] = codec::structured_hash("cancel", &c["cancel_request"])
        .unwrap()
        .into();
    let cancellation = wire::receipt_ref(&c["cancel_receipt"]).unwrap();
    c["cancellation_ref"] = cancellation.clone();
    c["result_seal"]["reservation_ref"] = reservation.clone();
    c["result_seal"]["admission_ref"] = admission.clone();
    c["result_seal"]["request_sha256"] = c["admit_receipt"]["request_sha256"].clone();
    let seal = wire::seal_ref(&c["result_seal"]).unwrap();
    c["seal_ref"] = seal.clone();
    let o = &mut c["lookup_completed"]["current"];
    o["reservation_ref"] = reservation;
    o["admission_ref"] = admission;
    o["cancellation_ref"] = cancellation;
    o["result_ref"] = seal;
    for (request, receipt) in [
        ("reserve_request", "reserve_receipt"),
        ("admit_request", "admit_receipt"),
        ("cancel_request", "cancel_receipt"),
    ] {
        wire::pair(&c[request], &c[receipt]).unwrap();
    }
    wire::observation(&c["lookup_completed"]["current"], Some(&c["result_seal"])).unwrap();
}

#[test]
fn successful_receipt_causality_uses_rebound_not_stale_refs() {
    for (reserve, admit, cancel, expected) in [
        (2, 2, 4, Some("native_profile_admission_causality")),
        (3, 2, 4, Some("native_profile_admission_causality")),
        (1, 2, 1, Some("native_profile_cancellation_causality")),
        (1, 2, 0, Some("native_profile_cancellation_causality")),
        (1, 2, 2, Some("native_profile_cancellation_causality")),
        (1, 3, 2, Some("native_profile_cancellation_causality")),
        (1, 2, 3, None),
    ] {
        let mut f = Fixture::new();
        let chain = {
            let mut s = f.state.lock().unwrap();
            s.chain["reserve_receipt"]["authority_revision"] = reserve.into();
            s.chain["admit_receipt"]["authority_revision"] = admit.into();
            s.chain["cancel_receipt"]["authority_revision"] = cancel.into();
            rebind_chain(&mut s.chain);
            s.chain.clone()
        };
        f.profile.attempt.admit = Some(chain["admit_request"].clone());
        f.profile.attempt.cancellations = vec![chain["cancel_request"].clone()];
        let floors = f.profile.history.lock().unwrap().clone();
        let result = f.verify("result", 2000);
        if let Some(code) = expected {
            assert_eq!(
                result.err().unwrap().code(),
                code,
                "{reserve}/{admit}/{cancel}"
            );
            assert_eq!(*f.profile.history.lock().unwrap(), floors);
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn reserved_cancellation_is_causal_but_unrelated_rejections_are_not_ordered() {
    for (reserve, cancel, allowed) in [(2, 2, false), (2, 1, false), (2, 3, true)] {
        let mut f = Fixture::new();
        f.profile.attempt.admit = None;
        let chain = {
            let mut s = f.state.lock().unwrap();
            s.sealed = false;
            s.chain["reserve_receipt"]["authority_revision"] = reserve.into();
            s.chain["cancel_receipt"]["authority_revision"] = cancel.into();
            s.chain["cancel_request"]["payload"]["execution_id"] = Value::Null;
            s.chain["cancel_receipt"]["facts"]["execution_id"] = Value::Null;
            s.chain["cancel_receipt"]["facts"]["local_termination"] =
                "observed_no_execution".into();
            rebind_chain(&mut s.chain);
            let o = &mut s.chain["lookup_completed"]["current"];
            for k in ["admission_ref", "execution_id", "result_ref"] {
                o[k] = Value::Null;
            }
            o["state"] = "terminated".into();
            o["terminal_cause"] = "cancelled".into();
            o["local_termination"] = "observed_no_execution".into();
            wire::observation(o, None).unwrap();
            s.chain.clone()
        };
        f.profile.attempt.cancellations = vec![chain["cancel_request"].clone()];
        let floors = f.profile.history.lock().unwrap().clone();
        let result = f.verify("observation", 2000);
        if allowed {
            result.unwrap();
        } else {
            assert_eq!(
                result.err().unwrap().code(),
                "native_profile_cancellation_causality"
            );
            assert_eq!(*f.profile.history.lock().unwrap(), floors);
        }
    }
    let f = Fixture::new();
    {
        let mut s = f.state.lock().unwrap();
        s.chain["cancel_receipt"]["outcome"] = "rejected".into();
        s.chain["cancel_receipt"]["reason"] = "unrelated_rejection".into();
        s.chain["cancel_receipt"]["authority_revision"] = 0.into();
        s.chain["cancel_receipt"]["facts"] = json!({"execution_authorized":false,"execution_id":null,"reservation_ref":s.chain["reservation_ref"]});
        s.chain["lookup_completed"]["current"]["cancellation_ref"] = Value::Null;
        wire::pair(&s.chain["cancel_request"], &s.chain["cancel_receipt"]).unwrap();
    }
    f.verify("result", 2000).unwrap();
}

fn fresh_historical_profile(f: &Fixture) -> NativeProfile {
    let executables = ["coven", "djinn"].map(|name| {
        let file = File::open(f._dir.path().join(name)).unwrap();
        SelectedExecutable {
            identity: identity(&file).unwrap(),
            file,
            source_ref: r(&format!("{name}-inventory")),
            build_ref: r(name),
        }
    });
    NativeProfile::provision(
        f.profile.data().clone(),
        f.profile.store.clone(),
        File::open(f._dir.path().join("store")).unwrap(),
        executables,
        Box::new(Reader(f.state.clone())),
        AttemptSelection {
            reserve: f.profile.attempt.reserve.clone(),
            admit: f.profile.attempt.admit.clone(),
            cancellations: f.profile.attempt.cancellations.clone(),
            source_manifest_ref: f.profile.attempt.source_manifest_ref.clone(),
        },
        Box::new(Host {
            approved: f.approved.clone(),
            native: false,
        }),
    )
    .unwrap()
}

#[test]
fn historical_receipt_key_survives_admit_seal_and_unselected_late_cancel() {
    let mut f = Fixture::new();
    f.profile.attempt.admit = None;
    f.profile.attempt.cancellations.clear();
    f.profile.attempt.source_manifest_ref = None;
    let chain = f.state.lock().unwrap().chain.clone();
    let mut pending = chain["lookup_completed"]["current"].clone();
    for key in [
        "admission_ref",
        "execution_id",
        "cancellation_ref",
        "result_ref",
        "terminal_cause",
    ] {
        pending[key] = Value::Null;
    }
    pending["state"] = json!("reserved");
    pending["local_termination"] = json!("not_observed");
    pending["authority_revision"] = chain["reserve_receipt"]["authority_revision"].clone();
    {
        let mut state = f.state.lock().unwrap();
        state.sealed = false;
        state.chain["lookup_completed"]["current"] = pending;
    }
    let selector = json!({"kind":"receipt","request":chain["reserve_request"]});
    let proof = || ProofSelector::decode(&codec::canonical(&selector).unwrap()).unwrap();
    let original = NativeVerifier.verify(&f.profile, proof(), 2000).unwrap();
    let key = original.proof_key_ref().clone();
    let retained = original.record().clone();
    for stage in ["admitted", "sealed", "late_cancel"] {
        let mut observation = chain["lookup_completed"]["current"].clone();
        if stage != "late_cancel" {
            observation["cancellation_ref"] = Value::Null;
        }
        if stage == "admitted" {
            observation["state"] = json!("admitted");
            observation["local_termination"] = json!("not_observed");
            observation["terminal_cause"] = Value::Null;
            observation["result_ref"] = Value::Null;
        }
        observation["observed_at_unix_ms"] = json!(2100);
        {
            let mut state = f.state.lock().unwrap();
            state.sealed = stage != "admitted";
            state.chain["lookup_completed"]["current"] = observation;
        }
        let fresh = NativeVerifier
            .reverify(&f.profile, &original, 3000)
            .unwrap();
        assert_eq!(*fresh.proof_key_ref(), key, "{stage}");
        assert_eq!(*original.record(), retained);
        assert!(fresh.record()["seal"].is_null());
        assert!(fresh.record()["result_artifact_ref"].is_null());
        assert!(fresh.result_bytes().is_none());
        let history = f.profile.history.lock().unwrap();
        let mut receipt_only = verifier::History::default();
        receipt_only.receipts = history.receipts.clone();
        assert_eq!(*history, receipt_only);
        drop(history);
        let profile = fresh_historical_profile(&f);
        let restarted = NativeVerifier.verify(&profile, proof(), 3100).unwrap();
        assert_eq!(*restarted.proof_key_ref(), key);
        for kind in ["observation", "result"] {
            assert!(
                NativeVerifier
                    .verify(&profile, super::tests::proof(kind, &chain), 3200)
                    .is_err()
            );
        }
    }
    drop(original);
    let profile = fresh_historical_profile(&f);
    assert_eq!(
        *NativeVerifier
            .verify(&profile, proof(), 4000)
            .unwrap()
            .proof_key_ref(),
        key
    );
}

#[test]
fn receipt_audit_neither_raises_nor_clears_explicit_observation_and_seal_history() {
    let f = Fixture::new();
    f.verify("result", 2000).unwrap();
    let history = f.profile.history.lock().unwrap().clone();
    f.state.lock().unwrap().chain["lookup_completed"]["current"]["observed_at_unix_ms"] =
        json!(2100);
    f.verify("receipt", 3000).unwrap();
    assert_eq!(*f.profile.history.lock().unwrap(), history);
    f.state.lock().unwrap().chain["lookup_completed"]["current"]["observed_at_unix_ms"] =
        json!(1500);
    f.verify("observation", 3000).unwrap();
    let history = f.profile.history.lock().unwrap().clone();
    {
        let mut s = f.state.lock().unwrap();
        s.sealed = false;
        s.chain["lookup_completed"]["current"]["state"] = json!("terminated");
        s.chain["lookup_completed"]["current"]["result_ref"] = Value::Null;
    }
    assert!(f.verify("receipt", 4000).is_err());
    assert_eq!(*f.profile.history.lock().unwrap(), history);
}

#[test]
fn receipt_retains_selected_admission_integrity_raw_checks_and_frozen_floors() {
    for tamper in [
        "selector",
        "raw",
        "offset",
        "octet",
        "extra",
        "receipt",
        "owner",
        "transcript",
        "not_available",
    ] {
        let f = Fixture::new();
        let history = f.profile.history.lock().unwrap().clone();
        f.state.lock().unwrap().tamper = tamper;
        assert!(f.verify("receipt", 2000).is_err(), "{tamper}");
        assert_eq!(*f.profile.history.lock().unwrap(), history);
    }
    for field in [
        "request_sha256",
        "policy_sha256",
        "context_sha256",
        "inputs_sha256",
        "native_session_id",
        "native_task_id",
        "execution_id",
    ] {
        let f = Fixture::new();
        {
            let mut s = f.state.lock().unwrap();
            s.chain["result_seal"][field] = if field.ends_with("sha256") {
                json!("0".repeat(64))
            } else {
                json!("foreign")
            };
            s.chain["lookup_completed"]["current"]["result_ref"] =
                wire::seal_ref(&s.chain["result_seal"]).unwrap();
        }
        assert!(f.verify("receipt", 2000).is_err(), "{field}");
        assert!(f.profile.history.lock().unwrap().receipts.is_empty());
    }
    let f = Fixture::new();
    f.verify("receipt", 2000).unwrap();
    let history = f.profile.history.lock().unwrap().clone();
    f.state.lock().unwrap().chain["cancel_receipt"]["authority_revision"] = json!(999);
    assert!(f.verify("receipt", 3000).is_err());
    assert_eq!(*f.profile.history.lock().unwrap(), history);
}

#[test]
fn receipt_malformed_future_foreign_and_below_floor_audit_preserves_history() {
    for change in [
        "extra",
        "future",
        "floor",
        "caller",
        "native_session_id",
        "native_task_id",
        "terminal",
    ] {
        let f = Fixture::new();
        let history = f.profile.history.lock().unwrap().clone();
        {
            let mut state = f.state.lock().unwrap();
            let observation = &mut state.chain["lookup_completed"]["current"];
            match change {
                "extra" => observation["unexpected"] = Value::Null,
                "future" => observation["observed_at_unix_ms"] = json!(3000),
                "floor" => observation["authority_revision"] = json!(0),
                "caller" => observation["caller"]["attempt_id"] = json!("foreign"),
                "terminal" => observation["terminal_cause"] = json!("failed"),
                field => observation[field] = json!("foreign"),
            }
        }
        assert!(f.verify("receipt", 2000).is_err(), "{change}");
        assert_eq!(*f.profile.history.lock().unwrap(), history);
    }
}

#[test]
fn receipt_audit_does_not_hide_selected_rejection_floor_from_later_observation() {
    let f = Fixture::new();
    {
        let mut state = f.state.lock().unwrap();
        state.chain["cancel_receipt"]["outcome"] = json!("rejected");
        state.chain["cancel_receipt"]["reason"] = json!("already_terminal");
        state.chain["cancel_receipt"]["authority_revision"] = json!(6);
        state.chain["cancel_receipt"]["facts"] = json!({"execution_authorized":false,
            "execution_id":null,"reservation_ref":state.chain["reservation_ref"]});
        state.chain["lookup_completed"]["current"]["cancellation_ref"] = Value::Null;
        state.chain["lookup_completed"]["current"]["authority_revision"] = json!(6);
    }
    f.verify("receipt", 2000).unwrap();
    let history = f.profile.history.lock().unwrap().clone();
    let mut receipt_only = verifier::History::default();
    receipt_only.receipts = history.receipts.clone();
    assert_eq!(history, receipt_only);
    f.state.lock().unwrap().chain["lookup_completed"]["current"]["authority_revision"] = json!(5);
    assert_eq!(
        f.verify("observation", 3000).err().unwrap().code(),
        "coordination_lookup_revision"
    );
    assert_eq!(*f.profile.history.lock().unwrap(), history);
}
