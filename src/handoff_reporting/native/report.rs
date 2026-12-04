use super::*;
use crate::{coordination::native as k, native_delivery::wire::*, storage::WorkspaceGuard};
use std::path::Path;

/// Derives a diagnostic report from the actual guarded K facade. The returned
/// DATA does not grant delivery, execution, review or human acceptance.
pub fn derive_report(
    root: &Path,
    query: &[u8],
    caller: &k::TrustedCoordinationCaller,
    guard: &WorkspaceGuard,
) -> Result<Report> {
    let progress = k::progress_with_guard(root, query, guard, caller)
        .map_err(|_| crate::Error("native_reporting_progress_unavailable"))?;
    from_basis(progress.basis()?)
}
pub(super) fn derive_snapshot(
    root: &Path,
    query: &[u8],
    caller: &k::TrustedCoordinationCaller,
    guard: &WorkspaceGuard,
) -> Result<(Report, k::KReportingSnapshot)> {
    let snapshot = k::reporting_snapshot_with_guard(root, query, guard, caller)
        .map_err(|_| crate::Error("native_reporting_progress_unavailable"))?;
    let report = from_basis(snapshot.basis().clone())?;
    Ok((report, snapshot))
}
pub(super) fn from_basis(basis: Basis) -> Result<Report> {
    use n::WireData;
    basis.validate()?;
    let summary_policy = SummaryPolicy {
        trigger: "each_material_change".into(),
        renderer: "actionable-v1".into(),
        max_report_bytes: 65536,
    };
    // JSON-string encoding keeps worker text inert and preserves every byte. The
    // renderer has no truncating branch: large inputs are explicitly refused.
    let mut summary = String::from("Native batch report (diagnostic, not acceptance)\n");
    for row in &basis.rows {
        summary.push_str(std::str::from_utf8(&encode(row)?)?);
        summary.push('\n');
    }
    summary.push_str("Composition: ");
    summary.push_str(std::str::from_utf8(&encode(
        &basis.composition_vector_ref,
    )?)?);
    summary.push_str("\nBlockers: ");
    summary.push_str(std::str::from_utf8(&encode(&basis.blockers)?)?);
    summary.push_str("\nNext gate: ");
    summary.push_str(std::str::from_utf8(&encode(&basis.next_gate)?)?);
    require(
        !summary.is_empty() && summary.len() <= 65536,
        "native_reporting_render_limit",
    )?;
    let basis_sha256 = c_hash(n::ReportingDomain::Basis, &basis)?;
    let logical_summary_key = c_hash(
        n::ReportingDomain::SummaryKey,
        &SummaryKey {
            batch_ref: basis.batch_ref.clone(),
            basis_sha256: basis_sha256.clone(),
            summary_policy: summary_policy.clone(),
        },
    )?;
    let report = Report {
        contract: n::REPORTING.into(),
        batch_ref: basis.batch_ref.clone(),
        basis_sha256,
        logical_summary_key,
        basis,
        summary_policy,
        summary_utf8: summary,
    };
    n::encode(&report)?;
    Ok(report)
}
