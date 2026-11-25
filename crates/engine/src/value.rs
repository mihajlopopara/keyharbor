//! Typed, lossless RESP2/RESP3 model sent to the UI.
//!
//! - Bytes travel as Base64 (`Blob`) and are never assumed to be UTF-8.
//! - Integers travel as decimal strings so values outside JS's safe integer
//!   range keep full precision. Doubles travel as strings so `inf`/`-inf`/`nan`
//!   survive JSON.
//! - Map entries keep server order and allow non-string keys.
//! - Output is bounded by `Limits`; truncation is always explicit.

use base64::Engine as _;
use redis::Value;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Raw bytes for IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Blob {
    pub b64: String,
    /// Full length of the original value in bytes.
    pub len: usize,
    /// True when `b64` contains only the first `max_bulk_bytes` bytes.
    pub truncated: bool,
}

impl Blob {
    pub fn from_bytes(bytes: &[u8], max: usize) -> Self {
        let cut = bytes.len().min(max);
        Blob {
            b64: base64::engine::general_purpose::STANDARD.encode(&bytes[..cut]),
            len: bytes.len(),
            truncated: cut < bytes.len(),
        }
    }
}

/// Command argument from the UI: either text (UTF-8) or exact bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export)]
pub enum Arg {
    Text { text: String },
    Bytes { b64: String },
}

impl Arg {
    pub fn into_bytes(self) -> Result<Vec<u8>, base64::DecodeError> {
        match self {
            Arg::Text { text } => Ok(text.into_bytes()),
            Arg::Bytes { b64 } => base64::engine::general_purpose::STANDARD.decode(b64),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[serde(tag = "t", rename_all = "snake_case")]
#[ts(export)]
pub enum RValue {
    Nil,
    /// 64-bit integer as a decimal string.
    Int {
        v: String,
    },
    Bulk {
        v: Blob,
    },
    Simple {
        v: String,
    },
    Okay,
    /// Double as Redis renders it (`inf`, `-inf`, `nan` preserved).
    Double {
        v: String,
    },
    Bool {
        v: bool,
    },
    BigNumber {
        v: String,
    },
    Verbatim {
        format: String,
        text: String,
    },
    Array {
        items: Vec<RValue>,
        omitted: usize,
    },
    Set {
        items: Vec<RValue>,
        omitted: usize,
    },
    Map {
        entries: Vec<(RValue, RValue)>,
        omitted: usize,
    },
    Attribute {
        data: Box<RValue>,
        attributes: Vec<(RValue, RValue)>,
    },
    Push {
        kind: String,
        items: Vec<RValue>,
        omitted: usize,
    },
    /// Error embedded in an aggregate (pipeline/transaction element).
    Error {
        code: String,
        message: String,
    },
    /// A reply type this build does not model yet, rendered for inspection.
    Unknown {
        debug: String,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Max bytes per bulk string sent to the UI.
    pub max_bulk_bytes: usize,
    /// Max elements per aggregate level.
    pub max_items: usize,
    /// Max nesting depth; deeper levels are summarised.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_bulk_bytes: 512 * 1024,
            max_items: 10_000,
            max_depth: 64,
        }
    }
}

pub fn fmt_double(d: f64) -> String {
    if d.is_nan() {
        "nan".into()
    } else if d.is_infinite() {
        if d > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        }
    } else {
        // Shortest representation that roundtrips.
        format!("{d:?}")
    }
}

/// Approximate wire size of a value, used for response-size reporting.
pub fn approx_size(v: &Value) -> usize {
    match v {
        Value::Nil | Value::Okay | Value::Boolean(_) => 4,
        Value::Int(_) | Value::Double(_) => 16,
        Value::BulkString(b) => b.len() + 8,
        Value::SimpleString(s) => s.len() + 3,
        Value::VerbatimString { text, .. } => text.len() + 8,
        Value::BigNumber(n) => n.to_string().len() + 3,
        Value::Array(xs) | Value::Set(xs) | Value::Push { data: xs, .. } => {
            8 + xs.iter().map(approx_size).sum::<usize>()
        }
        Value::Map(kv) => 8 + kv.iter().map(|(k, v)| approx_size(k) + approx_size(v)).sum::<usize>(),
        Value::Attribute { data, attributes } => {
            approx_size(data)
                + attributes
                    .iter()
                    .map(|(k, v)| approx_size(k) + approx_size(v))
                    .sum::<usize>()
        }
        Value::ServerError(e) => e.details().map_or(0, str::len) + e.code().len() + 3,
        other => format!("{other:?}").len(),
    }
}

pub fn convert(v: &Value, lim: &Limits) -> RValue {
    convert_at(v, lim, 0)
}

fn list(xs: &[Value], lim: &Limits, depth: usize) -> (Vec<RValue>, usize) {
    let n = xs.len().min(lim.max_items);
    (
        xs[..n].iter().map(|x| convert_at(x, lim, depth + 1)).collect(),
        xs.len() - n,
    )
}

fn pairs(kv: &[(Value, Value)], lim: &Limits, depth: usize) -> (Vec<(RValue, RValue)>, usize) {
    let n = kv.len().min(lim.max_items);
    (
        kv[..n]
            .iter()
            .map(|(k, v)| (convert_at(k, lim, depth + 1), convert_at(v, lim, depth + 1)))
            .collect(),
        kv.len() - n,
    )
}

fn convert_at(v: &Value, lim: &Limits, depth: usize) -> RValue {
    if depth > lim.max_depth {
        return RValue::Error {
            code: "KH_DEPTH".into(),
            message: "nesting too deep to display".into(),
        };
    }
    match v {
        Value::Nil => RValue::Nil,
        Value::Int(i) => RValue::Int { v: i.to_string() },
        Value::BulkString(b) => RValue::Bulk {
            v: Blob::from_bytes(b, lim.max_bulk_bytes),
        },
        Value::SimpleString(s) => RValue::Simple { v: s.clone() },
        Value::Okay => RValue::Okay,
        Value::Double(d) => RValue::Double { v: fmt_double(*d) },
        Value::Boolean(b) => RValue::Bool { v: *b },
        Value::BigNumber(n) => RValue::BigNumber { v: n.to_string() },
        Value::VerbatimString { format, text } => RValue::Verbatim {
            format: format.to_string(),
            text: text.clone(),
        },
        Value::Array(xs) => {
            let (items, omitted) = list(xs, lim, depth);
            RValue::Array { items, omitted }
        }
        Value::Set(xs) => {
            let (items, omitted) = list(xs, lim, depth);
            RValue::Set { items, omitted }
        }
        Value::Map(kv) => {
            let (entries, omitted) = pairs(kv, lim, depth);
            RValue::Map { entries, omitted }
        }
        Value::Attribute { data, attributes } => RValue::Attribute {
            data: Box::new(convert_at(data, lim, depth + 1)),
            attributes: pairs(attributes, lim, depth).0,
        },
        Value::Push { kind, data } => {
            let (items, omitted) = list(data, lim, depth);
            RValue::Push {
                kind: kind.to_string(),
                items,
                omitted,
            }
        }
        Value::ServerError(e) => RValue::Error {
            code: e.code().to_string(),
            message: e.details().unwrap_or_default().to_string(),
        },
        // redis::Value is non_exhaustive: keep anything new visible instead of dropping it.
        other => RValue::Unknown {
            debug: format!("{other:?}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lim() -> Limits {
        Limits {
            max_bulk_bytes: 4,
            max_items: 2,
            max_depth: 3,
        }
    }

    #[test]
    fn ints_are_strings_without_precision_loss() {
        assert_eq!(
            convert(&Value::Int(i64::MAX), &lim()),
            RValue::Int {
                v: "9223372036854775807".into()
            }
        );
        assert_eq!(
            convert(&Value::Int(i64::MIN), &lim()),
            RValue::Int {
                v: "-9223372036854775808".into()
            }
        );
    }

    #[test]
    fn doubles_keep_special_values() {
        assert_eq!(fmt_double(f64::INFINITY), "inf");
        assert_eq!(fmt_double(f64::NEG_INFINITY), "-inf");
        assert_eq!(fmt_double(f64::NAN), "nan");
        assert_eq!(fmt_double(0.1), "0.1");
        assert_eq!(fmt_double(3.0), "3.0");
    }

    #[test]
    fn nil_vs_empty_bulk() {
        assert_eq!(convert(&Value::Nil, &lim()), RValue::Nil);
        assert_eq!(
            convert(&Value::BulkString(vec![]), &lim()),
            RValue::Bulk {
                v: Blob {
                    b64: String::new(),
                    len: 0,
                    truncated: false
                }
            }
        );
    }

    #[test]
    fn bulk_truncation_is_explicit() {
        let RValue::Bulk { v } = convert(&Value::BulkString(vec![0, 1, 2, 3, 4, 5]), &lim()) else {
            panic!()
        };
        assert_eq!((v.len, v.truncated), (6, true));
        assert_eq!(v.b64, "AAECAw==");
    }

    #[test]
    fn aggregates_report_omitted_items() {
        let arr = Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
        let RValue::Array { items, omitted } = convert(&arr, &lim()) else {
            panic!()
        };
        assert_eq!((items.len(), omitted), (2, 1));
    }

    #[test]
    fn map_keeps_order_and_non_string_keys() {
        let m = Value::Map(vec![(Value::Int(2), Value::Okay), (Value::Int(1), Value::Nil)]);
        let RValue::Map { entries, .. } = convert(&m, &Limits::default()) else {
            panic!()
        };
        assert_eq!(entries[0].0, RValue::Int { v: "2".into() });
    }

    #[test]
    fn depth_is_bounded() {
        let mut v = Value::Int(1);
        for _ in 0..10 {
            v = Value::Array(vec![v]);
        }
        let s = serde_json::to_string(&convert(&v, &lim())).unwrap();
        assert!(s.contains("KH_DEPTH"));
    }

    #[test]
    fn arg_decoding() {
        assert_eq!(Arg::Text { text: "a".into() }.into_bytes().unwrap(), b"a");
        assert_eq!(Arg::Bytes { b64: "AP8=".into() }.into_bytes().unwrap(), vec![0, 255]);
        let parsed: Arg = serde_json::from_str(r#"{"b64":"AP8="}"#).unwrap();
        assert!(matches!(parsed, Arg::Bytes { .. }));
    }
}
