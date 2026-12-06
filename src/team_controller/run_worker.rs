//! The normal program's existing T gateway and actual K verifier/import calls.
use super::*;

impl NormalRun<'_> {
    pub(super) fn launch(
        &mut self,
        slot: usize,
        operation: kt::PilotOperation,
        pool: &mut WorkerPool,
        overlap: bool,
    ) -> Result<(Pending, Option<ControlledBarrier>)> {
        let unit = self.unit()?;
        self.inputs.current_plan(&self.plan, &unit)?;
        let input = self
            .inputs
            .effect(slot, operation, self.engine, self.clock.now()?, &unit)?;
        #[cfg(test)]
        let mut input = input;
        input.reader.enroll(&unit)?;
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
        let id = pool.insert(child)?;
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
        let mut rejected = false;
        let role = &self.plan.roles[pending.slot];
        let operation = if pending.operation == kt::PilotOperation::Reserve {
            "reserve"
        } else {
            "admit"
        };
        for kind in if operation == "reserve" {
            vec!["receipt", "observation"]
        } else {
            vec!["receipt", "observation", "result"]
        } {
            unit.check()?;
            pending.input.reader.enroll(unit)?;
            let progress = self.progress(unit)?;
            let attempt = progress
                .attempts
                .iter()
                .find(|a| a.caller == role.caller)
                .ok_or(crate::Error("team_controller_binding"))?;
            let selector = if kind == "receipt" {
                serde_json::json!({"kind":kind,"request":pending.input.request})
            } else {
                serde_json::json!({"kind":kind,"selector":{"contract":crate::coordination::codec::CONTRACT,"caller":role.caller,"reservation_ref":attempt.reservation_ref}})
            };
            let header = kt::ImportHeader {
                contract: k::CONTRACT.into(),
                authority_id: self.plan.coordination_authority_id.clone(),
                request_id: format!(
                    "normal-import-{operation}-{kind}-{}",
                    n::raw_sha256(&encode(&role.caller)?)
                ),
                expected_revision: progress.revision,
                at_unix_ms: self.clock.now()?,
                caller: role.caller.clone(),
                assignment_revision: attempt.assignment_revision,
                source_manifest_ref: pending.input.source_manifest.clone(),
                profile_ref: pending.input.profile.clone(),
            };
            #[cfg(test)]
            self.port
                .select_native_read(self.engine, &header, &Self::budget(unit)?)
                .map_err(|_| crate::Error("team_controller_native_unknown"))?;
            let proof = self
                .engine
                .controller_verify_native(
                    &header,
                    ProofSelector::decode(&encode(&selector)?)?,
                    &Self::budget(unit)?,
                )
                .map_err(|_| crate::Error("team_controller_native_unknown"))?;
            #[cfg(test)]
            if pending.slot == 3 {
                eprintln!(
                    "T_NORMAL_VERIFIED kind={kind} remaining_ms={} outcome={}",
                    unit.deadline()
                        .saturating_duration_since(Instant::now())
                        .as_millis(),
                    proof.record()["receipt"]["outcome"]
                );
            }
            let rejected_reserve = pending.operation == kt::PilotOperation::Reserve
                && kind == "receipt"
                && proof.record()["receipt"]["outcome"] == "rejected";
            let result = self
                .port
                .import(self.engine, header, &proof, &Self::budget(unit)?)
                .map_err(|error| {
                    #[cfg(test)]
                    phase_diagnostic(
                        unit.deadline(),
                        "import_error",
                        format_args!(
                            "slot={} operation={:?} kind={kind} reason={:?}",
                            pending.slot, pending.operation, error.reason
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
                    pending.slot,
                    pending.operation,
                    result.durability,
                    result.receipt.outcome,
                    result.receipt.reason
                ),
            );
            Self::recorded(&result)?;
            if rejected_reserve {
                rejected = true;
                break;
            }
        }
        #[cfg(test)]
        phase_diagnostic(
            unit.deadline(),
            "import_checkpoint_start",
            format_args!("slot={} operation={:?}", pending.slot, pending.operation),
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
        Ok(if rejected {
            NativeOutcome::RejectedReserve
        } else {
            NativeOutcome::Imported
        })
    }
    pub(super) fn collect(
        &mut self,
        pool: &mut WorkerPool,
        mut pending: Vec<Pending>,
        sibling_events: bool,
        barriers: &mut [ControlledBarrier],
    ) -> Result<NativeOutcome> {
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
                let unit = self.unit()?;
                if self.import(&completed, &unit)? == NativeOutcome::RejectedReserve {
                    outcome = NativeOutcome::RejectedReserve;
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
