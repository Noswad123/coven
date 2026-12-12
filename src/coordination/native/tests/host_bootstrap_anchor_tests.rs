use super::*;
use crate::coordination::native::tests::Fixture as NativeFixture;
use std::{
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct Fixture {
    native: NativeFixture,
    outside: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let native = NativeFixture::new();
        let outside = tempfile::Builder::new()
            .prefix("bootstrap-anchor-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(native.dir.path().parent().unwrap())
            .unwrap();
        Self { native, outside }
    }
    fn enroll(
        &self,
        budget: &EffectBudget,
        audit: &mut EnrollmentAudit,
    ) -> Result<SelectedBootstrapAnchor> {
        let guard = budget.guard(self.native.dir.path())?;
        SelectedBootstrapAnchor::enroll(
            &guard,
            self.native.engine.caller().workspace.clone(),
            "authority",
            "controlled-enrollment",
            7,
            self.outside.path(),
            budget,
            audit,
        )
    }
    fn path(&self) -> PathBuf {
        self.outside.path().join(NAMESPACE).join(SELECTOR)
    }
}
fn unit() -> EffectBudget {
    EffectBudget::new(
        Instant::now() + Duration::from_secs(3),
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap()
}
fn error<T>(result: Result<T>, expected: &str) {
    match result {
        Err(e) => assert_eq!(e.code(), expected),
        Ok(_) => panic!("expected {expected}"),
    }
}
fn rewrite(anchor: &SelectedBootstrapAnchor, bytes: &[u8]) {
    anchor.selector.set_len(0).unwrap();
    anchor.selector.write_all_at(bytes, 0).unwrap();
}
fn edges() -> Vec<(Step, Side)> {
    STEPS
        .into_iter()
        .flat_map(|step| [(step, Side::Before), (step, Side::After)])
        .collect()
}
fn other_id(value: &str) -> String {
    if value == "0".repeat(32) {
        "1".repeat(32)
    } else {
        "0".repeat(32)
    }
}

// Test-owned replacements only. Restore original paths even if an assertion or
// read panics; never delete a replacement whose actual identity has changed.
struct DirectorySwap {
    path: PathBuf,
    saved: PathBuf,
    original: Identity,
    replacement: Option<Identity>,
    restored: bool,
}
impl DirectorySwap {
    fn new(path: &Path) -> Self {
        let saved = path.with_extension("owned-old");
        assert!(!saved.try_exists().unwrap());
        let original = identity(&root_directory(path).unwrap()).unwrap();
        fs::rename(path, &saved).unwrap();
        let mut swap = Self {
            path: path.into(),
            saved,
            original,
            replacement: None,
            restored: false,
        };
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        swap.replacement = Some(identity(&root_directory(path).unwrap()).unwrap());
        swap
    }
    fn restore(&mut self) -> Result<()> {
        require(
            identity(&root_directory(&self.saved)?)? == self.original,
            "bootstrap_test_cleanup_identity",
        )?;
        if let Some(expected) = &self.replacement {
            require(
                identity(&root_directory(&self.path)?)? == *expected,
                "bootstrap_test_cleanup_identity",
            )?;
            fs::remove_dir(&self.path)?;
        } else {
            require(!self.path.try_exists()?, "bootstrap_test_cleanup_identity")?;
        }
        fs::rename(&self.saved, &self.path)?;
        self.restored = true;
        Ok(())
    }
}
impl Drop for DirectorySwap {
    fn drop(&mut self) {
        if !self.restored {
            if let Err(e) = self.restore() {
                eprintln!(
                    "bootstrap test cleanup failed: {} saved={}",
                    e.code(),
                    self.saved.display()
                );
                if !std::thread::panicking() {
                    panic!("bootstrap test cleanup failed");
                }
            }
        }
    }
}

#[test]
fn enrollment_reads_actual_scope_and_acknowledges_exact_setup_cost() {
    let f = Fixture::new();
    let budget = unit();
    let mut audit = EnrollmentAudit::default();
    let anchor = f.enroll(&budget, &mut audit).unwrap();
    let view = anchor.restore(&budget).unwrap();
    assert_eq!(audit.edges, edges());
    assert_eq!((audit.file_syncs, audit.directory_syncs), (1, 2));
    assert_eq!(view.policy.policy, POLICY);
    assert_eq!(
        view.policy.root,
        identity(&root_directory(f.native.dir.path()).unwrap()).unwrap()
    );
    assert_eq!(view.policy.workspace, f.native.engine.caller().workspace);
    assert_eq!(view.policy.authority, "authority");
    assert_eq!(view.policy.enrollment_id, "controlled-enrollment");
    assert_eq!(view.policy.generation, 7);
    assert_eq!(view.selector_bytes, anchor.descriptor.bytes.len());
    assert!(view.selector_bytes <= LIMIT);
    for file in [
        &anchor.root,
        &anchor.parent,
        &anchor.namespace,
        &anchor.selector,
    ] {
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        let fd_flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && fd_flags >= 0);
        assert_ne!(flags & libc::O_NONBLOCK, 0);
        assert_ne!(fd_flags & libc::FD_CLOEXEC, 0);
    }
    assert!(!anchor.parent_path.starts_with(&anchor.root_path));
    assert_eq!(
        fs::metadata(f.path()).unwrap().len() as usize,
        view.selector_bytes
    );
}

#[test]
fn owned_thread_moves_selected_fds_and_original_unit_without_authority() {
    let f = Fixture::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    let stop = Arc::new(AtomicBool::new(false));
    let budget = EffectBudget::new(deadline, stop.clone()).unwrap();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    let expected_inode = anchor.selector.metadata().unwrap().ino();
    // Only the actual owned cap and original budget move. No raw FD ownership
    // reconstruction, DTO restore, reserved FD, child process or new read unit.
    let result = std::thread::spawn(move || {
        assert!(budget.same_unit(deadline, &stop));
        assert_eq!(anchor.selector.metadata().unwrap().ino(), expected_inode);
        anchor.restore(&budget)
    })
    .join()
    .unwrap();
    let view = result.unwrap();
    assert_eq!(view.policy.policy, POLICY);
    assert_eq!(view.policy.workspace, f.native.engine.caller().workspace);
    // All moved FDs have dropped before the owning fixtures can be removed.
}

#[test]
fn stopped_and_expired_original_thread_units_have_exact_budget_failure() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    budget.stop_for_controlled_test();
    let (anchor, result) = std::thread::spawn(move || {
        let result = anchor.restore(&budget);
        (anchor, result)
    })
    .join()
    .unwrap();
    error(result, "controller_effect_budget");
    // An independent read attempt, not an enrollment retry or renewed budget.
    let deadline = Instant::now() + Duration::from_millis(20);
    let stop = Arc::new(AtomicBool::new(false));
    let budget = EffectBudget::new(deadline, stop.clone()).unwrap();
    let result = std::thread::spawn(move || {
        std::thread::sleep(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
        );
        assert!(budget.same_unit(deadline, &stop));
        assert!(!stop.load(Ordering::Acquire));
        anchor.restore(&budget)
    })
    .join()
    .unwrap();
    error(result, "controller_effect_budget");
}

#[test]
fn every_enrollment_edge_cut_issues_no_cap_and_leaves_only_known_prefix() {
    for (index, cut) in edges().into_iter().enumerate() {
        let f = Fixture::new();
        let budget = unit();
        let mut audit = EnrollmentAudit {
            cut: Some(cut),
            ..Default::default()
        };
        error(f.enroll(&budget, &mut audit), "bootstrap_cut");
        assert!(audit.reached, "{cut:?}");
        assert_eq!(audit.edges, edges()[..=index]);
        let all_edges = edges();
        let completed = &all_edges[..index];
        assert_eq!(
            audit.file_syncs,
            usize::from(
                completed.contains(&(Step::FileSync, Side::After))
                    || cut == (Step::FileSync, Side::After)
            )
        );
        assert_eq!(
            audit.directory_syncs,
            [Step::NamespaceSync, Step::ParentSync]
                .into_iter()
                .filter(
                    |step| completed.contains(&(*step, Side::After)) || cut == (*step, Side::After)
                )
                .count()
        );
        let namespace_exists = index >= 1;
        assert_eq!(f.outside.path().join(NAMESPACE).exists(), namespace_exists);
        assert_eq!(f.path().exists(), index >= 3);
        if index >= 3 {
            assert_eq!(fs::metadata(f.path()).unwrap().len() > 0, index >= 5);
        }
        // No restoration factory exists for these leftover bytes. A fresh
        // enrollment must not adopt them; the zero-effect first cut may retry.
        if namespace_exists {
            error(
                f.enroll(&budget, &mut EnrollmentAudit::default()),
                "bootstrap_namespace_create",
            );
        }
    }
}

#[test]
fn after_real_sync_faults_preserve_successful_ack_counts_without_cap() {
    for (step, expected) in [
        (Step::FileSync, (1, 0)),
        (Step::NamespaceSync, (1, 1)),
        (Step::ParentSync, (1, 2)),
    ] {
        let f = Fixture::new();
        let budget = unit();
        let mut audit = EnrollmentAudit {
            cut: Some((step, Side::After)),
            ..Default::default()
        };
        error(f.enroll(&budget, &mut audit), "bootstrap_cut");
        assert!(audit.reached);
        assert_eq!(audit.edges.last(), Some(&(step, Side::After)));
        assert_eq!((audit.file_syncs, audit.directory_syncs), expected);
        let raw = fs::read(f.path()).unwrap();
        assert!(raw.len() <= LIMIT);
        let data: PolicyData = serde_json::from_slice(&raw).unwrap();
        assert_eq!(data.policy, POLICY); // Bytes are DATA, not an issued cap.
    }
}

#[test]
fn existing_namespace_is_not_adopted_or_repaired() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    let original = fs::read(f.path()).unwrap();
    let mut audit = EnrollmentAudit::default();
    error(f.enroll(&budget, &mut audit), "bootstrap_namespace_create");
    assert_eq!(audit.edges, [(Step::NamespaceCreate, Side::Before)]);
    assert_eq!((audit.file_syncs, audit.directory_syncs), (0, 0));
    assert_eq!(fs::read(f.path()).unwrap(), original);
    anchor.restore(&budget).unwrap();
}

#[test]
fn missing_selected_leaf_denies_despite_readable_pinned_fd() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    fs::remove_file(f.path()).unwrap();
    assert_eq!(
        read_bounded(&anchor.selector).unwrap(),
        anchor.descriptor.bytes
    );
    error(anchor.restore(&budget), "bootstrap_selector_open");
    assert!(!f.path().exists());
}

#[test]
fn identical_selector_bytes_on_new_inode_are_not_selection() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    fs::rename(f.path(), f.path().with_extension("old")).unwrap();
    let mut replacement = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(f.path())
        .unwrap();
    replacement.write_all(&anchor.descriptor.bytes).unwrap();
    assert_ne!(
        identity(&replacement).unwrap(),
        anchor.descriptor.selector_identity
    );
    assert_eq!(fs::read(f.path()).unwrap(), anchor.descriptor.bytes);
    drop(replacement);
    error(anchor.restore(&budget), "bootstrap_selector_identity");
    drop(anchor);
    assert!(
        f.path().exists(),
        "dropping a cap must never unlink a replacement"
    );
}

#[test]
fn fifo_selected_leaf_refuses_nonblocking_with_exact_type_error() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    fs::rename(f.path(), f.path().with_extension("old")).unwrap();
    let path = CString::new(f.path().as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    error(anchor.restore(&budget), "bootstrap_selector_privacy");
}

#[test]
fn symlink_selected_leaf_is_never_followed() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    fs::rename(f.path(), f.path().with_extension("old")).unwrap();
    std::os::unix::fs::symlink("selector.old", f.path()).unwrap();
    error(anchor.restore(&budget), "bootstrap_selector_open");
}

#[test]
fn bounded_closed_selector_schema_and_exact_bytes_are_required() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    for (raw, expected) in [
        (vec![b'x'; LIMIT + 1], "bootstrap_selector_size"),
        (vec![], "bootstrap_selector_size"),
        (b"{".to_vec(), "bootstrap_selector_schema"),
        (b"{}".to_vec(), "bootstrap_selector_schema"),
    ] {
        rewrite(&anchor, &raw);
        error(anchor.restore(&budget), expected);
    }
    let mut unknown: serde_json::Value = serde_json::from_slice(&anchor.descriptor.bytes).unwrap();
    unknown["unknown"] = serde_json::json!(true);
    rewrite(&anchor, &serde_json::to_vec(&unknown).unwrap());
    error(anchor.restore(&budget), "bootstrap_selector_schema");
    let mut whitespace = anchor.descriptor.bytes.clone();
    whitespace.push(b' ');
    rewrite(&anchor, &whitespace);
    error(anchor.restore(&budget), "bootstrap_selector_bytes");
}

#[test]
fn selected_namespace_and_parent_replacement_refuse_actual_identity() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    let mut namespace_swap = DirectorySwap::new(&f.outside.path().join(NAMESPACE));
    error(anchor.restore(&budget), "bootstrap_namespace_identity");
    namespace_swap.restore().unwrap();
    let mut parent_swap = DirectorySwap::new(f.outside.path());
    let result = anchor.restore(&budget);
    parent_swap.restore().unwrap();
    error(result, "bootstrap_parent_identity");
}

#[test]
fn root_path_replacement_refuses_actual_inode_not_matching_workspace_dto() {
    let f = Fixture::new();
    let budget = unit();
    let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    let mut swap = DirectorySwap::new(f.native.dir.path());
    let result = anchor.restore(&budget);
    swap.restore().unwrap();
    error(result, "bootstrap_root_identity");
}

#[test]
fn selector_scope_substitutions_refuse_before_and_after_owned_thread_move() {
    let f = Fixture::new();
    let budget = unit();
    let mut anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
    for after_move in [false, true] {
        for field in [
            "root",
            "namespace",
            "workspace",
            "epoch",
            "authority",
            "enrollment_id",
            "generation",
        ] {
            let mut value: serde_json::Value =
                serde_json::from_slice(&anchor.descriptor.bytes).unwrap();
            match field {
                "root" | "namespace" => value[field]["inode"] = serde_json::json!(0),
                "workspace" => {
                    value["workspace"]["workspace_id"] = serde_json::json!(other_id(
                        &anchor.descriptor.policy.workspace.workspace_id
                    ))
                }
                "epoch" => {
                    value["workspace"]["epoch_id"] =
                        serde_json::json!(other_id(&anchor.descriptor.policy.workspace.epoch_id))
                }
                "generation" => value[field] = serde_json::json!(8),
                _ => value[field] = serde_json::json!("other"),
            }
            let bytes = serde_json::to_vec(&value).unwrap();
            if after_move {
                let read_budget = &budget;
                let (returned, result) = std::thread::scope(|scope| {
                    scope
                        .spawn(move || {
                            rewrite(&anchor, &bytes);
                            let result = anchor.restore(read_budget);
                            (anchor, result)
                        })
                        .join()
                        .unwrap()
                });
                anchor = returned;
                error(result, "bootstrap_selector_scope");
            } else {
                rewrite(&anchor, &bytes);
                error(anchor.restore(&budget), "bootstrap_selector_scope");
            }
        }
    }
}

#[test]
fn privacy_metadata_changes_refuse_before_and_after_thread_handoff() {
    for after_move in [false, true] {
        for target in ["selector", "namespace", "parent"] {
            let f = Fixture::new();
            let budget = unit();
            let anchor = f.enroll(&budget, &mut EnrollmentAudit::default()).unwrap();
            let expected = if target == "selector" {
                "bootstrap_selector_privacy"
            } else {
                "bootstrap_directory_privacy"
            };
            if after_move {
                let result = std::thread::spawn(move || {
                    match target {
                        "selector" => &anchor.selector,
                        "namespace" => &anchor.namespace,
                        _ => &anchor.parent,
                    }
                    .set_permissions(fs::Permissions::from_mode(if target == "selector" {
                        0o640
                    } else {
                        0o750
                    }))
                    .unwrap();
                    anchor.restore(&budget)
                })
                .join()
                .unwrap();
                error(result, expected);
            } else {
                let path = match target {
                    "selector" => f.path(),
                    "namespace" => f.outside.path().join(NAMESPACE),
                    _ => f.outside.path().into(),
                };
                fs::set_permissions(
                    path,
                    fs::Permissions::from_mode(if target == "selector" { 0o640 } else { 0o750 }),
                )
                .unwrap();
                error(anchor.restore(&budget), expected);
            }
        }
    }
}

#[test]
fn input_bounds_and_real_workspace_binding_reject_before_any_creation() {
    let f = Fixture::new();
    let budget = unit();
    let guard = budget.guard(f.native.dir.path()).unwrap();
    let workspace = f.native.engine.caller().workspace.clone();
    for (authority, enrollment, generation, expected) in [
        (
            "a".repeat(TEXT_LIMIT + 1),
            "enrollment".into(),
            1,
            "bootstrap_scope_text",
        ),
        (
            "authority".into(),
            "e".repeat(TEXT_LIMIT + 1),
            1,
            "bootstrap_scope_text",
        ),
        (
            "authority".into(),
            "enrollment".into(),
            0,
            "bootstrap_selector_policy",
        ),
    ] {
        let mut audit = EnrollmentAudit::default();
        error(
            SelectedBootstrapAnchor::enroll(
                &guard,
                workspace.clone(),
                &authority,
                &enrollment,
                generation,
                f.outside.path(),
                &budget,
                &mut audit,
            ),
            expected,
        );
        assert!(audit.edges.is_empty());
    }
    let mut wrong = workspace.clone();
    wrong.epoch_id = other_id(&workspace.epoch_id);
    error(
        SelectedBootstrapAnchor::enroll(
            &guard,
            wrong,
            "authority",
            "enrollment",
            1,
            f.outside.path(),
            &budget,
            &mut EnrollmentAudit::default(),
        ),
        "bootstrap_workspace",
    );
    let mut oversized_scope = workspace.clone();
    oversized_scope.workspace_id = "0".repeat(TEXT_LIMIT + 1);
    error(
        SelectedBootstrapAnchor::enroll(
            &guard,
            oversized_scope,
            "authority",
            "enrollment",
            1,
            f.outside.path(),
            &budget,
            &mut EnrollmentAudit::default(),
        ),
        "bootstrap_scope_text",
    );
    error(
        bounded_path(&PathBuf::from(format!("/{}", "p".repeat(LIMIT)))),
        "bootstrap_path_bound",
    );
    let invalid_parent = f.native.dir.path().join("private-invalid-anchor-parent");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&invalid_parent)
        .unwrap();
    error(
        SelectedBootstrapAnchor::enroll(
            &guard,
            workspace,
            "authority",
            "enrollment",
            1,
            &invalid_parent,
            &budget,
            &mut EnrollmentAudit::default(),
        ),
        "bootstrap_external_parent",
    );
    assert!(!f.outside.path().join(NAMESPACE).exists());
    assert!(!invalid_parent.join(NAMESPACE).exists());
}
