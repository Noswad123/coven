//! Directory association minimization, not DLP or native session history.
use super::model::{Inventory, digest};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    time::Instant,
};

#[cfg(all(test, unix))]
#[path = "privacy_fixture.rs"]
pub(super) mod fixture;

pub const PROFILE: &str = "directory_inventory_v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub profile: String,
    pub sensitive_root: String,
}

impl Policy {
    pub fn normalized(&self) -> Result<String> {
        let root = self
            .sensitive_root
            .strip_prefix("~/")
            .ok_or(Error("invalid_privacy_config"))?;
        let root = root.strip_suffix('/').unwrap_or(root);
        if self.profile != PROFILE
            || root.is_empty()
            || root.len() > 1024
            || root.contains('\u{fffd}')
            || root.chars().any(char::is_control)
            || root
                .split('/')
                .any(|p| p.is_empty() || matches!(p, "." | ".."))
            || root.split('/').count() > 256
        {
            return Err(Error("invalid_privacy_config"));
        }
        Ok(format!("~/{root}/"))
    }
    pub fn id(&self) -> Result<String> {
        Ok(digest(&[
            "coven.privacy.policy",
            PROFILE,
            &self.normalized()?,
        ]))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub terminal_id: String,
    pub class: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileInventory {
    pub profile: String,
    pub policy_id: String,
    pub inventory: Inventory,
    pub privacy: Vec<Record>,
}

pub(super) fn valid_pair(class: &str, reason: &str) -> bool {
    match class {
        "confirmed_outside" => reason == "outside",
        "restricted_tree" => reason == "inside_root",
        "unknown" => matches!(
            reason,
            "policy_root_unavailable"
                | "observation_changed"
                | "limit"
                | "invalid_directory_evidence"
                | "filesystem_indirection"
                | "conflicting_directories"
                | "missing_directory_evidence"
                | "mixed_ancestor"
        ),
        _ => false,
    }
}

pub(super) fn parse(value: serde_json::Value, policy: &Policy) -> Result<ProfileInventory> {
    let mut result: ProfileInventory =
        serde_json::from_value(value).map_err(|_| Error("schema_error"))?;
    result.inventory = super::parse_inventory(
        serde_json::to_value(&result.inventory).map_err(|_| Error("schema_error"))?,
    )?;
    if result.profile != PROFILE
        || result.policy_id != policy.id()?
        || result.privacy.len() != result.inventory.agents.len()
    {
        return Err(Error("schema_error"));
    }
    let mut seen = HashSet::new();
    for row in &result.privacy {
        let agent = result
            .inventory
            .agents
            .iter()
            .find(|a| a.terminal_id == row.terminal_id)
            .ok_or(Error("schema_error"))?;
        if !seen.insert(&row.terminal_id)
            || !valid_pair(&row.class, &row.reason)
            || [
                &agent.terminal_id,
                &agent.pane_id,
                &agent.workspace_id,
                &agent.tab_id,
            ]
            .iter()
            .any(|id| !super::valid_id(id))
            || (row.class != "confirmed_outside"
                && (agent.project.is_some()
                    || agent.pane_name.is_some()
                    || agent.activity != "unknown"
                    || agent.title != format!("Session {}", &agent.terminal_id[..12])
                    || agent
                        .provider
                        .as_deref()
                        .is_some_and(|p| family(p) != Some(p))
                    || agent
                        .provider_candidates
                        .iter()
                        .any(|p| family(p) != Some(p))))
        {
            return Err(Error("schema_error"));
        }
    }
    Ok(result)
}

fn family(value: &str) -> Option<&'static str> {
    // Recognition shares executable aliases, but never accepts paths as provider labels.
    if value.contains('/') {
        return None;
    }
    crate::agent_processes::provider_family(value)
}

#[derive(Default)]
pub(super) struct Evidence {
    pub hints: Vec<Option<String>>,
    pub runtime: Vec<Option<String>>,
    pub changed: bool,
    pub invalid: bool,
}

#[cfg(unix)]
fn identity(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(unix)]
pub(super) fn native_home() -> Option<PathBuf> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt};
    // Reentrant native account lookup; HOME is intentionally not consulted.
    let mut buf = vec![0u8; 65536];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() {
        return None;
    }
    let pwd = unsafe { pwd.assume_init() };
    if pwd.pw_dir.is_null() {
        return None;
    }
    let bytes = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_bytes();
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn native_home() -> Option<PathBuf> {
    None
}

#[cfg(unix)]
#[derive(PartialEq, Eq)]
struct Checked {
    directory: (u64, u64),
    ancestors: Vec<(u64, u64)>,
    observations: Vec<(PathBuf, Option<(u64, u64)>)>,
    indirection: bool,
}

#[cfg(unix)]
fn inspect(path: &Path, deadline: Instant) -> std::result::Result<Checked, &'static str> {
    if !path.is_absolute() || path.as_os_str().len() > 8192 {
        return Err("invalid_directory_evidence");
    }
    if path.components().count() > 256 {
        return Err("limit");
    }
    let mut current = PathBuf::from("/");
    let mut ancestors = Vec::new();
    let mut observations = Vec::new();
    let mut indirection = false;
    for component in std::iter::once(Component::RootDir).chain(path.components().skip(1)) {
        if Instant::now() >= deadline {
            return Err("limit");
        }
        match component {
            Component::RootDir => {}
            Component::Normal(part) => current.push(part),
            _ => return Err("invalid_directory_evidence"),
        }
        let metadata =
            std::fs::symlink_metadata(&current).map_err(|_| "invalid_directory_evidence")?;
        if metadata.file_type().is_symlink() {
            return Err("filesystem_indirection");
        }
        if !metadata.is_dir() {
            return Err("invalid_directory_evidence");
        }
        let id = identity(&metadata);
        ancestors.push(id);
        observations.push((current.clone(), Some(id)));
        let marker = current.join(".git");
        let marker_id = match std::fs::symlink_metadata(&marker) {
            Ok(m) => {
                if !m.is_dir() || m.file_type().is_symlink() {
                    indirection = true;
                }
                Some(identity(&m))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err("filesystem_indirection"),
        };
        observations.push((marker, marker_id));
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| "invalid_directory_evidence")?;
    let directory =
        identity(&std::fs::metadata(canonical).map_err(|_| "invalid_directory_evidence")?);
    if ancestors.last() != Some(&directory) {
        return Err("observation_changed");
    }
    Ok(Checked {
        directory,
        ancestors,
        observations,
        indirection,
    })
}

fn usable(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && value.starts_with('/')
        && !value.contains('\u{fffd}')
        && !value.chars().any(char::is_control)
        && !value.split('/').any(|p| matches!(p, "." | ".."))
}

#[cfg(unix)]
fn classify(
    root: Option<&Path>,
    evidence: &Evidence,
    deadline: Instant,
) -> (&'static str, &'static str) {
    classify_with_recheck(
        root,
        evidence,
        deadline,
        #[cfg(test)]
        || {},
    )
}

#[cfg(unix)]
fn classify_with_recheck(
    root: Option<&Path>,
    evidence: &Evidence,
    deadline: Instant,
    #[cfg(test)] before_recheck: impl FnOnce(),
) -> (&'static str, &'static str) {
    let Some(root) = root else {
        return ("unknown", "policy_root_unavailable");
    };
    let Ok(root_check) = inspect(root, deadline) else {
        return ("unknown", "policy_root_unavailable");
    };
    let mut reasons = HashSet::new();
    if root_check.indirection {
        reasons.insert("filesystem_indirection");
    }
    if evidence.changed {
        reasons.insert("observation_changed");
    }
    if evidence.invalid {
        reasons.insert("invalid_directory_evidence");
    }
    if evidence.runtime.is_empty() || evidence.runtime.iter().any(Option::is_none) {
        reasons.insert("missing_directory_evidence");
    }
    let mut checks = Vec::new();
    let mut inside = false;
    for value in evidence.hints.iter().chain(&evidence.runtime).flatten() {
        if !usable(value) {
            reasons.insert(if value.len() > 8192 {
                "limit"
            } else {
                "invalid_directory_evidence"
            });
            continue;
        }
        match inspect(Path::new(value), deadline) {
            Ok(check) => {
                if check.indirection {
                    reasons.insert("filesystem_indirection");
                }
                inside |= check.ancestors.contains(&root_check.directory);
                if root_check.ancestors.contains(&check.directory) {
                    reasons.insert("mixed_ancestor");
                }
                if checks
                    .first()
                    .is_some_and(|(_, first): &(String, Checked)| {
                        first.directory != check.directory
                    })
                {
                    reasons.insert("conflicting_directories");
                }
                checks.push((value.clone(), check));
            }
            Err(reason) => {
                reasons.insert(reason);
            }
        }
    }
    #[cfg(test)]
    before_recheck();
    // Recheck every component and marker, including definitive marker absence.
    if inspect(root, deadline).ok().as_ref() != Some(&root_check) {
        reasons.insert("observation_changed");
    }
    for (path, check) in &checks {
        if inspect(Path::new(path), deadline).ok().as_ref() != Some(check) {
            reasons.insert("observation_changed");
        }
    }
    if inside {
        return ("restricted_tree", "inside_root");
    }
    for reason in [
        "observation_changed",
        "limit",
        "invalid_directory_evidence",
        "filesystem_indirection",
        "conflicting_directories",
        "missing_directory_evidence",
        "mixed_ancestor",
    ] {
        if reasons.contains(reason) {
            return ("unknown", reason);
        }
    }
    ("confirmed_outside", "outside")
}

#[cfg(not(unix))]
fn classify(_: Option<&Path>, _: &Evidence, _: Instant) -> (&'static str, &'static str) {
    ("unknown", "policy_root_unavailable")
}

pub(super) fn project(
    inventory: Inventory,
    policy: &Policy,
    evidence: &std::collections::HashMap<String, Evidence>,
    deadline: Instant,
) -> Result<ProfileInventory> {
    let spec = policy.normalized()?;
    let root =
        native_home().map(|home| home.join(spec.trim_start_matches("~/").trim_end_matches('/')));
    project_with_root(inventory, policy, evidence, root.as_deref(), deadline)
}

fn project_with_root(
    mut inventory: Inventory,
    policy: &Policy,
    evidence: &std::collections::HashMap<String, Evidence>,
    root: Option<&Path>,
    deadline: Instant,
) -> Result<ProfileInventory> {
    let mut privacy = Vec::new();
    for agent in &mut inventory.agents {
        let empty = Evidence::default();
        let (class, reason) = classify(
            root,
            evidence.get(&agent.terminal_id).unwrap_or(&empty),
            deadline,
        );
        for (domain, id) in [
            ("terminal", &mut agent.terminal_id),
            ("pane", &mut agent.pane_id),
            ("workspace", &mut agent.workspace_id),
            ("tab", &mut agent.tab_id),
        ] {
            *id = digest(&["coven.privacy.locator", domain, &inventory.generation, id]);
        }
        if class != "confirmed_outside" {
            agent.title = format!("Session {}", &agent.terminal_id[..12]);
            agent.project = None;
            agent.pane_name = None;
            agent.activity = "unknown".into();
            agent.provider_candidates = agent
                .provider_candidates
                .iter()
                .filter_map(|p| family(p).map(str::to_owned))
                .collect();
            agent.provider_candidates.sort();
            agent.provider_candidates.dedup();
            agent.provider = if agent.evidence == "coven_process_discovery" {
                if agent.provider_candidates.len() == 1 {
                    agent.provider_candidates.first().cloned()
                } else {
                    None
                }
            } else {
                agent
                    .provider
                    .as_deref()
                    .and_then(family)
                    .map(str::to_owned)
            };
            if agent.evidence == "coven_process_discovery" && agent.provider_candidates.is_empty() {
                return Err(Error("schema_error"));
            }
        }
        privacy.push(Record {
            terminal_id: agent.terminal_id.clone(),
            class: class.into(),
            reason: reason.into(),
        });
    }
    Ok(ProfileInventory {
        profile: PROFILE.into(),
        policy_id: policy.id()?,
        inventory,
        privacy,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{collections::HashMap, time::Duration};

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }
    fn evidence(path: &Path) -> Evidence {
        Evidence {
            runtime: vec![Some(path.to_str().unwrap().into())],
            ..Evidence::default()
        }
    }
    fn policy() -> Policy {
        Policy {
            profile: PROFILE.into(),
            sensitive_root: "~/code/".into(),
        }
    }

    #[test]
    fn closed_normalized_policy_and_native_home() {
        let p = policy();
        let mut other = policy();
        other.sensitive_root = "~/code".into();
        assert_eq!(p.id().unwrap(), other.id().unwrap());
        for root in [
            "",
            "/code",
            "~other/code",
            "~/",
            "~/code//",
            "~/a//b",
            "~/a/../b",
            "~/./b",
            "~/a\nb",
            "~/a\u{fffd}",
        ] {
            other.sensitive_root = root.into();
            assert!(other.id().is_err(), "{root:?}");
        }
        other = policy();
        other.profile = "future".into();
        assert!(other.id().is_err());
        assert!(native_home().is_some_and(|p| p.is_absolute()));
        assert!(
            serde_json::from_str::<Policy>(
                r#"{"profile":"directory_inventory_v1","sensitive_root":"~/code/","extra":1}"#
            )
            .is_err()
        );
    }

    #[test]
    fn physical_fixture_setup_accepts_an_injected_home_alias_without_repairing_evidence() {
        let outer = fixture::Fixture::new();
        let home = outer.path().join("source-home");
        std::fs::create_dir(&home).unwrap();
        let alias = outer.path().join("home-alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        let fixture = fixture::Fixture::in_home(&alias);
        assert!(fixture.path().starts_with(&home));
        assert_eq!(fixture.path(), fixture.path().canonicalize().unwrap());
        let root = fixture.path().join("code");
        let outside = fixture.path().join("outside");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        assert_eq!(
            classify(Some(&root), &evidence(&outside), deadline()),
            ("confirmed_outside", "outside")
        );
        let unmodified_alias = alias.join(outside.strip_prefix(&home).unwrap());
        assert_eq!(
            classify(Some(&root), &evidence(&unmodified_alias), deadline()),
            ("unknown", "filesystem_indirection")
        );
    }

    #[test]
    fn native_home_and_projection_ignore_home_environment() {
        const CHILD: &str = "COVEN_PRIVACY_HOME_FIXTURE";
        if let Some(input) = std::env::var_os(CHILD) {
            let input: serde_json::Value = serde_json::from_str(input.to_str().unwrap()).unwrap();
            let home = Path::new(input["home"].as_str().unwrap());
            assert_eq!(native_home().as_deref(), Some(home));
            assert_ne!(std::env::var_os("HOME").unwrap(), home.as_os_str());
            let policy = Policy {
                profile: PROFILE.into(),
                sensitive_root: input["root_spec"].as_str().unwrap().into(),
            };
            let evidence = HashMap::from([(
                "t".into(),
                evidence(Path::new(input["outside"].as_str().unwrap())),
            )]);
            let projected = project(
                super::super::tests::inventory("t"),
                &policy,
                &evidence,
                deadline(),
            )
            .unwrap();
            assert_eq!(projected.privacy[0].class, "confirmed_outside");
            return;
        }
        let fixture = fixture::Fixture::new();
        let root = fixture.path().join("code");
        let outside = fixture.path().join("outside");
        let fake_home = fixture.path().join("untrusted-home");
        for path in [&root, &outside, &fake_home] {
            std::fs::create_dir(path).unwrap();
        }
        let input = serde_json::json!({"home":native_home().unwrap(), "root_spec":fixture.root_spec(&root), "outside":outside});
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "observer::privacy::tests::native_home_and_projection_ignore_home_environment",
                "--test-threads=1",
            ])
            .env("HOME", fake_home)
            .env(CHILD, input.to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }

    #[test]
    fn classifier_recheck_rejects_git_marker_creation_change_and_replacement() {
        for mutation in ["create", "change", "replace"] {
            let fixture = fixture::Fixture::new();
            let root = fixture.path().join("code");
            let outside = fixture.path().join("outside");
            std::fs::create_dir(&root).unwrap();
            std::fs::create_dir(&outside).unwrap();
            let marker = outside.join(".git");
            if mutation != "create" {
                std::fs::create_dir(&marker).unwrap();
            }
            let evidence = evidence(&outside);
            assert_eq!(
                classify(Some(&root), &evidence, deadline()),
                ("confirmed_outside", "outside")
            );
            let result = classify_with_recheck(Some(&root), &evidence, deadline(), || {
                if mutation != "create" {
                    // Keep the old inode alive so replacement cannot reuse its identity.
                    std::fs::rename(&marker, fixture.path().join("retired-marker")).unwrap();
                }
                if mutation == "change" {
                    std::fs::write(&marker, "gitdir: RECHECK_CANARY").unwrap();
                } else {
                    std::fs::create_dir(&marker).unwrap();
                }
            });
            assert_eq!(result, ("unknown", "observation_changed"), "{mutation}");
        }
    }

    #[test]
    fn outside_inside_ancestor_conflict_missing_invalid_lossy_and_precedence() {
        let dir = fixture::Fixture::new();
        let root = dir.path().join("code");
        let outside = dir.path().join("code-other");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let classify = |e: &Evidence| super::classify(Some(&root), e, deadline());
        assert_eq!(
            classify(&evidence(&outside)),
            ("confirmed_outside", "outside")
        );
        assert_eq!(
            classify(&evidence(&root)),
            ("restricted_tree", "inside_root")
        );
        assert_eq!(
            classify(&evidence(dir.path())),
            ("unknown", "mixed_ancestor")
        );
        assert_eq!(
            classify(&Evidence::default()),
            ("unknown", "missing_directory_evidence")
        );
        for path in [
            "relative",
            "",
            "/bad\npath",
            "/bad\u{fffd}path",
            "/gone/../path",
        ] {
            let e = Evidence {
                runtime: vec![Some(path.into())],
                ..Evidence::default()
            };
            assert_eq!(classify(&e), ("unknown", "invalid_directory_evidence"));
        }
        let mut e = evidence(&outside);
        e.hints.push(Some(dir.path().to_str().unwrap().into()));
        assert_eq!(classify(&e), ("unknown", "conflicting_directories"));
        e.runtime.push(None);
        e.changed = true;
        assert_eq!(classify(&e), ("unknown", "observation_changed"));
        e.hints.push(Some(root.to_str().unwrap().into()));
        assert_eq!(classify(&e), ("restricted_tree", "inside_root"));
        assert_eq!(
            super::classify(None, &e, deadline()),
            ("unknown", "policy_root_unavailable")
        );
        let e = Evidence {
            runtime: vec![Some(format!("/{}", "x".repeat(8192)))],
            ..Evidence::default()
        };
        assert_eq!(classify(&e), ("unknown", "limit"));
        let e = Evidence {
            runtime: vec![Some(format!("/{}", "component/".repeat(257)))],
            ..Evidence::default()
        };
        assert_eq!(classify(&e), ("unknown", "limit"));
        assert_eq!(
            classify(&evidence(&outside.join("deleted"))),
            ("unknown", "invalid_directory_evidence")
        );
    }

    #[test]
    fn symlinks_gitfiles_inner_and_ancestor_markers_and_replacement() {
        let dir = fixture::Fixture::new();
        let root = dir.path().join("code");
        let outside = dir.path().join("outside");
        let child = outside.join("child");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir(child.join(".git")).unwrap();
        assert_eq!(
            classify(Some(&root), &evidence(&child), deadline()),
            ("confirmed_outside", "outside")
        );
        std::fs::write(outside.join(".git"), "CANARY gitdir private").unwrap();
        assert_eq!(
            classify(Some(&root), &evidence(&child), deadline()),
            ("unknown", "filesystem_indirection")
        );
        std::fs::remove_file(outside.join(".git")).unwrap();
        std::os::unix::fs::symlink(&root, outside.join(".git")).unwrap();
        assert_eq!(
            classify(Some(&root), &evidence(&child), deadline()),
            ("unknown", "filesystem_indirection")
        );
        std::fs::remove_file(outside.join(".git")).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        assert_eq!(
            classify(Some(&root), &evidence(&alias), deadline()),
            ("unknown", "filesystem_indirection")
        );
        assert_eq!(
            classify(Some(&alias), &evidence(&child), deadline()),
            ("unknown", "policy_root_unavailable")
        );
        std::fs::write(root.join(".git"), "gitdir: CANARY").unwrap();
        // A marker inside the sensitive tree never permits ordinary metadata.
        assert_eq!(
            classify(Some(&root), &evidence(&root), deadline()),
            ("restricted_tree", "inside_root")
        );
    }

    #[test]
    fn lossy_native_bytes_and_real_replacement_spelling_cannot_confirm_outside() {
        use std::os::unix::ffi::OsStringExt;
        let dir = fixture::Fixture::new();
        let root = dir.path().join("code");
        std::fs::create_dir(&root).unwrap();
        let raw = dir
            .path()
            .join(std::ffi::OsString::from_vec(b"native\xff".to_vec()));
        let replacement = dir.path().join("native\u{fffd}");
        std::fs::create_dir(&raw).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        assert_eq!(raw.to_string_lossy(), replacement.to_string_lossy());
        for path in [&raw, &replacement] {
            let e = Evidence {
                runtime: vec![Some(path.to_string_lossy().into_owned())],
                ..Evidence::default()
            };
            assert_eq!(
                classify(Some(&root), &e, deadline()),
                ("unknown", "invalid_directory_evidence")
            );
        }
    }

    #[test]
    fn final_projection_canaries_positive_metadata_and_sidecar_integrity() {
        let dir = fixture::Fixture::new();
        let root = dir.path().join("code");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let mut inventory = super::super::tests::inventory("CANARY_TERMINAL");
        let a = &mut inventory.agents[0];
        a.title = "CANARY_TITLE".into();
        a.pane_name = Some("CANARY_LABEL".into());
        a.project = Some("CANARY_PROJECT".into());
        a.provider = Some("CANARY_PROVIDER".into());
        a.provider_candidates = vec!["CANARY_PROVIDER".into(), "claude-code".into()];
        let make = |path| {
            let evidence = HashMap::from([("CANARY_TERMINAL".into(), evidence(path))]);
            project_with_root(
                inventory.clone(),
                &policy(),
                &evidence,
                Some(&root),
                deadline(),
            )
            .unwrap()
        };
        let restricted = make(&root);
        let value = serde_json::to_value(&restricted).unwrap();
        assert!(!value.to_string().contains("CANARY"));
        assert_eq!(
            restricted.inventory.agents[0].provider_candidates,
            ["claude"]
        );
        assert_eq!(restricted.privacy[0].class, "restricted_tree");
        parse(value.clone(), &policy()).unwrap();
        let outside = make(&outside);
        assert_eq!(outside.inventory.agents[0].title, "CANARY_TITLE");
        assert_eq!(
            outside.inventory.agents[0].project.as_deref(),
            Some("CANARY_PROJECT")
        );
        assert_eq!(outside.privacy[0].class, "confirmed_outside");
        assert_eq!(
            outside.inventory.agents[0].terminal_id,
            restricted.inventory.agents[0].terminal_id
        );
        for kind in [
            "missing",
            "duplicate",
            "extra",
            "class",
            "reason",
            "handle",
            "policy",
            "profile",
            "leak",
        ] {
            let mut bad = value.clone();
            match kind {
                "missing" => bad["privacy"] = serde_json::json!([]),
                "duplicate" | "extra" => {
                    let row = bad["privacy"][0].clone();
                    bad["privacy"].as_array_mut().unwrap().push(row);
                }
                "class" => bad["privacy"][0]["class"] = "future".into(),
                "reason" => bad["privacy"][0]["reason"] = "outside".into(),
                "handle" => bad["privacy"][0]["terminal_id"] = "f".repeat(64).into(),
                "policy" => bad["policy_id"] = "f".repeat(64).into(),
                "profile" => bad["profile"] = "future".into(),
                _ => bad["inventory"]["agents"][0]["project"] = "CANARY".into(),
            }
            assert!(parse(bad, &policy()).is_err(), "{kind}");
        }
        let mut duplicate = value.clone();
        let mut second = duplicate["inventory"]["agents"][0].clone();
        second["terminal_id"] = "f".repeat(64).into();
        second["pane_id"] = "e".repeat(64).into();
        duplicate["inventory"]["agents"]
            .as_array_mut()
            .unwrap()
            .push(second);
        let record = duplicate["privacy"][0].clone();
        duplicate["privacy"].as_array_mut().unwrap().push(record);
        assert!(parse(duplicate, &policy()).is_err());
        let mut extension = value;
        extension["privacy"][0]["extra"] = "CANARY".into();
        assert!(parse(extension, &policy()).is_err());
    }
}
