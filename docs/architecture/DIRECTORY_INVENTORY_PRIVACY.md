# Directory-scoped inventory privacy

## Scope

`directory_inventory_v1` is an opt-in **SSH endpoint inventory profile**. It
minimizes metadata on the source host before helper stdout crosses SSH. Ordinary
endpoints retain their existing behavior. This is sampled directory association,
not confidential-content detection, DLP, complete process coverage, native session
history, authenticated task ownership, or a security sandbox.

The source implementation and synthetic checks are not installation, native macOS
qualification, or employer authorization. Enabling it requires compatible helper,
gateway and browser assets plus an approved data/access policy. Nothing starts,
installs or reconfigures a source host automatically.

## Configuration and negotiation

An SSH endpoint can add this object to its existing configuration:

```json
"privacy": {
  "profile": "directory_inventory_v1",
  "sensitive_root": "~/code/"
}
```

This is a configuration fragment, not a complete deployment file. Local endpoints
reject `privacy`. One bounded home-relative root is supported, with no exemptions
or policy expressions. A single trailing separator is normalized. Empty, control-
bearing, lossy U+FFFD, relative/non-home, `.`/`..`, excessive or empty-component root
specifications are rejected. Normalization participates in policy identity.

The gateway adds fixed `--require-profile directory_inventory_v1` to the configured
helper's `observer probe` invocation and sends the policy in bounded JSON stdin:

```json
{"operation":"profile_inventory","policy":{"profile":"directory_inventory_v1","sensitive_root":"~/code/"}}
```

The source expands home through native account lookup, **not gateway or environment
`HOME`**. An unresolved, unreadable or unsupported root makes rows unknown/restricted,
not positively outside. No target project, Git command, configuration interpreter
or model is executed to classify a directory.

The source replies through the existing closed helper envelope with `profile`,
`policy_id`, `inventory`, and a closed `privacy` sidecar. The sidecar has one record
per pseudonymized terminal handle with `class` and `reason`. Missing, duplicate,
extra, unknown or mismatched records fail validation. `policy_id` detects a requested
contract mismatch; it does not attest honest execution by a malicious helper.

Old helpers reject the required flag/operation. Old gateways reject the new config.
Required-profile helpers reject legacy/malformed/non-profile requests before source
acquisition. Profiled gateways never retry with an unrestricted request. Endpoints
without this option preserve the legacy request/reply.

## Classification and source projection

The helper retains both snapshot brackets and every returned foreground-process
row locally, including unrecognized providers and missing runtime CWD. Display
`project` text is not directory evidence: it can be cleaned/truncated. Native process
CWD is already available from compatible Kitsune builds; raw paths remain local.

Confirmed outside requires successful supported acquisition, usable CWD on every
returned process row, at least one such row, agreeing supplied snapshot hints, and
one directory identity disjoint from the root. Root equality/descendants restrict;
ancestors such as the source home are mixed/unknown. Missing/invalid/conflicting
evidence, capability limits, symlinks, gitfile/worktree indirection, filesystem
errors, lossily serialized U+FFFD paths and detected changes restrict. Path component
and native directory identities avoid prefix, case-folding and Unicode guesses.

Metadata checks inspect directory components and `.git` marker types/identities,
not repository contents/config. Traversal is bounded and identities are rechecked.
This detects some replacements, not every TOCTOU/ABA race, mount alias, unusual Git
layout, omitted process, or intermediate directory change. Logical limits do not
guarantee OS filesystem calls cannot block.

| Source result | Projection |
| --- | --- |
| `restricted_tree/inside_root` | Generic session title, no project or pane label, unknown activity, recognized provider families only |
| `unknown/<fixed reason>` | Same restricted projection; no unrestricted fallback |
| `confirmed_outside/outside` | Existing ordinary inventory metadata |

Unknown reasons are closed: `policy_root_unavailable`, `observation_changed`,
`limit`, `invalid_directory_evidence`, `filesystem_indirection`,
`conflicting_directories`, `missing_directory_evidence`, and `mixed_ancestor`.
Known inside evidence has precedence over other row uncertainty. Invalid acquisition
or protocol evidence fails the refresh rather than exporting a partial inventory.

All four source locators are pseudonymized for this profile. Generic titles use
those handles, not hashes of titles, paths or arguments. Correlation handles are
not authenticated native identity or a cryptographic anonymity promise. Provider
values/candidates for restricted rows use the recognized family mapping, not merely
a syntactically valid source token. Provenance remains separate from privacy class.

Final projection occurs after snapshot/process merging and before inventory
serialization. Raw process arguments are collected for discovery but are not
serialized in inventory. Collection permission is therefore a separate policy
question from the smaller exported field set.

## Output, native joins and credential authority

The required-profile helper refuses all output operations before upstream reads,
including confirmed-outside rows. Gateway output remains unavailable even if its
global output flag is enabled. Remote fleet cards do not gain native conversation,
follow-up, decision or control bindings.

This constrains the configured service path. An ordinary SSH credential or local
same-user process may have authority to omit the flag, execute another command,
replace the helper or access the raw socket. Mandatory credential confinement needs
a separately reviewed host-side execution restriction. No keys, forced commands,
VPNs, routes, listeners or networking rules are installed by the profile.

## Gateway/browser state

Profiled fleet endpoints add a `privacy` marker with `profile`, `policy_id`, and
`gateway_generation`. Each agent adds a closed `privacy: {class, reason}` field;
existing `evidence` still denotes observation provenance. Source-null project values
are rendered through the existing fleet DTO as empty project text; pane names are
null. No raw classifier paths or error strings are exported.

Only acknowledged, projected inventory is cached. Successful acquisition replaces
the entire row set. A privacy-class change fences the old card reference. Failure
or serving-path freshness expiry clears profiled rows/sidecars/references under
the cache lock, retaining endpoint health and last-observed time. Ordinary endpoints
still retain stale last-known cards.

The matching browser clears retained profiled rows and selected title/metadata/
output on invalidation, failure, expiry or reference loss. Request revisions and
gateway/profile fences reject out-of-order responses and marker downgrade. These
rules do not recall information delivered earlier, control old browsers, or detect
an unobserved move into the restricted tree immediately between polls.

Policy changes require a gateway restart and matching assets; there is no policy
hot reload. A previous legacy session may already have exported metadata. Deployment
must account for already-open views rather than promise retroactive deletion.

## Qualification and related documents

Synthetic Rust fixtures cover outside and restricted source paths, process-only
cards, malformed and failed acquisition, profile validation/output refusal,
filesystem marker changes and home lookup. Web fixtures cover state/DOM clearing,
marker mismatch and delayed responses. Tests do not contact a real source host or
establish native macOS/APFS, MSRV, physical-browser or installed acceptance.

- [Browser guide](../guides/COVEN_WEB.md)
- [Fleet/API contract](COVEN_WEB_CONTRACT.md)
- [Deployment and SSH restrictions](../operations/COVEN_WEB_DEPLOYMENT.md)
- [Development checks and resource lifecycle](../operations/DEVELOPMENT_CHECKS.md)
- [Source policy/classifier](../../src/observer/privacy.rs)
- [Source acquisition](../../src/observer/source.rs)
- [Gateway/cache](../../src/observer/mod.rs)
- [SSH transport](../../src/observer/transport.rs)
- [Browser state](../../clients/web/app.js)
