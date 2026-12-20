//! Original owned source capture shared by controlled constructor/checkpoint
//! proofs. Owners are deliberately NOT held by the Arc authority or its pins.
use super::{controller::*, trust::SelectedSources, *};
use crate::{
    native_delivery::wire::Caller,
    native_profile::FileIdentity,
    native_sources::{ResolvedSources, SourceCheck, SourceResolver, selection::*},
};
use std::{
    cell::{Cell, RefCell},
    fs::{self, File, OpenOptions},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

struct ClockState {
    now: AtomicU64,
    live: AtomicBool,
}
pub(super) struct CapturedClockOwner(Arc<ClockState>);
#[derive(Clone)]
pub(super) struct ClockPin(Arc<ClockState>);
pub(super) struct ClockControl(Arc<ClockState>);
impl CapturedClockOwner {
    pub(super) fn original() -> (Self, ClockControl) {
        let state = Arc::new(ClockState {
            now: AtomicU64::new(10),
            live: AtomicBool::new(true),
        });
        (Self(state.clone()), ClockControl(state))
    }
    pub(super) fn pin(&self) -> ClockPin {
        ClockPin(self.0.clone())
    }
}
impl Drop for CapturedClockOwner {
    fn drop(&mut self) {
        self.0.live.store(false, Ordering::Release);
    }
}
impl ClockControl {
    pub(super) fn live(&self) -> bool {
        self.0.live.load(Ordering::Acquire)
    }
    pub(super) fn advance(&self, now: u64) {
        assert!(now >= self.0.now.load(Ordering::Acquire));
        self.force(now);
    }
    pub(super) fn force(&self, now: u64) {
        self.0.now.store(now, Ordering::Release);
    }
    pub(super) fn retire(&self) {
        self.0.live.store(false, Ordering::Release);
    }
}
impl ClockPin {
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub(super) fn live(&self) -> bool {
        self.0.live.load(Ordering::Acquire)
    }
}
impl SemanticClock for ClockPin {
    fn now_unix_ms(&self) -> crate::Result<u64> {
        require(self.live(), "capture_clock_retired")?;
        let now = self.0.now.load(Ordering::Acquire);
        require(now <= SAFE, "capture_clock_range")?;
        Ok(now)
    }
}
fn id(f: &File) -> crate::Result<FileIdentity> {
    let m = f.metadata()?;
    Ok(FileIdentity {
        device: m.dev().to_string(),
        inode: m.ino().to_string(),
    })
}
fn stamp(f: &File) -> crate::Result<Vec<i128>> {
    let m = f.metadata()?;
    Ok(metadata_stamp(&m))
}
fn metadata_stamp(m: &fs::Metadata) -> Vec<i128> {
    vec![
        m.dev() as i128,
        m.ino() as i128,
        m.len() as i128,
        m.nlink() as i128,
        m.mode() as i128,
        m.uid() as i128,
        m.mtime() as i128,
        m.mtime_nsec() as i128,
        m.ctime() as i128,
        m.ctime_nsec() as i128,
    ]
}
fn bytes(f: &File, limit: usize) -> crate::Result<Vec<u8>> {
    let m = f.metadata()?;
    require(
        m.is_file() && m.nlink() == 1 && m.len() <= limit as u64,
        "capture_file_policy",
    )?;
    let before = metadata_stamp(&m);
    let mut bytes = vec![0; m.len() as usize];
    f.read_exact_at(&mut bytes, 0)?;
    require(stamp(f)? == before, "capture_file_changed")?;
    Ok(bytes)
}
pub(super) struct SourceAuthority {
    pub(super) caller: Caller,
    pub(super) selection: HostSelection,
    pub(super) root: File,
    pub(super) files: Vec<(File, FileIdentity, Vec<u8>)>,
    pub(super) registry: ControllerSelectionRevocation,
    root_path: PathBuf,
    root_policy: (u64, u64, u32, u32),
    root_stamp: Vec<i128>,
    stamps: Vec<Vec<i128>>,
    pub(super) selects: AtomicUsize,
    pub(super) fd_reads: AtomicUsize,
    pub(super) validations: AtomicUsize,
    current_reads: Arc<AtomicUsize>,
    limit: usize,
    strict: bool,
}
impl SourceAuthority {
    pub(super) fn live(&self) -> crate::Result<()> {
        require(self.registry.live(), "capture_source_retired_or_foreign")
    }
    pub(super) fn validate_resources(&self) -> crate::Result<()> {
        self.live()?;
        let held = self.root.metadata()?;
        let at = fs::symlink_metadata(&self.root_path)?;
        require(
            at.is_dir()
                && !at.file_type().is_symlink()
                && (at.dev(), at.ino(), at.mode(), at.uid()) == self.root_policy
                && (held.dev(), held.ino(), held.mode(), held.uid()) == self.root_policy,
            "capture_source_root",
        )?;
        require(
            metadata_stamp(&at) == self.root_stamp && stamp(&self.root)? == self.root_stamp,
            "capture_source_root_stamp",
        )?;
        for ((file, expected, original), saved) in self.files.iter().zip(&self.stamps) {
            self.fd_reads.fetch_add(1, Ordering::Relaxed);
            require(
                id(file)? == *expected
                    && stamp(file)? == *saved
                    && bytes(file, self.limit)? == *original
                    && stamp(file)? == *saved,
                "capture_source_fd",
            )?;
        }
        Ok(())
    }
    pub(super) fn identities(&self) -> crate::Result<Vec<(u64, u64)>> {
        let mut ids = Vec::new();
        let m = self.root.metadata()?;
        ids.push((m.dev(), m.ino()));
        for (f, _, _) in &self.files {
            let m = f.metadata()?;
            ids.push((m.dev(), m.ino()));
        }
        Ok(ids)
    }
}
pub(super) struct SourceAdapter(pub(super) Arc<SourceAuthority>);
impl SourceHost for SourceAdapter {
    fn select(&self, caller: &Caller, revision: u64) -> crate::Result<HostSelection> {
        self.0.selects.fetch_add(1, Ordering::Relaxed);
        require(
            *caller == self.0.caller && revision == 1,
            "capture_source_retired_or_foreign",
        )?;
        self.0.live()?;
        if self.0.strict {
            self.0.validate_resources()?;
        } else {
            // ctor26 retains its original ordering/refusal behavior; the new
            // source-checkpoint profile additionally binds full root/FD stamps.
            require(self.0.root.metadata()?.is_dir(), "capture_source_root")?;
            for (file, expected, original) in &self.0.files {
                require(
                    id(file)? == *expected && bytes(file, self.0.limit)? == *original,
                    "capture_source_fd",
                )?;
            }
        }
        Ok(self.0.selection.clone())
    }
}
pub(super) struct CapturedSource {
    pub(super) authority: Arc<SourceAuthority>,
    pub(super) resolved: ResolvedSources,
    pub(super) check: SourceCheck,
    pub(super) freshness: u64,
}
pub(super) fn mandatory_sources(purpose: Purpose, until: u64) -> Vec<Source> {
    [
        ("contract", b"contract".as_slice(), Class::AcceptedContract),
        ("criterion", b"criterion".as_slice(), Class::Requirement),
        ("rule", b"rule".as_slice(), Class::Rule),
    ]
    .into_iter()
    .map(|(name, body, class)| Source {
        reference: ExactRef {
            id: name.into(),
            sha256: codec::bytes_hash(body),
        },
        root_index: 0,
        path: name.into(),
        bytes: body.len() as u64,
        class,
        audiences: vec![purpose.clone()],
        allowed: true,
        current: true,
        applicability: Some(Applicability {
            reference: ExactRef {
                id: format!("{name}-applicability"),
                sha256: codec::bytes_hash(format!("{name}-applicability").as_bytes()),
            },
            valid_from: 10,
            valid_until: until,
        }),
    })
    .collect()
}
pub(super) fn capture_original(
    caller: Caller,
    selection: HostSelection,
    epoch: &ControllerSelectionGeneration,
    now: u64,
    question: &str,
    limit: usize,
    strict: bool,
) -> crate::Result<CapturedSource> {
    require(
        selection.roots.len() == 1 && selection.sources.len() <= 256,
        "capture_source_roster",
    )?;
    let root_path = PathBuf::from(&selection.roots[0]);
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(&root_path)?;
    let m = root.metadata()?;
    let mut files = Vec::new();
    let mut stamps = Vec::new();
    for source in &selection.sources {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(root_path.join(&source.path))?;
        let saved = stamp(&f)?;
        let raw = bytes(&f, limit)?;
        require(stamp(&f)? == saved, "capture_file_changed")?;
        files.push((f.try_clone()?, id(&f)?, raw));
        stamps.push(saved);
    }
    let authority = Arc::new(SourceAuthority {
        caller,
        selection,
        root,
        files,
        registry: epoch.revocation(),
        root_path,
        root_policy: (m.dev(), m.ino(), m.mode(), m.uid()),
        root_stamp: metadata_stamp(&m),
        stamps,
        selects: AtomicUsize::new(0),
        fd_reads: AtomicUsize::new(0),
        validations: AtomicUsize::new(0),
        current_reads: Arc::new(AtomicUsize::new(0)),
        limit,
        strict,
    });
    let resolver = SourceResolver::provision(Box::new(SourceAdapter(authority.clone())), 1000)?
        .controlled_reads(authority.current_reads.clone());
    let (resolved, check) = resolver.resolve(&authority.caller, 1, question, now)?; // resolve itself checks ONCE.
    drop(resolver);
    Ok(CapturedSource {
        authority,
        resolved,
        check,
        freshness: 1000,
    })
}

pub(crate) struct OriginalSourceOwners {
    key: Arc<SourceOwnerKey>,
    captured: Cell<bool>,
    generation: RefCell<Option<ControllerSelectionGeneration>>,
    clock: RefCell<Option<CapturedClockOwner>>,
    control: ClockControl,
}
struct SourceOwnerKey;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceFault {
    Bytes,
    Inode,
    Root,
    Alias,
    DropGeneration,
    DropClock,
    Clock(u64),
}
impl OriginalSourceOwners {
    pub(super) fn original() -> Self {
        let (clock, control) = CapturedClockOwner::original();
        Self {
            key: Arc::new(SourceOwnerKey),
            captured: Cell::new(false),
            generation: RefCell::new(Some(ControllerSelectionGeneration::new())),
            clock: RefCell::new(Some(clock)),
            control,
        }
    }
    pub(super) fn capture(
        &self,
        caller: Caller,
        selection: HostSelection,
    ) -> crate::Result<Arc<ContributorASourceBundle>> {
        require(
            !self.captured.replace(true),
            "source_checkpoint_capture_repeated",
        )?;
        require(
            selection.purpose == Purpose::Contribute
                && selection.role == RoleInputs::Ordinary
                && selection.sources.len() == 3
                && [Class::AcceptedContract, Class::Requirement, Class::Rule]
                    .iter()
                    .all(|class| {
                        selection
                            .sources
                            .iter()
                            .filter(|s| &s.class == class)
                            .count()
                            == 1
                    }),
            "source_checkpoint_input_profile",
        )?;
        let generation = self.generation.borrow();
        let clock = self.clock.borrow();
        let pin = clock
            .as_ref()
            .ok_or(crate::Error("capture_clock_retired"))?
            .pin();
        let captured = capture_original(
            caller,
            selection,
            generation
                .as_ref()
                .ok_or(crate::Error("capture_source_retired_or_foreign"))?,
            pin.now_unix_ms()?,
            "original ContributorA context",
            64 * 1024,
            true,
        )?;
        Ok(Arc::new(ContributorASourceBundle {
            owner_key: self.key.clone(),
            captured,
            clock: pin,
            query_age: 240000,
            missing: AtomicBool::new(false),
        }))
    }
    pub(crate) fn retire_generation(&self) {
        drop(self.generation.borrow_mut().take());
    }
    pub(crate) fn owns(&self, bundle: &ContributorASourceBundle) -> bool {
        Arc::ptr_eq(&self.key, &bundle.owner_key)
            && self
                .clock
                .borrow()
                .as_ref()
                .is_some_and(|c| c.pin().same(&bundle.clock))
    }
    pub(crate) fn retire_clock(&self) {
        drop(self.clock.borrow_mut().take());
    }
    pub(crate) fn set_clock(&self, now: u64) {
        self.control.force(now);
    }
}
pub(crate) struct ContributorASourceBundle {
    owner_key: Arc<SourceOwnerKey>,
    pub(super) captured: CapturedSource,
    pub(super) clock: ClockPin,
    pub(super) query_age: u64,
    pub(super) missing: AtomicBool,
}
impl ContributorASourceBundle {
    pub(crate) fn query_age(&self) -> u64 {
        self.query_age
    }
    pub(crate) fn apply(&self, fault: SourceFault) -> crate::Result<()> {
        let authority = &self.captured.authority;
        match fault {
            SourceFault::Bytes | SourceFault::Inode => {
                let path = authority
                    .root_path
                    .join(&authority.selection.sources[0].path);
                let mut raw = authority.files[0].2.clone();
                if fault == SourceFault::Inode {
                    fs::rename(&path, path.with_extension("saved"))?;
                } else {
                    raw[0] ^= 1;
                }
                fs::write(path, raw)?;
            }
            SourceFault::Root => {
                fs::rename(
                    &authority.root_path,
                    authority.root_path.with_extension("saved"),
                )?;
                fs::create_dir(&authority.root_path)?;
                for (source, (_, _, raw)) in
                    authority.selection.sources.iter().zip(&authority.files)
                {
                    fs::write(authority.root_path.join(&source.path), raw)?;
                }
            }
            _ => return Err(crate::Error("source_fault_requires_owner_or_target")),
        }
        Ok(())
    }
    pub(crate) fn source_path(&self) -> PathBuf {
        self.captured
            .authority
            .root_path
            .join(&self.captured.authority.selection.sources[0].path)
    }
    pub(super) fn resolver(&self) -> crate::Result<SourceResolver> {
        Ok(SourceResolver::provision(
            Box::new(SourceAdapter(self.captured.authority.clone())),
            self.captured.freshness,
        )?
        .controlled_reads(self.captured.authority.current_reads.clone()))
    }
    pub(super) fn selected<'a>(&'a self, resolver: &'a SourceResolver) -> SelectedSources<'a> {
        SelectedSources {
            resolver,
            resolved: &self.captured.resolved,
            check: &self.captured.check,
        }
    }
    pub(crate) fn selection(&self) -> crate::Result<super::types::Selection> {
        let m = self.captured.resolved.manifest();
        let p = self.captured.resolved.packet();
        Ok(super::types::Selection {
            packet_ref: serde_json::from_value(m["packet_ref"].clone())?,
            source_manifest_ref: self.captured.resolved.manifest_ref().clone(),
            context_ref: ExactRef {
                id: "context".into(),
                sha256: p["context_sha256"]
                    .as_str()
                    .ok_or(crate::Error("source_context"))?
                    .into(),
            },
            inputs_ref: ExactRef {
                id: "inputs".into(),
                sha256: p["inputs_sha256"]
                    .as_str()
                    .ok_or(crate::Error("source_inputs"))?
                    .into(),
            },
            composition_vector_ref: None,
            candidate: None,
        })
    }
    pub(super) fn validate(&self, resolver: &SourceResolver, at: u64) -> crate::Result<()> {
        self.captured
            .authority
            .validations
            .fetch_add(1, Ordering::Relaxed);
        resolver.validate(&self.captured.resolved, &self.captured.check, at)
    }
    /// Retained liveness only; this does not issue a read or execution grant.
    pub(crate) fn pure(&self) -> crate::Result<()> {
        self.captured.authority.live()?;
        require(self.clock.live(), "capture_clock_retired")
    }
    pub(super) fn sample(&self) -> crate::Result<u64> {
        self.clock.now_unix_ms()
    }
    pub(crate) fn counts(&self) -> serde_json::Value {
        use serde_json::json;
        json!({"host_selects":self.captured.authority.selects.load(Ordering::Relaxed),"authority_fd_reads":self.captured.authority.fd_reads.load(Ordering::Relaxed),
            "current_read_passes":self.captured.authority.current_reads.load(Ordering::Relaxed),
            "explicit_validations":self.captured.authority.validations.load(Ordering::Relaxed),"source_files":self.captured.authority.files.len(),
            "source_bytes":self.captured.authority.files.iter().map(|(_,_,b)|b.len()).sum::<usize>()})
    }
}
