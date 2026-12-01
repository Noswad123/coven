# Bounded context packets v1

Status: local implementation candidate for independent review, not native-qualified.
Namespace: `coven.context-packets.v1`. This is not a change to pilot v1.

## Trust and library boundary

`context_packets::resolve(request_bytes, &dyn SelectionAuthority)` returns a closed
JSON report. `SelectionAuthority::select(caller, assignment_revision)` is an injected
**trusted local control-plane** seam, not a worker-provided applicability assertion
or an authentication mechanism. It must supply the complete applicable rule/contract
set, current dependencies/decisions and frozen role inputs. No default implementation
discovers grants from paths, tickets, hashes, actors, links or the filesystem.
The controller must not expose this seam to worker-result input. An incomplete or
dishonest controller catalog cannot be detected by hashing. No malicious-host or
same-UID isolation is claimed.
The controller must deny private auth/config/session sources; the resolver never
discovers or reads them through ambient defaults. Content labels cannot detect secrets.

`command(args, authority)` is a bounded, read-only adapter for later parent-owned
CLI registration: `resolve --request-root ABS --request-path REL`. It reads one
explicit regular request file (<=1 MiB) with the same no-follow traversal used for
sources. Returns `(report, exit_code)`; 0 means structural readiness, 1 means blocked.
Invalid command arguments are library errors. There is no CLI registration here,
authority store, dispatch, provider, configuration discovery or project write.

## Closed DTO catalog (specified before implementation)

All fields below are required, including nullable fields. Unknown/duplicate fields,
versions, unsafe numbers, non-ASCII keys and depth >16 reject. Shared pilot canonical
JSON, Caller, ExactRef, root/path, file limits and input-manifest validators are reused.
IDs are nonempty ASCII <=128 bytes; digests are lowercase 64-hex. Arrays of refs are
sorted/unique by ID, string arrays lexically sorted/unique, sources/selections by
numeric root index then UTF-8 path; no normalization. Ordered ranges preserve order.

| Object | Exact fields |
| --- | --- |
| Resolve request | `contract`, `caller` (pilot Caller), `assignment_revision` (uint), `purpose`, `question` (nonempty UTF-8 <=8192 bytes), `requested_actions` (sorted subset of `read_file`, `search_files`), `selections` (Selection[]) |
| Selection | `source_ref` (ExactRef), `ranges` (Range[], nonempty) |
| Range | `start`, `end` (uint byte offsets, half-open, nonoverlapping, strictly ordered, UTF-8 boundaries); an empty file permits sole `[0,0)` |
| Trusted catalog | `contract`, `caller`, `assignment_revision`, `roots` (pilot root list), `action_ceiling` (same action subset), `sources` (Source[]), `requirements` (Requirements), `candidate_ref` (ExactRef or null), `contributor_refs` (ExactRef[]), `exclusions` (Exclusion[]), `independence` (Independence or null) |
| Source | `source_ref`, `root_index`, `path`, `bytes`, `classification`, `applicability_ref` (ExactRef or null), `access` (`allowed`, `denied`, `unknown`), `state` (`current`, `stale`, `superseded`, `unknown`), `audiences` (sorted purpose strings) |
| Requirements | `rules`, `contracts`, `criteria`, `dependencies`, `decisions`, `evidence` (each ExactRef[]) |
| Exclusion | `source_ref`, `reason` (nonempty <=8192 bytes) |
| Independence | `fresh_context` (must be true), `producer_attempt_ids` (nonempty sorted IDs; current Caller attempt must not occur) |

Purposes: `investigate`, `contribute`, `compose`, `verify`, `orchestrate`. The last
is control-plane context only, not a fifth native purpose. Source classifications:
`rule`, `accepted_contract`, `requirement`, `dependency`, `decision`, `candidate`,
`contribution`, `evidence`, `background`, `proposal`. No transcript classification
exists. The controller must never disguise private/unrelated conversation bodies
as selected evidence. Only current, allowed, explicitly selected, audience-matching
sources are read. Catalog bounds apply even to unselected source metadata.

Rules/contracts/criteria must each be nonempty and match their source classifications;
all six requirement lists must be selected in full, never sliced or excluded.
Rules/contracts/criteria/decisions require nonnull applicability refs. Selected
sources with those classifications must appear in the corresponding requirement
list, so an optional rule cannot evade completeness. Missing/denied/unknown/stale/
superseded required facts block; excluded references cannot satisfy requirements.
All catalog rules/contracts/criteria/decisions applicable to the requested audience
must occur in the mandatory sets even if not selected. Selected dependency/evidence
classifications must likewise occur in their respective requirement lists.

Verifier: exact full candidate plus nonempty independent evidence, nonempty
dependencies (cited inputs/changes/risks selected by controller), and Independence.
Evidence must have a different byte digest and file identity from the candidate.
This is structural separation, not proof of semantic independence. Composer: nonempty
frozen contributor refs (classification `contribution`), all selected in full, plus
the frozen exclusion set. This is exact membership, not a minimum: every selected
`contribution` source must have its exact ref in `contributor_refs`, whether selected
whole or sliced. An unfrozen contribution may remain in the broader catalog without
being selected. Catalog access/classification does not expand the frozen input set.
Other roles require null candidate/independence and empty
contributor refs; their catalogs may contain unselected role-isolated source metadata.
Excluded refs cannot also be selected; exclusions cannot remove mandatory facts.

## Output, exact bytes and limits

Report exact fields: `contract`, `readiness` (`structurally_ready` or `blocked`),
`diagnostics` (array of `{code}`), `packet` (Packet or null),
`native_qualification` (always `unestablished`), `execution_authorized` (always false).
Failure reports contain one fixed-code diagnostic and no partial packet/context.

Packet exact fields: `request`, `requirements`, `candidate_ref`, `contributor_refs`,
`exclusions`, `independence`, `roots`, `action_ceiling`, `manifest`, `inputs`,
`inputs_sha256`, `context_utf8`, `context_sha256`.
`inputs` is the unchanged pilot `{files:[{root_index,path,bytes,sha256}]}` and its
digest uses the unchanged pilot `inputs` domain. These describe whole selected
files, not just excerpts. Source and context digests are raw SHA256.

Manifest entries: `source` (exact catalog Source), `root_identity`, `file_identity`
(each `{device,inode}` as decimal strings), `ranges` (each `{start,end,sha256}` for
exact selected byte slice). Context is canonical UTF-8 JSON with exact fields
`contract`, `caller`, `assignment_revision`, `purpose`, `question`, `requested_actions`,
`action_ceiling`, `roots`, `requirements`, `candidate_ref`, `contributor_refs`,
`exclusions`, `independence`, `sources`; context sources contain `source`, `ranges`
(each `{start,end,sha256,utf8}`). Bodies are data with provenance, not grants.
Filesystem identities are outside context so equal selected bytes/selection produce
equal context across equivalent fixture roots only when the explicit root strings
also match. No timestamps, random IDs or wall-clock readiness enter output.

Limits: request/catalog/report <=1 MiB, <=256 sources, <=1 MiB/source, <=8 MiB total whole
selected bytes, context <=64 KiB. Root/path component count <=128, path <=4096 bytes,
<=256 ranges/source; reject rather than truncate. No recursive links or directory
enumeration. Linux/Unix anchored descriptor traversal opens every component no-follow,
rejects nonregular and multiply linked files, bounds reads, checks descriptor metadata
before/after, and reopens/rechecks all selected files and roots before publication.
All second reads must match original hashes/identities. This reduces accidental
drift; it is not an atomic filesystem snapshot. Non-Unix reads are unsupported.
The complete catalog is selected again before publication and must be unchanged.
Catalog source metadata also obeys the shared 8 MiB aggregate manifest ceiling;
the controller should provide a bounded assignment catalog, not a global index.
There is no hard I/O deadline against a stalled filesystem; native attempt time
enforcement remains a separate runtime responsibility.

Requested actions and the catalog ceiling describe requested local policy only;
neither is a native grant. Future admission still requires independent current
consent and runtime enforcement. A ready packet cannot dispatch itself.

## Integration and verification

The parent owns lib/CLI/Cargo/index registration. This page deliberately does not
edit those files. Focused tests live under `src/context_packets/`; no sibling notes
checkout is required at compile or runtime. Scoped fixture tests are not native
qualification, ticket acceptance or whole-application/retirement compatibility.
