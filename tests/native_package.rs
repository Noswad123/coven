//! Package inventory only: never recursively build a package under Cargo's lock.
//! The full legacy regression/oracle gate deliberately remains checkout-only.
use std::{collections::BTreeSet, path::Path, process::Command};

#[test]
fn native_source_package_boundary() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest: toml::Value = std::fs::read_to_string(root.join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(manifest["package"]["include"].as_array().is_some());
    let output = Command::new(env!("CARGO"))
        .args([
            "package",
            "--offline",
            "--locked",
            "--allow-dirty",
            "--list",
        ])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listing = String::from_utf8(output.stdout).unwrap();
    let files: BTreeSet<_> = listing.lines().collect();
    // A lexical regression guard, not a Rust AST or dynamic-execution proof.
    // These are the only retained source-local Python comparisons, all stdlib-only.
    let independent_callers = BTreeSet::from([
        "src/cli_operands/tests.rs",
        "src/unicode.rs",
        "src/workspace.rs",
        "src/workspace_commands/python/tests.rs",
        "src/checkpoint_guidance/timestamp/tests.rs",
    ]);
    let mut callers = BTreeSet::new();
    for file in files
        .iter()
        .filter(|file| file.starts_with("src/") && file.ends_with(".rs"))
    {
        let compact: String = std::fs::read_to_string(root.join(file))
            .unwrap()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let sites = compact.matches("Command::new(\"python3\")").count()
            + compact.matches("Command::new(\"python\")").count();
        if sites != 0 {
            assert_eq!(sites, 1, "unexpected Python source sites: {file}");
            assert!(
                independent_callers.contains(file),
                "legacy Python caller: {file}"
            );
            callers.insert(*file);
        }
    }
    assert_eq!(callers, independent_callers);
    // Cargo integration drivers are deliberately checkout-only. Require their
    // full manifest when checking a Git checkout, not in an extracted crate.
    if root.join(".git").exists() {
        for target in [
            "agent_directory_isolation",
            "workspace_commands",
            "init",
            "state_refresh",
            "legacy_lifecycle_workflow",
            "runtime_launch_workflow",
            "action_authority",
            "baseline_activation",
            "authority_confirmation",
            "ledger_authority",
            "ledger_receipts",
            "execution_authority",
            "execution_v2_authority",
            "execution_lifecycle",
            "execution_maintenance",
            "execution_inspection",
            "task_snapshots",
            "task_writers",
            "checkpoint_guidance",
            "checkpoint_workspace",
            "replacement_writers",
            "collection_writers",
            "workspace_locks",
            "group_observation_workflow",
            "process_integrations",
            "native_parity",
        ] {
            assert!(
                root.join(format!("tests/{target}.rs")).is_file(),
                "missing native integration target: {target}"
            );
        }
        let mut integration_callers = BTreeSet::new();
        for entry in std::fs::read_dir(root.join("tests")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|v| v.to_str()) != Some("rs") {
                continue;
            }
            let compact: String = std::fs::read_to_string(&path)
                .unwrap()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let sites = compact.matches("Command::new(\"python3\")").count()
                + compact.matches("Command::new(\"python\")").count();
            if sites != 0 {
                assert_eq!(
                    sites,
                    1,
                    "unexpected integration Python sites: {}",
                    path.display()
                );
                integration_callers
                    .insert(path.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
        assert_eq!(
            integration_callers,
            BTreeSet::from([
                "workers_readiness_native.rs".to_owned(),
                "value_compatibility.rs".to_owned(),
            ]),
            "only the two independent integration Python contracts remain"
        );
    }
    assert_eq!(
        files
            .iter()
            .filter(|file| file.starts_with("src/") && file.ends_with(".py"))
            .copied()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "src/workers/fixture.py",
            "src/workspace_commands/python/oracle.py",
            "src/checkpoint_guidance/timestamp/oracle.py",
        ]),
        "only the three independent source helpers remain"
    );
    // Frozen evidence replaces every active consumer of these retired helpers.
    for retired in [
        "src/launch/oracle.py",
        "src/launch/executable/native_oracle.py",
        "src/process/identity/tests/oracle.py",
        "src/process/identity/tests/which_oracle.py",
        "src/workers/oracle.py",
        "src/execution/source/oracle.py",
        "src/workspace_commands/history/oracle.py",
        "src/repositories/oracle.py",
        "src/djinn_observation/oracle.py",
        "src/group_publisher/counter_oracle.py",
        "src/group_publisher/oracle.py",
        "src/group_commands/oracle.py",
        "src/groups/oracle.py",
        "src/execution/mutation/oracle.py",
        "src/execution/mutation/graphs/oracle.py",
        "src/execution/mutation/effects/oracle.py",
        "src/execution/mutation/upgrade/oracle.py",
        "src/execution/mutation/capacity/oracle.py",
        "src/execution/inspection/projection/oracle.py",
        "src/init/mixed_overlap.py",
        "src/workspace_assets/oracle.py",
        "src/workspace_assets/init_oracle.py",
        "tests/_checkpoint_parity.py",
        "tests/_action_parity.py",
        "tests/_agent_directory_isolation.py",
        "tests/_authority_confirmation.py",
        "tests/_baseline_activation.py",
        "tests/_checkpoint_guidance_parity.py",
        "tests/_checkpoint_workspace_parity.py",
        "tests/_collection_parity.py",
        "tests/_execution_parity.py",
        "tests/_execution_v2_parity.py",
        "tests/_execution_inspection_parity.py",
        "tests/_execution_maintenance_parity.py",
        "tests/_execution_lifecycle_parity.py",
        "tests/_group_observation_parity.py",
        "tests/_init_parity.py",
        "tests/_ledger_parity.py",
        "tests/_legacy_lifecycle_parity.py",
        "tests/_process_integrations_parity.py",
        "tests/_receipt_parity.py",
        "tests/_rust_parity.py",
        "tests/_runtime_launch_parity.py",
        "tests/_state_refresh_parity.py",
        "tests/_task_snapshot_parity.py",
        "tests/_task_writer_parity.py",
        "tests/_workspace_commands_parity.py",
        "tests/_lock_parity.py",
        "tests/_replacement_writers.py",
    ] {
        assert!(
            !root.join(retired).exists(),
            "retired helper restored: {retired}"
        );
        assert!(
            !files.contains(retired),
            "retired helper packaged: {retired}"
        );
    }
    for file in &files {
        assert!(
            !file.starts_with("tests/retirement/fixtures/integration_")
                && *file != "tests/retirement/reviews/integration_dependency_layer.json",
            "checkout-only integration evidence shipped: {file}"
        );
        assert!(
            !file.starts_with("tools/"),
            "development harness shipped: {file}"
        );
        assert!(
            !file.split('/').any(|part| matches!(
                part,
                "runner" | "target" | ".git" | "__pycache__" | ".env" | ".ssh"
            )) && !file.ends_with(".pyc")
                && !file.ends_with(".pem")
                && !file.ends_with(".key"),
            "unexpected package payload: {file}"
        );
        assert!(
            !file.starts_with("tests/")
                || file.starts_with("tests/retirement/fixtures/")
                || file.starts_with("tests/retirement/reviews/")
                || *file == "tests/support/interactive_session_server.rs"
                || *file == "tests/support/session_prompt_fixture.rs"
                || *file == "tests/fixtures/copilot_hooks/kitsune-agent-state.sh"
                || *file == "tests/fixtures/copilot_hooks/KITSUNE_LICENSE"
                || *file == "tests/fixtures/pi_extension/kitsune-agent-state.ts"
                || *file == "tests/fixtures/pi_extension/KITSUNE_LICENSE"
                || *file == "tests/fixtures/opencode_extension/kitsune-agent-state.js"
                || *file == "tests/fixtures/opencode_extension/KITSUNE_LICENSE"
                || *file == "tests/fixtures/kitsune_process_policy/reference.json"
                || *file == "tests/native_package.rs",
            "checkout-only regression harness shipped: {file}"
        );
    }
    for required in [
        "src/main.rs",
        "clients/web/index.html",
        "clients/web/app.js",
        "clients/web/styles.css",
        "clients/web/service-worker.js",
        "build.rs",
        "src/hook_files/platform.rs",
        "src/private_access.rs",
        "src/agent_management/files.rs",
        "src/storage/delivery.rs",
        "src/hook_files/platform/linux.rs",
        "src/hook_files/platform/macos.rs",
        "src/hook_files/platform/macos_acl.c",
        "src/hook_files/platform/macos_acl_mock.c",
        "src/hook_files/platform/macos_acl_mock.h",
        "src/lib.rs",
        "src/session_resume_plans.rs",
        // Cargo omits whole nested packages even with explicit include patterns.
        "src/group_publisher/engine.rs",
        "src/group_publisher/live.rs",
        "src/group_publisher/model.rs",
        "src/group_publisher/native.rs",
        "src/group_publisher/tests.rs",
        "src/group_publisher/live_tests.rs",
        "src/group_publisher/native_tests.rs",
        "src/group_publisher/tests/engine_frozen.rs",
        "src/group_commands/tests/frozen.rs",
        "src/group_publisher/tests/counter_frozen.rs",
        "src/groups/tests/source_layer.rs",
        "src/execution/mutation/tests/source_layer.rs",
        "src/execution/mutation/capacity/newprivate_source_layer.rs",
        "src/ledger/source_layer.rs",
        "src/task_mutation/tests/contender.rs",
        "src/actions/mutation/tests/frozen.rs",
        "src/checkpoint_guidance/tests/frozen.rs",
        "src/workspace/source_fixture.rs",
        "src/state_commands/report_fixture.rs",
        "src/lead/tests/frozen.rs",
        "src/group_live/tests/frozen.rs",
        "src/workspace_assets/role.txt",
        "src/workspace_assets/starter.txt",
        "src/workspace_assets/fixture.rs",
        "src/execution/inspection/projection/vectors.json",
        "examples/interactive-demo/example.json",
        "examples/interactive-demo/tasks.json",
        "examples/interactive-demo/goal.md",
        "tests/retirement/fixtures/records.json",
        "tests/retirement/fixtures/checkpoints.json",
        "tests/retirement/fixtures/task_graphs.json",
        "tests/retirement/fixtures/launch.json",
        "tests/retirement/fixtures/launch_provenance.json",
        "tests/retirement/fixtures/launch_fallback.json",
        "tests/retirement/fixtures/process_identity.json",
        "tests/retirement/fixtures/process_identity_provenance.json",
        "tests/retirement/fixtures/worker_readiness.json",
        "tests/retirement/fixtures/worker_readiness_provenance.json",
        "tests/retirement/fixtures/execution_source.json",
        "tests/retirement/fixtures/execution_source_provenance.json",
        "tests/retirement/fixtures/history_rendering.json",
        "tests/retirement/fixtures/history_rendering_provenance.json",
        "tests/retirement/fixtures/repository_records.json",
        "tests/retirement/fixtures/repository_records_provenance.json",
        "tests/retirement/fixtures/djinn_decoder.json",
        "tests/retirement/fixtures/djinn_decoder_provenance.json",
        "tests/retirement/reviews/djinn_decoder_oracle.json",
        "tests/retirement/fixtures/group_counter.json",
        "tests/retirement/fixtures/group_counter_provenance.json",
        "tests/retirement/reviews/group_counter_oracle.json",
        "tests/retirement/fixtures/group_publisher_engine.json",
        "tests/retirement/fixtures/group_publisher_engine_provenance.json",
        "tests/retirement/reviews/group_publisher_engine_oracle.json",
        "tests/retirement/fixtures/group_commands.json",
        "tests/retirement/fixtures/group_commands_provenance.json",
        "tests/retirement/reviews/group_commands_oracle.json",
        "tests/retirement/fixtures/source_groups.json",
        "tests/retirement/fixtures/source_groups_provenance.json",
        "tests/retirement/fixtures/source_mutation_effects.json",
        "tests/retirement/fixtures/source_mutation_effects_provenance.json",
        "tests/retirement/fixtures/source_execution_support.json",
        "tests/retirement/fixtures/source_execution_support_provenance.json",
        "tests/retirement/fixtures/source_ledger.json",
        "tests/retirement/fixtures/source_ledger_provenance.json",
        "tests/retirement/fixtures/source_contenders.json",
        "tests/retirement/fixtures/source_contenders_provenance.json",
        "tests/retirement/fixtures/source_actions.json",
        "tests/retirement/fixtures/source_actions_provenance.json",
        "tests/retirement/fixtures/source_workspace.json",
        "tests/retirement/fixtures/source_workspace_provenance.json",
        "tests/retirement/fixtures/source_lead_init.json",
        "tests/retirement/fixtures/source_lead_init_provenance.json",
        "tests/retirement/fixtures/source_live_observation.json",
        "tests/retirement/fixtures/source_live_observation_provenance.json",
        "tests/retirement/reviews/source_dependency_layer.json",
        "tests/retirement/reviews/repository_record_oracle.json",
        "tests/retirement/reviews/execution_source_oracle.json",
        "tests/retirement/reviews/history_rendering_oracle.json",
        "tests/retirement/reviews/worker_readiness_oracles.json",
        "tests/retirement/reviews/process_identity_oracles.json",
        "tests/retirement/reviews/launch_fallback_oracle.json",
        "tests/retirement/fixtures/presentation.json",
        "tests/retirement/fixtures/presentation_provenance.json",
        "tests/retirement/fixtures/workspace_assets.json",
        "tests/retirement/fixtures/workspace_init.json",
        "tests/retirement/fixtures/workspace_assets_provenance.json",
        "tests/retirement/fixtures/checkpoint_inspection.json",
        "tests/retirement/fixtures/checkpoint_inspection_provenance.json",
        "src/presentation_test_fixture.rs",
        "src/launch/retirement.rs",
        "src/launch/executable/fixture.rs",
        "src/launch/executable/fallback.rs",
        "src/process/identity/tests/frozen.rs",
        "src/workers/tests/frozen.rs",
        "src/execution/source/tests/frozen.rs",
        "src/workspace_commands/history/tests/frozen.rs",
        "src/repositories/frozen_records.rs",
        "src/djinn_observation/tests/frozen.rs",
        // Separate integration producer remains active; it is not the retired oracle.
        "src/workers/fixture.py",
        "src/groups/retirement.rs",
        "src/handoff/retirement.rs",
        "tests/retirement/reviews/task_graphs.json",
        "tests/retirement/reviews/workspace_assets_oracles.json",
        "tests/retirement/reviews/checkpoint_inspection_oracle.json",
        "tests/support/interactive_session_server.rs",
        "tests/support/session_prompt_fixture.rs",
        "src/copilot_hooks.rs",
        "src/pi_extension.rs",
        "src/pi_extension/template.js",
        "src/extension_assets.rs",
        "src/agent_discovery.rs",
        "src/agent_discovery_watch.rs",
        "src/agent_processes.rs",
        "tests/fixtures/kitsune_process_policy/reference.json",
        "src/opencode_extension.rs",
        "src/opencode_extension/template.js",
        "tests/fixtures/opencode_extension/kitsune-agent-state.js",
        "tests/fixtures/opencode_extension/KITSUNE_LICENSE",
        "tests/fixtures/pi_extension/kitsune-agent-state.ts",
        "tests/fixtures/pi_extension/KITSUNE_LICENSE",
        "tests/fixtures/copilot_hooks/kitsune-agent-state.sh",
        "tests/fixtures/copilot_hooks/KITSUNE_LICENSE",
    ] {
        assert!(
            files.contains(required),
            "missing package input: {required}"
        );
    }
    assert_eq!(
        files
            .iter()
            .filter(|file| file.starts_with("clients/"))
            .copied()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "clients/web/index.html",
            "clients/web/app.js",
            "clients/web/styles.css",
            "clients/web/service-worker.js"
        ]),
        "only the Coven Web runtime assets belong in the source package"
    );
}

#[test]
fn native_help_matches_candidate_formula() {
    let output = Command::new(env!("CARGO_BIN_EXE_coven"))
        .arg("--help")
        .env_clear()
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("Manage multi-agent coven workspaces"));
    assert!(!help.contains("Python coven remains the default"));
}
