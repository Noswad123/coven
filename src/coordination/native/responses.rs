//! Source-qualified receipt response bounds, not pilot-schema limits or grants.
use super::{types::*, *};
use crate::{
    coordination::wire,
    native_profile::{
        FileIdentity, Mode, NativeProfile, StoreBinding,
        trust::{ReadOperation, SelectedRead},
    },
};
use serde_json::{Value, json};
use std::{fs::File, sync::Arc};

/// Trusted source/conformance enrollment only. The host must establish that this
/// EXACT profile uses this encoder/enforcer and that native decision publication
/// uses the same finite reason-code policy. A mode, label, DTO or observed sample
/// cannot establish this obligation. Approval includes the exact original request,
/// executable/source/build identities, adapter and approved component conformance.
pub(crate) trait ReceiptBoundAuthority {
    fn approve_receipt_producer(
        &self,
        profile: &NativeProfile,
        request: &Value,
        producer: &ReceiptResponseProducer,
    ) -> crate::Result<()>;
}

/// A closed producer policy with an actual bounded encoder. No numeric bound or
/// JSON-to-capability constructor exists. Provisioning alone does not qualify a
/// profile: the separate source/conformance attestation below is mandatory.
#[derive(Clone)]
pub(crate) struct ReceiptResponseProducer(Arc<Vec<String>>);
impl ReceiptResponseProducer {
    pub(crate) fn provision(reason_codes: Vec<String>) -> crate::Result<Self> {
        require(
            !reason_codes.is_empty()
                && reason_codes.len() <= 256
                && reason_codes.iter().all(|s| !s.is_empty()),
            "receipt_response_policy",
        )?;
        Ok(Self(Arc::new(reason_codes)))
    }
    pub(crate) fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    fn source_ref(&self) -> crate::Result<String> {
        Ok(codec::bytes_hash(&encode(
            &json!({"encoder_source_sha256":codec::bytes_hash(include_bytes!("responses.rs")),"reason_codes":*self.0}),
        )?))
    }
    fn selector(request: &Value) -> Value {
        json!({"contract":codec::CONTRACT,"caller":request["caller"],"target_operation":request["operation"],"request_id":request["request_id"]})
    }
    /// Must be called by the qualified producer BEFORE publishing its native
    /// decision. All valid output paths, including rejection and receipt audit,
    /// are closed and checked here; the emitted bytes are the canonical reply.
    pub(crate) fn encode_lookup(
        &self,
        receipt: &Value,
        current: &Value,
        seal: Option<&Value>,
    ) -> crate::Result<Vec<u8>> {
        let selector = json!({"contract":codec::CONTRACT,"caller":receipt["caller"],"target_operation":receipt["operation"],"request_id":receipt["request_id"]});
        let response = json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found",
            "receipt_ref":wire::receipt_ref(receipt)?,"receipt":receipt,"current":current});
        wire::lookup(&response, seal)?;
        let bytes = encode(&response)?;
        self.enforce(&selector, &bytes)?;
        Ok(bytes)
    }
    fn enforce(&self, selector: &Value, bytes: &[u8]) -> crate::Result<()> {
        // Check bytes before parsing or exporting a reply to the verifier. A
        // breach is corruption/conformance failure, never a no-execution proof.
        require(
            bytes.len() <= self.lookup_limit(selector)?,
            "receipt_response_conformance_breach",
        )?;
        let value = crate::native_delivery::parse_json(bytes)?;
        require(
            value["selector"] == *selector && encode(&value)? == bytes,
            "receipt_response_conformance_breach",
        )?;
        if value["outcome"] == "found" && value["receipt"]["outcome"] == "rejected" {
            require(
                self.0
                    .iter()
                    .any(|code| value["receipt"]["reason"] == *code),
                "receipt_response_conformance_breach",
            )?;
        }
        Ok(())
    }
    /// Upper bound for the COMPLETE lookup response, including current audit,
    /// selector, Ref and schema keys. Every unknown ASCII ID uses its maximum
    /// canonical encoding; all other pilot fields are fixed enums/digests/uints.
    fn lookup_limit(&self, selector: &Value) -> crate::Result<usize> {
        let id = "\u{1}".repeat(128);
        let sha = "0".repeat(64);
        let rf = json!({"id":id,"sha256":sha});
        let caller = json!({"authority_id":id,"run_id":id,"assignment_id":id,"attempt_id":id});
        let current = json!({"contract":codec::CONTRACT,"caller":caller,"reservation_ref":rf,"admission_ref":rf,
            "native_session_id":id,"native_task_id":id,"execution_id":id,"authority_revision":SAFE,"observed_at_unix_ms":SAFE,
            "basis":"persisted_authority","live_status":"unestablished","state":"result_available","cancellation_ref":rf,
            "local_termination":"observed_no_execution","terminal_cause":"completed","result_ref":rf});
        let operation = selector["target_operation"]
            .as_str()
            .ok_or(crate::Error("receipt_response_operation"))?;
        let (outcome, facts) = match operation {
            "reserve" => (
                "reserved",
                json!({"reservation_id":id,"native_session_id":id,"native_task_id":id,"pool":id,"units":1,"execution_authorized":false}),
            ),
            "admit" => (
                "admitted",
                json!({"reservation_ref":rf,"native_session_id":id,"native_task_id":id,"execution_id":id,
                "policy_sha256":sha,"context_sha256":sha,"inputs_sha256":sha,"execution_authorized":true}),
            ),
            "cancel" => (
                "cancel_acknowledged",
                json!({"reservation_ref":rf,"execution_id":id,"cancellation_id":id,"local_termination":"observed_no_execution","capacity_released":false}),
            ),
            _ => return Err(crate::Error("receipt_response_operation")),
        };
        let reason = self
            .0
            .iter()
            .max_by_key(|s| encode(s).map(|b| b.len()).unwrap_or(usize::MAX))
            .ok_or(crate::Error("receipt_response_policy"))?;
        let mut maximum = 0;
        for (outcome, reason, facts) in [
            (outcome, Value::Null, facts),
            (
                "rejected",
                json!(reason),
                json!({"execution_authorized":false,"execution_id":null,"reservation_ref":rf}),
            ),
        ] {
            let receipt = json!({"contract":codec::CONTRACT,"operation":operation,"caller":caller,"request_id":id,"request_sha256":sha,
                "authority_revision":SAFE,"outcome":outcome,"reason":reason,"facts":facts});
            let response = json!({"contract":codec::CONTRACT,"selector":selector,"outcome":"found","receipt_ref":rf,"receipt":receipt,"current":current});
            maximum = maximum.max(encode(&response)?.len());
        }
        // NativeProfile's existing lookup limit is part of the selected protocol.
        require(maximum <= LIMIT, "receipt_response_unrepresentable")?;
        Ok(maximum)
    }
    pub(crate) fn wrap(&self, inner: Box<dyn SelectedRead>) -> Box<dyn SelectedRead> {
        Box::new(BoundedReceiptRead {
            inner,
            producer: self.clone(),
        })
    }
    pub(crate) fn qualify(
        &self,
        profile: &NativeProfile,
        request: &Value,
        host: &impl ReceiptBoundAuthority,
    ) -> crate::Result<ReceiptResponseBound> {
        wire::request(request)?;
        let operation = request["operation"]
            .as_str()
            .ok_or(crate::Error("receipt_response_operation"))?;
        let nonce = request["request_id"]
            .as_str()
            .ok_or(crate::Error("receipt_response_nonce"))?;
        require(
            profile.selected_request(operation, nonce) == Some(request),
            "receipt_response_registry",
        )?;
        host.approve_receipt_producer(profile, request, self)?;
        Ok(ReceiptResponseBound {
            profile: std::ptr::from_ref(profile),
            profile_data: encode(profile.data())?,
            store: encode(profile.store_binding())?,
            request: request.clone(),
            source_ref: self.source_ref()?,
            lookup_bytes: self.lookup_limit(&Self::selector(request))?,
        })
    }
}
struct BoundedReceiptRead {
    inner: Box<dyn SelectedRead>,
    producer: ReceiptResponseProducer,
}
impl SelectedRead for BoundedReceiptRead {
    fn provenance(&self) -> Mode {
        self.inner.provenance()
    }
    fn executable_binding(&self) -> Option<(&FileIdentity, &ExactRef, &ExactRef)> {
        self.inner.executable_binding()
    }
    fn check_binding(&self, root: &File, binding: &StoreBinding) -> crate::Result<()> {
        self.inner.check_binding(root, binding)
    }
    fn read(
        &self,
        root: &File,
        binding: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> crate::Result<Vec<u8>> {
        let bytes = self.inner.read(root, binding, operation, request)?;
        if operation == ReadOperation::Lookup {
            self.producer
                .enforce(&crate::native_delivery::parse_json(request)?, &bytes)?;
        }
        Ok(bytes)
    }
}
/// Opaque, operation-specific host attestation, not deserializable wire DATA.
pub(crate) struct ReceiptResponseBound {
    profile: *const NativeProfile,
    profile_data: Vec<u8>,
    store: Vec<u8>,
    request: Value,
    source_ref: String,
    lookup_bytes: usize,
}
impl ReceiptResponseBound {
    pub(super) fn validate(&self, profile: &NativeProfile, request: &Value) -> crate::Result<()> {
        require(
            std::ptr::eq(self.profile, profile)
                && self.profile_data == encode(profile.data())?
                && self.store == encode(profile.store_binding())?
                && self.request == *request
                && profile.selected_request(
                    request["operation"]
                        .as_str()
                        .ok_or(crate::Error("receipt_response_operation"))?,
                    request["request_id"]
                        .as_str()
                        .ok_or(crate::Error("receipt_response_nonce"))?,
                ) == Some(request),
            "receipt_response_binding",
        )
    }
    pub(super) fn same(&self, other: &Self) -> bool {
        self.profile == other.profile
            && self.profile_data == other.profile_data
            && self.store == other.store
            && self.request == other.request
            && self.source_ref == other.source_ref
            && self.lookup_bytes == other.lookup_bytes
    }
    pub(super) fn preflight(&self, profile: &NativeProfile, authority: &str) -> crate::Result<()> {
        self.validate(profile, &self.request)?;
        let hash = ExactRef {
            id: "0".repeat(64),
            sha256: "0".repeat(64),
        };
        let future = ExactRef {
            id: "\u{1}".repeat(128),
            sha256: "0".repeat(64),
        };
        let caller = serde_json::from_value(self.request["caller"].clone())?;
        let selector = json!({"kind":"receipt","request":self.request});
        let header = ImportHeader {
            contract: CONTRACT.into(),
            authority_id: authority.into(),
            request_id: "\u{1}".repeat(128),
            expected_revision: SAFE - 2,
            at_unix_ms: SAFE,
            caller,
            assignment_revision: SAFE,
            source_manifest_ref: Some(future.clone()),
            profile_ref: serde_json::from_value(profile.profile_ref().clone())?,
        };
        let request = Request {
            contract: CONTRACT.into(),
            authority_id: authority.into(),
            request_id: header.request_id.clone(),
            expected_revision: header.expected_revision,
            at_unix_ms: SAFE,
            control: Control::ImportNative(Box::new(ImportMetadata {
                header,
                proof_selector: selector.clone(),
                proof_key_ref: hash.clone(),
            })),
        };
        let evidence = EvidenceRecord {
            kind: "receipt".into(),
            origin: match profile.data().mode {
                Mode::Controlled => Origin::ControlledProducer,
                Mode::OperatorNative => Origin::NativeRuntime,
            },
            profile_ref: serde_json::from_value(profile.profile_ref().clone())?,
            store_binding_ref: profile.data().store_binding_ref.clone(),
            source_manifest_ref: Some(future),
            selector,
            request_ref: Some(ExactRef {
                id: self.request["request_id"]
                    .as_str()
                    .ok_or(crate::Error("receipt_response_nonce"))?
                    .into(),
                sha256: codec::structured_hash(
                    self.request["operation"]
                        .as_str()
                        .ok_or(crate::Error("receipt_response_operation"))?,
                    &self.request,
                )?,
            }),
            receipt: None,
            observation: None,
            seal: None,
            result_artifact_ref: None,
            verified_at_unix_ms: SAFE,
        };
        let record = StoredRecord {
            kind: "import_native".into(),
            payload: serde_json::to_value(evidence)?,
            source_checks: vec![],
        };
        let receipt = Receipt {
            contract: CONTRACT.into(),
            authority_id: authority.into(),
            request_id: request.request_id.clone(),
            request_sha256: hash.sha256.clone(),
            revision: SAFE - 1,
            outcome: Outcome::Recorded,
            reason: None,
            record_ref: Some(hash.clone()),
        };
        let frame = Frame {
            contract: CONTRACT.into(),
            authority_id: authority.into(),
            revision: SAFE - 1,
            previous_ref: Some(hash.clone()),
            phase: Phase::Stage,
            request_ref: hash.clone(),
            request: Some(request),
            record: Some(record),
            receipt: Some(receipt),
            stage_ref: None,
            at_unix_ms: SAFE,
        };
        // Both null placeholders occupy four bytes. Their replacement values
        // together are bounded by the COMPLETE canonical lookup response above.
        let size = encode(&frame)?
            .len()
            .checked_sub(8)
            .and_then(|n| n.checked_add(self.lookup_bytes))
            .ok_or(crate::Error("receipt_response_size"))?;
        require(
            encode(frame.request.as_ref().unwrap())?.len() <= LIMIT && size <= LIMIT,
            "receipt_response_size",
        )?;
        let entry = super::store::Entry {
            stage: frame,
            stage_bytes: vec![],
            stage_ref: hash,
            confirmed: false,
        };
        require(
            encode(&super::store::confirmation(&entry))?.len() <= LIMIT,
            "receipt_response_size",
        )
    }
}
