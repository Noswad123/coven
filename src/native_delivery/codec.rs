use super::{DELIVERY, REPORTING, wire::*};
use crate::{Result, coordination::codec as pilot, error::require};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

pub const MAX_C: usize = 1 << 20;
pub const MAX_N: usize = 512 << 10;
pub const SAFE: u64 = 9_007_199_254_740_991;

pub(super) mod sealed {
    pub trait Sealed {}
}
/// Sealed schema/local-invariant validation only. Implementations confer no authority.
pub trait WireData: sealed::Sealed + Serialize + DeserializeOwned {
    const NAMESPACE: Namespace;
    fn validate(&self) -> Result<()>;
}
pub trait FrameData: WireData {}
impl FrameData for Request {}
impl FrameData for Reply {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    Delivery,
    Reporting,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryDomain {
    Configuration,
    Connection,
    Policy,
    Destination,
    Consent,
    ReadAuthority,
    Binding,
    DeliveryKey,
    Message,
    Receipt,
    Summary,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportingDomain {
    AuthorizedVector,
    Batch,
    Basis,
    Report,
    SummaryKey,
    CompositionVector,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    Delivery(DeliveryDomain),
    Reporting(ReportingDomain),
}
impl Domain {
    fn prefix(self) -> (&'static str, &'static str) {
        use DeliveryDomain as N;
        use ReportingDomain as C;
        match self {
            Self::Delivery(k) => (
                DELIVERY,
                match k {
                    N::Configuration => "configuration",
                    N::Connection => "connection",
                    N::Policy => "policy",
                    N::Destination => "destination",
                    N::Consent => "consent",
                    N::ReadAuthority => "read-authority",
                    N::Binding => "binding",
                    N::DeliveryKey => "delivery-key",
                    N::Message => "message",
                    N::Receipt => "receipt",
                    N::Summary => "summary",
                },
            ),
            Self::Reporting(k) => (
                REPORTING,
                match k {
                    C::AuthorizedVector => "authorized-vector",
                    C::Batch => "batch",
                    C::Basis => "basis",
                    C::Report => "report",
                    C::SummaryKey => "summary-key",
                    C::CompositionVector => "composition-vector",
                },
            ),
        }
    }
}

/// Strict duplicate-free JSON, bounded to C's ceiling; no wire schema or authority.
pub fn parse_json(raw: &[u8]) -> Result<Value> {
    require(raw.len() <= MAX_C, "native_delivery_size")?;
    let mut i = 0;
    let (mut quoted, mut escaped) = (false, false);
    while i < raw.len() {
        let b = raw[i];
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else if b == b'"' {
            quoted = true;
        } else if b == b'-' || b == b'+' {
            return Err(crate::Error("native_delivery_number"));
        } else if b.is_ascii_digit() {
            let start = i;
            while i < raw.len() && !b",]} \r\n\t:".contains(&raw[i]) {
                i += 1;
            }
            require(
                raw[start..i].iter().all(u8::is_ascii_digit),
                "native_delivery_number",
            )?;
            continue;
        }
        i += 1;
    }
    pilot::decode(raw)
}
fn tree(v: &Value, depth: usize) -> Result<()> {
    match v {
        Value::Array(a) => {
            require(depth < 16, "native_delivery_depth")?;
            for v in a {
                tree(v, depth + 1)?;
            }
        }
        Value::Object(o) => {
            require(depth < 16, "native_delivery_depth")?;
            for (k, v) in o {
                require(k.is_ascii(), "native_delivery_ascii_keys")?;
                tree(v, depth + 1)?;
            }
        }
        Value::Number(n) => require(
            n.as_u64().is_some_and(|n| n <= SAFE),
            "native_delivery_number",
        )?,
        _ => {}
    }
    Ok(())
}
pub fn canonical_json(value: &Value) -> Result<Vec<u8>> {
    tree(value, 0)?;
    let raw = pilot::canonical(value)?;
    require(raw.len() <= MAX_C, "native_delivery_size")?;
    Ok(raw)
}
pub fn raw_sha256(bytes: &[u8]) -> String {
    pilot::bytes_hash(bytes)
}
fn size(namespace: Namespace, raw: &[u8]) -> Result<()> {
    let bytes = raw.len() + usize::from(namespace == Namespace::Delivery && !raw.ends_with(b"\n"));
    require(
        bytes
            <= match namespace {
                Namespace::Delivery => MAX_N,
                Namespace::Reporting => MAX_C,
            },
        "native_delivery_size",
    )
}
pub fn decode<T: WireData>(raw: &[u8]) -> Result<T> {
    size(T::NAMESPACE, raw)?;
    let data: T = serde_json::from_value(parse_json(raw)?)?;
    data.validate()?;
    // Raw escapes/whitespace and canonical representation have separate bounds.
    size(
        T::NAMESPACE,
        &canonical_json(&serde_json::to_value(&data)?)?,
    )?;
    Ok(data)
}
pub fn encode<T: WireData>(data: &T) -> Result<Vec<u8>> {
    data.validate()?;
    let raw = canonical_json(&serde_json::to_value(data)?)?;
    size(T::NAMESPACE, &raw)?;
    Ok(raw)
}
pub fn decode_frame<T: FrameData>(raw: &[u8]) -> Result<T> {
    require(
        raw.ends_with(b"\n") && !raw[..raw.len() - 1].contains(&b'\n'),
        "native_delivery_frame",
    )?;
    decode(raw)
}
pub fn encode_frame<T: FrameData>(data: &T) -> Result<Vec<u8>> {
    let mut bytes = encode(data)?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn hash<T: Serialize>(domain: Domain, value: &T) -> Result<String> {
    let (namespace, kind) = domain.prefix();
    let mut raw = format!("{namespace}/{kind}\n").into_bytes();
    raw.extend(canonical_json(&serde_json::to_value(value)?)?);
    Ok(raw_sha256(&raw))
}
pub fn structured_hash(domain: Domain, value: &Value) -> Result<String> {
    use DeliveryDomain as N;
    use ReportingDomain as C;
    let raw = canonical_json(value)?;
    macro_rules! check {
        ($ty:ty) => {{
            decode::<$ty>(&raw)?;
        }};
    }
    match domain {
        Domain::Delivery(d) => match d {
            N::Configuration => check!(Configuration),
            N::Connection => check!(ConnectionDescriptor),
            N::Policy => check!(Policy),
            N::Destination => check!(Destination),
            N::Consent => check!(ConsentRecord),
            N::ReadAuthority => check!(ReadAuthority),
            N::Binding => check!(Receive),
            N::DeliveryKey => check!(DeliveryKey),
            N::Message => check!(NativeMessage),
            N::Receipt => check!(Receipt),
            N::Summary => check!(Publication),
        },
        Domain::Reporting(d) => match d {
            C::AuthorizedVector => check!(AuthorizedVector),
            C::Batch => check!(Batch),
            C::Basis => check!(Basis),
            C::Report => check!(Report),
            C::SummaryKey => check!(SummaryKey),
            C::CompositionVector => check!(CompositionVector),
        },
    }
    hash(domain, value)
}
pub fn reference(domain: Domain, value: &Value, id: &str) -> Result<ExactRef> {
    super::schema::id(id)?;
    let sha256 = structured_hash(domain, value)?;
    let expected = match domain {
        Domain::Delivery(DeliveryDomain::Destination) => Some(sha256.as_str()),
        Domain::Delivery(DeliveryDomain::Consent) => value["consent_id"].as_str(),
        Domain::Delivery(DeliveryDomain::ReadAuthority) => value["read_id"].as_str(),
        Domain::Delivery(DeliveryDomain::Receipt) => value["receipt_id"].as_str(),
        Domain::Delivery(DeliveryDomain::Summary) => value["publication_id"].as_str(),
        Domain::Reporting(ReportingDomain::Report) => value["logical_summary_key"].as_str(),
        _ => None,
    };
    require(
        expected.is_none_or(|expected| expected == id),
        "native_delivery_ref_id",
    )?;
    Ok(ExactRef {
        id: id.into(),
        sha256,
    })
}
