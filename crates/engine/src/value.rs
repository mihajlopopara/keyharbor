//! Conversion of redis-rs replies into the UI reply model (`RValue`).

use redis::Value;

pub use kh_domain::value::*;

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
}
