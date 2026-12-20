//! Selected-root denial map. Rows are exercised on the real Host route, not DATA grants.
use super::*;
use crate::native_profile::{NativeProfile, ProofSelector};
use std::cell::Cell;

pub(crate) const SURFACES: [&str; 24] = [
    "lookup_found_and_absent",
    "progress",
    "progress_with_guard",
    "reporting_and_release_hook",
    "ordinary_projection_families",
    "retained_projection",
    "current_effect_entry",
    "ordinary_native_admission",
    "semantic_admission",
    "selector_capability_export",
    "authorize_read",
    "authorize_control",
    "profile",
    "selected_profile_fallback",
    "import_profile",
    "result_store",
    "sources",
    "receipt_response_bound",
    "admission_consent",
    "effect_selection_snapshot",
    "semantic_selection_and_retirement",
    "linked_selection_snapshot",
    "inventory_and_settlement",
    "retired_raw_scope_and_restoration",
];

pub(super) struct SelectedGates {
    profile: Rc<NativeProfile>,
    callbacks: Arc<std::sync::atomic::AtomicUsize>,
    old_pin: ScopePin,
    projection: ControllerProjection,
    reporting: KReportingSnapshot,
    query: ProgressQuery,
    prepared: ExactRef,
    prepare: PrepareEffect,
    original: Request,
    tip: ExactRef,
}
fn denied<T>(result: crate::Result<T>, code: &'static str) -> crate::Result<()> {
    require(
        result.err().is_some_and(|e| e.code() == code),
        "host_gate_failure_class",
    )
}
fn unauthorized<T>(result: NativeResult<T>) -> crate::Result<()> {
    require(
        result
            .err()
            .is_some_and(|e| e.reason == Reason::Unauthorized),
        "host_gate_native_failure_class",
    )
}
struct NeverRestore(Cell<usize>);
impl RawInventoryHost for NeverRestore {
    fn validate_owned(&self, _: &RawOwnershipRequirement<'_>) -> crate::Result<OwnedArtifactStore> {
        self.0.set(self.0.get() + 1);
        Err(crate::Error("host_gate_raw_callback_reached"))
    }
}
struct NeverWrite(Cell<usize>);
impl EvidenceIo for NeverWrite {
    fn read_for_sync(&self, _: &Path, _: usize) -> crate::Result<Vec<u8>> {
        self.0.set(self.0.get() + 1);
        Err(crate::Error("host_gate_unexpected_read"))
    }
    fn open_for_sync(&self, _: &Path) -> std::io::Result<File> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public open"))
    }
    fn regular_for_sync(&self, _: &File) -> std::io::Result<bool> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public metadata"))
    }
    fn mkdir(&self, _: &Path) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public mkdir"))
    }
    fn temporary(&self, _: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public temporary"))
    }
    fn temporary_outcome(&self, _: &Path) -> crate::storage::TemporaryOutcome {
        self.0.set(self.0.get() + 1);
        crate::storage::TemporaryOutcome::ProvenUncreated(std::io::Error::other(
            "unexpected public I/O",
        ))
    }
    fn write(&self, _: &mut File, _: &[u8]) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public I/O"))
    }
    fn sync_file(&self, _: &File) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public file sync"))
    }
    fn link(&self, _: &Path, _: &Path) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public link"))
    }
    fn sync_dir(&self, _: &Path) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public directory sync"))
    }
    fn cleanup(&self, _: tempfile::NamedTempFile) -> std::io::Result<()> {
        self.0.set(self.0.get() + 1);
        Err(std::io::Error::other("unexpected public cleanup"))
    }
}
impl SelectedGates {
    pub(super) fn capture(
        engine: &NativeCoordination,
        target: &Target,
        profile: Rc<NativeProfile>,
        callbacks: Arc<std::sync::atomic::AtomicUsize>,
    ) -> crate::Result<Self> {
        let caller = engine.caller();
        let query = ProgressQuery {
            contract: CONTRACT.into(),
            authority_id: caller.authority.clone(),
            batch_ref: target.plan.batch_ref.clone(),
            now_unix_ms: target.clock.sample()?,
            max_age_ms: target.plan.limits.batch_ms,
        };
        require(
            std::ptr::eq(
                caller
                    .host
                    .profile(&caller.batches[0].pins[2].profile_ref)?,
                profile.as_ref(),
            ),
            "host_gate_original_profile",
        )?;
        let projection = engine
            .controller_projection(&query, &target.units.k)
            .map_err(|_| crate::Error("host_gate_capture_projection"))?;
        projection.check()?;
        let guard = target.units.k.guard(&caller.root)?;
        let reporting =
            store::reporting_snapshot_with_guard(&caller.root, &encode(&query)?, &guard, caller)
                .map_err(|_| crate::Error("host_gate_capture_reporting"))?;
        require(
            reporting.valid_at(query.now_unix_ms),
            "host_gate_original_reporting",
        )?;
        let h = store::load_with_budget(caller, Some(&target.units.k))
            .map_err(|_| crate::Error("host_gate_capture_history"))?;
        let entry = h
            .entries
            .values()
            .find(|e| e.stage.revision == 5)
            .ok_or(crate::Error("host_gate_preparation"))?;
        let Control::PrepareEffect(prepare) = &entry.stage.request.as_ref().unwrap().control else {
            return Err(crate::Error("host_gate_preparation"));
        };
        Ok(Self {
            profile,
            callbacks,
            old_pin: caller.domain.raw_pin().fork()?,
            projection,
            reporting,
            query,
            prepared: entry
                .stage
                .receipt
                .as_ref()
                .unwrap()
                .record_ref
                .clone()
                .ok_or(crate::Error("host_gate_prepared_ref"))?,
            prepare: prepare.clone(),
            original: entry.stage.request.as_ref().unwrap().clone(),
            tip: h.tip.unwrap(),
        })
    }

    pub(super) fn check_public_entries(
        &self,
        engine: &mut NativeCoordination,
        header: &ImportHeader,
        evidence: &crate::native_profile::VerifiedNativeEvidence,
        target: &Target,
    ) -> crate::Result<()> {
        let callbacks = self.callbacks.load(Ordering::Acquire);
        let reads = store::read_trace::counts().frame_reads;
        let io = NeverWrite(Cell::new(0));
        let guard = target.units.k.guard(&engine.caller().root)?;
        let before = engine.caller().budget.inventory(&guard)?;
        drop(guard);
        let original = encode(&self.original)?;
        unauthorized(engine.apply(&original))?;
        unauthorized(engine.apply_with(&original, &io))?;
        unauthorized(engine.controller_apply(&original, &target.units.k))?;
        unauthorized(engine.controller_apply_with(&original, &target.units.k, &io))?;
        unauthorized(engine.import_native(header.clone(), evidence))?;
        unauthorized(engine.controller_import_native(header.clone(), evidence, &target.units.k))?;
        unauthorized(engine.controller_import_with(
            header.clone(),
            evidence,
            &target.units.k,
            &io,
        ))?;
        unauthorized(engine.controller_original_request(&self.prepared, &target.units.k))?;
        unauthorized(engine.controller_verify_native(
            header,
            ProofSelector::decode(&encode(&evidence.record()["selector"])?)?,
            &target.units.k,
        ))?;
        unauthorized(engine.controller_current_effect(
            &self.original.request_id,
            &self.prepared,
            self.query.now_unix_ms,
            &target.units.k,
        ))?;
        unauthorized(engine.controller_projection(&self.query, &target.units.k))?;
        let guard = target.units.k.guard(&engine.caller().root)?;
        unauthorized(engine.controller_validate_projection(
            &self.projection,
            &guard,
            &target.units.k,
        ))?;
        denied(
            engine.enroll_journal_directory(&target.units.k),
            "reserve_import_public_denied",
        )?;
        require(
            io.0.get() == 0
                && engine.caller().budget.inventory(&guard)? == before
                && self.callbacks.load(Ordering::Acquire) == callbacks
                && store::read_trace::counts().frame_reads == reads,
            "host_gate_public_side_effect",
        )
    }

    pub(super) fn check_entered(
        &self,
        packet: &PreparedReserveImportPublication<'_>,
    ) -> crate::Result<()> {
        packet.check_entered_publication()?;
        let callbacks = self.callbacks.load(Ordering::Acquire);
        let reads = store::read_trace::counts().frame_reads;
        let c = packet.caller();
        let context = packet.context();
        let before = c.budget.inventory(context.guard)?;
        let stage: Frame = decode(packet.stage().1)?;
        let request = stage
            .request
            .as_ref()
            .ok_or(crate::Error("host_gate_request"))?;
        let Control::ImportNative(metadata) = &request.control else {
            return Err(crate::Error("host_gate_import"));
        };
        let profile_ref = &metadata.header.profile_ref;
        let pin = &c.batches[0].pins[2];
        let query = encode(&self.query)?;
        let mut reached = [false; 24];
        for key in [&self.original.request_id, &metadata.header.request_id] {
            unauthorized(store::lookup(
                &c.root,
                &encode(&LookupQuery {
                    contract: CONTRACT.into(),
                    authority_id: c.authority.clone(),
                    request_id: key.clone(),
                })?,
                c,
            ))?;
        }
        reached[0] = true;
        unauthorized(store::progress(&c.root, &query, c))?;
        reached[1] = true;
        unauthorized(store::progress_with_guard(
            &c.root,
            &query,
            context.guard,
            c,
        ))?;
        reached[2] = true;
        unauthorized(store::reporting_snapshot_with_guard(
            &c.root,
            &query,
            context.guard,
            c,
        ))?;
        denied(
            crate::handoff_reporting::native::derive_snapshot(&c.root, &query, c, context.guard),
            "native_reporting_progress_unavailable",
        )?;
        require(
            !self.reporting.valid_at(self.query.now_unix_ms),
            "host_gate_reporting_retired",
        )?;
        reached[3] = true;
        unauthorized(super::super::controller::guarded_projection(
            c,
            &self.query,
            context.unit,
        ))?;
        unauthorized(
            super::super::controller::guarded_pending_verify_projection_observed(
                c,
                &self.query,
                context.unit,
            ),
        )?;
        unauthorized(
            super::super::controller::guarded_composer_reserve_imported_projection_observed(
                c,
                &self.query,
                context.unit,
            ),
        )?;
        reached[4] = true;
        denied(self.projection.check(), "scope_guard_retired")?;
        reached[5] = true;
        unauthorized(super::super::controller::current_effect(
            c,
            &self.original.request_id,
            &self.prepared,
            self.query.now_unix_ms,
            context.unit,
        ))?;
        reached[6] = true;
        denied(c.domain.admit(), "reserve_import_public_denied")?;
        reached[7] = true;
        denied(
            c.domain.admit_semantic(request),
            "reserve_import_public_denied",
        )?;
        reached[8] = true;
        denied(c.domain.fork(), "candidate_member_not_exportable")?;
        denied(
            c.domain.immutable_transfer(),
            "reserve_import_public_denied",
        )?;
        reached[9] = true;
        denied(
            c.host.authorize_read(&c.authority),
            "reserve_import_callback_denied",
        )?;
        reached[10] = true;
        denied(
            c.host.authorize_control(request, &request.control),
            "reserve_import_public_denied",
        )?;
        reached[11] = true;
        denied(
            c.host.profile(profile_ref),
            "reserve_import_callback_denied",
        )?;
        reached[12] = true;
        denied(
            c.host.selected_profile(&self.original.control, profile_ref),
            "reserve_import_callback_denied",
        )?;
        reached[13] = true;
        denied(
            c.host.import_profile(metadata),
            "reserve_import_callback_denied",
        )?;
        reached[14] = true;
        denied(
            c.host.result_store(&metadata.header),
            "reserve_import_callback_denied",
        )?;
        reached[15] = true;
        denied(
            c.host
                .sources(&metadata.header.caller, 1, self.query.now_unix_ms),
            "reserve_import_callback_denied",
        )?;
        reached[16] = true;
        let original_request = self
            .profile
            .selected_request("reserve", &self.prepare.request_ref.id)
            .ok_or(crate::Error("host_gate_original_request"))?;
        denied(
            c.host
                .receipt_response_bound(&self.profile, original_request),
            "reserve_import_callback_denied",
        )?;
        reached[17] = true;
        denied(
            c.host.admission_consent(&metadata.header.caller, 1),
            "reserve_import_callback_denied",
        )?;
        reached[18] = true;
        denied(
            c.host.controller_selection_snapshot(SelectionBinding {
                prepared_ref: &self.prepared,
                effect: &self.prepare,
                profile_ref,
                scope_ref: &pin.scope_ref,
                selection: None,
            }),
            "reserve_import_callback_denied",
        )?;
        reached[19] = true;
        denied(
            c.host
                .controller_semantic_selection_snapshot(SemanticSelectionBinding {
                    request,
                    batch: &self.query.batch_ref,
                    operator: &pin.owner_ref,
                }),
            "reserve_import_public_denied",
        )?;
        c.host.controller_retire_semantic_selection();
        reached[20] = true;
        // LinkedSelectionScope is metadata, not a grant. The wrapper must refuse
        // before consulting a linked registry, including on this unlinked root.
        let linked = LinkedSelectionScope {
            old_batch_ref: self.query.batch_ref.clone(),
            new_batch_ref: self.query.batch_ref.clone(),
            old_vector_ref: c.batches[0].batch.authorized_batch_vector_ref.clone(),
            new_vector_ref: c.batches[0].batch.authorized_batch_vector_ref.clone(),
            predecessor: c.batches[0].pins[3].role.caller.clone(),
            replacement: pin.role.caller.clone(),
            unaffected: c.batches[0].pins[..2].to_vec(),
        };
        let tip = Some(self.tip.clone());
        denied(
            c.host
                .controller_linked_selection_snapshot(LinkedSelectionBinding {
                    scope: &linked,
                    tip: &tip,
                    predecessor_only: true,
                }),
            "reserve_import_callback_denied",
        )?;
        reached[21] = true;
        let a = c.budget.inventory(context.guard)?;
        let r = InventoryRequirement {
            root: &c.root,
            workspace: &c.workspace,
            root_identity: &c.root_identity,
            authority_id: &c.authority,
            history_tip: Some(&self.tip),
            journal_bytes: 0,
            journal_frames: 6,
            reserved_bytes_floor: a.reserved,
            reserved_frames_floor: a.reserved_frames,
            inert_temp_bytes: 0,
            inert_temps: 0,
        };
        denied(
            c.inventory.validate(&r, a),
            "reserve_import_callback_denied",
        )?;
        denied(
            c.inventory.validate_settlement(&r, a),
            "reserve_import_callback_denied",
        )?;
        denied(
            c.inventory.original_owned_files(),
            "reserve_import_callback_denied",
        )?;
        denied(
            c.host.settlement_read_authority(),
            "reserve_import_callback_denied",
        )?;
        reached[22] = true;
        denied(self.old_pin.enter(), "scope_guard_retired")?;
        let never = NeverRestore(Cell::new(0));
        denied(
            ArtifactStore::restore_owned(
                context.guard,
                c.workspace.clone(),
                &c.authority,
                "retired-original",
                serde_json::to_value(&c.root_identity)?,
                serde_json::to_value(&c.root_identity)?,
                vec![],
                &self.tip,
                c.budget.clone(),
                &self.old_pin,
                &never,
            ),
            "scope_guard_retired",
        )?;
        require(never.0.get() == 0, "host_gate_raw_callback")?;
        reached[23] = true;
        require(
            reached.into_iter().all(|v| v)
                && c.budget.inventory(context.guard)? == before
                && self.callbacks.load(Ordering::Acquire) == callbacks
                && store::read_trace::counts().frame_reads == reads,
            "host_gate_entered_side_effect",
        )?;
        packet.check_entered_publication()
    }
}
