//! Key browser backend: bounded SCAN pages with metadata, and bounded loading
//! of a key's value by type. Mutations go through `exec`/`pipeline` so they get
//! the same read-only and session checks as everything else.
//!
//! Guarantees surfaced to the UI:
//! - SCAN is not a snapshot: pages can repeat keys and miss concurrently
//!   changed ones; `complete` only means the cursor returned to 0.
//! - Keys are never truncated (they are identifiers). Element values above
//!   `max_element_bytes` are truncated and flagged; the UI must not edit those.
//! - A key that vanished or changed type between steps is reported, not guessed.

use redis::Value;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::manager::Engine;
use crate::slot::key_slot;
use crate::topology::PipelineRoute;
use crate::value::{fmt_double, Arg, Blob};

const MAX_KEY_BYTES: usize = 1 << 20;
const MAX_PAGE: u32 = 5000;

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ScanRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    /// Cursor from the previous page; "0" starts a new scan.
    pub cursor: String,
    /// Glob pattern (SCAN MATCH), as bytes or text.
    pub pattern: Option<Arg>,
    /// COUNT hint; the server may return more or fewer keys.
    pub count: u32,
    /// SCAN TYPE filter (string, hash, list, set, zset, stream, or a module type).
    pub type_filter: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct KeyEntry {
    pub key: Blob,
    /// `None` if the key disappeared before its type was read.
    pub key_type: Option<String>,
    /// Milliseconds; -1 = no expiry, -2 = key no longer exists.
    pub ttl_ms: f64,
    /// Cluster: node that returned the key.
    pub node: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ScanPage {
    pub cursor: String,
    /// The cursor returned to 0: every key present for the whole scan was seen
    /// at least once. Not a point-in-time snapshot.
    pub complete: bool,
    pub keys: Vec<KeyEntry>,
    pub duration_ms: f64,
    /// Cluster: primaries appeared/disappeared during the scan — results may
    /// be incomplete or contain keys that moved.
    pub topology_changed: bool,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct LoadRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    pub key: Arg,
    /// Continuation: SCAN-style cursor (hash/set), offset (list/zset) or last
    /// stream id. `None` loads the first page.
    pub cursor: Option<String>,
    /// Elements per page.
    pub limit: u32,
    /// Max bytes of a string value / of each element.
    pub max_bytes: u32,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct StreamEntry {
    pub id: String,
    /// Field/value pairs in server order; repeated field names are kept.
    pub fields: Vec<(Blob, Blob)>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum KeyValue {
    /// Key does not exist (anymore).
    Missing,
    String {
        value: Blob,
    },
    Hash {
        entries: Vec<(Blob, Blob)>,
        next: Option<String>,
    },
    List {
        items: Vec<Blob>,
        offset: f64,
        next: Option<String>,
    },
    Set {
        members: Vec<Blob>,
        next: Option<String>,
    },
    /// Scores as Redis renders them (`inf`, `-inf` kept).
    Zset {
        members: Vec<(Blob, String)>,
        offset: f64,
        next: Option<String>,
    },
    Stream {
        entries: Vec<StreamEntry>,
        next: Option<String>,
    },
    /// Module or unknown type: inspect through the console.
    Other {
        type_name: String,
    },
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct KeyDetails {
    pub key: Blob,
    pub key_type: String,
    pub ttl_ms: f64,
    /// Number of elements (bytes for strings). `None` when unknown.
    pub len: Option<f64>,
    pub encoding: Option<String>,
    /// MEMORY USAGE in bytes; `None` when unavailable or forbidden.
    pub memory_bytes: Option<f64>,
    pub value: KeyValue,
    pub duration_ms: f64,
}

pub(crate) fn bytes_of(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::BulkString(b) => Some(b.clone()),
        Value::SimpleString(s) => Some(s.as_bytes().to_vec()),
        Value::VerbatimString { text, .. } => Some(text.as_bytes().to_vec()),
        Value::Int(i) => Some(i.to_string().into_bytes()),
        Value::Double(d) => Some(fmt_double(*d).into_bytes()),
        Value::Okay => Some(b"OK".to_vec()),
        _ => None,
    }
}

pub(crate) fn string_of(v: &Value) -> Option<String> {
    bytes_of(v).map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub(crate) fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        other => string_of(other)?.parse().ok(),
    }
}

pub(crate) fn items(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Array(xs) | Value::Set(xs) => Some(xs),
        _ => None,
    }
}

fn protocol(msg: &str) -> EngineError {
    EngineError::new(ErrorKind::Protocol, msg)
}

/// Flat `[k, v, k, v]` (RESP2), nested `[[k, v], …]` or a map (RESP3) → pairs.
pub(crate) fn pairs(v: &Value) -> Vec<(Value, Value)> {
    match v {
        Value::Map(kv) => kv.clone(),
        Value::Array(xs) if xs.iter().all(|x| matches!(x, Value::Array(p) if p.len() == 2)) && !xs.is_empty() => xs
            .iter()
            .filter_map(|x| match x {
                Value::Array(p) => Some((p[0].clone(), p[1].clone())),
                _ => None,
            })
            .collect(),
        Value::Array(xs) => xs
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| (c[0].clone(), c[1].clone()))
            .collect(),
        _ => vec![],
    }
}

impl Engine {
    pub async fn scan_page(&self, req: ScanRequest) -> EngineResult<ScanPage> {
        if let Some(con) = self.cluster_conn(&req.connection_id)? {
            return self.cluster_scan_page(req, con).await;
        }
        let mut scan: Vec<Vec<u8>> = vec![b"SCAN".to_vec(), req.cursor.clone().into_bytes()];
        if let Some(p) = req.pattern {
            let p = p
                .into_bytes()
                .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid pattern: {e}")))?;
            if !p.is_empty() {
                scan.push(b"MATCH".to_vec());
                scan.push(p);
            }
        }
        scan.push(b"COUNT".to_vec());
        scan.push(req.count.clamp(1, MAX_PAGE).to_string().into_bytes());
        if let Some(t) = req.type_filter.filter(|t| !t.is_empty()) {
            scan.push(b"TYPE".to_vec());
            scan.push(t.into_bytes());
        }

        let (mut res, d1) = self
            .pipeline_raw(
                &format!("{}#scan", req.request_id),
                &req.connection_id,
                req.db,
                &[scan],
                None,
            )
            .await?;
        let reply = res.pop().ok_or_else(|| protocol("empty SCAN reply"))??;
        let parts = items(&reply).ok_or_else(|| protocol("SCAN reply is not an array"))?;
        let cursor = parts
            .first()
            .and_then(string_of)
            .ok_or_else(|| protocol("SCAN reply has no cursor"))?;
        let keys: Vec<Vec<u8>> = parts
            .get(1)
            .and_then(items)
            .map(|ks| ks.iter().filter_map(bytes_of).collect())
            .unwrap_or_default();

        let mut meta = Vec::with_capacity(keys.len() * 2);
        for k in &keys {
            meta.push(vec![b"TYPE".to_vec(), k.clone()]);
            meta.push(vec![b"PTTL".to_vec(), k.clone()]);
        }
        let (meta_res, d2) = self
            .pipeline_raw(
                &format!("{}#meta", req.request_id),
                &req.connection_id,
                req.db,
                &meta,
                None,
            )
            .await?;
        let mut it = meta_res.into_iter();
        let entries = keys
            .into_iter()
            .map(|k| {
                let t = it
                    .next()
                    .and_then(|r| r.ok())
                    .and_then(|v| string_of(&v))
                    .filter(|t| t != "none");
                let ttl = it.next().and_then(|r| r.ok()).and_then(|v| int_of(&v)).unwrap_or(-2);
                KeyEntry {
                    key: Blob::from_bytes(&k, MAX_KEY_BYTES),
                    key_type: t,
                    ttl_ms: ttl as f64,
                    node: None,
                }
            })
            .collect();
        Ok(ScanPage {
            complete: cursor == "0",
            cursor,
            keys: entries,
            duration_ms: d1 + d2,
            topology_changed: false,
        })
    }

    pub async fn load_key(&self, req: LoadRequest) -> EngineResult<KeyDetails> {
        let key = req
            .key
            .clone()
            .into_bytes()
            .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid key: {e}")))?;
        let limit = req.limit.clamp(1, MAX_PAGE) as i64;
        let max = (req.max_bytes.max(16)) as usize;
        let k = || key.clone();
        let rid = |s: &str| format!("{}#{s}", req.request_id);

        // Two attempts: if the type changes between the steps, read again.
        for _ in 0..2 {
            let head = vec![
                vec![b"TYPE".to_vec(), k()],
                vec![b"PTTL".to_vec(), k()],
                vec![b"OBJECT".to_vec(), b"ENCODING".to_vec(), k()],
                vec![b"MEMORY".to_vec(), b"USAGE".to_vec(), k()],
            ];
            let (h, d1) = self
                .pipeline_raw_routed(
                    &rid("head"),
                    &req.connection_id,
                    req.db,
                    &head,
                    None,
                    PipelineRoute::Slot(key_slot(&key)),
                )
                .await?;
            let mut h = h.into_iter();
            let key_type = h.next().unwrap()?.as_string_lossy();
            let ttl_ms = h.next().unwrap().ok().as_ref().and_then(int_of).unwrap_or(-2) as f64;
            let encoding = h.next().unwrap().ok().as_ref().and_then(string_of);
            let memory_bytes = h.next().unwrap().ok().as_ref().and_then(int_of).map(|m| m as f64);

            let blob = |b: &[u8]| Blob::from_bytes(b, max);
            let base = |len, value, d| KeyDetails {
                key: Blob::from_bytes(&key, MAX_KEY_BYTES),
                key_type: key_type.clone(),
                ttl_ms,
                len,
                encoding: encoding.clone(),
                memory_bytes,
                value,
                duration_ms: d1 + d,
            };
            if key_type == "none" {
                return Ok(base(None, KeyValue::Missing, 0.0));
            }
            let start: i64 = req.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
            let cursor = req.cursor.clone().unwrap_or_else(|| "0".into());
            let n = limit.to_string().into_bytes();
            let cmds: Vec<Vec<Vec<u8>>> = match key_type.as_str() {
                "string" => vec![
                    vec![b"STRLEN".to_vec(), k()],
                    vec![
                        b"GETRANGE".to_vec(),
                        k(),
                        b"0".to_vec(),
                        (max as i64 - 1).to_string().into_bytes(),
                    ],
                ],
                "hash" => vec![
                    vec![b"HLEN".to_vec(), k()],
                    vec![
                        b"HSCAN".to_vec(),
                        k(),
                        cursor.clone().into_bytes(),
                        b"COUNT".to_vec(),
                        n.clone(),
                    ],
                ],
                "list" => vec![
                    vec![b"LLEN".to_vec(), k()],
                    vec![
                        b"LRANGE".to_vec(),
                        k(),
                        start.to_string().into_bytes(),
                        (start + limit - 1).to_string().into_bytes(),
                    ],
                ],
                "set" => vec![
                    vec![b"SCARD".to_vec(), k()],
                    vec![
                        b"SSCAN".to_vec(),
                        k(),
                        cursor.clone().into_bytes(),
                        b"COUNT".to_vec(),
                        n.clone(),
                    ],
                ],
                "zset" => vec![
                    vec![b"ZCARD".to_vec(), k()],
                    vec![
                        b"ZRANGE".to_vec(),
                        k(),
                        start.to_string().into_bytes(),
                        (start + limit - 1).to_string().into_bytes(),
                        b"WITHSCORES".to_vec(),
                    ],
                ],
                "stream" => {
                    // Newest first; continue strictly before the last id seen.
                    let end = match &req.cursor {
                        Some(id) => format!("({id}").into_bytes(),
                        None => b"+".to_vec(),
                    };
                    vec![
                        vec![b"XLEN".to_vec(), k()],
                        vec![
                            b"XREVRANGE".to_vec(),
                            k(),
                            end,
                            b"-".to_vec(),
                            b"COUNT".to_vec(),
                            n.clone(),
                        ],
                    ]
                }
                other => {
                    return Ok(base(
                        None,
                        KeyValue::Other {
                            type_name: other.to_string(),
                        },
                        0.0,
                    ));
                }
            };
            let (r, d2) = self
                .pipeline_raw_routed(
                    &rid("body"),
                    &req.connection_id,
                    req.db,
                    &cmds,
                    None,
                    PipelineRoute::Slot(key_slot(&key)),
                )
                .await?;
            let mut r = r.into_iter();
            let len = r.next().unwrap();
            let body = r.next().unwrap();
            match (&len, &body) {
                (Err(e), _) | (_, Err(e)) if e.kind == ErrorKind::WrongType => continue, // type changed; retry
                _ => {}
            }
            let len = len?;
            let body = body?;
            let len_n = int_of(&len).map(|x| x as f64);
            let value = match key_type.as_str() {
                "string" => KeyValue::String {
                    value: {
                        let b = bytes_of(&body).unwrap_or_default();
                        let total = len_n.unwrap_or(b.len() as f64) as usize;
                        Blob {
                            truncated: b.len() < total,
                            len: total,
                            ..blob(&b)
                        }
                    },
                },
                "hash" | "set" => {
                    let parts = items(&body).ok_or_else(|| protocol("unexpected scan reply"))?;
                    let next = parts.first().and_then(string_of).filter(|c| c != "0");
                    let payload = parts.get(1).cloned().unwrap_or(Value::Nil);
                    if key_type == "hash" {
                        let entries = pairs(&payload)
                            .iter()
                            .filter_map(|(f, v)| Some((blob(&bytes_of(f)?), blob(&bytes_of(v)?))))
                            .collect();
                        KeyValue::Hash { entries, next }
                    } else {
                        let members = items(&payload)
                            .unwrap_or(&[])
                            .iter()
                            .filter_map(bytes_of)
                            .map(|b| blob(&b))
                            .collect();
                        KeyValue::Set { members, next }
                    }
                }
                "list" => {
                    let xs: Vec<Blob> = items(&body)
                        .unwrap_or(&[])
                        .iter()
                        .filter_map(bytes_of)
                        .map(|b| blob(&b))
                        .collect();
                    let end = start + xs.len() as i64;
                    let next = (len_n.is_some_and(|l| (end as f64) < l)).then(|| end.to_string());
                    KeyValue::List {
                        items: xs,
                        offset: start as f64,
                        next,
                    }
                }
                "zset" => {
                    let members: Vec<(Blob, String)> = pairs(&body)
                        .iter()
                        .filter_map(|(m, s)| Some((blob(&bytes_of(m)?), string_of(s)?)))
                        .collect();
                    let end = start + members.len() as i64;
                    let next = (len_n.is_some_and(|l| (end as f64) < l)).then(|| end.to_string());
                    KeyValue::Zset {
                        members,
                        offset: start as f64,
                        next,
                    }
                }
                "stream" => {
                    let entries: Vec<StreamEntry> = items(&body)
                        .unwrap_or(&[])
                        .iter()
                        .filter_map(|e| {
                            let e = items(e)?;
                            let id = string_of(e.first()?)?;
                            let fields = items(e.get(1)?)?
                                .chunks(2)
                                .filter(|c| c.len() == 2)
                                .filter_map(|c| Some((blob(&bytes_of(&c[0])?), blob(&bytes_of(&c[1])?))))
                                .collect();
                            Some(StreamEntry { id, fields })
                        })
                        .collect();
                    let next = (entries.len() as i64 == limit)
                        .then(|| entries.last().map(|e| e.id.clone()))
                        .flatten();
                    KeyValue::Stream { entries, next }
                }
                _ => unreachable!(),
            };
            return Ok(base(len_n, value, d2));
        }
        Err(EngineError::new(
            ErrorKind::WrongType,
            "the key changed type while it was being read; refresh to try again",
        ))
    }
}

/// Scan state per primary, serialized into the page cursor as JSON;
/// `DONE` marks a node whose cursor returned to 0.
type NodeCursors = std::collections::BTreeMap<String, String>;
const DONE: &str = "done";

impl Engine {
    async fn cluster_scan_page(
        &self,
        req: ScanRequest,
        con: redis::cluster_async::ClusterConnection,
    ) -> EngineResult<ScanPage> {
        let started = std::time::Instant::now();
        let primaries: Vec<String> = Engine::cluster_node_ids(&con, false)
            .await?
            .into_iter()
            .map(|(a, _)| a)
            .collect();
        let mut cursors: NodeCursors = if req.cursor == "0" || req.cursor.is_empty() {
            primaries.iter().map(|a| (a.clone(), "0".to_string())).collect()
        } else {
            serde_json::from_str(&req.cursor)
                .map_err(|_| EngineError::new(ErrorKind::InvalidInput, "invalid cluster scan cursor"))?
        };
        // Topology change: new primaries start from 0, vanished ones are dropped.
        let mut changed = false;
        for a in &primaries {
            if !cursors.contains_key(a) {
                cursors.insert(a.clone(), "0".into());
                changed = true;
            }
        }
        let before = cursors.len();
        cursors.retain(|a, _| primaries.contains(a));
        changed |= cursors.len() != before;

        let pattern = match req.pattern {
            Some(p) => p
                .into_bytes()
                .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid pattern: {e}")))?,
            None => vec![],
        };
        let active: Vec<String> = cursors
            .iter()
            .filter(|(_, c)| c.as_str() != DONE)
            .map(|(a, _)| a.clone())
            .collect();
        let per_node = (req.count.clamp(1, MAX_PAGE) as usize / active.len().max(1)).max(10);
        let mut found: Vec<(String, Vec<u8>)> = vec![];
        for addr in &active {
            let mut args = vec![b"SCAN".to_vec(), cursors[addr].clone().into_bytes()];
            if !pattern.is_empty() {
                args.push(b"MATCH".to_vec());
                args.push(pattern.clone());
            }
            args.push(b"COUNT".to_vec());
            args.push(per_node.to_string().into_bytes());
            if let Some(t) = req.type_filter.as_ref().filter(|t| !t.is_empty()) {
                args.push(b"TYPE".to_vec());
                args.push(t.clone().into_bytes());
            }
            let reply = Engine::cluster_scan_node(&con, addr, &args).await?;
            let parts = items(&reply).ok_or_else(|| protocol("SCAN reply is not an array"))?;
            let next = parts
                .first()
                .and_then(string_of)
                .ok_or_else(|| protocol("SCAN reply has no cursor"))?;
            for k in parts
                .get(1)
                .and_then(items)
                .map(|ks| ks.iter().filter_map(bytes_of).collect::<Vec<_>>())
                .unwrap_or_default()
            {
                found.push((addr.clone(), k));
            }
            cursors.insert(addr.clone(), if next == "0" { DONE.into() } else { next });
        }

        // Metadata: one pipeline per node, sent to the node that returned the keys.
        let mut keys = Vec::with_capacity(found.len());
        for addr in &active {
            let mine: Vec<&Vec<u8>> = found.iter().filter(|(a, _)| a == addr).map(|(_, k)| k).collect();
            if mine.is_empty() {
                continue;
            }
            let mut meta = Vec::with_capacity(mine.len() * 2);
            for k in &mine {
                meta.push(vec![b"TYPE".to_vec(), (*k).clone()]);
                meta.push(vec![b"PTTL".to_vec(), (*k).clone()]);
            }
            let (res, _) = self
                .pipeline_raw_routed(
                    &format!("{}#meta-{addr}", req.request_id),
                    &req.connection_id,
                    Some(0),
                    &meta,
                    None,
                    PipelineRoute::Address(addr.clone()),
                )
                .await?;
            let mut it = res.into_iter();
            for k in mine {
                let t = it
                    .next()
                    .and_then(|r| r.ok())
                    .and_then(|v| string_of(&v))
                    .filter(|t| t != "none");
                let ttl = it.next().and_then(|r| r.ok()).and_then(|v| int_of(&v)).unwrap_or(-2);
                keys.push(KeyEntry {
                    key: Blob::from_bytes(k, MAX_KEY_BYTES),
                    key_type: t,
                    ttl_ms: ttl as f64,
                    node: Some(addr.clone()),
                });
            }
        }
        let complete = cursors.values().all(|c| c == DONE);
        self.activity.record(
            &req.connection_id,
            0,
            &[vec![
                b"SCAN".to_vec(),
                b"(cluster)".to_vec(),
                format!("{} primaries", active.len()).into_bytes(),
            ]],
            started.elapsed().as_secs_f64() * 1000.0,
            None,
        );
        Ok(ScanPage {
            cursor: if complete {
                "0".into()
            } else {
                serde_json::to_string(&cursors).unwrap_or_default()
            },
            complete,
            keys,
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            topology_changed: changed,
        })
    }
}

trait LossyString {
    fn as_string_lossy(&self) -> String;
}

impl LossyString for Value {
    fn as_string_lossy(&self) -> String {
        string_of(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_handles_resp2_and_resp3_shapes() {
        let flat = Value::Array(vec![
            Value::BulkString(b"a".to_vec()),
            Value::BulkString(b"1".to_vec()),
            Value::BulkString(b"b".to_vec()),
            Value::BulkString(b"2".to_vec()),
        ]);
        assert_eq!(pairs(&flat).len(), 2);
        let nested = Value::Array(vec![
            Value::Array(vec![Value::BulkString(b"a".to_vec()), Value::Double(1.5)]),
            Value::Array(vec![Value::BulkString(b"b".to_vec()), Value::Double(f64::INFINITY)]),
        ]);
        let p = pairs(&nested);
        assert_eq!(string_of(&p[1].1).as_deref(), Some("inf"));
        let map = Value::Map(vec![(
            Value::BulkString(b"f".to_vec()),
            Value::BulkString(b"v".to_vec()),
        )]);
        assert_eq!(pairs(&map).len(), 1);
    }

    #[test]
    fn flat_list_of_two_element_strings_is_not_mistaken_for_nested() {
        // ["k1","v1"] flat must give one pair, not be treated as nested arrays.
        let flat = Value::Array(vec![
            Value::BulkString(b"k1".to_vec()),
            Value::BulkString(b"v1".to_vec()),
        ]);
        assert_eq!(pairs(&flat).len(), 1);
    }
}
