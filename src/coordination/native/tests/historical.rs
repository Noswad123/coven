//! Historical receipt verification, not a K import/integration test.
use super::*;
use crate::native_profile::{NativeVerifier, ProofSelector};
use serde_json::Value;
use std::sync::Mutex;

struct HistoricalReader {
    receipt: Value,
    observation: Arc<Mutex<Value>>,
    binding: StoreBinding,
}

impl SelectedRead for HistoricalReader {
    fn provenance(&self) -> Mode {
        Mode::Controlled
    }

    fn check_binding(&self, _: &File, expected: &StoreBinding) -> crate::Result<()> {
        require(*expected == self.binding, "historical_test_store")
    }

    fn read(
        &self,
        _: &File,
        _: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> crate::Result<Vec<u8>> {
        let selector = crate::native_delivery::parse_json(request)?;
        let observation = self.observation.lock().unwrap().clone();
        let response = match operation {
            ReadOperation::Lookup => {
                require(
                    selector["target_operation"] == "reserve"
                        && selector["request_id"] == self.receipt["request_id"],
                    "historical_test_unselected_request",
                )?;
                json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found",
                    "receipt_ref":crate::coordination::wire::receipt_ref(&self.receipt)?,
                    "receipt":self.receipt,"current":observation})
            }
            ReadOperation::Result => json!({"contract":codec::CONTRACT,"selector":selector,
                "outcome":"not_available","observation":observation,"seal_ref":null,"seal":null}),
            _ => return Err(crate::Error("historical_test_unexpected_read")),
        };
        codec::canonical(&response)
    }
}

/// The exact original profile is deliberately provisioned again, not carried
/// over via a live engine, private evidence constructor or saved verifier floors.
fn pending_profile(
    directory: &Path,
    request: &Value,
    receipt: &Value,
    observation: Arc<Mutex<Value>>,
) -> NativeProfile {
    let root = File::open(directory.join("store")).unwrap();
    let store = StoreBinding {
        store_ref: rf("historical-store"),
        authority_id: request["caller"]["authority_id"].as_str().unwrap().into(),
        workspace_binding: Workspace {
            workspace_id: "historical-workspace".into(),
            epoch_id: "historical-epoch".into(),
        },
        root_identity: identity(&root).unwrap(),
    };
    let executables = ["coven", "djinn"].map(|name| {
        let file = File::open(directory.join(name)).unwrap();
        SelectedExecutable {
            identity: identity(&file).unwrap(),
            file,
            source_ref: rf(&format!("historical-{name}-source")),
            build_ref: rf(name),
        }
    });
    let data = ProfileData {
        mode: Mode::Controlled,
        contract_refs: vec![rf("historical-contract")],
        vector_refs: vec![rf("historical-vector")],
        coven_source_ref: executables[0].source_ref.clone(),
        coven_build_ref: executables[0].build_ref.clone(),
        djinn_source_ref: executables[1].source_ref.clone(),
        djinn_build_ref: executables[1].build_ref.clone(),
        adapter_ref: rf("historical-adapter"),
        store_binding_ref: ExactRef {
            id: "historical-binding".into(),
            sha256: codec::bytes_hash(&encode(&store).unwrap()),
        },
        conformance_ref: rf("historical-conformance"),
    };
    NativeProfile::provision(
        data,
        store.clone(),
        root,
        executables,
        Box::new(HistoricalReader {
            receipt: receipt.clone(),
            observation,
            binding: store,
        }),
        AttemptSelection {
            reserve: request.clone(),
            admit: None,
            cancellations: vec![],
            source_manifest_ref: None,
        },
        Box::new(Approval),
    )
    .unwrap()
}

#[test]
fn original_pending_receipt_reverifies_after_admission_with_fresh_historical_profile() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("store")).unwrap();
    for name in ["coven", "djinn"] {
        fs::write(directory.path().join(name), name).unwrap();
    }
    let vectors: Value =
        serde_json::from_str(include_str!("../../pilot-contract-v1-vectors.json")).unwrap();
    let mut chain = vectors["chain"].clone();
    chain["reserve_request"]["payload"]["purpose"] = json!("compose");
    chain["reserve_receipt"]["request_sha256"] =
        json!(codec::structured_hash("reserve", &chain["reserve_request"]).unwrap());
    let reservation = crate::coordination::wire::receipt_ref(&chain["reserve_receipt"]).unwrap();
    chain["admit_request"]["payload"]["reservation_ref"] = reservation.clone();
    chain["admit_receipt"]["facts"]["reservation_ref"] = reservation.clone();
    chain["admit_receipt"]["request_sha256"] =
        json!(codec::structured_hash("admit", &chain["admit_request"]).unwrap());
    let admission = crate::coordination::wire::receipt_ref(&chain["admit_receipt"]).unwrap();
    chain["lookup_completed"]["current"]["reservation_ref"] = reservation;
    chain["lookup_completed"]["current"]["admission_ref"] = admission;
    for operation in ["reserve", "admit"] {
        crate::coordination::wire::pair(
            &chain[format!("{operation}_request")],
            &chain[format!("{operation}_receipt")],
        )
        .unwrap();
    }
    let request = &chain["reserve_request"];
    let receipt = &chain["reserve_receipt"];
    let mut pending = chain["lookup_completed"]["current"].clone();
    for key in [
        "admission_ref",
        "execution_id",
        "cancellation_ref",
        "terminal_cause",
        "result_ref",
    ] {
        pending[key] = Value::Null;
    }
    pending["state"] = json!("reserved");
    pending["local_termination"] = json!("not_observed");
    pending["authority_revision"] = receipt["authority_revision"].clone();
    let observation = Arc::new(Mutex::new(pending));
    let selector = json!({"kind":"receipt","request":request});
    let proof = || ProofSelector::decode(&encode(&selector).unwrap()).unwrap();
    let profile = pending_profile(directory.path(), request, receipt, observation.clone());
    let original = NativeVerifier.verify(&profile, proof(), 2000).unwrap();
    assert_eq!(original.record()["receipt"], *receipt);
    assert_eq!(original.record()["source_manifest_ref"], Value::Null);
    let original_profile = profile.profile_ref().clone();
    let original_key = original.proof_key_ref().clone();

    let mut admitted = chain["lookup_completed"]["current"].clone();
    admitted["state"] = json!("admitted");
    admitted["local_termination"] = json!("not_observed");
    admitted["terminal_cause"] = Value::Null;
    admitted["result_ref"] = Value::Null;
    admitted["cancellation_ref"] = Value::Null;
    admitted["authority_revision"] = chain["admit_receipt"]["authority_revision"].clone();
    admitted["observed_at_unix_ms"] = json!(2001);
    crate::coordination::wire::observation(&admitted, None).unwrap();
    *observation.lock().unwrap() = admitted;
    let reverified = NativeVerifier.reverify(&profile, &original, 3000).unwrap();
    assert_eq!(*reverified.proof_key_ref(), original_key);
    assert_eq!(original.record()["verified_at_unix_ms"], 2000);
    drop(original);
    drop(reverified);
    drop(profile);
    let fresh_profile = pending_profile(directory.path(), request, receipt, observation);
    assert_eq!(*fresh_profile.profile_ref(), original_profile);
    let fresh = NativeVerifier
        .verify(&fresh_profile, proof(), 3001)
        .unwrap();
    assert_eq!(*fresh.proof_key_ref(), original_key);
    assert_eq!(fresh.record()["receipt"], *receipt);
    assert_eq!(fresh.record()["source_manifest_ref"], Value::Null);
    assert_eq!(fresh.record()["observation"]["state"], "admitted");
    assert_eq!(original_key["id"], original_key["sha256"]);
}
