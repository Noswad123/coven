# Native Selected Sources V1

Scope: host-provisioned selected-source and generic raw-artifact component. No installed
host policy, native qualification, dispatch, consumption or acceptance is supplied.
Normative namespace: `coven.coordination-native.v1` (K), sections 2 and 7 of the
reviewed native coordination API. Packet structure remains `CONTEXT_PACKETS_V1.md`.

## Trust Boundary

`SourceResolver` is provisioned only by in-crate trusted host wiring. Its host
returns a typed complete `HostSelection`, not worker JSON or an allow-catalog.
The host must establish the assignment owner/constraints, complete applicable
rules/contracts/criteria, role inputs, action ceiling, private-tree exclusions,
generation and all original applicability/decision horizons. No production host
implementation or discovery default is installed. Completeness cannot be inferred
from links, hashes or directory contents, and a dishonest host is out of scope.

The resolver derives mandatory sets from all host-selected classifications,
selects full instructions and checks audience, explicit exclusions, access and
currentness before reading. It uses the existing packet resolver for complete
instruction and frozen composer/verifier validation. The fixed pilot read-only
policy uses exactly the selected roots/actions and grants no native authority.
Candidate, contribution and independence inputs can only originate in typed host
selection; serialized packet inputs do not provision a resolver.

`ResolvedSources` and `SourceCheck` have private fields, no `Deserialize`, public
constructor or generic JSON conversion. Public immutable accessors expose retained
data, not constructors. SourceManifest is exactly the K retained shape, with
numeric-root/path ordered files and actual root/file device/inode identities.
Its Ref uses `K/source-manifest`; SourceCheck uses `K/source-check`, each with
`id=sha256=H(domain,data)`. Packet Ref hashes canonical packet bytes; context hashes
exact context bytes; inputs and policy keep their pilot structured hash domains.

## Currentness

Only the narrow crate-internal `context_packets::read_selected` seam reads sources.
Traversal is unchanged: anchored no-follow components, single-link regular files,
bounded bytes, before/after descriptor stamps. Original reads span packet creation.
Currentness compares complete original reads, including private stamps, before and
after reselecting live host policy. It rejects source/root replacement, same-byte
stamp drift, missing/denied/unestablished selection and generation changes.
Private-tree checks are lexical component-boundary checks before opening sources;
all selected paths also undergo the anchored reader's strict path validation.
The host must list every private tree, including any separately exposed mount alias.

Resolution takes trusted current time and returns both resolved sources and an
initial SourceCheck; expired/future governing facts cannot return a packet.
Only successful actual reads and trusted live policy mint a current SourceCheck;
failures return errors, never a positive capability or partial packet. Retained
applicability refs are derived from selected sources and explicit governing host
facts; decision refs from selected decisions and governing host decisions. Lists
are exact-ref sorted/unique. Horizon is the minimum of safe-saturated
`checked_at + freshness` and every original applicable/decision expiry. Freshness
must be positive and <=300000 ms. Future facts/checks and unsafe uints reject;
both endpoints are inclusive. `validate` rereads sources and policy without
extending the old check. A fresh check never renews old consumption or decisions.
This is bounded cooperative consistency checking, not an atomic filesystem snapshot.

## Raw Artifacts

`ArtifactStore` is independently provisioned under an existing workspace guard,
ledger epoch and existing K parent directory. Provisioning explicitly creates one
new private owned directory; it never adopts an existing directory. Up to four
host-selected raw refs/counts are frozen at provisioning, <=1 MiB per leaf and
<=4 MiB selected total. Empty and non-UTF8 bodies are valid. Only exact count/hash
bytes can be published to fixed numeric leaves. Paths and matching foreign bytes
are not authority. No transcript/control/private-root discovery is performed.

Publication reuses guarded immutable storage primitives: no overwrite, rename,
prune, orphan adoption or nested lock acquisition. Every operation checks current
workspace/epoch and root/directory identities. Replay is an explicit mutator that
requires this instance's original successful observation, anchored stamp equality
and exact bytes before durability confirmation; it never adopts a foreign leaf.
Tamper and unresolved failed writes block, retaining their reservations.

The parent must share one privately provisioned `ArtifactBudget` across all K
writers, initialized from its trusted complete retained/reserved inventory.
The budget enforces <=64 MiB retained+reserved bytes, <=16 temporary entries,
<=256 frames, and four selected bodies/4 MiB across stores sharing the budget.
Artifact and maximum actual temporary bytes are charged before
creation. Positive cleanup releases only the temporary charge; successful durable
publication transfers the final reservation to retained bytes exactly once.
Uncertainty holds final reservations, including after failure; failed cleanup
holds temporary bytes/count too. No automatic reclaim or read-side confirmation.
Definite temporary-creation failure with no owned entry restores the call's original
charges/reservation and attempt state; it cannot consume a phantom slot or close a leaf.
The later facade owns metadata/headroom reservation, crash/restart inventory and
serialization of this shared accounting; independent per-store budgets are invalid.

Raw storage confers **no native provenance**. ARC-0036/controller must require
ARC-0033 private verified-native-result evidence before using a leaf as a native
result, and must run native I/O outside the workspace guard. This module contains
no native/provider calls or acceptance/consumption promotion.

## Validation Scope

Owned temporary fixtures exercise actual anchored traversal and guarded immutable
storage, inclusive original horizons, callback-time drift, complete role inputs,
links/FIFO/limits, source/identity/generation drift, binary bytes, quota denial,
foreign guards, tamper, replay and durability uncertainty. Tests use the runner's
disk-backed `TMPDIR`; they never inspect installed stores or user-private sources.
Component checks do not establish installed host policy, restart-integrated inventory
or native qualification. Subsequent integrations require their own review and QA.
