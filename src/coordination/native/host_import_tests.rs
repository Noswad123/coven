//! Prospective terminal bridge cases. No case is evidence until reviewed/executed.
use super::*;
use crate::coordination::native::positive_inventory::{OriginalFilePolicy, OriginalOwnedFile};
use std::collections::BTreeMap;
use std::os::unix::fs::OpenOptionsExt;

pub(super) struct TerminalBaseline {
    disk: DiskInventory,
    immutable_inputs: Vec<PathBuf>,
}
impl TerminalBaseline {
    pub(super) fn for_plan(disk: DiskInventory, plan: &team::Plan) -> crate::Result<Self> {
        let roles = [
            ("a", team::Purpose::Contribute),
            ("b", team::Purpose::Contribute),
            ("c", team::Purpose::Compose),
            ("d", team::Purpose::Verify),
        ];
        require(plan.roles.len() == roles.len(), "host_original_roles")?;
        let mut immutable_inputs = vec![PathBuf::from("coven.json")];
        for (role, (name, purpose)) in plan.roles.iter().zip(roles) {
            require(
                role.caller == who(name) && role.purpose == purpose,
                "host_original_roles",
            )?;
            for binary in ["coven", "djinn"] {
                immutable_inputs.push(PathBuf::from(format!(
                    "{binary}-{}",
                    role.caller.assignment_id
                )));
            }
            if role.purpose == team::Purpose::Compose {
                immutable_inputs.push(PathBuf::from(format!(
                    "runtime-{}.json",
                    role.caller.assignment_id
                )));
            }
        }
        Ok(Self {
            disk,
            immutable_inputs,
        })
    }
}
impl InventoryHost for TerminalBaseline {
    fn validate(
        &self,
        r: &InventoryRequirement<'_>,
        actual: BudgetInventory,
    ) -> crate::Result<Vec<u64>> {
        self.disk.verify(r, actual)
    }
    fn original_owned_files(&self) -> crate::Result<Vec<OriginalOwnedFile>> {
        let evidence = self.disk.evidence()?;
        let mut selected = BTreeMap::<PathBuf, bool>::new();
        let frames = evidence["frames"]
            .as_array()
            .ok_or(crate::Error("host_original_frames"))?;
        require(frames.len() == 6, "host_original_frames")?;
        for (index, frame) in frames.iter().enumerate() {
            check_leaf(&self.disk.root, &frame["leaf"])?;
            require(
                frame["leaf"]["relative"].as_str() == store::path(index as u64 + 1).to_str(),
                "host_original_frames",
            )?;
            selected.insert(
                PathBuf::from(
                    frame["leaf"]["relative"]
                        .as_str()
                        .ok_or(crate::Error("host_original_path"))?,
                ),
                true,
            );
        }
        let owner = self
            .disk
            .directory
            .strip_prefix(&self.disk.root)
            .map_err(|_| crate::Error("host_original_owner"))?;
        for name in ["catalog.json", "evidence.json"] {
            selected.insert(owner.join(name), false);
        }
        for relative in &self.immutable_inputs {
            selected.insert(relative.clone(), false);
        }
        require(
            selected.len() == crate::coordination::native::host_import::ORIGINAL_FILE_COUNT,
            "host_original_roster",
        )?;
        // The selected mutable domain FD, T ownership log, T frames and T catalog
        // are explicitly NOT immutable baseline files. Selector is its own H role.
        // Task-ledger bindings retain their separate WorkspaceBindingCapture;
        // no duplicate physical copy or second O adoption is made here.
        selected
            .into_iter()
            .map(|(relative, accounted)| {
                let file = fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                    .open(self.disk.root.join(&relative))?;
                let policy = if accounted {
                    OriginalFilePolicy::NativeImmutable
                } else if relative.starts_with(owner) {
                    OriginalFilePolicy::PrivateWitness
                } else {
                    OriginalFilePolicy::SelectedConfig
                };
                Ok(OriginalOwnedFile {
                    relative,
                    file,
                    accounted,
                    policy,
                })
            })
            .collect()
    }
}

fn terminal(fault: group::Fault) -> (group::Audit, tempfile::TempDir, tempfile::TempDir) {
    let Prepared {
        root,
        inventory,
        seed,
        mut plan,
        ..
    } = Case::prepare(None);
    plan.roles[2].keys.reserve = "reserve-c".into();
    let (mut parent, admission) =
        gt::Parent::prepare_terminal(root.path(), inventory.path(), plan.clone()).unwrap();
    let audit = group::run_terminal(
        Seed {
            original: seed,
            plan,
            rejected: false,
            fault,
            terminal: true,
        },
        &mut parent,
        admission,
        fault,
    )
    .unwrap();
    crate::coordination::native::host_import::audit::emit(fault, &audit);
    assert!(audit.custody.released && audit.custody.joined && audit.custody.drained);
    assert!(!root.path().join(store::path(11)).exists());
    (audit, root, inventory)
}

#[test]
fn terminal_two_real_host_acks_checkpoint_and_completion_without_continuation() {
    let (audit, root, _) = terminal(group::Fault::None);
    assert_eq!(audit.error, None);
    assert_eq!(audit.admission, group::AdmissionTruth::TerminalClosed);
    assert!(
        audit.qualification.completion_issued
            && audit.qualification.parent_retired
            && audit.qualification.actor_read
            && audit.qualification.consumed
            && audit.qualification.parent_accepted
    );
    assert!(!audit.qualification.g2_qualified && !audit.publication.g2.attempted);
    let host = audit.publication.host.as_ref().unwrap();
    assert_eq!(host.ledger_records, 6);
    assert_eq!(host.qualified_members, 2);
    assert_eq!(host.owned_frame_fds, 4);
    assert_eq!(host.w, 32768);
    assert_eq!(host.native_frame_limit, 8192);
    assert_eq!(host.ledger_body_limit, 4096);
    assert_eq!(host.h, host.o + 77824);
    assert_eq!(host.invoice_bytes, host.o + 110592);
    assert_eq!(host.new_final_frames, 0);
    assert_eq!(host.temp_promises, 4);
    assert_eq!(host.ordinary_callback_denials, [4, 4]);
    assert!(host.entered_checks.iter().flatten().all(|n| *n > 0));
    assert!(
        host.frame_bytes
            .iter()
            .all(|n| n.is_some_and(|n| n <= 8192))
    );
    let final_account = audit.publication.members[1]
        .qualified_accounting
        .as_ref()
        .unwrap();
    assert_eq!(final_account.inventory.frames, 30);
    assert_eq!(final_account.inventory.reserved_frames, 20);
    assert_eq!(final_account.inventory.temps, 4);
    assert_eq!(final_account.inventory.selected, (0, 0));
    assert_eq!(final_account.claimed, (32768, 0));
    assert_eq!(
        final_account.inventory.retained + final_account.inventory.reserved,
        host.base_retained + 10 * MIB + host.invoice_bytes
    );
    assert!(root.path().join(store::path(10)).is_file());
}

#[test]
fn terminal_shared_post_commit_qualification_refusal_retains_committed_but_unqualified() {
    let (audit, _, _) = terminal(group::Fault::ParentAfterCommit);
    assert!(audit.publication.t.ordinary.is_some());
    assert!(!audit.publication.t.log_poisoned);
    assert!(!audit.qualification.completion_issued && audit.fenced);
    assert_eq!(audit.publication.host.as_ref().unwrap().ledger_records, 6);
}

#[test]
fn terminal_parent_retirement_and_original_t_fork_are_required() {
    for fault in [
        group::Fault::EarlyRetirement,
        group::Fault::ForkLogInode,
        group::Fault::ForkLogPrefix,
        group::Fault::ExtraTFrame,
        group::Fault::ForeignCheckpoint,
    ] {
        let (audit, _, _) = terminal(fault);
        assert!(audit.probe.fault_hit.load(Ordering::Acquire));
        assert!(audit.error.is_some() && !audit.qualification.consumed && audit.fenced);
        assert_eq!(
            audit.publication.host.as_ref().unwrap().qualified_members,
            2
        );
        let source = audit
            .publication
            .host
            .as_ref()
            .unwrap()
            .actor_error_code
            .as_deref();
        let expected = match fault {
            group::Fault::EarlyRetirement => "group_parent_aliases",
            group::Fault::ForkLogInode => "group_checkpoint_selected_file",
            group::Fault::ForkLogPrefix => "group_checkpoint_original_log_prefix",
            group::Fault::ExtraTFrame => "group_checkpoint_namespace",
            group::Fault::ForeignCheckpoint => "group_checkpoint_expected_refs",
            _ => unreachable!(),
        };
        assert_eq!(source, Some(expected));
        assert!(audit.qualification.completion_issued && audit.qualification.parent_retired);
        assert_eq!(
            audit.probe.actor_read_started.load(Ordering::Acquire),
            fault != group::Fault::EarlyRetirement
        );
        assert!(!audit.qualification.actor_read);
        assert!(!audit.probe.retired_binding_checked.load(Ordering::Acquire));
    }
}

#[test]
fn terminal_original_stop_owner_and_clock_cannot_be_renewed() {
    for fault in [
        group::Fault::OwnerDrop,
        group::Fault::StopClone,
        group::Fault::RawStop,
        group::Fault::ClockRegress,
        group::Fault::ClockExpired,
        group::Fault::GateBusy,
        group::Fault::GatePoison,
        group::Fault::ForeignClock,
    ] {
        let (audit, _, _) = terminal(fault);
        assert!(audit.probe.fault_hit.load(Ordering::Acquire));
        assert!(audit.error.is_some() && !audit.qualification.consumed && audit.fenced);
        assert!(audit.qualification.completion_issued && audit.qualification.parent_retired);
        let final_tail = matches!(
            fault,
            group::Fault::GateBusy
                | group::Fault::GatePoison
                | group::Fault::ClockRegress
                | group::Fault::ClockExpired
        );
        assert_eq!(audit.qualification.actor_read, final_tail);
        assert_eq!(
            audit.probe.actor_read_started.load(Ordering::Acquire),
            final_tail
        );
        assert_eq!(
            audit.probe.actor_resources_checked.load(Ordering::Acquire),
            final_tail
        );
        assert_eq!(
            audit.probe.retired_binding_checked.load(Ordering::Acquire),
            final_tail
        );
        assert_eq!(
            audit.probe.gate_try_reached.load(Ordering::Acquire),
            final_tail
        );
        let expected = match fault {
            group::Fault::GateBusy | group::Fault::GatePoison => "group_owner_gate_unavailable",
            group::Fault::ClockRegress | group::Fault::ClockExpired => {
                "group_original_material_clock"
            }
            group::Fault::ForeignClock => "group_original_clock_identity",
            _ => "team_controller_stopped",
        };
        assert_eq!(
            audit
                .publication
                .host
                .as_ref()
                .unwrap()
                .actor_error_code
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn terminal_lost_completion_never_succeeds_from_cold_commit_data() {
    for fault in [
        group::Fault::DropCompletion,
        group::Fault::LateCompletion,
        group::Fault::ParentPanic,
    ] {
        let (audit, _, _) = terminal(fault);
        assert!(audit.error.is_some() && !audit.qualification.consumed && audit.fenced);
        assert_eq!(audit.publication.host.as_ref().unwrap().ledger_records, 6);
        assert!(audit.probe.fault_hit.load(Ordering::Acquire));
        assert!(audit.publication.t.ordinary.is_some());
        assert!(audit.probe.projection_acquired.load(Ordering::Acquire));
        assert!(audit.qualification.parent_retired);
        if fault != group::Fault::ParentPanic {
            assert!(audit.qualification.completion_issued);
            assert!(audit.publication.parent_qualification_error.is_none());
            assert_eq!(
                audit
                    .publication
                    .host
                    .as_ref()
                    .unwrap()
                    .actor_error_code
                    .as_deref(),
                Some(if fault == group::Fault::DropCompletion {
                    "group_completion_missing"
                } else {
                    "team_controller_deadline"
                })
            );
        } else {
            assert_eq!(
                audit.publication.parent_qualification_error,
                Some("group_parent_panicked")
            );
        }
        assert!(!audit.publication.g2.attempted && !audit.qualification.g2_qualified);
    }
}

#[test]
fn terminal_physical_prefixes_never_mint_an_ack_after_lost_qualification() {
    for (fault, records, members, fds) in [
        (group::Fault::HostAfterStage, 1, 0, 1),
        (group::Fault::HostAfterConfirm, 2, 0, 2),
        (group::Fault::HostCommitAckLost, 3, 0, 2),
        (group::Fault::HostSecondBodyOversize, 3, 1, 2),
        (group::Fault::HostWrongConfirmFd, 2, 0, 2),
        (group::Fault::HostAfterCleanup, 1, 0, 1),
        (group::Fault::HostStageAckBodyOversize, 1, 0, 1),
        (group::Fault::HostCommitBodyOversize, 2, 0, 2),
    ] {
        let (audit, _, _) = terminal(fault);
        assert!(audit.probe.fault_hit.load(Ordering::Acquire));
        assert!(audit.error.is_some() && audit.fenced);
        assert!(!audit.qualification.completion_issued && !audit.qualification.consumed);
        let h = audit.publication.host.as_ref().unwrap();
        assert_eq!(h.ledger_records, records);
        assert_eq!(h.qualified_members, members);
        assert_eq!(h.owned_frame_fds, fds);
        let expected_error = match fault {
            group::Fault::HostAfterStage | group::Fault::HostAfterConfirm => {
                "host_import_publication_ack_lost"
            }
            group::Fault::HostCommitAckLost => "host_import_commit_ack_lost",
            group::Fault::HostSecondBodyOversize
            | group::Fault::HostStageAckBodyOversize
            | group::Fault::HostCommitBodyOversize => "host_import_ledger_body_bound",
            group::Fault::HostWrongConfirmFd => "host_import_owned_file",
            group::Fault::HostAfterCleanup => "host_import_cleanup_ack_lost",
            _ => unreachable!(),
        };
        assert_eq!(h.publication_error_code.as_deref(), Some(expected_error));
        assert!(h.ledger_bytes <= 65536);
        let a = audit.publication.after_error.as_ref().unwrap();
        assert_eq!(a.inventory.frames, 30);
        assert_eq!(a.inventory.temps, 4);
        assert_eq!(a.inventory.selected, (0, 0));
        assert_eq!(
            a.inventory.retained + a.inventory.reserved,
            h.base_retained + 10 * MIB + h.invoice_bytes
        );
    }
}

#[test]
fn terminal_temporary_outcomes_preserve_exact_claim_and_owned_fd_custody() {
    for (fault, unresolved, owned) in [
        (group::Fault::HostUnknownTemporary, true, 0),
        (group::Fault::HostProvenUncreated, false, 0),
        (group::Fault::HostCreatedUnknown, true, 1),
    ] {
        let (audit, _, _) = terminal(fault);
        assert!(
            audit.error.is_some() && audit.fenced && audit.probe.fault_hit.load(Ordering::Acquire)
        );
        let h = audit.publication.host.as_ref().unwrap();
        assert_eq!(h.ledger_records, 1);
        assert_eq!(h.qualified_members, 0);
        assert_eq!(h.retained_temp_claims[0], Some(unresolved));
        assert_eq!(h.owned_frame_fds, owned);
        let a = &audit.publication.after_error.as_ref().unwrap().inventory;
        assert_eq!(a.temps, 4);
        assert_eq!(a.frames, 30);
        assert_eq!(
            a.retained + a.reserved,
            h.base_retained + 10 * MIB + h.invoice_bytes
        );
        assert!(a.retained >= h.base_retained + h.h + h.settled_final_bytes);
        assert_eq!(a.reserved_frames, 24 - h.settled_final_frames);
    }
}

#[test]
fn terminal_cleaned_working_bytes_are_not_available_to_native_final_claims() {
    let (audit, _, _) = terminal(group::Fault::HostStealWorking);
    assert_eq!(audit.error, None);
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert_eq!(
        audit
            .publication
            .host
            .as_ref()
            .unwrap()
            .working_steal_denied,
        Some(true)
    );
    assert_eq!(
        audit.publication.members[1]
            .qualified_accounting
            .as_ref()
            .unwrap()
            .claimed,
        (32768, 0)
    );
}

#[test]
fn terminal_member_two_failure_keeps_real_member_one_and_original_host() {
    for (fault, records, qualified, physical) in [
        (group::Fault::Member2BeforeWrite, 3, 1, 8),
        (group::Fault::Member2Witness, 6, 2, 10),
        (group::Fault::FenceBetweenMembers, 3, 1, 8),
        (group::Fault::ForeignGroup, 6, 2, 10),
        (group::Fault::ForeignUnit, 6, 2, 10),
    ] {
        let (audit, root, _) = terminal(fault);
        assert!(
            audit.error.is_some() && audit.fenced && audit.probe.fault_hit.load(Ordering::Acquire)
        );
        let h = audit.publication.host.as_ref().unwrap();
        assert_eq!(h.ledger_records, records);
        assert_eq!(h.qualified_members, qualified);
        assert!(root.path().join(store::path(physical)).exists());
        assert!(!audit.qualification.consumed);
        if fault == group::Fault::Member2Witness {
            assert_eq!(audit.probe.members.load(Ordering::Acquire), 1);
            assert_eq!(h.qualified_members, 2);
            let observation = &audit.publication.members[1];
            assert_eq!(observation.error, Some("group_host_member2_witness"));
            assert_eq!(
                h.actor_error_code.as_deref(),
                Some("team_controller_native_unknown")
            );
            assert_eq!(audit.error, Some("team_controller_native_unknown"));
            assert!(h.publication_error_code.is_none());
            assert!(observation.attempted);
            let report = observation.report.as_ref().unwrap();
            assert_eq!(report.receipt.outcome, Outcome::Recorded);
            assert_eq!(report.durability, Durability::Committed);
            assert_eq!(report.current_revision, 10);
            assert!(!observation.witness);
            assert!(observation.after.is_none() && observation.qualified_accounting.is_none());
            let receipt = &audit.publication.members[0];
            assert!(receipt.witness && receipt.qualified_accounting.is_some());
            assert!(receipt.error.is_none());
            assert_eq!(h.ledger_records, 6);
            assert_eq!(h.owned_frame_fds, 4);
            assert_eq!(h.settled_final_frames, 4);
            assert_eq!(h.retained_temp_claims, [Some(false); 4]);
            let retained = audit.publication.after_error.as_ref().unwrap();
            assert_eq!(retained.inventory.frames, 30);
            assert_eq!(retained.inventory.reserved_frames, 20);
            assert_eq!(retained.inventory.temps, 4);
            assert_eq!(retained.inventory.selected, (0, 0));
            assert_eq!(retained.claimed, (32768, 0));
            assert_eq!(
                retained.inventory.retained,
                h.base_retained + h.h + h.settled_final_bytes
            );
            assert_eq!(
                retained.inventory.reserved,
                10 * MIB + h.w - h.settled_final_bytes
            );
            assert_eq!(
                retained.inventory.retained + retained.inventory.reserved,
                h.base_retained + 10 * MIB + h.invoice_bytes
            );
            assert!(!audit.publication.t.attempted && audit.publication.t.ordinary.is_none());
            assert!(audit.publication.parent_qualification_error.is_none());
            assert!(!audit.probe.projection_acquired.load(Ordering::Acquire));
            assert!(!audit.probe.granted.load(Ordering::Acquire));
            assert!(!audit.qualification.completion_issued && !audit.qualification.parent_retired);
            assert!(!audit.qualification.actor_read && !audit.qualification.parent_accepted);
            assert!(!audit.publication.g2.attempted && !audit.qualification.g2_qualified);
            assert!(audit.fenced && audit.custody.teardown_fence && audit.custody.phase_closed);
            assert!(audit.custody.released && audit.custody.joined && audit.custody.drained);
        }
    }
}

#[test]
fn terminal_real_host_frame_version_change_after_t_commit_is_unqualified() {
    let (audit, root, _) = terminal(group::Fault::HostReadFrameVersion);
    assert!(audit.probe.fault_hit.load(Ordering::Acquire));
    assert!(audit.publication.t.ordinary.is_some() && audit.publication.t.finish_verified);
    assert_eq!(
        audit.publication.parent_qualification_error,
        Some("group_host_read_version_after_commit")
    );
    assert!(
        !audit.publication.t.log_poisoned
            && !audit.qualification.completion_issued
            && !audit.qualification.consumed
    );
    assert!(
        audit.qualification.parent_retired
            && audit.probe.projection_acquired.load(Ordering::Acquire)
    );
    assert_eq!(
        audit.publication.host.as_ref().unwrap().qualified_members,
        2
    );
    assert!(root.path().join(store::path(10)).exists());
    assert!(!audit.publication.g2.attempted);
}

#[test]
fn terminal_selected_scope_all_24_denials_share_real_entered_ledger_and_frame_checks() {
    let (audit, _, _) = terminal(group::Fault::None);
    assert_eq!(audit.error, None);
    assert_eq!(
        crate::coordination::native::host_import::gates::SURFACES.len(),
        24
    );
    let h = audit.publication.host.as_ref().unwrap();
    assert!(h.entered_checks.iter().flatten().all(|n| *n > 0));
    assert_eq!(h.ledger_records, 6);
    assert_eq!(h.qualified_members, 2);
    assert!(audit.qualification.parent_accepted && !audit.publication.g2.attempted);
}

#[test]
fn terminal_size_helpers_are_data_only_and_enforce_each_exact_boundary() {
    use crate::coordination::native::host_import::{
        check_bound, check_frame_bounds, root_encoding,
    };
    // No fabricated PreparedReserveImportPublication, allocator or selected FD.
    check_frame_bounds(8191, 8192).unwrap();
    check_frame_bounds(8192, 8192).unwrap();
    assert_eq!(
        check_frame_bounds(8193, 8192).unwrap_err().code(),
        "host_import_frame_bound"
    );
    assert_eq!(
        check_frame_bounds(8192, 8193).unwrap_err().code(),
        "host_import_frame_bound"
    );
    assert!(check_frame_bounds(0, 1).is_err());
    assert_eq!(root_encoding(&json!("x".repeat(509))).unwrap().len(), 511);
    assert_eq!(root_encoding(&json!("x".repeat(510))).unwrap().len(), 512);
    assert_eq!(
        root_encoding(&json!("x".repeat(511))).unwrap_err().code(),
        "host_import_root_bound"
    );
    check_bound(4095, 4096, "host_import_ledger_body_bound").unwrap();
    check_bound(4096, 4096, "host_import_ledger_body_bound").unwrap();
    assert_eq!(
        check_bound(4097, 4096, "host_import_ledger_body_bound")
            .unwrap_err()
            .code(),
        "host_import_ledger_body_bound"
    );
}

// Complete plain Audit DATA through the real encoder; no ArtifactBudget, FD,
// live Owner, pool, lease, publication or ACK is constructed by codec tests.
fn terminal_audit_data() -> group::Audit {
    use crate::coordination::native::host_import::HostAudit;
    let h = HostAudit {
        native_frame_limit: 8192,
        ledger_body_limit: 4096,
        actor_error_code: Some("group_native_read".into()),
        publication_error_code: None,
        base_retained: 30,
        o: 100,
        h: 77924,
        w: 32768,
        invoice_bytes: 110692,
        new_final_frames: 0,
        temp_promises: 4,
        ledger_records: 0,
        ledger_bytes: 0,
        qualified_members: 0,
        owned_frame_fds: 0,
        frame_bytes: [None; 4],
        working_steal_denied: None,
        original_baseline_fds: crate::coordination::native::host_import::ORIGINAL_BASELINE_FDS,
        live_publication_fds: 1,
        read_capture_fds: None,
        retained_temp_claims: [None; 4],
        settled_final_bytes: 0,
        settled_final_frames: 0,
        ordinary_callback_denials: [0, 0],
        entered_checks: [[0; 2]; 2],
    };
    group::Audit {
        probe: Arc::new(group::Probe::default()),
        error: Some("group_native_read"),
        fenced: true,
        publication: group::PublicationTruth {
            host: Some(h),
            after_error: Some(group::Accounting {
                inventory: BudgetInventory {
                    retained: 30 + 77924,
                    reserved: 10 * MIB + 32768,
                    frames: 30,
                    reserved_frames: 24,
                    temps: 4,
                    selected: (0, 0),
                },
                claimed: (32768, 0),
            }),
            ..group::PublicationTruth::default()
        },
        qualification: group::QualificationTruth {
            completion_issued: false,
            parent_retired: false,
            actor_read: false,
            consumed: false,
            parent_accepted: false,
            g2_qualified: false,
        },
        admission: group::AdmissionTruth::NormalFencedBeforeClose,
        custody: group::CustodyTruth {
            released: true,
            joined: true,
            teardown_fence: true,
            io_entered: false,
            io_fenced_while_owned: false,
            parent_retired: false,
            phase_closed: true,
            drained: true,
        },
    }
}

#[test]
fn terminal_audit_codec_rejects_missing_duplicate_oversize_and_bad_units() {
    use crate::coordination::native::host_import::audit;
    let mut row = audit::row(group::Fault::None, &terminal_audit_data());
    let line = |v: &Value| format!("{}{}\n", audit::MARKER, serde_json::to_string(v).unwrap());
    let valid = line(&row);
    audit::validate_output(&valid, &[group::Fault::None]).unwrap();
    assert!(audit::validate_output("", &[group::Fault::None]).is_err());
    assert!(audit::validate_output(&(valid.clone() + &valid), &[group::Fault::None]).is_err());
    row["host"]["new_final_frames"] = json!(4);
    assert!(audit::validate_output(&line(&row), &[group::Fault::None]).is_err());
    row["host"]["new_final_frames"] = json!(0);
    row["host"]["frame_bytes"][1] = json!(8193);
    assert!(audit::validate_output(&line(&row), &[group::Fault::None]).is_err());
    let oversized = format!("{}{}\n", audit::MARKER, "x".repeat(audit::MAX_ROW_BYTES));
    assert!(audit::validate_output(&oversized, &[group::Fault::None]).is_err());
}

#[test]
fn terminal_audit_requires_complete_closed_group_axes_and_resource_profile() {
    use crate::coordination::native::{group_completion::audit as ga, host_import::audit};
    let data = terminal_audit_data();
    let row = audit::row(group::Fault::None, &data);
    let validate = |v: &Value| {
        audit::validate_output(
            &format!("{}{}\n", audit::MARKER, serde_json::to_string(v).unwrap()),
            &[group::Fault::None],
        )
    };
    validate(&row).unwrap();
    let mut minimal = row.clone();
    minimal["group"] = json!({"schema":1,"case_fault":"None"});
    assert!(validate(&minimal).is_err());
    let whole = ga::row(group::Fault::None, false, &data);
    ga::validate_row(&whole).unwrap();
    assert!(ga::validate_row(&row["group"]).is_err());
    assert!(ga::validate_row_for_profile(&whole, ga::ResourceProfile::TerminalHost).is_err());
    for axis in [
        "publication",
        "qualification",
        "admission",
        "custody",
        "resources",
    ] {
        let mut bad = row.clone();
        bad["group"].as_object_mut().unwrap().remove(axis);
        assert!(validate(&bad).is_err(), "missing {axis}");
        let mut bad = row.clone();
        bad["group"][axis] = json!(false);
        assert!(validate(&bad).is_err(), "wrong type for {axis}");
    }
    for path in [
        vec!["group"],
        vec!["group", "publication"],
        vec!["group", "publication", "receipt"],
        vec!["group", "publication", "t"],
        vec!["group", "qualification"],
        vec!["group", "custody"],
        vec!["group", "resources"],
        vec!["host"],
    ] {
        let mut bad = row.clone();
        let mut object = &mut bad;
        for key in path {
            object = &mut object[key];
        }
        object["ContinuationSlot"] = json!(true);
        assert!(validate(&bad).is_err());
    }
    let mut bad = row.clone();
    bad["group"]["resources"]["components"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(validate(&bad).is_err());
    for value in [json!(257), json!(true), json!(256.0)] {
        let mut bad = row.clone();
        bad["group"]["resources"]["k_frames_cap"] = value;
        assert!(validate(&bad).is_err());
    }
    let mut bad = row.clone();
    bad["group"]["resources"]["components"][0]["descriptors"] = json!(true);
    assert!(validate(&bad).is_err());
    let mut bad = row.clone();
    bad["group"]["resources"]["components"][0]["Frame"] = json!(1);
    assert!(validate(&bad).is_err());
    let mut bad = row.clone();
    bad["group"]["publication"]["qualified_k_members"] = json!(0.0);
    assert!(validate(&bad).is_err());
    for (key, value) in [
        ("frames", json!(true)),
        ("reserved_frames", json!(24.0)),
        ("selected_artifacts", json!(false)),
        ("selected_bytes", json!(u64::MAX)),
    ] {
        let mut bad = row.clone();
        bad["group"]["publication"]["after_error"][key] = value;
        assert!(validate(&bad).is_err());
    }
    let mut bad = row.clone();
    bad["group"]["publication"]["after_error"]["selected_frames"] = json!(0);
    assert!(validate(&bad).is_err());
    let mut bad = row.clone();
    bad["host"]
        .as_object_mut()
        .unwrap()
        .remove("read_capture_fds");
    assert!(validate(&bad).is_err());
    for key in ["attempted", "returned_committed", "witness"] {
        let mut bad = row.clone();
        bad["group"]["publication"]["g2"][key] = json!(true);
        assert!(validate(&bad).is_err());
    }
    let mut bad = row.clone();
    bad["group"]["qualification"]["g2_qualified"] = json!(true);
    assert!(validate(&bad).is_err());
    let mut bad = row.clone();
    bad["group"]["qualification"]["consumed"] = json!(true);
    assert!(validate(&bad).is_err());
}

#[test]
fn terminal_audit_rejects_duplicate_json_and_overflow_without_panicking() {
    use crate::coordination::native::host_import::audit;
    let row = audit::row(group::Fault::None, &terminal_audit_data());
    let body = serde_json::to_string(&row).unwrap();
    let top_duplicate = format!("{}{{\"schema\":1,{}\n", audit::MARKER, &body[1..]);
    assert!(audit::validate_output(&top_duplicate, &[group::Fault::None]).is_err());
    let nested_duplicate = body.replacen(
        "\"g2_qualified\":false",
        "\"g2_qualified\":false,\"g2_qualified\":false",
        1,
    );
    assert_ne!(nested_duplicate, body);
    assert!(
        audit::validate_output(
            &format!("{}{nested_duplicate}\n", audit::MARKER),
            &[group::Fault::None]
        )
        .is_err()
    );
    for field in [
        "o",
        "base_retained",
        "h",
        "invoice_bytes",
        "ledger_bytes",
        "settled_final_bytes",
    ] {
        let mut bad = row.clone();
        bad["host"][field] = json!(u64::MAX);
        let input = format!(
            "{}{}\n",
            audit::MARKER,
            serde_json::to_string(&bad).unwrap()
        );
        let result =
            std::panic::catch_unwind(|| audit::validate_output(&input, &[group::Fault::None]));
        assert!(matches!(result, Ok(Err(_))), "overflow field {field}");
    }
    for field in [
        "retained_bytes",
        "reserved_bytes",
        "claimed_bytes",
        "frames",
        "reserved_frames",
    ] {
        let mut bad = row.clone();
        bad["group"]["publication"]["after_error"][field] = json!(u64::MAX);
        let input = format!(
            "{}{}\n",
            audit::MARKER,
            serde_json::to_string(&bad).unwrap()
        );
        let result =
            std::panic::catch_unwind(|| audit::validate_output(&input, &[group::Fault::None]));
        assert!(matches!(result, Ok(Err(_))), "overflow account {field}");
    }
    let mut bad = row.clone();
    bad["host"]["o"] = json!(64 * MIB);
    bad["host"]["h"] = json!(64 * MIB + 77824);
    bad["host"]["invoice_bytes"] = json!(64 * MIB + 110592);
    assert!(
        audit::validate_output(
            &format!(
                "{}{}\n",
                audit::MARKER,
                serde_json::to_string(&bad).unwrap()
            ),
            &[group::Fault::None]
        )
        .is_err()
    );
    let mut bad = row.clone();
    bad["host"]["base_retained"] = json!(64 * MIB - 10 * MIB);
    assert!(
        audit::validate_output(
            &format!(
                "{}{}\n",
                audit::MARKER,
                serde_json::to_string(&bad).unwrap()
            ),
            &[group::Fault::None]
        )
        .is_err()
    );
}

#[test]
fn terminal_original_roster_is_exact_and_missing_compose_runtime_fails_closed() {
    use crate::coordination::native::host_import::{
        ORIGINAL_BASELINE_FDS, ORIGINAL_FILE_COUNT, TERMINAL_READ_FDS, audit,
    };
    use crate::coordination::native::positive_inventory::OwnedLegacyBaseline;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Prepared {
        root,
        inventory,
        seed,
        mut plan,
        ..
    } = Case::prepare(None);
    plan.roles[2].keys.reserve = "reserve-c".into();
    let (parent, _admission) =
        gt::Parent::prepare_terminal(root.path(), inventory.path(), plan.clone()).unwrap();
    let state = group::Factory::construct(
        Seed {
            original: seed,
            plan,
            rejected: false,
            fault: group::Fault::None,
            terminal: true,
        },
        &parent.setup,
        Arc::new(group::Probe::default()),
    )
    .unwrap();
    for name in ["a", "b", "d"] {
        assert!(!root.path().join(format!("runtime-{name}.json")).exists());
    }
    let selected = state
        .engine
        .caller()
        .inventory
        .original_owned_files()
        .unwrap();
    for file in &selected {
        if matches!(
            file.policy,
            OriginalFilePolicy::PrivateWitness | OriginalFilePolicy::NativeImmutable
        ) {
            let metadata = file.file.metadata().unwrap();
            assert!(metadata.is_file());
            assert_eq!(metadata.mode() & 0o7777, 0o600);
            assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
            assert_eq!(metadata.nlink(), 1);
        }
    }
    let mut expected = BTreeMap::<PathBuf, bool>::new();
    for revision in 1..=6 {
        expected.insert(store::path(revision), true);
    }
    for name in ["catalog.json", "evidence.json"] {
        expected.insert(PathBuf::from("owned-inventory-evidence").join(name), false);
    }
    expected.insert(PathBuf::from("coven.json"), false);
    expected.insert(PathBuf::from("runtime-c.json"), false);
    for name in ["a", "b", "c", "d"] {
        for binary in ["coven", "djinn"] {
            expected.insert(PathBuf::from(format!("{binary}-{name}")), false);
        }
    }
    assert_eq!(
        selected
            .iter()
            .map(|f| (f.relative.clone(), f.accounted))
            .collect::<BTreeMap<_, _>>(),
        expected
    );
    assert_eq!(selected.len(), ORIGINAL_FILE_COUNT);
    assert_eq!(ORIGINAL_BASELINE_FDS, ORIGINAL_FILE_COUNT + 2);
    assert_eq!(TERMINAL_READ_FDS, ORIGINAL_BASELINE_FDS + 4 + 2 + 1);
    assert_eq!(
        audit::DESCRIPTOR_COMPONENTS
            .iter()
            .map(|(_, n)| n)
            .sum::<usize>(),
        157
    );
    let guard = parent.setup.k.guard(root.path()).unwrap();
    let charged: usize = selected
        .iter()
        .filter(|f| f.accounted)
        .map(|f| f.file.metadata().unwrap().len() as usize)
        .sum();
    assert_eq!(charged, state.budget.inventory(&guard).unwrap().retained);
    let history = store::load_with_budget(state.engine.caller(), Some(&parent.setup.k)).unwrap();
    let baseline = OwnedLegacyBaseline::capture(state.engine.caller(), &guard, &history).unwrap();
    baseline.check(&guard).unwrap();
    // Deliberate negative mutation only, never a permission repair after capture.
    let witness = selected
        .iter()
        .find(|file| matches!(file.policy, OriginalFilePolicy::PrivateWitness))
        .unwrap();
    fs::set_permissions(
        root.path().join(&witness.relative),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert_eq!(
        baseline.check(&guard).unwrap_err().code(),
        "candidate_baseline_integrity"
    );
    assert_eq!(
        OwnedLegacyBaseline::capture(state.engine.caller(), &guard, &history)
            .err()
            .unwrap()
            .code(),
        "candidate_baseline_policy"
    );
    drop(baseline);
    drop(guard);
    drop(selected);
    fs::remove_file(root.path().join("runtime-c.json")).unwrap();
    assert!(
        state
            .engine
            .caller()
            .inventory
            .original_owned_files()
            .is_err()
    );
    assert!(!root.path().join(".k-terminal-imports").exists());
}

#[test]
fn terminal_reader_delay_receiver_abort_and_post_sync_fence_preserve_custody() {
    for fault in [
        group::Fault::DelayedRead,
        group::Fault::ReceiverTimeout,
        group::Fault::HostPostSyncFence,
    ] {
        let (audit, _, _) = terminal(fault);
        assert!(audit.error.is_some() && audit.fenced);
        assert!(audit.custody.io_entered && audit.custody.io_fenced_while_owned);
        assert!(!audit.probe.early_release_observed.load(Ordering::Acquire));
        assert!(audit.probe.stop_was_false.load(Ordering::Acquire));
        assert_eq!(audit.probe.members.load(Ordering::Acquire), 0);
        let h = audit.publication.host.as_ref().unwrap();
        assert_eq!(h.qualified_members, 0);
        if fault == group::Fault::HostPostSyncFence {
            assert_eq!(h.ledger_records, 1);
            assert_eq!(h.owned_frame_fds, 1);
            assert_eq!(h.retained_temp_claims[0], Some(true));
        } else {
            assert_eq!(h.ledger_records, 0);
        }
    }
}

#[test]
fn terminal_8k_amendment_codec_binds_native_cap_without_widening_ledger_or_root() {
    use crate::coordination::native::host_import::{audit, check_bound, root_encoding};
    let mut row = audit::row(group::Fault::None, &terminal_audit_data());
    let validate = |v: &Value| {
        audit::validate_output(
            &format!("{}{}\n", audit::MARKER, serde_json::to_string(v).unwrap()),
            &[group::Fault::None],
        )
    };
    row["host"]["frame_bytes"][0] = json!(8192);
    validate(&row).unwrap();
    for (field, value) in [
        ("native_frame_limit", 4096),
        ("ledger_body_limit", 8192),
        ("w", 16384),
        ("invoice_bytes", 94308),
        ("new_final_frames", 4),
        ("temp_promises", 2),
    ] {
        let mut bad = row.clone();
        bad["host"][field] = json!(value);
        assert!(validate(&bad).is_err(), "mismatched {field}");
    }
    for bytes in [8191, 8192] {
        let mut supported = row.clone();
        supported["host"]["frame_bytes"][0] = json!(bytes);
        validate(&supported).unwrap();
    }
    row["host"]["frame_bytes"][0] = json!(8193);
    assert!(validate(&row).is_err());
    for bytes in [4095, 4096] {
        check_bound(bytes, 4096, "host_import_ledger_body_bound").unwrap();
    }
    assert!(check_bound(4097, 4096, "host_import_ledger_body_bound").is_err());
    for bytes in [511, 512] {
        assert_eq!(
            root_encoding(&json!("x".repeat(bytes - 2))).unwrap().len(),
            bytes
        );
    }
    assert!(root_encoding(&json!("x".repeat(511))).is_err());
}
