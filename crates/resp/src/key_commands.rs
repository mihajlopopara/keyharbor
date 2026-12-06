//! Redis translation of `KeyCommand`s. Edits of existing values are Lua
//! compare-and-set scripts, so a value changed by someone else since it was
//! loaded is reported (`changed`), not overwritten. All commands go through
//! the normal pipeline path: read-only mode, the Sentinel write guard and the
//! activity log apply as for any other write.

use std::time::Instant;

use redis::Value;

use crate::command::{CommandOutcome, Element, ElementRef, KeyCommand, KeyCommandResult};
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::manager::Engine;
use crate::pipe::{RespPipe, SessionPipe};
use crate::value::Arg;

/// ARGV: expected, new. Keeps the TTL.
const LUA_STRING_SET: &str =
    "if redis.call('GET', KEYS[1]) == ARGV[1] then redis.call('SET', KEYS[1], ARGV[2], 'KEEPTTL') return 1 end return 0";

/// ARGV: old field, expected value, new field, new value.
const LUA_HASH_SET: &str = "local cur = redis.call('HGET', KEYS[1], ARGV[1])
if cur ~= ARGV[2] then return 0 end
if ARGV[1] ~= ARGV[3] then
  if redis.call('HEXISTS', KEYS[1], ARGV[3]) == 1 then return -1 end
  redis.call('HDEL', KEYS[1], ARGV[1])
end
redis.call('HSET', KEYS[1], ARGV[3], ARGV[4]) return 1";

/// ARGV: index, expected, new.
const LUA_LIST_SET: &str = "if redis.call('LINDEX', KEYS[1], ARGV[1]) == ARGV[2] then redis.call('LSET', KEYS[1], ARGV[1], ARGV[3]) return 1 end return 0";

/// ARGV: index, expected, unique placeholder. Removes exactly that element.
const LUA_LIST_DEL: &str = "if redis.call('LINDEX', KEYS[1], ARGV[1]) == ARGV[2] then redis.call('LSET', KEYS[1], ARGV[1], ARGV[3]) redis.call('LREM', KEYS[1], 1, ARGV[3]) return 1 end return 0";

/// ARGV: old member, new member.
const LUA_SET_REPLACE: &str = "if redis.call('SISMEMBER', KEYS[1], ARGV[1]) == 0 then return 0 end
if redis.call('SISMEMBER', KEYS[1], ARGV[2]) == 1 and ARGV[1] ~= ARGV[2] then return -1 end
redis.call('SREM', KEYS[1], ARGV[1]) redis.call('SADD', KEYS[1], ARGV[2]) return 1";

/// ARGV: old member, new member, new score.
const LUA_ZSET_REPLACE: &str = "if redis.call('ZSCORE', KEYS[1], ARGV[1]) == false then return 0 end
if ARGV[1] ~= ARGV[2] then
  if redis.call('ZSCORE', KEYS[1], ARGV[2]) ~= false then return -1 end
  redis.call('ZREM', KEYS[1], ARGV[1])
end
redis.call('ZADD', KEYS[1], ARGV[3], ARGV[2]) return 1";

/// How the reply of the last command maps to an outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Read {
    /// Any non-error reply means applied.
    Done,
    /// 1 applied, 0 changed, -1 name taken (the scripts above).
    Cas,
    /// 1 applied, 0 changed (the key or element was already gone).
    Count,
    /// 1 applied, 0 name taken (RENAMENX).
    RenameNx,
    /// OK applied, nil key exists (SET NX).
    SetNx,
}

#[derive(Debug, PartialEq)]
struct Plan {
    cmds: Vec<Vec<Vec<u8>>>,
    read: Read,
}

fn bytes(a: &Arg) -> EngineResult<Vec<u8>> {
    a.clone()
        .into_bytes()
        .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid base64 argument: {e}")))
}

fn cmd(parts: &[&[u8]]) -> Vec<Vec<u8>> {
    parts.iter().map(|p| p.to_vec()).collect()
}

fn eval(script: &str, key: &[u8], argv: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut c = cmd(&[b"EVAL", script.as_bytes(), b"1", key]);
    c.extend(argv);
    c
}

fn whole(n: f64) -> Vec<u8> {
    format!("{}", n as i64).into_bytes()
}

/// The command that adds `e` to the collection at `key`.
fn add(key: &[u8], e: &Element) -> EngineResult<Vec<Vec<u8>>> {
    Ok(match e {
        Element::String { value } => cmd(&[b"SET", key, &bytes(value)?]),
        Element::HashField { field, value } => cmd(&[b"HSET", key, &bytes(field)?, &bytes(value)?]),
        Element::ListItem { value, head: false } => cmd(&[b"RPUSH", key, &bytes(value)?]),
        Element::ListItem { value, head: true } => cmd(&[b"LPUSH", key, &bytes(value)?]),
        Element::SetMember { member } => cmd(&[b"SADD", key, &bytes(member)?]),
        Element::ZsetMember { member, score } => cmd(&[b"ZADD", key, score.trim().as_bytes(), &bytes(member)?]),
        Element::StreamEntry { fields } => {
            let mut c = cmd(&[b"XADD", key, b"*"]);
            for (f, v) in fields {
                c.push(bytes(f)?);
                c.push(bytes(v)?);
            }
            c
        }
    })
}

/// Commands for everything except creating a non-string key (see `apply`).
fn plan(c: &KeyCommand) -> EngineResult<Plan> {
    let key = bytes(c.key())?;
    let k = key.as_slice();
    let one = |c: Vec<Vec<u8>>, read| Plan { cmds: vec![c], read };
    Ok(match c {
        KeyCommand::Create { first, ttl_s, .. } => {
            let Element::String { value } = first else {
                return Err(EngineError::new(
                    ErrorKind::Internal,
                    "only string keys are created in one step",
                ));
            };
            let mut c = cmd(&[b"SET", k, &bytes(value)?, b"NX"]);
            if let Some(s) = ttl_s {
                c.push(b"EX".to_vec());
                c.push(whole(*s));
            }
            one(c, Read::SetNx)
        }
        KeyCommand::Delete { .. } => one(cmd(&[b"UNLINK", k]), Read::Count),
        KeyCommand::Rename { to, overwrite, .. } => {
            let to = bytes(to)?;
            if *overwrite {
                one(cmd(&[b"RENAME", k, &to]), Read::Done)
            } else {
                one(cmd(&[b"RENAMENX", k, &to]), Read::RenameNx)
            }
        }
        KeyCommand::Expire { ttl_s, .. } => one(cmd(&[b"EXPIRE", k, &whole(*ttl_s)]), Read::Count),
        KeyCommand::Persist { .. } => one(cmd(&[b"PERSIST", k]), Read::Done),
        KeyCommand::ReplaceString { expected, value, .. } => one(
            eval(LUA_STRING_SET, k, vec![bytes(expected)?, bytes(value)?]),
            Read::Cas,
        ),
        KeyCommand::AddElement { element, .. } => one(add(k, element)?, Read::Done),
        KeyCommand::ReplaceElement { old, new, .. } => {
            let c = match (old, new) {
                (ElementRef::HashField { field, expected }, Element::HashField { field: nf, value }) => eval(
                    LUA_HASH_SET,
                    k,
                    vec![bytes(field)?, bytes(expected)?, bytes(nf)?, bytes(value)?],
                ),
                (ElementRef::ListItem { index, expected }, Element::ListItem { value, .. }) => {
                    eval(LUA_LIST_SET, k, vec![whole(*index), bytes(expected)?, bytes(value)?])
                }
                (ElementRef::SetMember { member }, Element::SetMember { member: nm }) => {
                    eval(LUA_SET_REPLACE, k, vec![bytes(member)?, bytes(nm)?])
                }
                (ElementRef::ZsetMember { member }, Element::ZsetMember { member: nm, score }) => eval(
                    LUA_ZSET_REPLACE,
                    k,
                    vec![bytes(member)?, bytes(nm)?, score.trim().as_bytes().to_vec()],
                ),
                _ => {
                    return Err(EngineError::new(
                        ErrorKind::InvalidInput,
                        "this element can't be replaced; remove it and add a new one",
                    ))
                }
            };
            one(c, Read::Cas)
        }
        KeyCommand::RemoveElement { element, .. } => match element {
            ElementRef::HashField { field, .. } => one(cmd(&[b"HDEL", k, &bytes(field)?]), Read::Count),
            ElementRef::SetMember { member } => one(cmd(&[b"SREM", k, &bytes(member)?]), Read::Count),
            ElementRef::ZsetMember { member } => one(cmd(&[b"ZREM", k, &bytes(member)?]), Read::Count),
            ElementRef::StreamEntry { id } => one(cmd(&[b"XDEL", k, id.trim().as_bytes()]), Read::Count),
            ElementRef::ListItem { index, expected } => {
                let placeholder = format!("__kh_del_{}", uuid::Uuid::new_v4()).into_bytes();
                one(
                    eval(LUA_LIST_DEL, k, vec![whole(*index), bytes(expected)?, placeholder]),
                    Read::Cas,
                )
            }
        },
    })
}

fn outcome(read: Read, v: &Value) -> EngineResult<CommandOutcome> {
    let unexpected = || EngineError::new(ErrorKind::Protocol, format!("unexpected reply {v:?} to a key command"));
    Ok(match (read, v) {
        (Read::Done, _) => CommandOutcome::Applied,
        (Read::Cas, Value::Int(1)) | (Read::Count, Value::Int(1..)) | (Read::RenameNx, Value::Int(1)) => {
            CommandOutcome::Applied
        }
        (Read::Cas | Read::Count, Value::Int(0)) => CommandOutcome::Changed,
        (Read::Cas, Value::Int(-1)) | (Read::RenameNx, Value::Int(0)) => CommandOutcome::NameTaken,
        (Read::SetNx, Value::Okay) => CommandOutcome::Applied,
        (Read::SetNx, Value::SimpleString(s)) if s == "OK" => CommandOutcome::Applied,
        // Transports that return every string as bulk (Upstash's base64 mode).
        (Read::SetNx, Value::BulkString(b)) if b == b"OK" => CommandOutcome::Applied,
        (Read::SetNx, Value::Nil) => CommandOutcome::KeyExists,
        _ => return Err(unexpected()),
    })
}

impl Engine {
    /// Applies one key command on `connection_id`. Cancelled with
    /// `cancel(request_id)`.
    pub async fn apply_key_command(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        command: KeyCommand,
    ) -> EngineResult<KeyCommandResult> {
        let pipe = SessionPipe {
            engine: self,
            connection_id,
        };
        apply_on(&pipe, request_id, db, command).await
    }
}

/// Applies one key command through any RESP pipe.
pub async fn apply_on(
    pipe: &dyn RespPipe,
    request_id: &str,
    db: Option<u32>,
    command: KeyCommand,
) -> EngineResult<KeyCommandResult> {
    command.validate()?;
    let started = Instant::now();
    let outcome = match &command {
        KeyCommand::Create { key, first, ttl_s } if !matches!(first, Element::String { .. }) => {
            // Two steps, as without Lua there is no atomic "create unless
            // it exists" for collections: a key created in between is
            // extended, not replaced.
            let k = bytes(key)?;
            let exists = run_all(pipe, &format!("{request_id}#0"), db, vec![cmd(&[b"EXISTS", &k])]).await?;
            if matches!(exists.first(), Some(Value::Int(1..))) {
                CommandOutcome::KeyExists
            } else {
                let mut cmds = vec![add(&k, first)?];
                if let Some(s) = ttl_s {
                    cmds.push(cmd(&[b"EXPIRE", &k, &whole(*s)]));
                }
                run_all(pipe, &format!("{request_id}#1"), db, cmds).await?;
                CommandOutcome::Applied
            }
        }
        _ => {
            let p = plan(&command)?;
            let replies = run_all(pipe, request_id, db, p.cmds).await?;
            let last = replies
                .last()
                .ok_or_else(|| EngineError::new(ErrorKind::Internal, "no reply"))?;
            outcome(p.read, last)?
        }
    };
    Ok(KeyCommandResult {
        outcome,
        duration_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

/// Runs `cmds` in order and returns their replies, or the first error.
async fn run_all(
    pipe: &dyn RespPipe,
    request_id: &str,
    db: Option<u32>,
    cmds: Vec<Vec<Vec<u8>>>,
) -> EngineResult<Vec<Value>> {
    let (replies, _) = pipe.send(request_id, db, &cmds, None).await?;
    replies.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Arg {
        Arg::Text { text: s.into() }
    }

    fn texts(c: &[Vec<u8>]) -> Vec<String> {
        c.iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect()
    }

    #[test]
    fn plans_use_the_expected_redis_commands() {
        let p = plan(&KeyCommand::Expire {
            key: t("k"),
            ttl_s: 60.0,
        })
        .unwrap();
        assert_eq!(texts(&p.cmds[0]), ["EXPIRE", "k", "60"]);
        let p = plan(&KeyCommand::Rename {
            key: t("a"),
            to: t("b"),
            overwrite: false,
        })
        .unwrap();
        assert_eq!(
            (texts(&p.cmds[0]), p.read),
            (vec!["RENAMENX".into(), "a".into(), "b".into()], Read::RenameNx)
        );
        let p = plan(&KeyCommand::Create {
            key: t("s"),
            first: Element::String { value: t("v") },
            ttl_s: Some(5.0),
        })
        .unwrap();
        assert_eq!(texts(&p.cmds[0]), ["SET", "s", "v", "NX", "EX", "5"]);
        let p = plan(&KeyCommand::AddElement {
            key: t("x"),
            element: Element::StreamEntry {
                fields: vec![(t("f"), t("v"))],
            },
        })
        .unwrap();
        assert_eq!(texts(&p.cmds[0]), ["XADD", "x", "*", "f", "v"]);
        let p = plan(&KeyCommand::ReplaceElement {
            key: t("z"),
            old: ElementRef::ZsetMember { member: t("a") },
            new: Element::ZsetMember {
                member: t("b"),
                score: " 2.5 ".into(),
            },
        })
        .unwrap();
        let c = texts(&p.cmds[0]);
        assert_eq!(
            (c[0].as_str(), &c[3..]),
            ("EVAL", &["z".to_string(), "a".into(), "b".into(), "2.5".into()][..])
        );
    }

    #[test]
    fn replies_map_to_outcomes() {
        assert_eq!(outcome(Read::Cas, &Value::Int(0)).unwrap(), CommandOutcome::Changed);
        assert_eq!(outcome(Read::Cas, &Value::Int(-1)).unwrap(), CommandOutcome::NameTaken);
        assert_eq!(
            outcome(Read::RenameNx, &Value::Int(0)).unwrap(),
            CommandOutcome::NameTaken
        );
        assert_eq!(outcome(Read::SetNx, &Value::Nil).unwrap(), CommandOutcome::KeyExists);
        assert_eq!(outcome(Read::Count, &Value::Int(2)).unwrap(), CommandOutcome::Applied);
        assert!(outcome(Read::Cas, &Value::Int(7)).is_err());
    }
}
