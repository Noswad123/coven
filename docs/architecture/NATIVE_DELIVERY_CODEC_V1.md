# Native delivery codec v1

Pure untrusted wire data for `djinn.handoff-delivery.v1` (N) and
`coven.handoff-reporting-native.v1` (C). This API is specified before implementation.
It does not implement or register a receiver, native coordination facade, controller,
transport, CLI, storage, clock, consent resolver or verified-evidence constructor.
Valid receipts, consent records, status enum names and hashes are **data**, never
authentication, current authority, native provenance, readiness or acceptance.

## Public data API

- `wire::*`: closed serializable/deserializable structs for every frozen section
  2–5 object, restricted native message/part shapes, requests, replies and success
  unions. All nullable fields are required (explicit JSON null, never omission).
  Strings retain their exact bytes; u64 device/inode fields remain decimal strings.
- `WireData`: sealed trait implemented only for the declared data DTOs. Its
  `validate` method checks schema/local relations, not authority or external facts.
- `decode<T: WireData>(&[u8]) -> Result<T>`: strict raw profile, closed typed decode,
  local semantic checks and size bounds. Output is still untrusted data.
- `encode<T: WireData>(&T) -> Result<Vec<u8>>`: revalidates constructed data and
  returns canonical JSON without LF. No serde-only path is a validated decoder.
- `parse_json(&[u8]) -> Result<Value>`, `canonical_json(&Value) -> Result<Vec<u8>>`,
  `raw_sha256(&[u8]) -> String`: pure bounded strict-profile/canonical/raw utilities.
- `Domain::{Delivery(DeliveryDomain),Reporting(ReportingDomain)}`:
  closed approved hash catalogs only. `structured_hash(Domain,&Value)` validates
  that domain's complete payload before hashing its unchanged namespace prefix.
  `reference(Domain,&Value,id)` additionally checks prescribed Ref IDs (destination,
  consent, read authority, report, receipt, publication). No path/ref resolution.
- `decode_frame<T: FrameData>`, `encode_frame<T: FrameData>`: Request/Reply only,
  exactly one LF-terminated JSON line, <=512 KiB including LF. Ordinary data decode
  accepts complete JSON with optional terminal LF and always reserves frame LF room.
- `check_report_inputs(report,batch,vector)`,
  `check_receive_inputs(receive,report,consent,configuration,connection,request_message)`,
  `check_receipt_inputs(receive,receipt,request_message)`,
  `check_publication_inputs(publication,summary_message,destination,configuration,receipt)`,
  `check_read_binding(selector,read_authority,receipt)` and
  `check_exchange(request,reply)` check only relations between supplied typed data.
  They never fetch unresolved refs, check current time/revocation or authenticate origin.

## Profile and local invariants

Reuse existing pure strict JSON/canonical/raw SHA256 helpers without changing pilot
or manual/fixture domains. An additional raw number-token guard rejects exponent,
fraction, signed and negative-zero spellings before ordinary JSON materialization.
Duplicate decoded/escaped keys, invalid UTF-8/surrogates, BOM, non-ASCII schema keys,
depth >16 and unsafe integers reject. Programmatically constructed values are checked
before recursive canonicalization. Numbers are digits-only safe uints. Decimal-u64
strings are canonical, lossless and bounded to the full u64 range, not JS numbers.

Every nested object is closed. IDs are 1..128 ASCII non-space printable bytes;
native/UUID/workspace IDs, counts, sorted uniqueness, fixed policies, intervals,
lexical absolute paths and HTTPS descriptor syntax have their own checks. Path
checks are lexical only: no claim of no-symlink/current filesystem verification.
Lists <=256, checks/blockers <=64, ordinary text <=16384 UTF-8 bytes. The five
specified report/part/publication payload locations permit <=65536 exact UTF-8
bytes, with nonempty/count/hash rules and report-control-character restrictions.
C canonical objects <=1 MiB; N data/frame encoded size reserves terminal LF within
512 KiB. Refuse exhaustion without normalization, coercion or truncation.

Check self-contained basis/summary/destination/delivery-key/raw text hashes, receipt
refs, event ranges, complete native message links, interval/generation constraints,
status/publication/claim-ID consistency, reply result/error exclusivity and correlation.
External refs, source applicability, consent currentness, message presence claims,
provider/SDK provenance and all runtime scheduling remain unestablished by the codec.

## Frozen fixture and conformance boundary

Owned regular asset: `src/native_delivery/native-delivery-contract-v1-vectors.json`,
exact SHA256 `d7e1ac2b030676dd6c029f997037d07928336e694d6cf080e2f4603dcc44ca40`.
Contract SHA256 `78bbf2e34569431e5eddd4e11b6484ff56810b32e1bc4aedac08b31b240bb45c`.
No runtime/default-test dependency on sibling notes paths. Test-only chain indirections
and scalar repeat recipes are expanded by tests, never accepted as runtime fields.
Tests consume all shared codec/raw/structured/expanded-chain/rejection/boundary rows
and local closed-schema, binding, size, numeric, UTF-8 and roundtrip counterexamples.
The 13 semantic catalog cases are future receiver/controller behavior, **not**
executed merely by checking JSON/hash fixtures. Codec conformance is not native
qualification, DB/durability/ownership proof, report-only execution or user delivery.

Parent owns lib/Cargo/index registration and later shared API integration; this
module supplies no conversion into a trusted native-evidence capability.
