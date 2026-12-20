//! The normal program's existing T gateway and actual K verifier/import calls.
use super::*;

enum ImportPolicy {
    Normal,
    #[cfg(all(test, target_os = "linux"))]
    SuccessfulComposerReserve {
        original: Arc<k::EffectBudget>,
        fence: super::super::group_admission::FencePin,
    },
}
#[cfg(all(test, target_os = "linux"))]
enum ImportReadRoute<'a> {
    Ordinary,
    Host(&'a k::host_import::HostImportAccess),
}

/// Borrowed selection only, not group admission or publication/completion proof.
/// The concrete owning actor must admit the group before selecting/verifying and
/// qualify each actual publication plus its independent witness/postchecks.
pub(crate) struct SelectedNativeImportBinding<'a> {
    plan: &'a Plan,
    slot: usize,
    operation: kt::PilotOperation,
    input: &'a NativeInput,
    unit: &'a ControlUnit,
    policy: ImportPolicy,
    #[cfg(all(test, target_os = "linux"))]
    read_route: ImportReadRoute<'a>,
}
#[cfg(all(test, target_os = "linux"))]
impl<'a> SelectedNativeImportBinding<'a> {
    /// Select against an ACTUAL confirmed K preparation and selected request.
    /// This reads metadata only; it never verifies a receipt before group entry.
    pub(crate) fn successful_composer_reserve(
        plan: &'a Plan,
        slot: usize,
        input: &'a NativeInput,
        target: &'a super::super::group_completion::Target,
        engine: &k::NativeCoordination,
        prepared: &ExactRef,
        host: Option<&'a k::host_import::HostImportAccess>,
    ) -> Result<Self> {
        let unit = target.units.t.as_ref();
        let fence = target.fence.clone();
        fence.require_active_reserve()?;
        require(
            unit.stop().installed_normal_fence()?.same(&fence),
            "group_import_original_fence",
        )?;
        let original = unit.controlled_native_budget()?.clone();
        let role = plan
            .roles
            .get(slot)
            .ok_or(crate::Error("group_import_selection"))?;
        require(
            role.purpose == Purpose::Compose
                && input.source_manifest.is_none()
                && input.request["operation"] == "reserve"
                && input.request["caller"] == serde_json::json!(role.caller)
                && input.request["request_id"] == role.keys.reserve,
            "group_import_selection",
        )?;
        let (selected, profile) = match host {
            Some(host) => host.original_request(engine, prepared),
            None => engine.controller_original_request(prepared, &original),
        }
        .map_err(|_| crate::Error("group_import_preparation"))?;
        require(
            selected == input.request && profile == input.profile,
            "group_import_preparation",
        )?;
        Ok(Self {
            plan,
            slot,
            operation: kt::PilotOperation::Reserve,
            input,
            unit,
            policy: ImportPolicy::SuccessfulComposerReserve { original, fence },
            read_route: match host {
                Some(host) => ImportReadRoute::Host(host),
                None => ImportReadRoute::Ordinary,
            },
        })
    }
}

/// Members ONLY: the required T checkpoint, guard/reference retirement and group
/// completion remain the trusted caller's obligation. A port report is DATA.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn import_successful_composer_reserve(
    binding: &SelectedNativeImportBinding<'_>,
    engine: &mut k::NativeCoordination,
    port: &mut dyn CoordinationPort,
    clock: &Clock,
) -> Result<()> {
    require(
        matches!(
            &binding.policy,
            ImportPolicy::SuccessfulComposerReserve { .. }
        ),
        "group_import_policy",
    )?;
    require(
        import_members(binding, engine, port, clock, &mut |_, _| Ok(()))?
            == NativeOutcome::Imported,
        "group_import_policy",
    )
}
/// Regression entry to the EXACT normal member loop; no Pending/WorkerId and no
/// claim that the outer normal checkpoint/scheduler has executed.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn import_normal_reserve_members_only(
    selected: &SelectedNativeImportBinding<'_>,
    engine: &mut k::NativeCoordination,
    port: &mut dyn CoordinationPort,
    clock: &Clock,
) -> Result<bool> {
    let normal = SelectedNativeImportBinding {
        plan: selected.plan,
        slot: selected.slot,
        operation: selected.operation,
        input: selected.input,
        unit: selected.unit,
        policy: ImportPolicy::Normal,
        read_route: ImportReadRoute::Ordinary,
    };
    import_members(&normal, engine, port, clock, &mut |_, _| Ok(()))
        .map(|outcome| outcome == NativeOutcome::RejectedReserve)
}

pub(super) fn native_import_progress(
    engine: &k::NativeCoordination,
    plan: &Plan,
    clock: &Clock,
    unit: &ControlUnit,
) -> Result<kt::Progress> {
    unit.check().inspect_err(|error| {
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "progress_unit_error",
            format_args!("reason={}", error.code()),
        );
        let _ = error;
    })?;
    engine
        .controller_projection(
            &kt::ProgressQuery {
                contract: k::CONTRACT.into(),
                authority_id: plan.coordination_authority_id.clone(),
                batch_ref: plan.batch_ref.clone(),
                now_unix_ms: clock.now()?,
                max_age_ms: plan.limits.batch_ms,
            },
            &*unit.native_budget()?,
        )
        .map(|p| p.progress().clone())
        .map_err(|error| {
            #[cfg(test)]
            phase_diagnostic(
                unit.deadline(),
                "progress_projection_error",
                format_args!("reason={:?}", error.reason),
            );
            let _ = error;
            crate::Error("team_controller_native_unknown")
        })
}

fn import_members(
    binding: &SelectedNativeImportBinding<'_>,
    engine: &mut k::NativeCoordination,
    port: &mut dyn CoordinationPort,
    clock: &Clock,
    after_import: &mut dyn FnMut(
        &str,
        &crate::native_profile::VerifiedNativeEvidence,
    ) -> Result<()>,
) -> Result<NativeOutcome> {
    let unit = binding.unit;
    let role = &binding.plan.roles[binding.slot];
    let operation = if binding.operation == kt::PilotOperation::Reserve {
        "reserve"
    } else {
        "admit"
    };
    for kind in if operation == "reserve" {
        vec!["receipt", "observation"]
    } else {
        vec!["receipt", "observation", "result"]
    } {
        #[cfg(all(test, target_os = "linux"))]
        if let ImportPolicy::SuccessfulComposerReserve { fence, .. } = &binding.policy {
            fence.require_active_reserve()?;
        }
        unit.check()?;
        binding.input.reader.enroll(unit)?;
        #[cfg(all(test, target_os = "linux"))]
        let host = match &binding.read_route {
            ImportReadRoute::Ordinary => None,
            ImportReadRoute::Host(host) => Some(*host),
        };
        #[cfg(all(test, target_os = "linux"))]
        let progress = if let Some(host) = host {
            host.progress(
                engine,
                &kt::ProgressQuery {
                    contract: k::CONTRACT.into(),
                    authority_id: binding.plan.coordination_authority_id.clone(),
                    batch_ref: binding.plan.batch_ref.clone(),
                    now_unix_ms: clock.now()?,
                    max_age_ms: binding.plan.limits.batch_ms,
                },
            )
            .map_err(|_| crate::Error("team_controller_native_unknown"))?
        } else {
            native_import_progress(engine, binding.plan, clock, unit)?
        };
        #[cfg(not(all(test, target_os = "linux")))]
        let progress = native_import_progress(engine, binding.plan, clock, unit)?;
        let attempt = progress
            .attempts
            .iter()
            .find(|a| a.caller == role.caller)
            .ok_or(crate::Error("team_controller_binding"))?;
        #[cfg(all(test, target_os = "linux"))]
        if let ImportPolicy::SuccessfulComposerReserve { original, .. } = &binding.policy {
            require(
                Arc::ptr_eq(original, unit.controlled_native_budget()?)
                    && binding.operation == kt::PilotOperation::Reserve
                    && role.purpose == Purpose::Compose
                    && progress.revision == if kind == "receipt" { 6 } else { 8 }
                    && attempt.assignment_revision == 1
                    && attempt.selection.is_none()
                    && attempt.profile_ref == binding.input.profile
                    && attempt.admission_ref.is_none()
                    && attempt.seal_ref.is_none()
                    && if kind == "receipt" {
                        attempt.reservation_ref.is_none() && attempt.observation.is_none()
                    } else {
                        attempt.reservation_ref.is_some()
                    },
                "group_import_member_binding",
            )?;
        }
        let selector = if kind == "receipt" {
            serde_json::json!({"kind":kind,"request":binding.input.request})
        } else {
            serde_json::json!({"kind":kind,"selector":{"contract":crate::coordination::codec::CONTRACT,"caller":role.caller,"reservation_ref":attempt.reservation_ref}})
        };
        let header = kt::ImportHeader {
            contract: k::CONTRACT.into(),
            authority_id: binding.plan.coordination_authority_id.clone(),
            request_id: format!(
                "normal-import-{operation}-{kind}-{}",
                n::raw_sha256(&encode(&role.caller)?)
            ),
            expected_revision: progress.revision,
            at_unix_ms: clock.now()?,
            caller: role.caller.clone(),
            assignment_revision: attempt.assignment_revision,
            source_manifest_ref: binding.input.source_manifest.clone(),
            profile_ref: binding.input.profile.clone(),
        };
        #[cfg(test)]
        let mut verifying = super::super::measurement::Span::new(
            super::super::measurement::Metric::Verify,
            binding.slot as u16 * 4
                + match kind {
                    "receipt" => 0,
                    "observation" => 1,
                    _ => 2,
                },
        );
        #[cfg(test)]
        port.select_native_read(engine, &header, &*unit.native_budget()?)
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        #[cfg(all(test, target_os = "linux"))]
        if let ImportPolicy::SuccessfulComposerReserve { fence, .. } = &binding.policy {
            fence.require_active_reserve()?;
        }
        let selector = ProofSelector::decode(&encode(&selector)?)?;
        #[cfg(all(test, target_os = "linux"))]
        let verified = if let Some(host) = host {
            host.verify(engine, &header, selector)
        } else {
            engine.controller_verify_native(&header, selector, &*unit.native_budget()?)
        };
        #[cfg(not(all(test, target_os = "linux")))]
        let verified = engine.controller_verify_native(&header, selector, &*unit.native_budget()?);
        let proof = verified.map_err(|_| crate::Error("team_controller_native_unknown"))?;
        #[cfg(test)]
        {
            verifying.finish(super::super::measurement::Status::Ok);
            drop(verifying);
        }
        #[cfg(test)]
        if binding.slot == 3 && !super::super::measurement::enabled() {
            eprintln!(
                "T_NORMAL_VERIFIED kind={kind} remaining_ms={} outcome={}",
                unit.deadline()
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
                proof.record()["receipt"]["outcome"]
            );
        }
        #[cfg(all(test, target_os = "linux"))]
        if matches!(
            &binding.policy,
            ImportPolicy::SuccessfulComposerReserve { .. }
        ) {
            let record = proof.record();
            require(
                record["kind"] == kind
                    && record["origin"] == "controlled_producer"
                    && record["profile_ref"] == serde_json::json!(binding.input.profile)
                    && record["store_binding_ref"] == serde_json::json!(role.store_binding_ref)
                    && record["source_manifest_ref"].is_null()
                    && record["seal"].is_null()
                    && record["result_artifact_ref"].is_null(),
                "group_import_unsupported_evidence",
            )?;
            if kind == "receipt" {
                let receipt = &record["receipt"];
                require(
                    record["selector"]["request"] == binding.input.request
                        && receipt["operation"] == "reserve"
                        && receipt["caller"] == serde_json::json!(role.caller)
                        && receipt["request_id"] == binding.input.request["request_id"]
                        && receipt["request_sha256"]
                            == crate::coordination::codec::structured_hash(
                                "reserve",
                                &binding.input.request,
                            )?
                        && receipt["outcome"] == "reserved"
                        && receipt["facts"]["execution_authorized"] == false,
                    "group_import_successful_reserve_required",
                )?;
            }
            let observation = &record["observation"];
            require(
                (kind == "receipt" && observation.is_null())
                    || (observation["caller"] == serde_json::json!(role.caller)
                        && observation["state"] == "reserved"
                        && observation["admission_ref"].is_null()
                        && observation["execution_id"].is_null()
                        && observation["cancellation_ref"].is_null()
                        && observation["result_ref"].is_null()
                        && observation["local_termination"] == "not_observed"
                        && (kind == "receipt"
                            || observation["reservation_ref"]
                                == serde_json::json!(attempt.reservation_ref))),
                "group_import_reserved_observation_required",
            )?;
        }
        let rejected_reserve = binding.operation == kt::PilotOperation::Reserve
            && kind == "receipt"
            && proof.record()["receipt"]["outcome"] == "rejected";
        #[cfg(test)]
        let mut importing = super::super::measurement::Span::new(
            super::super::measurement::Metric::Import,
            binding.slot as u16 * 4
                + match kind {
                    "receipt" => 0,
                    "observation" => 1,
                    _ => 2,
                },
        );
        // Ordinary import performs its required re-verification outside the
        // guard. The concrete group port must also save/validate its witness.
        #[cfg(all(test, target_os = "linux"))]
        if let ImportPolicy::SuccessfulComposerReserve { fence, .. } = &binding.policy {
            fence.require_active_reserve()?;
        }
        let result = port
            .import(engine, header, &proof, &*unit.native_budget()?)
            .map_err(|error| {
                #[cfg(test)]
                phase_diagnostic(
                    unit.deadline(),
                    "import_error",
                    format_args!(
                        "slot={} operation={:?} kind={kind} reason={:?}",
                        binding.slot, binding.operation, error.reason
                    ),
                );
                let _ = error;
                crate::Error("team_controller_native_unknown")
            })?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "import_return",
            format_args!(
                "slot={} operation={:?} kind={kind} durability={:?} outcome={:?} reason={:?}",
                binding.slot,
                binding.operation,
                result.durability,
                result.receipt.outcome,
                result.receipt.reason
            ),
        );
        NormalRun::recorded(&result)?;
        after_import(kind, &proof)?;
        #[cfg(test)]
        {
            importing.finish(super::super::measurement::Status::Ok);
            drop(importing);
        }
        if rejected_reserve {
            return Ok(NativeOutcome::RejectedReserve);
        }
    }
    Ok(NativeOutcome::Imported)
}

impl NormalRun<'_> {
    pub(super) fn launch(
        &mut self,
        slot: usize,
        operation: kt::PilotOperation,
        pool: &mut WorkerPool,
        overlap: bool,
    ) -> Result<(Pending, Option<ControlledBarrier>)> {
        #[cfg(test)]
        let mut timing = super::super::measurement::Span::new(
            super::super::measurement::Metric::ControlUnit,
            16 + slot as u16 * 4 + u16::from(operation == kt::PilotOperation::Admit),
        );
        let unit = self.unit()?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "launch_effect_start",
            format_args!("slot={slot} operation={operation:?}"),
        );
        self.inputs.current_plan(&self.plan, &unit)?;
        let input = self
            .inputs
            .effect(slot, operation, self.engine, self.clock.now()?, &unit)?;
        #[cfg(test)]
        let mut input = input;
        input.reader.enroll(&unit)?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "launch_effect_end",
            format_args!("slot={slot} operation={operation:?}"),
        );
        let progress = self.progress(&unit)?;
        let role = &self.plan.roles[slot];
        let assignment = progress
            .attempts
            .iter()
            .find(|a| a.caller == role.caller)
            .ok_or(crate::Error("team_controller_binding"))?;
        let name = match operation {
            kt::PilotOperation::Reserve => "reserve",
            kt::PilotOperation::Admit => "admit",
            _ => return Err(crate::Error("team_controller_binding")),
        };
        let key = if operation == kt::PilotOperation::Reserve {
            &role.keys.reserve
        } else {
            &role.keys.admit
        };
        require(
            input.request["request_id"] == *key
                && input.request["caller"] == serde_json::json!(role.caller)
                && (operation != kt::PilotOperation::Admit
                    || input.request["payload"]["provider"] == serde_json::json!(role.provider)),
            "team_controller_binding",
        )?;
        let digest = crate::coordination::codec::structured_hash(name, &input.request)?;
        let prepared_key = format!("normal-prepare-{}", n::raw_sha256(key.as_bytes()));
        let prepared = self
            .apply(
                &k::Request {
                    contract: k::CONTRACT.into(),
                    authority_id: self.plan.coordination_authority_id.clone(),
                    request_id: prepared_key.clone(),
                    expected_revision: progress.revision,
                    at_unix_ms: self.clock.now()?,
                    control: kt::Control::PrepareEffect(kt::PrepareEffect {
                        caller: role.caller.clone(),
                        assignment_revision: assignment.assignment_revision,
                        operation,
                        request_ref: ExactRef {
                            id: key.clone(),
                            sha256: digest.clone(),
                        },
                        request_sha256: digest,
                    }),
                },
                &unit,
            )?
            .receipt
            .record_ref
            .ok_or(crate::Error("team_controller_native_unknown"))?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "launch_prepare_end",
            format_args!("slot={slot} operation={operation:?}"),
        );
        let selected = SelectedWorker::select(
            input.executable.try_clone()?,
            input.source.clone(),
            input.build.clone(),
            MIB,
        )?;
        let current = self
            .engine
            .controller_current_effect(
                &prepared_key,
                &prepared,
                self.clock.now()?,
                &Self::budget(&unit)?,
            )
            .map_err(|_| crate::Error("team_controller_native_unknown"))?;
        let reader = QualifiedReader::selected(current.profile(), &input.reader)?;
        let frozen = FrozenEffect::freeze_current(
            current,
            &prepared_key,
            &reader,
            self.clock.now()?,
            &unit,
        )?;
        let context = EffectContext {
            owner: self.owner,
            reader: &reader,
            unit: &unit,
            clock: self.clock,
        };
        let permit = frozen
            .claim(
                self.journal,
                self.engine,
                &context,
                &crate::storage::SystemEvidenceIo,
            )?
            .ok_or(crate::Error("team_controller_effect_spent"))?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "launch_claim_end",
            format_args!("slot={slot} operation={operation:?}"),
        );
        let worker_input = freeze_input(&permit, self.journal.root())?;
        #[cfg(test)]
        let worker_input = if let Some((state, outcome)) = input.publication.take() {
            worker_input.controlled_publish(self.journal.root(), state, &input.request, &outcome)?
        } else {
            worker_input
        };
        let (worker_input, barrier) = controlled_barrier(worker_input, overlap)?;
        #[cfg(test)]
        self.inputs.claimed(slot, operation)?;
        let deadline = if operation == kt::PilotOperation::Reserve {
            Instant::now() + Duration::from_secs(3)
        } else {
            Instant::now() + Duration::from_millis(self.plan.limits.admit_wait_ms)
        };
        let child = frozen.invoke(permit, self.engine, &selected, worker_input, &context)?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "launch_invoke_end",
            format_args!("slot={slot} operation={operation:?}"),
        );
        let id = pool.insert(child)?;
        #[cfg(test)]
        timing.finish(super::super::measurement::Status::Ok);
        Ok((
            Pending {
                id,
                slot,
                input,
                operation,
                deadline,
            },
            barrier,
        ))
    }
    fn import(&mut self, pending: &Pending, unit: &ControlUnit) -> Result<NativeOutcome> {
        let role = &self.plan.roles[pending.slot];
        let operation = if pending.operation == kt::PilotOperation::Reserve {
            "reserve"
        } else {
            "admit"
        };
        let binding = SelectedNativeImportBinding {
            plan: &self.plan,
            slot: pending.slot,
            operation: pending.operation,
            input: &pending.input,
            unit,
            policy: ImportPolicy::Normal,
            #[cfg(all(test, target_os = "linux"))]
            read_route: ImportReadRoute::Ordinary,
        };
        #[cfg(test)]
        let inputs = &*self.inputs;
        #[cfg(test)]
        let root = self.journal.root();
        let outcome = import_members(
            &binding,
            self.engine,
            self.port,
            self.clock,
            &mut |kind, proof| {
                #[cfg(test)]
                if pending.slot == 0
                    && operation == "admit"
                    && kind == "observation"
                    && matches!(inputs.controlled_selection_fault(), 150 | 151)
                {
                    require(
                        proof.record()["observation"]["state"] == "running",
                        "controlled_dispatcher_running_required",
                    )?;
                    std::fs::write(
                        root.join("dispatcher-native-running-imported"),
                        b"actual committed K Admit and running observation before result import",
                    )?;
                    if inputs.controlled_selection_fault() == 151 {
                        // Actual controller failure after verified native imports.
                        // Unwinding reaps its OWN workers and joins its OWN monitor;
                        // no finalization receipt or fence-release proof is emitted.
                        panic!("controlled dispatcher crash after native running import");
                    }
                    loop {
                        unit.check()?;
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                let _ = (kind, proof);
                Ok(())
            },
        )?;
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "import_checkpoint_start",
            format_args!("slot={} operation={:?}", pending.slot, pending.operation),
        );
        #[cfg(test)]
        let mut checkpoint_time = super::super::measurement::Span::new(
            super::super::measurement::Metric::Checkpoint,
            pending.slot as u16,
        );
        let checkpoint = import_checkpoint(
            self.journal,
            self.engine,
            format!(
                "normal-result-{operation}-{}",
                n::raw_sha256(&encode(&role.caller)?)
            ),
            self.clock.now()?,
            unit,
        );
        #[cfg(test)]
        match &checkpoint {
            Ok(result) => phase_diagnostic(
                unit.deadline(),
                "import_checkpoint_end",
                format_args!(
                    "slot={} operation={:?} durability={:?} outcome={:?} reason={:?}",
                    pending.slot,
                    pending.operation,
                    result.durability,
                    result.receipt.outcome,
                    result.receipt.reason
                ),
            ),
            Err(error) => phase_diagnostic(
                unit.deadline(),
                "import_checkpoint_end",
                format_args!(
                    "slot={} operation={:?} reason={}",
                    pending.slot,
                    pending.operation,
                    error.code()
                ),
            ),
        }
        checkpoint?;
        #[cfg(test)]
        checkpoint_time.finish(super::super::measurement::Status::Ok);
        Ok(outcome)
    }
    pub(super) fn collect(
        &mut self,
        pool: &mut WorkerPool,
        mut pending: Vec<Pending>,
        sibling_events: bool,
        barriers: &mut [ControlledBarrier],
    ) -> Result<NativeOutcome> {
        #[cfg(test)]
        let mut waiting =
            super::super::measurement::Span::new(super::super::measurement::Metric::NativeWait, 0);
        let mut outcome = NativeOutcome::Imported;
        while !pending.is_empty() {
            if pending.iter().any(|child| Instant::now() >= child.deadline) {
                self.owner.stop();
                pool.begin_stop();
                return Err(crate::Error("team_controller_deadline"));
            }
            for (id, poll) in self.owner.poll_workers(pool, self.clock)? {
                if poll == WorkerPoll::Pending {
                    continue;
                }
                let index = pending
                    .iter()
                    .position(|p| p.id == id)
                    .ok_or(crate::Error("team_worker_binding"))?;
                let completed = pending.remove(index);
                // ACK loss never creates another prepare/invocation/key.
                require(
                    Instant::now() < completed.deadline,
                    "team_controller_deadline",
                )?;
                #[cfg(test)]
                let mut bundle = super::super::measurement::Span::new(
                    super::super::measurement::Metric::ImportBundle,
                    completed.slot as u16,
                );
                let unit = self.unit()?;
                if self.import(&completed, &unit)? == NativeOutcome::RejectedReserve {
                    outcome = NativeOutcome::RejectedReserve;
                }
                #[cfg(test)]
                {
                    bundle.finish(super::super::measurement::Status::Ok);
                    drop(bundle);
                }
                #[cfg(test)]
                let keep_reaped = outcome == NativeOutcome::RejectedReserve
                    && self.inputs.controlled_selection_fault() == 32;
                #[cfg(not(test))]
                let keep_reaped = false;
                if !keep_reaped {
                    pool.retire(&id)?;
                }
                if sibling_events {
                    self.report(Material::SiblingResult, pool)?;
                }
                if sibling_events && pending.len() == 1 {
                    #[cfg(test)]
                    std::fs::write(self.journal.root().join("normal-first-result"), b"first native result verified and imported while sibling held at readiness")?;
                    release_siblings(barriers)?;
                }
            }
            if !pending.is_empty() {
                self.unit()?.pause()?;
            }
        }
        #[cfg(test)]
        waiting.finish(super::super::measurement::Status::Ok);
        Ok(outcome)
    }
    pub(super) fn single(
        &mut self,
        slot: usize,
        operation: kt::PilotOperation,
        pool: &mut WorkerPool,
    ) -> Result<NativeOutcome> {
        let (pending, _) = self.launch(slot, operation, pool, false)?;
        self.collect(pool, vec![pending], false, &mut [])
    }
}
