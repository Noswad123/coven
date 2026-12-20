//! Shared independent durable-fixture inventory evaluator. Input records come
//! from the qualified owning backend, never from journal discovery. C1 adds
//! original-FD custody and Replace-only admission around this SAME evaluator.
use super::{trust::InventoryRequirement, types::Frame, *};
use crate::native_sources::artifacts::BudgetInventory;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

fn identity(path: &Path) -> crate::Result<Value> {
    let file = File::open(path)?;
    let m = file.metadata()?;
    Ok(json!({"device":m.dev().to_string(),"inode":m.ino().to_string()}))
}
fn directory_stamp(path: &Path) -> crate::Result<Value> {
    crate::read_fs::observed::metadata(path, &fs::symlink_metadata(path)?)?;
    identity(path)
}
pub(super) fn counts(a: BudgetInventory) -> Value {
    json!({"retained":a.retained,"reserved":a.reserved,"temps":a.temps,"frames":a.frames,
        "reserved_frames":a.reserved_frames,"selected":a.selected})
}
pub(super) fn check_leaf(root: &Path, v: &Value) -> crate::Result<Vec<u8>> {
    let rel = Path::new(v["relative"].as_str().ok_or(crate::Error("owner_path"))?);
    let path = crate::read_fs::managed(root, rel, false)?;
    require(identity(&path)? == v["identity"], "owner_identity_changed")?;
    let bytes = crate::read_fs::read_regular(&path, MIB)?;
    require(
        bytes.len() as u64 == v["bytes"] && codec::bytes_hash(&bytes) == v["sha256"],
        "owner_bytes_changed",
    )?;
    Ok(bytes)
}
pub(super) fn verify_raw(
    root: &Path,
    catalog: &Value,
    evidence: &Value,
) -> crate::Result<(usize, usize, usize)> {
    if let Some(selections) = catalog["raw_selections"].as_array() {
        let publications = evidence["raw_publications"]
            .as_array()
            .ok_or(crate::Error("owner_raw_publications"))?;
        require(publications.len() <= selections.len(), "owner_unknown_raw")?;
        let mut actual = 0;
        let mut selected = 0;
        for selection in selections {
            let directory = root.join(
                selection["directory"]
                    .as_str()
                    .ok_or(crate::Error("owner_raw_directory"))?,
            );
            require(
                directory_stamp(&directory)? == selection["directory_identity"],
                "owner_raw_directory_identity",
            )?;
            selected += selection["bytes"]
                .as_u64()
                .ok_or(crate::Error("owner_raw_bytes"))? as usize;
        }
        for publication in publications {
            let selection = selections
                .iter()
                .find(|s| s["leaf"] == publication["leaf"]["relative"])
                .ok_or(crate::Error("owner_unknown_raw"))?;
            require(
                publication["durable"] == true
                    && publication["leaf"]["bytes"] == selection["bytes"]
                    && publication["leaf"]["sha256"] == selection["reference"]["sha256"],
                "owner_raw_publication",
            )?;
            check_leaf(root, &publication["leaf"])?;
            actual += selection["bytes"].as_u64().unwrap() as usize;
        }
        return Ok((actual, selections.len(), selected));
    }
    let selection = &catalog["raw_selection"];
    let publication = &evidence["raw_publication"];
    if selection.is_null() {
        require(publication.is_null(), "owner_unknown_raw")?;
        return Ok((0, 0, 0));
    }
    let directory = root.join(
        selection["directory"]
            .as_str()
            .ok_or(crate::Error("owner_raw_directory"))?,
    );
    require(
        directory_stamp(&directory)? == selection["directory_identity"],
        "owner_raw_directory_identity",
    )?;
    let bytes = selection["bytes"]
        .as_u64()
        .ok_or(crate::Error("owner_raw_bytes"))? as usize;
    if publication.is_null() {
        return Ok((0, 1, bytes));
    }
    require(
        publication["durable"] == true
            && publication["leaf"]["relative"] == selection["leaf"]
            && publication["leaf"]["bytes"] == selection["bytes"]
            && publication["leaf"]["sha256"] == selection["reference"]["sha256"],
        "owner_raw_publication",
    )?;
    check_leaf(root, &publication["leaf"])?;
    Ok((bytes, 1, bytes))
}
pub(super) fn verify(
    root: &Path,
    catalog: &Value,
    evidence: &Value,
    r: &InventoryRequirement<'_>,
    a: BudgetInventory,
) -> crate::Result<Vec<u64>> {
    if crate::read_fs::observed::settlement_active() {
        let mut directories: std::collections::BTreeMap<PathBuf, Vec<std::ffi::OsString>> =
            std::collections::BTreeMap::new();
        let selections = catalog["raw_selections"]
            .as_array()
            .map(|a| a.iter().collect::<Vec<_>>())
            .unwrap_or_else(|| {
                if catalog["raw_selection"].is_null() {
                    vec![]
                } else {
                    vec![&catalog["raw_selection"]]
                }
            });
        for selection in selections {
            let directory = root.join(
                selection["directory"]
                    .as_str()
                    .ok_or(crate::Error("owner_raw_directory"))?,
            );
            let names = directories.entry(directory).or_default();
            let published = evidence["raw_publications"]
                .as_array()
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item["leaf"]["relative"] == selection["leaf"])
                })
                || evidence["raw_publication"]["leaf"]["relative"] == selection["leaf"];
            if published {
                names.push(
                    Path::new(selection["leaf"].as_str().unwrap())
                        .file_name()
                        .unwrap()
                        .into(),
                );
            }
        }
        for artifact in catalog["artifacts"]
            .as_array()
            .ok_or(crate::Error("owner_artifacts"))?
        {
            let leaf = root.join(
                artifact["relative"]
                    .as_str()
                    .ok_or(crate::Error("owner_path"))?,
            );
            directories
                .entry(leaf.parent().unwrap().into())
                .or_default()
                .push(leaf.file_name().unwrap().into());
        }
        for (directory, mut expected) in directories {
            expected.sort();
            let mut names = fs::read_dir(&directory)?
                .take(257)
                .map(|e| e.map(|e| e.file_name()))
                .collect::<std::io::Result<Vec<_>>>()?;
            names.sort();
            require(names == expected, "owner_settlement_raw_namespace")?;
            crate::read_fs::observed::namespace(&directory, Some(&names))?;
        }
    }
    require(
        r.root == root
            && catalog["root_identity"] == json!(r.root_identity)
            && catalog["workspace"] == json!(r.workspace)
            && catalog["authority_id"] == r.authority_id
            && evidence["catalog_sha256"] == codec::bytes_hash(&encode(catalog)?)
            && evidence["budget"] == counts(a),
        "owner_binding_or_inventory_changed",
    )?;
    require(
        evidence["artifacts"] == catalog["artifacts"],
        "owner_artifact_omitted",
    )?;
    let artifacts = catalog["artifacts"]
        .as_array()
        .ok_or(crate::Error("owner_artifacts"))?;
    for artifact in artifacts {
        check_leaf(root, artifact)?;
    }
    let (raw_bytes, raw_count, raw_selected_bytes) = verify_raw(root, catalog, evidence)?;
    let frames = evidence["frames"]
        .as_array()
        .ok_or(crate::Error("owner_frames"))?;
    let mut tip = None;
    let mut frame_bytes = 0;
    let mut uncertain_bytes = 0;
    let mut unsettled = vec![];
    for (i, owned) in frames.iter().enumerate() {
        let raw = check_leaf(root, &owned["leaf"])?;
        let f: Frame = decode(&raw)?;
        require(
            f.revision == i as u64 + 1 && f.previous_ref == tip,
            "owner_causal_gap",
        )?;
        tip = Some(reference(Domain::Frame, &f)?);
        frame_bytes += raw.len();
        if owned["durable"] != true {
            unsettled.push(f.revision);
            uncertain_bytes += raw.len();
        }
    }
    require(
        tip.as_ref() == r.history_tip
            && frames.len() == r.journal_frames
            && frame_bytes == r.journal_bytes
            && evidence["tip"] == json!(tip),
        "owner_history_tip_changed",
    )?;
    require(
        evidence["unpublished_holds"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "owner_unpublished_unresolved",
    )?;
    let temps = evidence["temps"]
        .as_array()
        .ok_or(crate::Error("owner_temps"))?;
    let mut temp_charge = 0;
    for temp in temps {
        let path =
            crate::read_fs::managed(root, Path::new(temp["relative"].as_str().unwrap()), false)?;
        require(
            identity(&path)? == temp["identity"]
                && fs::metadata(path)?.len() <= temp["charge"].as_u64().unwrap(),
            "owner_temp_changed",
        )?;
        temp_charge += temp["charge"].as_u64().unwrap() as usize;
    }
    let artifact_bytes: usize = artifacts
        .iter()
        .map(|a| a["bytes"].as_u64().unwrap() as usize)
        .sum();
    let expected = BudgetInventory {
        retained: frame_bytes - uncertain_bytes + temp_charge + artifact_bytes + raw_bytes,
        reserved: r.reserved_bytes_floor + uncertain_bytes - raw_bytes,
        temps: temps.len(),
        frames: r.journal_frames + r.reserved_frames_floor,
        reserved_frames: r.reserved_frames_floor + unsettled.len(),
        selected: (
            artifacts.len() + raw_count,
            artifact_bytes + raw_selected_bytes,
        ),
    };
    require(
        a == expected && temps.len() >= r.inert_temps && temp_charge >= r.inert_temp_bytes,
        "owner_charge_mismatch",
    )?;
    Ok(unsettled)
}
