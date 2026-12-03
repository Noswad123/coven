use super::*;
use crate::{
    coordination::{codec, wire},
    native_delivery::wire::{ExactRef, Workspace},
};
use serde::Serialize;
use serde_json::json;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Controlled,
    OperatorNative,
}

/// Retained DATA only. Even an exact copy cannot provision a profile.
#[derive(Clone, Debug, Serialize)]
pub struct ProfileData {
    pub mode: Mode,
    pub contract_refs: Vec<ExactRef>,
    pub vector_refs: Vec<ExactRef>,
    pub coven_source_ref: ExactRef,
    pub coven_build_ref: ExactRef,
    pub djinn_source_ref: ExactRef,
    pub djinn_build_ref: ExactRef,
    pub adapter_ref: ExactRef,
    pub store_binding_ref: ExactRef,
    pub conformance_ref: ExactRef,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileIdentity {
    pub device: String,
    pub inode: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StoreBinding {
    pub store_ref: ExactRef,
    pub authority_id: String,
    pub workspace_binding: Workspace,
    pub root_identity: FileIdentity,
}

fn exact(r: &ExactRef) -> Result<()> {
    require(
        !r.id.is_empty()
            && r.id.len() <= 128
            && r.id.is_ascii()
            && r.sha256.len() == 64
            && r.sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "native_profile_ref",
    )
}

pub(super) fn identity(file: &File) -> Result<FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        Ok(FileIdentity {
            device: m.dev().to_string(),
            inode: m.ino().to_string(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(crate::Error("native_profile_platform"))
    }
}

/// Already-selected open handles, supplied by the trusted host, never paths from JSON.
/// Build Ref sha256 is the raw executable hash; source refs resolve host-reviewed
/// exact inventories, not a branch name or an inferred relationship to the binary.
pub(crate) struct SelectedExecutable {
    pub file: File,
    pub identity: FileIdentity,
    pub source_ref: ExactRef,
    pub build_ref: ExactRef,
}
impl SelectedExecutable {
    pub(super) fn check(&self) -> Result<()> {
        use sha2::{Digest, Sha256};
        exact(&self.source_ref)?;
        exact(&self.build_ref)?;
        let before = self.file.metadata()?;
        require(
            before.is_file()
                && before.len() <= 256 * 1024 * 1024
                && identity(&self.file)? == self.identity,
            "native_profile_executable_identity",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            require(before.nlink() == 1, "native_profile_executable_links")?;
        }
        // try_clone shares a cursor; profile verification serializes its reads.
        // The trusted host transfers exclusive use of these selected handles.
        let mut f = self.file.try_clone()?;
        f.seek(SeekFrom::Start(0))?;
        let mut hash = Sha256::new();
        let mut bytes = 0u64;
        let mut buf = [0u8; 16384];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            bytes += n as u64;
            require(
                bytes <= 256 * 1024 * 1024,
                "native_profile_executable_limit",
            )?;
            hash.update(&buf[..n]);
        }
        let after = self.file.metadata()?;
        require(
            bytes == before.len()
                && after.len() == bytes
                && before.modified()? == after.modified()?
                && identity(&self.file)? == self.identity
                && format!("{:x}", hash.finalize()) == self.build_ref.sha256,
            "native_profile_executable_changed",
        )
    }
}

/// Exact original requests selected by the host. A registry entry is historical
/// read authority only, not current execution consent. At most 16 keys per attempt.
pub(crate) struct AttemptSelection {
    pub reserve: Value,
    pub admit: Option<Value>,
    pub cancellations: Vec<Value>,
    pub source_manifest_ref: Option<ExactRef>,
}

/// Deliberately crate-only: implementing this trait is trusted host code, not an
/// extension/worker API. The concrete Linux process reader must be explicitly
/// provisioned; there is no default reader or store discovery.
pub(crate) trait SelectedRead: Send + Sync {
    fn provenance(&self) -> Mode;
    fn executable_binding(&self) -> Option<(&FileIdentity, &ExactRef, &ExactRef)> {
        None
    }
    /// Must check the actual selected authority's store/workspace/epoch against
    /// binding using this exact anchored root. Missing/corrupt binding is unknown.
    fn check_binding(&self, root: &File, binding: &StoreBinding) -> Result<()>;
    /// Only lookup/inspect/result/result-read, with explicit historical read
    /// authorization. result-read MUST use the reviewed ownership/transcript
    /// verification, not synthesize chunks from a file with a matching hash.
    fn read(
        &self,
        root: &File,
        binding: &StoreBinding,
        operation: ReadOperation,
        request: &[u8],
    ) -> Result<Vec<u8>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadOperation {
    Lookup,
    Inspect,
    Result,
    ResultRead,
}

/// Host approval is a capability, not a public actor/ref constructor. Its fields
/// stay here; only an explicit trusted host callback can approve an exact selection.
pub(crate) trait ProfileHost: Send + Sync {
    fn approve_components(
        &self,
        data: &ProfileData,
        store: &StoreBinding,
        coven: &SelectedExecutable,
        djinn: &SelectedExecutable,
    ) -> Result<()>;
    /// Separate gate. Default absence blocks operator-native provisioning.
    fn approve_native_components(&self, _: &ProfileData) -> Result<()> {
        Err(crate::Error("native_profile_conformance_absent"))
    }
}

pub struct NativeProfile {
    pub(super) data: ProfileData,
    pub(super) profile_ref: Value,
    pub(super) store: StoreBinding,
    root: File,
    coven: SelectedExecutable,
    djinn: SelectedExecutable,
    host: Box<dyn ProfileHost>,
    pub(super) reader: Box<dyn SelectedRead>,
    pub(super) attempt: AttemptSelection,
    pub(super) history: Mutex<super::verifier::History>,
}

impl NativeProfile {
    /// Only trusted in-crate host wiring can call this; there is intentionally no
    /// installed operator-native profile or provisioning CLI in this increment.
    pub(crate) fn provision(
        data: ProfileData,
        store: StoreBinding,
        root: File,
        executables: [SelectedExecutable; 2],
        reader: Box<dyn SelectedRead>,
        attempt: AttemptSelection,
        host: Box<dyn ProfileHost>,
    ) -> Result<Self> {
        let [coven, djinn] = executables;
        for id in [
            &store.authority_id,
            &store.workspace_binding.workspace_id,
            &store.workspace_binding.epoch_id,
        ] {
            require(
                !id.is_empty() && id.len() <= 128 && id.is_ascii(),
                "native_profile_store_identity",
            )?;
        }
        for r in [
            &data.coven_source_ref,
            &data.coven_build_ref,
            &data.djinn_source_ref,
            &data.djinn_build_ref,
            &data.adapter_ref,
            &data.store_binding_ref,
            &data.conformance_ref,
            &store.store_ref,
        ] {
            exact(r)?;
        }
        for refs in [&data.contract_refs, &data.vector_refs] {
            require(
                !refs.is_empty() && refs.len() <= 16 && refs.windows(2).all(|w| w[0] < w[1]),
                "native_profile_refs",
            )?;
            for r in refs {
                exact(r)?;
            }
        }
        require(
            coven.source_ref == data.coven_source_ref
                && coven.build_ref == data.coven_build_ref
                && djinn.source_ref == data.djinn_source_ref
                && djinn.build_ref == data.djinn_build_ref,
            "native_profile_build_binding",
        )?;
        require(
            data.store_binding_ref.sha256
                == codec::bytes_hash(&codec::canonical(&serde_json::to_value(&store)?)?),
            "native_profile_store_binding",
        )?;
        wire::request(&attempt.reserve)?;
        let caller = &attempt.reserve["caller"];
        require(
            attempt.reserve["operation"] == "reserve"
                && caller["authority_id"] == store.authority_id,
            "native_profile_attempt",
        )?;
        require(
            attempt.cancellations.len() <= 14,
            "native_profile_key_limit",
        )?;
        if let Some(a) = &attempt.admit {
            wire::request(a)?;
            require(
                a["operation"] == "admit"
                    && a["caller"] == *caller
                    && attempt.source_manifest_ref.is_some(),
                "native_profile_admission_selection",
            )?;
        }
        for c in &attempt.cancellations {
            wire::request(c)?;
            require(
                c["operation"] == "cancel" && c["caller"] == *caller,
                "native_profile_cancel_selection",
            )?;
        }
        if let Some(r) = &attempt.source_manifest_ref {
            exact(r)?;
        }
        let mut keys = std::collections::BTreeSet::new();
        for r in std::iter::once(&attempt.reserve)
            .chain(attempt.admit.iter())
            .chain(&attempt.cancellations)
        {
            require(
                codec::canonical(r)?.len() <= 256 * 1024,
                "native_profile_request_limit",
            )?;
            require(
                keys.insert((
                    r["operation"].clone().to_string(),
                    r["request_id"].clone().to_string(),
                )),
                "native_profile_duplicate_key",
            )?;
        }
        let profile_ref = reference("profile", &serde_json::to_value(&data)?)?;
        let profile = Self {
            data,
            profile_ref,
            store,
            root,
            coven,
            djinn,
            host,
            reader,
            attempt,
            history: Mutex::new(super::verifier::History::default()),
        };
        profile.check()?;
        Ok(profile)
    }

    pub fn data(&self) -> &ProfileData {
        &self.data
    }
    pub fn profile_ref(&self) -> &Value {
        &self.profile_ref
    }
    /// Revalidate the selected capability outside a workspace guard: the selected
    /// runtime reader may perform I/O. This grants no execution permission.
    pub(crate) fn validate_selected(&self) -> Result<()> {
        self.check()
    }
    /// Immutable selected binding data, not a constructor or authorization grant.
    pub(crate) fn store_binding(&self) -> &StoreBinding {
        &self.store
    }
    /// Original selected registry data only; finding a request grants no effect.
    pub(crate) fn selected_request(&self, operation: &str, request_id: &str) -> Option<&Value> {
        std::iter::once(&self.attempt.reserve)
            .chain(self.attempt.admit.iter())
            .chain(&self.attempt.cancellations)
            .find(|request| {
                request["operation"] == operation && request["request_id"] == request_id
            })
    }
    pub(super) fn check(&self) -> Result<()> {
        require(
            self.reader.provenance() == self.data.mode,
            "native_profile_producer_mode",
        )?;
        self.host
            .approve_components(&self.data, &self.store, &self.coven, &self.djinn)?;
        if self.data.mode == Mode::OperatorNative {
            self.host.approve_native_components(&self.data)?;
        }
        if let Some((identity, source, build)) = self.reader.executable_binding() {
            require(
                *identity == self.djinn.identity
                    && *source == self.djinn.source_ref
                    && *build == self.djinn.build_ref,
                "native_profile_reader_executable",
            )?;
        } else {
            require(
                self.data.mode == Mode::Controlled,
                "native_profile_reader_executable",
            )?;
        }
        require(
            self.root.metadata()?.is_dir() && identity(&self.root)? == self.store.root_identity,
            "native_profile_root_changed",
        )?;
        self.coven.check()?;
        self.djinn.check()?;
        self.reader.check_binding(&self.root, &self.store)
    }
    pub(super) fn read(&self, operation: ReadOperation, selector: &Value) -> Result<Value> {
        self.check_store()?;
        let raw = self.reader.read(
            &self.root,
            &self.store,
            operation,
            &codec::canonical(selector)?,
        )?;
        require(
            raw.len()
                <= if operation == ReadOperation::ResultRead {
                    128 * 1024
                } else {
                    256 * 1024
                },
            "native_profile_read_limit",
        )?;
        let value = crate::native_delivery::parse_json(&raw)?;
        self.check_store()?;
        require(
            value["selector"] == *selector,
            "native_profile_selector_mismatch",
        )?;
        Ok(value)
    }
    fn check_store(&self) -> Result<()> {
        require(
            identity(&self.root)? == self.store.root_identity,
            "native_profile_root_changed",
        )?;
        self.reader.check_binding(&self.root, &self.store)
    }
    pub(super) fn origin(&self) -> &'static str {
        match self.data.mode {
            Mode::Controlled => "controlled_producer",
            Mode::OperatorNative => "native_runtime",
        }
    }
    pub(super) fn source_ref(&self) -> Value {
        json!(self.attempt.source_manifest_ref)
    }
}
