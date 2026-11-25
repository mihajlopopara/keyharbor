//! Byte <-> display encodings. Redis data is always handled as raw bytes;
//! these helpers only render or parse a *view* of those bytes.
//!
//! Every encoding must roundtrip: `decode(enc, encode(enc, bytes)) == bytes`.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum Encoding {
    /// UTF-8 text. Encoding fails (returns `None`) when bytes are not valid UTF-8.
    Text,
    /// redis-cli style escaped text: printable ASCII as-is, everything else `\xNN`.
    Escaped,
    /// Lowercase hex, no separators.
    Hex,
    /// Standard Base64 with padding.
    Base64,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DecodeError {
    #[error("invalid hex input at position {0}")]
    Hex(usize),
    #[error("invalid base64 input: {0}")]
    Base64(String),
    #[error("invalid escape sequence at position {0}")]
    Escape(usize),
}

/// Render bytes with the given encoding. `Text` returns `None` for non-UTF-8 input
/// so the caller can fall back to an explicit binary view instead of silently
/// replacing characters.
pub fn encode(enc: Encoding, bytes: &[u8]) -> Option<String> {
    match enc {
        Encoding::Text => std::str::from_utf8(bytes).ok().map(str::to_owned),
        Encoding::Escaped => Some(escape(bytes)),
        Encoding::Hex => Some(hex::encode(bytes)),
        Encoding::Base64 => Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
    }
}

/// Parse user input in the given encoding back into raw bytes.
pub fn decode(enc: Encoding, input: &str) -> Result<Vec<u8>, DecodeError> {
    match enc {
        Encoding::Text => Ok(input.as_bytes().to_vec()),
        Encoding::Escaped => unescape(input),
        Encoding::Hex => {
            let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
            hex::decode(&cleaned).map_err(|e| match e {
                hex::FromHexError::InvalidHexCharacter { index, .. } => DecodeError::Hex(index),
                _ => DecodeError::Hex(cleaned.len()),
            })
        }
        Encoding::Base64 => base64::engine::general_purpose::STANDARD
            .decode(input.trim())
            .map_err(|e| DecodeError::Base64(e.to_string())),
    }
}

pub fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

pub fn unescape(input: &str) -> Result<Vec<u8>, DecodeError> {
    let src = input.as_bytes();
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        let b = src[i];
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        let next = *src.get(i + 1).ok_or(DecodeError::Escape(i))?;
        match next {
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'\'' => out.push(b'\''),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'0' => out.push(0),
            b'x' => {
                let h = src.get(i + 2..i + 4).ok_or(DecodeError::Escape(i))?;
                let s = std::str::from_utf8(h).map_err(|_| DecodeError::Escape(i))?;
                out.push(u8::from_str_radix(s, 16).map_err(|_| DecodeError::Escape(i))?);
                i += 4;
                continue;
            }
            _ => return Err(DecodeError::Escape(i)),
        }
        i += 2;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<Vec<u8>> {
        vec![
            vec![],
            b"hello".to_vec(),
            "naïve café 🥙".as_bytes().to_vec(),
            (0u8..=255).collect(),
            vec![0, 0, 0],
            b"\\x41 \"quoted\"\n".to_vec(),
            vec![0xff, 0xfe, b'a', 0x80],
        ]
    }

    #[test]
    fn roundtrip_all_binary_encodings() {
        for s in samples() {
            for enc in [Encoding::Escaped, Encoding::Hex, Encoding::Base64] {
                let shown = encode(enc, &s).unwrap();
                assert_eq!(decode(enc, &shown).unwrap(), s, "{enc:?} roundtrip for {s:?}");
            }
        }
    }

    #[test]
    fn text_refuses_invalid_utf8() {
        assert_eq!(encode(Encoding::Text, &[0xff, 0xfe]), None);
        assert_eq!(encode(Encoding::Text, "crème".as_bytes()).as_deref(), Some("crème"));
    }

    #[test]
    fn empty_input_is_empty_bytes() {
        for enc in [Encoding::Text, Encoding::Escaped, Encoding::Hex, Encoding::Base64] {
            assert_eq!(decode(enc, "").unwrap(), Vec::<u8>::new());
        }
    }

    #[test]
    fn escape_is_readable() {
        assert_eq!(escape(b"a\x00b\n\xff"), "a\\x00b\\n\\xff");
        assert_eq!(unescape("\\x41\\x42c").unwrap(), b"ABc");
    }

    #[test]
    fn bad_input_reports_position() {
        assert_eq!(decode(Encoding::Hex, "0g"), Err(DecodeError::Hex(1)));
        assert_eq!(unescape("ab\\q"), Err(DecodeError::Escape(2)));
        assert_eq!(unescape("\\x4"), Err(DecodeError::Escape(0)));
        assert!(decode(Encoding::Base64, "!!!").is_err());
    }
}
