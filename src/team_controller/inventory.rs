//! Private, stable-inode ownership witness. Seals acknowledge a successful body
//! sync, not merely a visible checksum. There is deliberately no tail repair.
use super::*;
use sha2::{Digest, Sha256};
use std::{io::Read, os::unix::fs::OpenOptionsExt};

const BODY: &[u8; 8] = b"TOWNBODY";
const SEAL: &[u8; 8] = b"TOWNSEAL";
const OVERHEAD: usize = 4096;
const MAX_EVENTS: u64 = 385;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Charges {
    future_bytes: usize,
    future_frames: usize,
    native_holds: BTreeMap<String, NativeHold>,
    stop_bytes: usize,
    stop_frames: usize,
}
impl Charges {
    fn of(i: &Inventory) -> Self {
        Self {
            future_bytes: i.future_bytes,
            future_frames: i.future_frames,
            native_holds: i.native_holds.clone(),
            stop_bytes: i.stop_bytes,
            stop_frames: i.stop_frames,
        }
    }
    fn apply(self, i: &mut Inventory) -> Result<()> {
        require(
            self.future_bytes <= MAX_BYTES
                && self.future_frames <= MAX_FRAMES
                && self.stop_bytes <= STOP_BYTES
                && self.stop_frames <= STOP_FRAMES
                && self.native_holds.len() <= 4,
            "team_controller_inventory",
        )?;
        let mut bytes = 0usize;
        let mut frames = 0usize;
        for (key, hold) in &self.native_holds {
            schema::digest(key)?;
            require(
                hold.bytes <= MAX_BYTES && hold.frames <= MAX_FRAMES && hold.outcomes <= 3,
                "team_controller_inventory",
            )?;
            bytes += hold.bytes;
            frames += hold.frames;
        }
        require(
            bytes <= self.future_bytes && frames <= self.future_frames,
            "team_controller_inventory",
        )?;
        i.future_bytes = self.future_bytes;
        i.future_frames = self.future_frames;
        i.native_holds = self.native_holds;
        i.stop_bytes = self.stop_bytes;
        i.stop_frames = self.stop_frames;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Delta {
    Init {
        stop_bytes: usize,
        stop_frames: usize,
    },
    Begin {
        entry: PublicationEntry,
        charges: Charges,
    },
    Advance {
        completed_stage_ref: ExactRef,
        next: PublicationEntry,
    },
    Finish {
        completed_confirm_ref: ExactRef,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    sequence: u64,
    prev_body_sha256: Option<String>,
    catalog_hash: String,
    log_identity: Identity,
    delta: Delta,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Cursor {
    len: u64,
    sequence: u64,
    hash: Option<String>,
}
pub(super) struct Cached {
    raw: Vec<u8>,
    inventory: Inventory,
    cursor: Cursor,
}
pub(super) fn read_cached(j: &Journal) -> Result<(Inventory, Cursor)> {
    // Cache only parsing, never selection or bytes. Every use rereads the entire
    // independently selected inode, including seals, and compares exact bytes.
    let (file, raw) = read_raw(&j.caller.inventory, &j.caller.catalog)?;
    if let Some(c) = j.log_cache.borrow().as_ref()
        && c.raw == raw
    {
        validate_read(&file, &j.caller.inventory, &j.caller.catalog, raw.len())?;
        return Ok((c.inventory.clone(), c.cursor.clone()));
    }
    let (inventory, cursor) = parse(&raw, &j.caller.catalog)?;
    validate_read(&file, &j.caller.inventory, &j.caller.catalog, raw.len())?;
    *j.log_cache.borrow_mut() = Some(Cached {
        raw,
        inventory: inventory.clone(),
        cursor: cursor.clone(),
    });
    Ok((inventory, cursor))
}
#[cfg(all(test, target_os = "linux"))]
pub(super) fn local_log_events(j: &Journal) -> Result<u64> {
    read_cached(j).map(|(_, cursor)| cursor.sequence)
}

pub(super) fn open(dir: &Path, catalog: &Catalog, append: bool) -> Result<File> {
    require(
        catalog.format_version == Some(3),
        "team_controller_inventory_version",
    )?;
    let path = dir.join("ownership.log");
    let file = fs::OpenOptions::new()
        .read(true)
        .append(append)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)?;
    owned(&file, &path, catalog)?;
    Ok(file)
}
fn owned(file: &File, path: &Path, catalog: &Catalog) -> Result<()> {
    let m = file.metadata()?;
    super::super::publication::private_file(file)?;
    require(
        m.nlink() == 1
            && Some(file_identity(file)?) == catalog.ownership_log_identity
            && identity(path)? == file_identity(file)?,
        "team_controller_identity",
    )?;
    Ok(())
}

pub(super) fn enroll(dir: &Path) -> Result<Identity> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(dir.join("ownership.log"))?;
    let m = file.metadata()?;
    super::super::publication::private_file(&file)?;
    require(m.nlink() == 1, "team_controller_identity")?;
    file.sync_all()?;
    crate::platform::sync_directory(dir)?;
    file_identity(&file)
}
fn empty(c: &Catalog) -> Result<Inventory> {
    Ok(Inventory {
        format_version: Some(3),
        publication: None,
        catalog_sha256: n::raw_sha256(&encode(c)?),
        tip: None,
        leaves: vec![],
        temps: vec![],
        unpublished_holds: vec![],
        future_bytes: 0,
        future_frames: 0,
        native_holds: BTreeMap::new(),
        stop_bytes: STOP_BYTES,
        stop_frames: STOP_FRAMES,
    })
}
fn envelope(c: &Catalog, cursor: &Cursor, delta: Delta) -> Result<Envelope> {
    Ok(Envelope {
        sequence: cursor.sequence,
        prev_body_sha256: cursor.hash.clone(),
        catalog_hash: n::raw_sha256(&encode(c)?),
        log_identity: c
            .ownership_log_identity
            .clone()
            .ok_or(crate::Error("team_controller_inventory"))?,
        delta,
    })
}
fn checked_json(e: &Envelope) -> Result<Vec<u8>> {
    let json = encode(e)?;
    let frame_bytes = match &e.delta {
        Delta::Begin { entry, .. } => encode(&entry.frame)?.len(),
        Delta::Advance { next, .. } => encode(&next.frame)?.len(),
        _ => 0,
    };
    require(
        json.len() + 96 <= frame_bytes + OVERHEAD && frame_bytes <= MIB,
        "team_controller_storage_limit",
    )?;
    Ok(json)
}
fn encoded(e: &Envelope) -> Result<(Vec<u8>, Vec<u8>, String)> {
    let json = checked_json(e)?;
    let hash = Sha256::digest(&json);
    let mut body = Vec::with_capacity(json.len() + 48);
    body.extend(BODY);
    body.extend(3u32.to_be_bytes());
    body.extend((json.len() as u32).to_be_bytes());
    body.extend(&json);
    body.extend(hash);
    let mut seal = Vec::with_capacity(48);
    seal.extend(SEAL);
    seal.extend(e.sequence.to_be_bytes());
    seal.extend(hash);
    Ok((body, seal, format!("{hash:x}")))
}
pub(super) fn initialize(dir: &Path, catalog: &Catalog) -> Result<()> {
    let cursor = Cursor {
        len: 0,
        sequence: 0,
        hash: None,
    };
    let e = envelope(
        catalog,
        &cursor,
        Delta::Init {
            stop_bytes: STOP_BYTES,
            stop_frames: STOP_FRAMES,
        },
    )?;
    let (body, seal, _) = encoded(&e)?;
    let mut file = open(dir, catalog, true)?;
    require(file.metadata()?.len() == 0, "team_controller_inventory")?;
    file.write_all(&body)?;
    file.sync_all()?;
    file.write_all(&seal)?;
    Ok(())
}
fn validate_entry(p: &PublicationEntry, i: &Inventory, phase: FramePhase) -> Result<()> {
    let raw = encode(&p.frame)?;
    require(
        p.phase == phase
            && p.frame.phase == phase
            && matches!(p.state, PublicationState::Planned)
            && p.revision == i.leaves.len() as u64 + 1
            && p.revision <= MAX_FRAMES as u64
            && p.target == format!("{:06}.json", p.revision)
            && p.frame.revision == p.revision
            && p.previous_ref == i.tip
            && p.frame.previous_ref == i.tip
            && p.request_ref == p.frame.request_ref
            && p.bytes == raw.len()
            && raw.len() <= MIB
            && p.sha256 == n::raw_sha256(&raw)
            && p.frame_ref == reference_bytes(Domain::Frame, &raw)
            && p.identity
                .device
                .parse::<u64>()
                .is_ok_and(|v| v.to_string() == p.identity.device)
            && p.identity
                .inode
                .parse::<u64>()
                .is_ok_and(|v| v > 0 && v.to_string() == p.identity.inode),
        "team_controller_inventory",
    )
}
fn complete(i: &mut Inventory, expected: &ExactRef, phase: FramePhase) -> Result<PublicationEntry> {
    let p = i
        .publication
        .take()
        .ok_or(crate::Error("team_controller_inventory"))?;
    require(
        p.phase == phase && &p.frame_ref == expected,
        "team_controller_inventory",
    )?;
    i.leaves.push(Leaf {
        name: p.target.clone(),
        identity: p.identity.clone(),
        bytes: p.bytes,
        sha256: p.sha256.clone(),
        durable: true,
    });
    i.tip = Some(p.frame_ref.clone());
    Ok(p)
}
fn reduce(i: &mut Inventory, e: Envelope) -> Result<()> {
    match e.delta {
        Delta::Init {
            stop_bytes,
            stop_frames,
        } => require(
            e.sequence == 0 && stop_bytes == STOP_BYTES && stop_frames == STOP_FRAMES,
            "team_controller_inventory",
        )?,
        Delta::Begin { entry, charges } => {
            require(
                e.sequence > 0 && i.publication.is_none() && i.leaves.len() % 2 == 0,
                "team_controller_inventory",
            )?;
            validate_entry(&entry, i, FramePhase::Stage)?;
            let pair_bytes = entry.bytes + encode(&confirmation(&entry.frame)?)?.len();
            let stopping = entry
                .frame
                .record
                .as_ref()
                .is_some_and(|r| r.request.operation == JournalOperation::Stop);
            require(
                charges.stop_bytes
                    == if stopping {
                        i.stop_bytes
                            .checked_sub(pair_bytes)
                            .ok_or(crate::Error("team_controller_inventory"))?
                    } else {
                        i.stop_bytes
                    }
                    && charges.stop_frames
                        == if stopping {
                            i.stop_frames
                                .checked_sub(2)
                                .ok_or(crate::Error("team_controller_inventory"))?
                        } else {
                            i.stop_frames
                        }
                    && charges.future_frames % 2 == 0
                    && charges.native_holds.values().all(|h| h.frames % 2 == 0),
                "team_controller_inventory",
            )?;
            charges.apply(i)?;
            i.publication = Some(entry);
        }
        Delta::Advance {
            completed_stage_ref,
            next,
        } => {
            let stage = complete(i, &completed_stage_ref, FramePhase::Stage)?;
            validate_entry(&next, i, FramePhase::Confirm)?;
            require(
                encode(&next.frame)? == encode(&confirmation(&stage.frame)?)?,
                "team_controller_inventory",
            )?;
            i.publication = Some(next);
        }
        Delta::Finish {
            completed_confirm_ref,
        } => {
            complete(i, &completed_confirm_ref, FramePhase::Confirm)?;
        }
    }
    Ok(())
}
fn read_raw(dir: &Path, c: &Catalog) -> Result<(File, Vec<u8>)> {
    let mut file = open(dir, c, false)?;
    let before = file.metadata()?;
    let len = before.len();
    require(
        len > 0 && len <= MAX_BYTES as u64,
        "team_controller_storage_uncertain",
    )?;
    let mut raw = Vec::with_capacity(len as usize);
    (&mut file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut raw)?;
    require(raw.len() as u64 == len, "team_controller_storage_uncertain")?;
    crate::read_fs::observed::file(&dir.join("ownership.log"), &file, &before, &raw)?;
    Ok((file, raw))
}
fn validate_read(file: &File, dir: &Path, c: &Catalog, len: usize) -> Result<()> {
    require(
        file.metadata()?.len() == len as u64,
        "team_controller_storage_uncertain",
    )?;
    owned(file, &dir.join("ownership.log"), c)
}
pub(super) fn read(dir: &Path, c: &Catalog) -> Result<(Inventory, Cursor)> {
    let (file, raw) = read_raw(dir, c)?;
    let parsed = parse(&raw, c)?;
    validate_read(&file, dir, c, raw.len())?;
    Ok(parsed)
}
fn parse(raw: &[u8], c: &Catalog) -> Result<(Inventory, Cursor)> {
    let len = raw.len() as u64;
    require(
        c.format_version == Some(3),
        "team_controller_inventory_version",
    )?;
    require(
        len > 0 && len <= MAX_BYTES as u64,
        "team_controller_storage_uncertain",
    )?;
    let mut i = empty(c)?;
    let mut cursor = Cursor {
        len: 0,
        sequence: 0,
        hash: None,
    };
    while cursor.len < len {
        require(
            cursor.sequence < MAX_EVENTS && len - cursor.len >= 96,
            "team_controller_storage_uncertain",
        )?;
        let offset = cursor.len as usize;
        let header = &raw[offset..offset + 16];
        require(
            &header[..8] == BODY && header[8..12] == 3u32.to_be_bytes(),
            "team_controller_inventory",
        )?;
        let size = u32::from_be_bytes(header[12..16].try_into().unwrap()) as usize;
        require(
            size <= MIB + OVERHEAD && size as u64 + 96 <= len - cursor.len,
            "team_controller_storage_uncertain",
        )?;
        let json = &raw[offset + 16..offset + 16 + size];
        let hash = Sha256::digest(json);
        let stored_hash = &raw[offset + 16 + size..offset + 48 + size];
        let seal = &raw[offset + 48 + size..offset + 96 + size];
        require(
            hash[..] == *stored_hash
                && &seal[..8] == SEAL
                && seal[8..16] == cursor.sequence.to_be_bytes()
                && seal[16..] == hash[..],
            "team_controller_storage_uncertain",
        )?;
        let e: Envelope = serde_json::from_value(crate::strict_json::decode(json)?)?;
        require(
            checked_json(&e)? == json
                && e.sequence == cursor.sequence
                && e.prev_body_sha256 == cursor.hash
                && e.catalog_hash == i.catalog_sha256
                && Some(e.log_identity.clone()) == c.ownership_log_identity
                && (e.sequence == 0) == matches!(e.delta, Delta::Init { .. }),
            "team_controller_inventory",
        )?;
        reduce(&mut i, e)?;
        cursor.hash = Some(format!("{hash:x}"));
        cursor.sequence += 1;
        cursor.len += size as u64 + 96;
    }
    Ok((i, cursor))
}
fn log_bound(bytes: usize, frames: usize) -> usize {
    bytes + frames.div_ceil(2) * 3 * OVERHEAD
}
pub(super) fn storage_charge(dir: &Path, i: &Inventory) -> Result<usize> {
    if i.format_version != Some(3) {
        return Ok(2 * MIB);
    }
    let actual = fs::symlink_metadata(dir.join("ownership.log"))?.len();
    require(actual <= MAX_BYTES as u64, "team_controller_storage_limit")?;
    let pending = match &i.publication {
        Some(p) if p.phase == FramePhase::Stage => {
            2 * encode(&confirmation(&p.frame)?)?.len() + 2 * OVERHEAD
        }
        Some(_) => OVERHEAD,
        None => 0,
    };
    Ok(actual as usize
        + pending
        + log_bound(i.future_bytes, i.future_frames)
        + log_bound(i.stop_bytes, i.stop_frames))
}
pub(super) fn publish(
    j: &Journal,
    next: &Inventory,
    unit: &ControlUnit,
    io: &impl OwnershipLogIo,
) -> Result<()> {
    let (mut old, cursor) = read_cached(j)?;
    require(
        j.log_cursor
            .borrow()
            .as_ref()
            .is_none_or(|old| *old == cursor),
        "team_controller_storage_uncertain",
    )?;
    *j.log_cursor.borrow_mut() = Some(cursor.clone());
    let delta = match (&old.publication, &next.publication) {
        (None, Some(p)) => Delta::Begin {
            entry: p.clone(),
            charges: Charges::of(next),
        },
        (Some(p), Some(q)) => Delta::Advance {
            completed_stage_ref: p.frame_ref.clone(),
            next: q.clone(),
        },
        (Some(p), None) => Delta::Finish {
            completed_confirm_ref: p.frame_ref.clone(),
        },
        _ => return Err(crate::Error("team_controller_storage_uncertain")),
    };
    let e = envelope(&j.caller.catalog, &cursor, delta)?;
    let (body, seal, hash) = encoded(&e)?;
    reduce(&mut old, e)?;
    require(
        encode(&old)? == encode(next)? && cursor.sequence < MAX_EVENTS,
        "team_controller_inventory",
    )?;
    let data: usize = next.leaves.iter().map(|l| l.bytes).sum::<usize>()
        + next.publication.as_ref().map_or(0, |p| p.bytes);
    require(
        encode(&j.caller.catalog)?.len()
            + storage_charge(&j.caller.inventory, next)?
            + body.len()
            + seal.len()
            + data
            + next.future_bytes
            + next.stop_bytes
            <= MAX_BYTES,
        "team_controller_storage_limit",
    )?;
    let mut file = open(&j.caller.inventory, &j.caller.catalog, true)?;
    require(
        file.metadata()?.len() == cursor.len,
        "team_controller_storage_uncertain",
    )?;
    unit.check()?;
    super::super::publication::point(super::super::publication::Point::Replace)?;
    // Poison before the first possible write. Only an entirely unwritten attempt
    // can roll back; successful sealing still needs the original final check.
    j.log_poisoned.set(true);
    if let Err(error) = io.write(&mut file, &body) {
        if file.metadata()?.len() == cursor.len
            && file_identity(&file)? == j.caller.catalog.ownership_log_identity.clone().unwrap()
        {
            j.log_poisoned.set(false);
        }
        return Err(error.into());
    }
    owned(
        &file,
        &j.caller.inventory.join("ownership.log"),
        &j.caller.catalog,
    )?;
    require(
        file.metadata()?.len() == cursor.len + body.len() as u64,
        "team_controller_storage_uncertain",
    )?;
    let mut actual = vec![0u8; body.len()];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut actual, cursor.len)?;
    require(actual == body, "team_controller_storage_uncertain")?;
    unit.check()?;
    super::super::publication::barrier!(
        next.leaves.len(),
        "ownership_log",
        io.sync_ownership_log(&file)
    )?;
    unit.check()?;
    super::super::publication::point(super::super::publication::Point::Replaced)?;
    owned(
        &file,
        &j.caller.inventory.join("ownership.log"),
        &j.caller.catalog,
    )?;
    io.write(&mut file, &seal)?;
    unit.check()?;
    super::super::publication::point(super::super::publication::Point::Cleanup)?;
    owned(
        &file,
        &j.caller.inventory.join("ownership.log"),
        &j.caller.catalog,
    )?;
    let mut actual_seal = [0u8; 48];
    std::os::unix::fs::FileExt::read_exact_at(
        &file,
        &mut actual_seal,
        cursor.len + body.len() as u64,
    )?;
    require(
        actual_seal.as_slice() == seal,
        "team_controller_storage_uncertain",
    )?;
    require(
        file.metadata()?.len() == cursor.len + body.len() as u64 + seal.len() as u64
            && file_identity(&file)? == j.caller.catalog.ownership_log_identity.clone().unwrap(),
        "team_controller_inventory",
    )?;
    #[cfg(all(test, target_os = "linux"))]
    if next.publication.is_none() {
        j.local_note(super::super::local_checkpoint::Event::FinishVerified)?;
    }
    unit.check()?;
    j.log_poisoned.set(false);
    #[cfg(all(test, target_os = "linux"))]
    if next.publication.is_some() {
        j.local_note(super::super::local_checkpoint::Event::OwnershipIntentVerified)?;
    }
    *j.log_cursor.borrow_mut() = Some(Cursor {
        len: cursor.len + body.len() as u64 + seal.len() as u64,
        sequence: cursor.sequence + 1,
        hash: Some(hash.clone()),
    });
    if let Some(c) = j.log_cache.borrow_mut().as_mut() {
        c.raw.extend(&body);
        c.raw.extend(&seal);
        c.inventory = next.clone();
        c.cursor = Cursor {
            len: cursor.len + body.len() as u64 + seal.len() as u64,
            sequence: cursor.sequence + 1,
            hash: Some(hash),
        };
    }
    #[cfg(all(test, target_os = "linux"))]
    if next.publication.is_some() {
        // The verified BODY/SEAL establishes the promise, not a transport ACK.
        j.group_intent_verified(next, cursor.len + body.len() as u64 + seal.len() as u64)?;
        io.ownership_intent_verified()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_buffer_parser_matches_read_and_rejects_unsealed_or_foreign_data() {
        let dir = tempfile::tempdir().unwrap();
        let identity = enroll(dir.path()).unwrap();
        let catalog = Catalog {
            lineage_commitment: None,
            format_version: Some(3),
            ownership_log_identity: Some(identity.clone()),
            root: dir.path().into(),
            root_identity: identity.clone(),
            directory_identity: identity.clone(),
            inventory_identity: identity.clone(),
            lock_identity: identity,
            workspace: n::wire::Workspace {
                workspace_id: "workspace".into(),
                epoch_id: "epoch".into(),
            },
            authority_id: "controller".into(),
            plan_refs: vec![],
        };
        initialize(dir.path(), &catalog).unwrap();
        let (file, raw) = read_raw(dir.path(), &catalog).unwrap();
        let (inventory, cursor) = parse(&raw, &catalog).unwrap();
        let (read_inventory, read_cursor) = read(dir.path(), &catalog).unwrap();
        assert_eq!(
            encode(&inventory).unwrap(),
            encode(&read_inventory).unwrap()
        );
        assert!(cursor == read_cursor);
        let size = u32::from_be_bytes(raw[12..16].try_into().unwrap()) as usize;
        assert_eq!(cursor.hash, Some(n::raw_sha256(&raw[16..16 + size])));
        for end in 0..raw.len() {
            assert!(parse(&raw[..end], &catalog).is_err(), "cut {end}");
        }
        for offset in [0, 8, 12, 16, 16 + size, 48 + size, 56 + size] {
            let mut corrupt = raw.clone();
            corrupt[offset] ^= 1;
            assert!(parse(&corrupt, &catalog).is_err(), "offset {offset}");
        }
        let mut repeated = raw.clone();
        repeated.extend(&raw);
        assert!(parse(&repeated, &catalog).is_err());
        let mut foreign = catalog.clone();
        foreign
            .ownership_log_identity
            .as_mut()
            .unwrap()
            .inode
            .push('0');
        assert!(parse(&raw, &foreign).is_err());

        // Parsing must describe this exact buffer, never reread a changed file.
        let mut corrupt = raw.clone();
        corrupt[16 + size] ^= 1;
        fs::write(dir.path().join("ownership.log"), &corrupt).unwrap();
        assert!(parse(&raw, &catalog).unwrap().1 == cursor);
        assert!(read(dir.path(), &catalog).is_err());
        fs::write(dir.path().join("ownership.log"), &raw[..raw.len() - 1]).unwrap();
        assert!(validate_read(&file, dir.path(), &catalog, raw.len()).is_err());
    }
}
