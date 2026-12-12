//! Standalone synthetic pair kernel. NOT a K backend, InventoryHost, native proof,
//! execution grant, resource-closure proof, or physical-power-loss certification.
//! The fixture parent is trusted against concurrent adversarial rename. Checking
//! identity before unlink is NOT an atomic unlink-by-inode primitive.
use crate::{Result, error::require, native_delivery::raw_sha256};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

const FORMAT: &str = "controlled-pair-live-only-v1";
const POOL: usize = 128 * 1024;
const LEDGER: usize = 64 * 1024;
const PAYLOAD: usize = 4096;
const METADATA: usize = 256;
const CONTROL: usize = 4096;
const PROTECTED: usize = 4096;
const SEAL: &[u8] = b"PAIRSEAL";
const NAMES: [&str; 7] = [
    "catalog",
    "host.lock",
    "ledger",
    "stage.tmp",
    "stage.final",
    "confirm.tmp",
    "confirm.final",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrototypeSelection {
    LiveOnlyV1,
    Unselected,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Fresh,
    Busy,
    AckReady,
    Spent,
    Unknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Id {
    dev: u64,
    ino: u64,
}
fn id(file: &File) -> Result<Id> {
    let m = file.metadata()?;
    Ok(Id {
        dev: m.dev(),
        ino: m.ino(),
    })
}
fn cstr(name: &str) -> Result<CString> {
    CString::new(name).map_err(|_| crate::Error("prototype_name"))
}
fn opened(dir: &File, name: &str, create: bool) -> Result<File> {
    require(NAMES.contains(&name), "prototype_name")?;
    let flags = libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if create {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
        } else {
            libc::O_RDONLY
        };
    let fd = unsafe { libc::openat(dir.as_raw_fd(), cstr(name)?.as_ptr(), flags, 0o600) };
    require(fd >= 0, "prototype_open")?;
    let file = unsafe { File::from_raw_fd(fd) };
    let m = file.metadata()?;
    require(
        m.is_file() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o7777 == 0o600,
        "prototype_file_privacy",
    )?;
    Ok(file)
}
fn directory(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let m = file.metadata()?;
    require(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o7777 == 0o700,
        "prototype_directory_privacy",
    )?;
    Ok(file)
}
fn bytes(file: &File, limit: usize) -> Result<Vec<u8>> {
    let len =
        usize::try_from(file.metadata()?.len()).map_err(|_| crate::Error("prototype_size"))?;
    require(len <= limit, "prototype_size")?;
    let mut raw = vec![0; len];
    file.read_exact_at(&mut raw, 0)?;
    Ok(raw)
}

struct Unit {
    deadline: Instant,
    stop: Rc<Cell<bool>>,
}
impl Unit {
    fn new() -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(3),
            stop: Rc::new(Cell::new(false)),
        }
    }
    fn check(&self) -> Result<()> {
        require(
            !self.stop.get() && Instant::now() < self.deadline,
            "prototype_unit",
        )
    }
}
// Private budget seam. A native adapter delegates to the borrowed original
// EffectBudget/context; marker is RAM association identity, NOT copied stop state.
trait Checks {
    fn check(&self) -> Result<()>;
    fn deadline(&self) -> Instant;
    fn marker(&self) -> &Rc<Cell<bool>>;
    fn request_stop(&self);
}
impl Checks for Unit {
    fn check(&self) -> Result<()> {
        Unit::check(self)
    }
    fn deadline(&self) -> Instant {
        self.deadline
    }
    fn marker(&self) -> &Rc<Cell<bool>> {
        &self.stop
    }
    fn request_stop(&self) {
        self.stop.set(true);
    }
}
#[derive(Serialize)]
struct Pair {
    key: String,
    generation: u64,
    predecessor: String,
    stage: Vec<u8>,
    confirm: Vec<u8>,
}
impl Pair {
    fn synthetic(generation: u64) -> Self {
        let stage = format!("SYNTHETIC stage {generation}").into_bytes();
        let confirm = format!("SYNTHETIC confirm {}", raw_sha256(&stage)).into_bytes();
        Self {
            key: "synthetic-only".into(),
            generation,
            predecessor: "synthetic-predecessor".into(),
            stage,
            confirm,
        }
    }
    fn digest(&self) -> Result<String> {
        self.check()?;
        Ok(raw_sha256(&serde_json::to_vec(self)?))
    }
    fn check(&self) -> Result<()> {
        require(
            self.generation > 0
                && !self.key.is_empty()
                && self.key.len() <= METADATA
                && !self.predecessor.is_empty()
                && self.predecessor.len() <= METADATA
                && !self.stage.is_empty()
                && !self.confirm.is_empty()
                && self.stage.len() <= PAYLOAD
                && self.confirm.len() <= PAYLOAD,
            "prototype_pair",
        )
    }
}

// Logical-byte/capacity MODEL, not ArtifactBudget or exact Btrfs allocation.
// R+U+F+H fits the already-charged pool; external charge is existing+P+pool,
// never pool+its contents. No second lease, refund, or capacity recycling.
// Existing CONTROL bytes reserve the bounded catalog plus empty lock outside
// the pool. H=LEDGER is a worst-case logical ledger allowance inside the pool.
// Directory/inode metadata and Btrfs extent allocation are NOT measured by this model.
#[derive(Clone, Debug)]
struct PoolModel {
    capacity: usize,
    existing: usize,
    protected: usize,
    max_frames: usize,
    max_temps: usize,
    leased: bool,
    lengths: [usize; 2],
    progress: [u8; 2],
}
impl PoolModel {
    fn new() -> Self {
        Self {
            capacity: POOL,
            existing: CONTROL,
            protected: PROTECTED,
            max_frames: 256,
            max_temps: 16,
            leased: false,
            lengths: [0; 2],
            progress: [0; 2],
        }
    }
    fn totals(&self) -> (usize, usize, usize, usize) {
        let (mut r, mut u, mut f) = (0, 0, 0);
        for (&len, &phase) in self.lengths.iter().zip(&self.progress) {
            match phase {
                0 => f += 2 * len,
                1 => {
                    u += len;
                    f += len;
                }
                2 => u += 2 * len,
                3 => {
                    r += len;
                    u += len;
                }
                _ => r += len,
            }
        }
        (r, u, f, LEDGER)
    }
    fn check(&self) -> Result<()> {
        let (r, u, f, h) = self.totals();
        require(
            self.existing
                .checked_add(self.protected)
                .and_then(|n| n.checked_add(self.capacity))
                .is_some_and(|n| n <= 64 * 1024 * 1024)
                && r + u + f + h <= self.capacity
                && self.max_temps >= 2
                && self.max_frames >= 4,
            "prototype_pool",
        )
    }
    fn lease(&mut self, pair: &Pair) -> Result<()> {
        require(!self.leased, "prototype_lease_spent")?;
        pair.check()?;
        let mut next = self.clone();
        next.lengths = [pair.stage.len(), pair.confirm.len()];
        next.check()?;
        next.leased = true;
        *self = next;
        Ok(())
    }
    fn advance(&mut self, frame: usize, phase: u8) -> Result<()> {
        require(
            frame < 2
                && phase <= 4
                && (phase == self.progress[frame] || phase == self.progress[frame] + 1),
            "prototype_model_order",
        )?;
        self.progress[frame] = phase;
        self.check()
    }
    fn charged_once(&self) -> usize {
        self.existing + self.protected + self.capacity
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    BeginBody,
    BeginSync,
    BeginSeal,
    StageCreate,
    StageWrite,
    StageFileSync,
    StageLink,
    StageDirSync,
    StageCleanup,
    StageCleanupSync,
    AckBody,
    AckSync,
    AckSeal,
    ConfirmCreate,
    ConfirmWrite,
    ConfirmFileSync,
    ConfirmLink,
    ConfirmDirSync,
    ConfirmCleanup,
    ConfirmCleanupSync,
    CommitBody,
    CommitSync,
    CommitSeal,
}
const STEPS: [Step; 23] = [
    Step::BeginBody,
    Step::BeginSync,
    Step::BeginSeal,
    Step::StageCreate,
    Step::StageWrite,
    Step::StageFileSync,
    Step::StageLink,
    Step::StageDirSync,
    Step::StageCleanup,
    Step::StageCleanupSync,
    Step::AckBody,
    Step::AckSync,
    Step::AckSeal,
    Step::ConfirmCreate,
    Step::ConfirmWrite,
    Step::ConfirmFileSync,
    Step::ConfirmLink,
    Step::ConfirmDirSync,
    Step::ConfirmCleanup,
    Step::ConfirmCleanupSync,
    Step::CommitBody,
    Step::CommitSync,
    Step::CommitSeal,
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Before,
    After,
}
#[derive(Clone, Copy)]
enum Injection {
    None,
    Cut(Step, Edge),
    Partial(Step),
    WrongBytes(Step),
    Stop(Step),
    SubstituteCleanup,
    Reenter,
}
struct Fault {
    injection: Injection,
    reached: Cell<bool>,
    seen: RefCell<Vec<(Step, Edge)>>,
}
impl Fault {
    fn new(injection: Injection) -> Self {
        Self {
            injection,
            reached: Cell::new(false),
            seen: RefCell::new(vec![]),
        }
    }
}
#[derive(Default, Debug)]
struct SyncCounts {
    enrollment: usize,
    witness: usize,
    file: usize,
    directory: usize,
    cleanup: usize,
}

struct Life {
    alive: Cell<bool>,
    gate: Cell<Gate>,
    generation: u64,
}
impl Life {
    fn may_begin(&self, generation: u64) -> bool {
        self.alive.get() && self.gate.get() == Gate::Fresh && generation == self.generation
    }
}
struct LiveTxnToken {
    life: Rc<Life>,
    pair: Pair,
    binding: String,
    deadline: Instant,
    stop: Rc<Cell<bool>>,
    stage_ack: bool,
    done: bool,
}
impl Drop for LiveTxnToken {
    fn drop(&mut self) {
        if !self.done {
            self.life.gate.set(Gate::Unknown);
        }
    }
}
struct LiveAck {
    life: Rc<Life>,
    deadline: Instant,
    stop: Rc<Cell<bool>>,
    generation: u64,
    consumed: bool,
}
impl Drop for LiveAck {
    fn drop(&mut self) {
        if !self.consumed {
            self.life.gate.set(Gate::Unknown);
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Catalog {
    format: String,
    generation: u64,
    directory: Id,
    lock: Id,
    ledger: Id,
    pool: usize,
}
#[derive(Clone, Serialize, Deserialize)]
struct Fact {
    name: String,
    inode: Id,
    len: usize,
    digest: String,
}
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    kind: String,
    generation: u64,
    pair: String,
    previous: String,
    facts: Vec<Fact>,
    logical_rufh: [usize; 4],
}
struct Owned {
    file: File,
    tmp: &'static str,
    final_name: &'static str,
    expected: Vec<u8>,
}
struct Host {
    path: PathBuf,
    dir: File,
    lock: File,
    ledger: RefCell<File>,
    catalog: Catalog,
    life: Rc<Life>,
    pool: RefCell<PoolModel>,
    frames: RefCell<[Option<Owned>; 2]>,
    previous: RefCell<String>,
    expected_ledger: RefCell<Vec<u8>>,
    syncs: RefCell<SyncCounts>,
}
impl Drop for Host {
    fn drop(&mut self) {
        self.life.alive.set(false);
        self.life.gate.set(Gate::Unknown);
    }
}
impl Host {
    fn enroll(
        root: &Path,
        selection: PrototypeSelection,
        generation: u64,
        unit: &Unit,
    ) -> Result<Self> {
        require(
            selection == PrototypeSelection::LiveOnlyV1 && generation > 0,
            "prototype_selection",
        )?;
        unit.check()?;
        let path = root.join("pair");
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let dir = directory(&path)?;
        let lock = opened(&dir, "host.lock", true)?;
        require(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "prototype_host_busy",
        )?;
        let ledger = opened(&dir, "ledger", true)?;
        let catalog = Catalog {
            format: FORMAT.into(),
            generation,
            directory: id(&dir)?,
            lock: id(&lock)?,
            ledger: id(&ledger)?,
            pool: POOL,
        };
        let catalog_bytes = serde_json::to_vec(&catalog)?;
        require(catalog_bytes.len() <= CONTROL, "prototype_control_cap")?;
        let mut cat = opened(&dir, "catalog", true)?;
        cat.write_all(&catalog_bytes)?;
        lock.sync_all()?;
        ledger.sync_all()?;
        cat.sync_all()?;
        dir.sync_all()?;
        File::open(root)?.sync_all()?;
        unit.check()?;
        Ok(Self {
            path,
            dir,
            lock,
            ledger: RefCell::new(ledger),
            catalog,
            life: Rc::new(Life {
                alive: Cell::new(true),
                gate: Cell::new(Gate::Fresh),
                generation,
            }),
            pool: RefCell::new(PoolModel::new()),
            frames: RefCell::new([None, None]),
            previous: RefCell::new(String::new()),
            expected_ledger: RefCell::new(vec![]),
            syncs: RefCell::new(SyncCounts {
                enrollment: 5,
                ..Default::default()
            }),
        })
    }
    fn namespace(&self) -> Result<()> {
        require(
            self.life.alive.get()
                && id(&self.dir)? == self.catalog.directory
                && id(&self.lock)? == self.catalog.lock,
            "prototype_identity",
        )?;
        require(
            id(&directory(&self.path)?)? == self.catalog.directory,
            "prototype_identity",
        )?;
        for name in ["catalog", "host.lock", "ledger"] {
            let f = opened(&self.dir, name, false)?;
            require(f.metadata()?.nlink() == 1, "prototype_identity")?;
            if name == "ledger" {
                require(
                    id(&f)? == self.catalog.ledger
                        && bytes(&f, LEDGER)? == *self.expected_ledger.borrow(),
                    "prototype_identity",
                )?;
            }
            if name == "host.lock" {
                require(
                    id(&f)? == self.catalog.lock && f.metadata()?.len() == 0,
                    "prototype_identity",
                )?;
            }
            if name == "catalog" {
                require(
                    bytes(&f, CONTROL)? == serde_json::to_vec(&self.catalog)?,
                    "prototype_catalog",
                )?;
            }
        }
        let names = fs::read_dir(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))?
            .take(NAMES.len() + 1)
            .collect::<std::io::Result<Vec<_>>>()?;
        require(
            names
                .iter()
                .all(|e| e.file_name().to_str().is_some_and(|n| NAMES.contains(&n)))
                && names.len() <= NAMES.len(),
            "prototype_namespace",
        )
    }
    fn token(&self, token: &LiveTxnToken, unit: &impl Checks) -> Result<()> {
        let owned = Rc::ptr_eq(&self.life, &token.life);
        let result = (|| {
            require(owned, "prototype_token")?;
            token.pair.check()?;
            require(
                token.pair.generation == self.life.generation
                    && token.binding == token.pair.digest()?
                    && self.life.gate.get() == Gate::Busy
                    && unit.deadline() == token.deadline
                    && Rc::ptr_eq(unit.marker(), &token.stop),
                "prototype_token",
            )?;
            unit.check()?;
            self.namespace()?;
            self.pool.borrow().check()
        })();
        if owned && result.is_err() {
            self.life.gate.set(Gate::Unknown);
        }
        result
    }
    fn step<T>(
        &self,
        step: Step,
        unit: &impl Checks,
        fault: &Fault,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        unit.check()?;
        self.namespace()?;
        unit.check()?;
        fault.seen.borrow_mut().push((step, Edge::Before));
        if matches!(fault.injection, Injection::Cut(s,Edge::Before) if s == step) {
            fault.reached.set(true);
            return Err(crate::Error("prototype_cut"));
        }
        if matches!(fault.injection, Injection::Reenter) && step == Step::BeginBody {
            fault.reached.set(true);
            require(
                self.begin(
                    Pair::synthetic(self.life.generation),
                    unit,
                    &Fault::new(Injection::None),
                )
                .is_err(),
                "prototype_reentrancy",
            )?;
        }
        let value = action()?;
        unit.check()?;
        self.namespace()?;
        unit.check()?;
        fault.seen.borrow_mut().push((step, Edge::After));
        if matches!(fault.injection, Injection::Cut(s,Edge::After) if s == step) {
            fault.reached.set(true);
            return Err(crate::Error("prototype_cut"));
        }
        if matches!(fault.injection, Injection::Stop(s) if s == step) {
            fault.reached.set(true);
            unit.request_stop();
        }
        unit.check()?;
        Ok(value)
    }
    fn write_part(&self, file: &mut File, data: &[u8], step: Step, fault: &Fault) -> Result<()> {
        if matches!(fault.injection, Injection::Partial(s) if s == step) {
            file.write_all(&data[..data.len().max(2) / 2])?;
            fault.reached.set(true);
            return Err(crate::Error("prototype_partial"));
        }
        if matches!(fault.injection, Injection::WrongBytes(s) if s == step) {
            let mut wrong = data.to_vec();
            wrong[0] ^= 1;
            file.write_all(&wrong)?;
            fault.reached.set(true);
            return Ok(());
        }
        file.write_all(data)?;
        Ok(())
    }
    fn fact(&self, owned: &Owned) -> Result<Fact> {
        let at = opened(&self.dir, owned.final_name, false)?;
        require(
            id(&at)? == id(&owned.file)?
                && bytes(&owned.file, PAYLOAD)? == owned.expected
                && bytes(&at, PAYLOAD)? == owned.expected,
            "prototype_payload",
        )?;
        let present = match fs::symlink_metadata(self.path.join(owned.tmp)) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        if present {
            require(
                id(&opened(&self.dir, owned.tmp, false)?)? == id(&owned.file)?,
                "prototype_alias",
            )?;
            let index = usize::from(owned.tmp == "confirm.tmp");
            require(self.pool.borrow().progress[index] != 4, "prototype_alias")?;
        }
        require(
            owned.file.metadata()?.nlink() == if present { 2 } else { 1 },
            "prototype_alias",
        )?;
        Ok(Fact {
            name: owned.final_name.into(),
            inode: id(&owned.file)?,
            len: owned.expected.len(),
            digest: raw_sha256(&owned.expected),
        })
    }
    fn checkpoint(&self, kind: &str, pair: &Pair, unit: &impl Checks, fault: &Fault) -> Result<()> {
        pair.check()?;
        let steps = match kind {
            "BEGIN" => [Step::BeginBody, Step::BeginSync, Step::BeginSeal],
            "STAGE_ACK" => [Step::AckBody, Step::AckSync, Step::AckSeal],
            _ => [Step::CommitBody, Step::CommitSync, Step::CommitSeal],
        };
        let facts = if kind == "BEGIN" {
            vec![]
        } else {
            self.frames
                .borrow()
                .iter()
                .flatten()
                .map(|f| self.fact(f))
                .collect::<Result<Vec<_>>>()?
        };
        let (r, u, f, h) = self.pool.borrow().totals();
        let record = Record {
            kind: kind.into(),
            generation: pair.generation,
            pair: pair.digest()?,
            previous: self.previous.borrow().clone(),
            facts,
            logical_rufh: [r, u, f, h],
        };
        let data = serde_json::to_vec(&record)?;
        require(data.len() <= 4096, "prototype_record")?;
        let hash = raw_sha256(&data);
        let mut body = (data.len() as u32).to_be_bytes().to_vec();
        body.extend(&data);
        body.extend(hash.as_bytes());
        require(
            self.ledger.borrow().metadata()?.len() as usize + body.len() + SEAL.len() <= LEDGER,
            "prototype_ledger_cap",
        )?;
        self.step(steps[0], unit, fault, || {
            self.write_part(&mut self.ledger.borrow_mut(), &body, steps[0], fault)?;
            self.expected_ledger.borrow_mut().extend(&body);
            Ok(())
        })?;
        self.step(steps[1], unit, fault, || {
            self.ledger.borrow().sync_all()?;
            self.syncs.borrow_mut().witness += 1;
            Ok(())
        })?;
        self.step(steps[2], unit, fault, || {
            self.write_part(&mut self.ledger.borrow_mut(), SEAL, steps[2], fault)?;
            self.expected_ledger.borrow_mut().extend(SEAL);
            Ok(())
        })?;
        *self.previous.borrow_mut() = hash;
        Ok(())
    }
    fn begin(&self, pair: Pair, unit: &impl Checks, fault: &Fault) -> Result<LiveTxnToken> {
        pair.check()?;
        let binding = pair.digest()?;
        require(self.life.may_begin(pair.generation), "prototype_live_only")?;
        unit.check()?;
        self.namespace()?;
        require(
            fs::read_dir(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))?
                .take(4)
                .count()
                == 3,
            "prototype_namespace_not_fresh",
        )?;
        self.pool.borrow_mut().lease(&pair)?;
        self.life.gate.set(Gate::Busy);
        let result = self.checkpoint("BEGIN", &pair, unit, fault);
        if result.is_err() {
            self.life.gate.set(Gate::Unknown);
        }
        result?;
        Ok(LiveTxnToken {
            life: self.life.clone(),
            pair,
            binding,
            deadline: unit.deadline(),
            stop: unit.marker().clone(),
            stage_ack: false,
            done: false,
        })
    }
    fn publish(
        &self,
        index: usize,
        payload: &[u8],
        unit: &impl Checks,
        fault: &Fault,
    ) -> Result<()> {
        let (tmp, final_name, steps) = if index == 0 {
            (
                "stage.tmp",
                "stage.final",
                [
                    Step::StageCreate,
                    Step::StageWrite,
                    Step::StageFileSync,
                    Step::StageLink,
                    Step::StageDirSync,
                    Step::StageCleanup,
                    Step::StageCleanupSync,
                ],
            )
        } else {
            (
                "confirm.tmp",
                "confirm.final",
                [
                    Step::ConfirmCreate,
                    Step::ConfirmWrite,
                    Step::ConfirmFileSync,
                    Step::ConfirmLink,
                    Step::ConfirmDirSync,
                    Step::ConfirmCleanup,
                    Step::ConfirmCleanupSync,
                ],
            )
        };
        // A cut after create can leave a real inode with no live registry entry.
        // BEGIN bounds the names/capacity, but cold code never adopts that inode.
        let file = self.step(steps[0], unit, fault, || opened(&self.dir, tmp, true))?;
        self.frames.borrow_mut()[index] = Some(Owned {
            file,
            tmp,
            final_name,
            expected: payload.to_vec(),
        });
        self.pool.borrow_mut().advance(index, 1)?;
        self.step(steps[1], unit, fault, || {
            self.write_part(
                &mut self.frames.borrow_mut()[index].as_mut().unwrap().file,
                payload,
                steps[1],
                fault,
            )
        })?;
        require(
            bytes(&self.frames.borrow()[index].as_ref().unwrap().file, PAYLOAD)? == payload,
            "prototype_payload",
        )?;
        self.step(steps[2], unit, fault, || {
            self.frames.borrow()[index]
                .as_ref()
                .unwrap()
                .file
                .sync_all()?;
            self.syncs.borrow_mut().file += 1;
            Ok(())
        })?;
        self.step(steps[3], unit, fault, || {
            let owned = self.frames.borrow();
            let owned = owned[index].as_ref().unwrap();
            require(
                id(&opened(&self.dir, tmp, false)?)? == id(&owned.file)?,
                "prototype_identity",
            )?;
            require(
                unsafe {
                    libc::linkat(
                        self.dir.as_raw_fd(),
                        cstr(tmp)?.as_ptr(),
                        self.dir.as_raw_fd(),
                        cstr(final_name)?.as_ptr(),
                        0,
                    )
                } == 0,
                "prototype_link",
            )?;
            self.fact(owned)?;
            Ok(())
        })?;
        self.pool.borrow_mut().advance(index, 2)?;
        self.step(steps[4], unit, fault, || {
            self.dir.sync_all()?;
            self.syncs.borrow_mut().directory += 1;
            Ok(())
        })?;
        self.pool.borrow_mut().advance(index, 3)?;
        self.step(steps[5], unit, fault, || {
            if matches!(fault.injection, Injection::SubstituteCleanup) && index == 0 {
                fs::rename(
                    self.path.join(tmp),
                    self.path.parent().unwrap().join("saved-stage.tmp"),
                )?;
                opened(&self.dir, tmp, true)?.write_all(b"FOREIGN")?;
                fault.reached.set(true);
            }
            let owned = self.frames.borrow();
            let owned = owned[index].as_ref().unwrap();
            // No adversarial concurrent rename is assumed between this check
            // and unlinkat. Refuse a substitution already present at this point.
            unit.check()?;
            self.namespace()?;
            require(
                id(&opened(&self.dir, owned.tmp, false)?)? == id(&owned.file)?,
                "prototype_cleanup_identity",
            )?;
            require(self.life.gate.get() == Gate::Busy, "prototype_cleanup_gate")?;
            unit.check()?;
            require(
                unsafe { libc::unlinkat(self.dir.as_raw_fd(), cstr(tmp)?.as_ptr(), 0) } == 0,
                "prototype_cleanup",
            )?;
            Ok(())
        })?;
        self.step(steps[6], unit, fault, || {
            self.dir.sync_all()?;
            self.syncs.borrow_mut().cleanup += 1;
            Ok(())
        })?;
        self.pool.borrow_mut().advance(index, 4)
    }
    fn stage(&self, token: &mut LiveTxnToken, unit: &impl Checks, fault: &Fault) -> Result<()> {
        self.token(token, unit)?;
        let result = (|| {
            require(self.pool.borrow().progress == [0, 0], "prototype_order")?;
            self.publish(0, &token.pair.stage, unit, fault)?;
            self.checkpoint("STAGE_ACK", &token.pair, unit, fault)
        })();
        if result.is_err() {
            self.life.gate.set(Gate::Unknown);
        } else {
            token.stage_ack = true;
        }
        result
    }
    fn commit(
        &self,
        mut token: LiveTxnToken,
        unit: &impl Checks,
        fault: &Fault,
    ) -> Result<LiveAck> {
        self.token(&token, unit)?;
        let result: Result<()> = (|| {
            require(
                token.stage_ack && self.pool.borrow().progress == [4, 0],
                "prototype_order",
            )?;
            self.publish(1, &token.pair.confirm, unit, fault)?;
            self.checkpoint("COMMIT", &token.pair, unit, fault)?;
            self.token(&token, unit)?;
            for owned in self.frames.borrow().iter().flatten() {
                self.fact(owned)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.life.gate.set(Gate::Unknown);
        }
        result?;
        unit.check()?;
        token.done = true;
        self.life.gate.set(Gate::AckReady);
        Ok(LiveAck {
            life: self.life.clone(),
            deadline: token.deadline,
            stop: token.stop.clone(),
            generation: token.pair.generation,
            consumed: false,
        })
    }
    fn accept_ack(&self, mut ack: LiveAck, unit: &impl Checks) -> Result<()> {
        require(
            Rc::ptr_eq(&ack.life, &self.life)
                && ack.generation == self.life.generation
                && self.life.gate.get() == Gate::AckReady
                && unit.deadline() == ack.deadline
                && Rc::ptr_eq(unit.marker(), &ack.stop),
            "prototype_ack",
        )?;
        unit.check()?;
        self.namespace()?;
        self.pool.borrow().check()?;
        for owned in self.frames.borrow().iter().flatten() {
            self.fact(owned)?;
        }
        unit.check()?;
        ack.consumed = true;
        self.life.gate.set(Gate::Spent);
        Ok(())
    }
    fn observed_logical(&self) -> Result<(usize, usize)> {
        let payload = self
            .frames
            .borrow()
            .iter()
            .flatten()
            .map(|f| f.file.metadata().map(|m| m.len() as usize))
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .sum();
        let entries = fs::read_dir(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))?
            .collect::<std::io::Result<Vec<_>>>()?
            .len();
        Ok((payload, entries)) // Logical lengths/names, NOT exclusive Btrfs physical allocation.
    }
}

// Historical LEDGER data only. Does not validate current payloads or establish
// a clean ArtifactBudget inventory. No mutation/refund/re-enrollment/LiveAck API.
struct ColdHistory {
    records: Vec<Record>,
    ledger_torn: bool,
    pool_hold: usize,
}
impl ColdHistory {
    fn read(path: &Path) -> Result<Self> {
        let dir = directory(path)?;
        let cat: Catalog =
            serde_json::from_slice(&bytes(&opened(&dir, "catalog", false)?, CONTROL)?)?;
        require(
            cat.format == FORMAT && cat.pool == POOL && cat.directory == id(&dir)?,
            "prototype_cold_catalog",
        )?;
        let lock = opened(&dir, "host.lock", false)?;
        require(
            id(&lock)? == cat.lock && lock.metadata()?.len() == 0,
            "prototype_cold_identity",
        )?;
        let ledger = opened(&dir, "ledger", false)?;
        require(id(&ledger)? == cat.ledger, "prototype_cold_identity")?;
        let raw = bytes(&ledger, LEDGER)?;
        let mut at = 0;
        let mut records = vec![];
        let mut previous = String::new();
        let parsed: Result<()> = (|| {
            while at < raw.len() {
                require(raw.len() - at >= 4, "prototype_torn")?;
                let size = u32::from_be_bytes(raw[at..at + 4].try_into().unwrap()) as usize;
                require(
                    size <= 4096 && raw.len() - at >= size + 76,
                    "prototype_torn",
                )?;
                let data = &raw[at + 4..at + 4 + size];
                let hash = raw_sha256(data);
                require(
                    &raw[at + 4 + size..at + 68 + size] == hash.as_bytes()
                        && &raw[at + 68 + size..at + 76 + size] == SEAL,
                    "prototype_torn",
                )?;
                let record: Record = serde_json::from_slice(data)?;
                let expected = ["BEGIN", "STAGE_ACK", "COMMIT"]
                    .get(records.len())
                    .ok_or(crate::Error("prototype_history"))?;
                require(
                    serde_json::to_vec(&record)? == data
                        && record.facts.len() == records.len()
                        && record.kind == *expected
                        && record.generation == cat.generation
                        && record.previous == previous
                        && records
                            .first()
                            .is_none_or(|first: &Record| first.pair == record.pair),
                    "prototype_history",
                )?;
                previous = hash;
                records.push(record);
                at += size + 76;
            }
            Ok(())
        })();
        Ok(Self {
            records,
            ledger_torn: parsed.is_err(),
            pool_hold: cat.pool,
        })
    }
}

#[path = "host_pair_native_bridge.rs"]
pub(super) mod native_bridge;
#[cfg(test)]
#[path = "host_pair_protocol_tests.rs"]
mod tests;
