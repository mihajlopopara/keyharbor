//! Local fallback command classification.
//!
//! The authoritative source is the connected server (`COMMAND INFO` / `COMMAND DOCS`,
//! wired in Phase 3). This table exists so that safety decisions — read-only mode,
//! session isolation, blocking detection — never depend on introspection being
//! permitted. Anything not listed here is `Unknown` and is treated as unsafe.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Risk {
    /// Verified read-only data access.
    Read,
    /// Mutates data.
    Write,
    /// Server administration / configuration / topology.
    Admin,
    /// Not in the verified table; must not pass read-only mode.
    Unknown,
}

/// How a command interacts with connection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SessionKind {
    /// Safe on a shared multiplexed connection.
    Shared,
    /// Blocks the connection; needs a dedicated connection that is dropped on cancel.
    Blocking,
    /// Changes connection state (SELECT, MULTI, WATCH, HELLO, CLIENT TRACKING...).
    Stateful,
    /// Switches the connection into a push mode (SUBSCRIBE, MONITOR).
    Subscription,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Classification {
    pub risk: Risk,
    pub session: SessionKind,
}

const READ: &[&str] = &[
    "GET",
    "GETRANGE",
    "SUBSTR",
    "MGET",
    "STRLEN",
    "LCS",
    "EXISTS",
    "TYPE",
    "TTL",
    "PTTL",
    "EXPIRETIME",
    "PEXPIRETIME",
    "DBSIZE",
    "SCAN",
    "RANDOMKEY",
    "KEYS",
    "DUMP",
    "TOUCH",
    "HGET",
    "HMGET",
    "HGETALL",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HSTRLEN",
    "HEXISTS",
    "HSCAN",
    "HRANDFIELD",
    "HTTL",
    "HPTTL",
    "HEXPIRETIME",
    "HPEXPIRETIME",
    "LRANGE",
    "LINDEX",
    "LLEN",
    "LPOS",
    "SMEMBERS",
    "SISMEMBER",
    "SMISMEMBER",
    "SCARD",
    "SSCAN",
    "SRANDMEMBER",
    "SINTER",
    "SUNION",
    "SDIFF",
    "SINTERCARD",
    "ZRANGE",
    "ZRANGEBYSCORE",
    "ZREVRANGEBYSCORE",
    "ZRANGEBYLEX",
    "ZREVRANGEBYLEX",
    "ZREVRANGE",
    "ZRANK",
    "ZREVRANK",
    "ZSCORE",
    "ZMSCORE",
    "ZCARD",
    "ZCOUNT",
    "ZLEXCOUNT",
    "ZSCAN",
    "ZRANDMEMBER",
    "ZINTER",
    "ZUNION",
    "ZDIFF",
    "ZINTERCARD",
    "GETBIT",
    "BITCOUNT",
    "BITPOS",
    "BITFIELD_RO",
    "PFCOUNT",
    "GEOPOS",
    "GEODIST",
    "GEOHASH",
    "GEOSEARCH",
    "GEORADIUS_RO",
    "GEORADIUSBYMEMBER_RO",
    "XRANGE",
    "XREVRANGE",
    "XLEN",
    "XINFO",
    "XPENDING",
    "EVAL_RO",
    "EVALSHA_RO",
    "FCALL_RO",
    "PING",
    "ECHO",
    "TIME",
    "INFO",
    "ROLE",
    "LASTSAVE",
    "LOLWUT",
    "COMMAND",
    "MEMORY",
    "OBJECT",
    "SLOWLOG",
    "LATENCY",
    "PUBSUB",
];

/// Subcommands that make an otherwise-read container command mutate state.
const READ_CONTAINER_WRITE_SUBS: &[(&str, &str)] = &[("SLOWLOG", "RESET"), ("LATENCY", "RESET"), ("MEMORY", "PURGE")];

const WRITE: &[&str] = &[
    "SET",
    "SETNX",
    "SETEX",
    "PSETEX",
    "MSET",
    "MSETNX",
    "GETSET",
    "GETDEL",
    "GETEX",
    "APPEND",
    "SETRANGE",
    "INCR",
    "INCRBY",
    "INCRBYFLOAT",
    "DECR",
    "DECRBY",
    "DEL",
    "UNLINK",
    "RENAME",
    "RENAMENX",
    "COPY",
    "MOVE",
    "EXPIRE",
    "PEXPIRE",
    "EXPIREAT",
    "PEXPIREAT",
    "PERSIST",
    "RESTORE",
    "HSET",
    "HSETNX",
    "HMSET",
    "HDEL",
    "HINCRBY",
    "HINCRBYFLOAT",
    "HEXPIRE",
    "HPEXPIRE",
    "HEXPIREAT",
    "HPEXPIREAT",
    "HPERSIST",
    "HGETDEL",
    "HGETEX",
    "HSETEX",
    "LPUSH",
    "RPUSH",
    "LPUSHX",
    "RPUSHX",
    "LPOP",
    "RPOP",
    "LSET",
    "LINSERT",
    "LREM",
    "LTRIM",
    "LMOVE",
    "RPOPLPUSH",
    "LMPOP",
    "SADD",
    "SREM",
    "SPOP",
    "SMOVE",
    "SINTERSTORE",
    "SUNIONSTORE",
    "SDIFFSTORE",
    "ZADD",
    "ZREM",
    "ZINCRBY",
    "ZPOPMIN",
    "ZPOPMAX",
    "ZMPOP",
    "ZREMRANGEBYRANK",
    "ZREMRANGEBYSCORE",
    "ZREMRANGEBYLEX",
    "ZRANGESTORE",
    "ZINTERSTORE",
    "ZUNIONSTORE",
    "ZDIFFSTORE",
    "SETBIT",
    "BITOP",
    "BITFIELD",
    "PFADD",
    "PFMERGE",
    "GEOADD",
    "GEOSEARCHSTORE",
    "GEORADIUS",
    "GEORADIUSBYMEMBER",
    "XADD",
    "XDEL",
    "XTRIM",
    "XGROUP",
    "XACK",
    "XCLAIM",
    "XAUTOCLAIM",
    "XSETID",
    "XREADGROUP",
    "EVAL",
    "EVALSHA",
    "FCALL",
    "SCRIPT",
    "FUNCTION",
    "PUBLISH",
    "SPUBLISH",
    "FLUSHDB",
    "FLUSHALL",
    "SORT",
    "SORT_RO",
];

const ADMIN: &[&str] = &[
    "CONFIG",
    "ACL",
    "CLIENT",
    "CLUSTER",
    "BGSAVE",
    "SAVE",
    "BGREWRITEAOF",
    "SHUTDOWN",
    "REPLICAOF",
    "SLAVEOF",
    "FAILOVER",
    "DEBUG",
    "MODULE",
    "SWAPDB",
    "SENTINEL",
    "SYNC",
    "PSYNC",
    "REPLCONF",
    "WAIT",
    "WAITAOF",
    "READONLY",
    "READWRITE",
];

const BLOCKING: &[&str] = &[
    "BLPOP",
    "BRPOP",
    "BRPOPLPUSH",
    "BLMOVE",
    "BLMPOP",
    "BZPOPMIN",
    "BZPOPMAX",
    "BZMPOP",
    "WAIT",
    "WAITAOF",
];

const STATEFUL: &[&str] = &[
    "SELECT",
    "MULTI",
    "EXEC",
    "DISCARD",
    "WATCH",
    "UNWATCH",
    "HELLO",
    "AUTH",
    "RESET",
    "QUIT",
    "READONLY",
    "READWRITE",
    "ASKING",
];

const SUBSCRIPTION: &[&str] = &[
    "SUBSCRIBE",
    "PSUBSCRIBE",
    "SSUBSCRIBE",
    "UNSUBSCRIBE",
    "PUNSUBSCRIBE",
    "SUNSUBSCRIBE",
    "MONITOR",
];

fn upper(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_ascii_uppercase()
}

fn has_arg(args: &[Vec<u8>], word: &str) -> bool {
    args.iter().skip(1).any(|a| a.eq_ignore_ascii_case(word.as_bytes()))
}

pub fn classify(args: &[Vec<u8>]) -> Classification {
    let Some(first) = args.first() else {
        return Classification {
            risk: Risk::Unknown,
            session: SessionKind::Shared,
        };
    };
    let name = upper(first);
    let sub = args.get(1).map(|s| upper(s)).unwrap_or_default();
    let n = name.as_str();

    let mut risk = if READ.contains(&n) {
        Risk::Read
    } else if WRITE.contains(&n) {
        Risk::Write
    } else if ADMIN.contains(&n) {
        Risk::Admin
    } else if STATEFUL.contains(&n) || SUBSCRIPTION.contains(&n) {
        // Session commands are not data mutations, but are admin-ish for MONITOR.
        if n == "MONITOR" {
            Risk::Admin
        } else {
            Risk::Read
        }
    } else {
        Risk::Unknown
    };
    if READ_CONTAINER_WRITE_SUBS.iter().any(|(c, s)| *c == n && *s == sub) {
        risk = Risk::Admin;
    }
    // CLIENT LIST / CLIENT INFO / CONFIG GET / ACL WHOAMI are reads.
    if matches!(
        (n, sub.as_str()),
        ("CLIENT", "LIST" | "INFO" | "GETNAME" | "ID")
            | ("CONFIG", "GET")
            | ("ACL", "WHOAMI" | "CAT" | "LIST" | "USERS" | "GETUSER" | "LOG")
            | (
                "CLUSTER",
                "INFO" | "NODES" | "SHARDS" | "SLOTS" | "KEYSLOT" | "MYID" | "COUNTKEYSINSLOT"
            )
    ) {
        risk = Risk::Read;
    }
    // SORT ... STORE writes; plain SORT is read.
    if n == "SORT" && !has_arg(args, "STORE") {
        risk = Risk::Read;
    }
    if n == "SORT_RO" {
        risk = Risk::Read;
    }

    let blocking_stream = matches!(n, "XREAD" | "XREADGROUP") && has_arg(args, "BLOCK");
    if n == "XREAD" {
        risk = Risk::Read;
    }

    let session = if SUBSCRIPTION.contains(&n) {
        SessionKind::Subscription
    } else if STATEFUL.contains(&n)
        || (n == "CLIENT"
            && matches!(
                sub.as_str(),
                "TRACKING" | "SETNAME" | "REPLY" | "NO-EVICT" | "NO-TOUCH" | "CACHING"
            ))
    {
        SessionKind::Stateful
    } else if BLOCKING.contains(&n) || blocking_stream {
        SessionKind::Blocking
    } else {
        SessionKind::Shared
    };
    Classification { risk, session }
}

/// Every command name the local table knows (sorted, unique). The server
/// catalog marks the ones a server lacks as `unsupported`.
pub fn known_commands() -> impl Iterator<Item = &'static str> {
    let mut all: Vec<&'static str> = READ
        .iter()
        .chain(WRITE)
        .chain(ADMIN)
        .chain(BLOCKING)
        .chain(STATEFUL)
        .chain(SUBSCRIPTION)
        .chain(["XREAD"].iter())
        .copied()
        .collect();
    all.sort_unstable();
    all.dedup();
    all.into_iter()
}

/// Read-only mode gate. Only verified reads pass; unknown commands are rejected.
pub fn allowed_in_read_only(args: &[Vec<u8>]) -> bool {
    classify(args).risk == Risk::Read
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<Vec<u8>> {
        s.split(' ').map(|p| p.as_bytes().to_vec()).collect()
    }

    #[test]
    fn read_only_gate() {
        assert!(allowed_in_read_only(&a("get k")));
        assert!(allowed_in_read_only(&a("CONFIG GET maxmemory")));
        assert!(!allowed_in_read_only(&a("CONFIG SET maxmemory 1")));
        assert!(!allowed_in_read_only(&a("SET k v")));
        assert!(!allowed_in_read_only(&a("FLUSHALL")));
        assert!(!allowed_in_read_only(&a("SLOWLOG RESET")));
        assert!(!allowed_in_read_only(&a("SORT k STORE dst")));
        assert!(allowed_in_read_only(&a("SORT k LIMIT 0 1")));
        assert!(!allowed_in_read_only(&a("EVAL x 0")));
        assert!(allowed_in_read_only(&a("EVAL_RO x 0")));
        assert!(
            !allowed_in_read_only(&a("MYMODULE.DOSOMETHING x")),
            "unknown must be rejected"
        );
        assert!(!allowed_in_read_only(&a("MONITOR")));
        assert!(!allowed_in_read_only(&a("XREADGROUP GROUP g c STREAMS s >")));
        assert!(!allowed_in_read_only(&[]));
    }

    #[test]
    fn session_kinds() {
        assert_eq!(classify(&a("BLPOP q 0")).session, SessionKind::Blocking);
        assert_eq!(classify(&a("XREAD BLOCK 0 STREAMS s $")).session, SessionKind::Blocking);
        assert_eq!(classify(&a("XREAD COUNT 1 STREAMS s 0")).session, SessionKind::Shared);
        assert_eq!(classify(&a("select 2")).session, SessionKind::Stateful);
        assert_eq!(classify(&a("CLIENT TRACKING on")).session, SessionKind::Stateful);
        assert_eq!(classify(&a("MULTI")).session, SessionKind::Stateful);
        assert_eq!(classify(&a("SUBSCRIBE ch")).session, SessionKind::Subscription);
        assert_eq!(classify(&a("GET k")).session, SessionKind::Shared);
    }
}
