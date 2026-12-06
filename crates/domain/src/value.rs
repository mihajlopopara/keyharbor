//! Typed, lossless reply model sent to the UI (RESP2/RESP3 shaped).
//!
//! - Bytes travel as Base64 (`Blob`) and are never assumed to be UTF-8.
//! - Integers travel as decimal strings so values outside JS's safe integer
//!   range keep full precision. Doubles travel as strings so `inf`/`-inf`/`nan`
//!   survive JSON.
//! - Map entries keep server order and allow non-string keys.
//! - Output is bounded by `Limits`; truncation is always explicit.

use base64::Engine as _;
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
    /// Exact bytes, sent as Base64.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Arg::Bytes {
            b64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arg_decoding() {
        assert_eq!(Arg::Text { text: "a".into() }.into_bytes().unwrap(), b"a");
        assert_eq!(Arg::Bytes { b64: "AP8=".into() }.into_bytes().unwrap(), vec![0, 255]);
        let parsed: Arg = serde_json::from_str(r#"{"b64":"AP8="}"#).unwrap();
        assert!(matches!(parsed, Arg::Bytes { .. }));
    }
}
