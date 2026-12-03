//! Pure closed native-delivery wire DATA; never evidence, consent or a capability.
//! See `docs/architecture/NATIVE_DELIVERY_CODEC_V1.md` for API and trust boundaries.
#![deny(warnings, clippy::all)]
mod codec;
mod relations;
mod schema;
pub mod wire;

pub use codec::{
    DeliveryDomain, Domain, FrameData, Namespace, ReportingDomain, WireData, canonical_json,
    decode, decode_frame, encode, encode_frame, parse_json, raw_sha256, reference, structured_hash,
};
pub use relations::*;

pub const DELIVERY: &str = "djinn.handoff-delivery.v1";
pub const REPORTING: &str = "coven.handoff-reporting-native.v1";

#[cfg(test)]
mod tests;
