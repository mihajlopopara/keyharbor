//! Server command catalog: what the connected server offers and what this
//! user may run.
//!
//! Sources, in order of authority:
//! - `COMMAND` (arity, flags, ACL categories, key positions/specs, tips,
//!   subcommands) — Redis 2.8.13+, subcommands since 7.0.
//! - `COMMAND DOCS` (summary, since, group, complexity, arguments, history,
//!   deprecation) — Redis 7.0+.
//! - `ACL WHOAMI` + `ACL GETUSER` (the user's own command rules, evaluated
//!   against the categories above) — Redis 6.0+; often denied to restricted
//!   users, in which case permissions stay unknown until the server refuses a
//!   command (`NOPERM … run the 'x' command`), which marks it forbidden.
//! - The local fallback table (`catalog.rs`) for names the server lacks
//!   (`unsupported`) or when `COMMAND` itself is refused.
//!
//! Status per command: `supported` (on the server, ACL allows), `forbidden`
//! (on the server, ACL denies), `unsupported` (not on this server),
//! `unknown` (could not be determined).

use std::collections::{HashMap, HashSet};

use redis::Value;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::catalog::{self, Classification, Risk};
use crate::error::{EngineError, EngineResult, ErrorKind};

// ------------------------------------------------------------------ types

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CommandStatus {
    Supported,
    Unsupported,
    Forbidden,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SpecSource {
    /// Reported by the connected server.
    #[default]
    Server,
    /// Known to KeyHarbor's local table only.
    Local,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct ArgDoc {
    pub name: String,
    /// `string`, `integer`, `double`, `key`, `pattern`, `unix-time`,
    /// `pure-token`, `oneof`, `block`.
    pub kind: String,
    pub display: Option<String>,
    pub token: Option<String>,
    pub optional: bool,
    pub multiple: bool,
    pub multiple_token: bool,
    pub since: Option<String>,
    pub deprecated_since: Option<String>,
    pub summary: Option<String>,
    pub key_spec_index: Option<i32>,
    pub arguments: Vec<ArgDoc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryEntry {
    pub version: String,
    pub change: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct CommandDoc {
    pub summary: Option<String>,
    pub since: Option<String>,
    pub group: Option<String>,
    pub complexity: Option<String>,
    pub module: Option<String>,
    pub doc_flags: Vec<String>,
    pub deprecated_since: Option<String>,
    pub replaced_by: Option<String>,
    pub history: Vec<HistoryEntry>,
    pub arguments: Vec<ArgDoc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct KeySpec {
    pub flags: Vec<String>,
    /// e.g. `index 1`, `keyword STREAMS (from 1)`.
    pub begin_search: String,
    /// e.g. `range: last 0, step 1`, `keynum: count at +0, first +1, step 1`.
    pub find_keys: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct CommandSpec {
    /// Server name, lowercase, `parent|sub` for subcommands (ACL notation).
    pub id: String,
    /// Display name: `GET`, `CONFIG SET`, `JSON.GET`.
    pub name: String,
    pub arity: i32,
    pub flags: Vec<String>,
    pub acl_categories: Vec<String>,
    pub first_key: i32,
    pub last_key: i32,
    pub key_step: i32,
    pub key_specs: Vec<KeySpec>,
    pub tips: Vec<String>,
    pub doc: Option<CommandDoc>,
    /// Rendered from the docs, e.g. `SET key value [NX | XX] [GET] …`.
    pub syntax: Option<String>,
    pub source: SpecSource,
    #[serde(default)]
    pub status: CommandStatus,
    /// KeyHarbor's own classification (read-only gate, session handling).
    pub classification: Classification,
    pub subcommands: Vec<CommandSpec>,
}

/// What the server reported; this part is cached per server identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerCommands {
    pub commands: Vec<CommandSpec>,
    pub docs_available: bool,
    pub warnings: Vec<String>,
    pub fetched_at_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CatalogOrigin {
    /// Fetched from the server just now.
    Server,
    /// Server data from the local cache (same profile, server and version).
    Cache,
    /// `COMMAND` unavailable: names from KeyHarbor's local table only.
    Local,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct CommandCatalog {
    pub origin: CatalogOrigin,
    /// When the server data was fetched (Unix ms); 0 for `local`.
    pub fetched_at_ms: f64,
    pub server_version: Option<String>,
    /// `COMMAND DOCS` answered (Redis 7+): summaries and syntax are available.
    pub docs_available: bool,
    /// User whose ACL rules were evaluated, when they could be read.
    pub acl_user: Option<String>,
    /// Why permissions are not (fully) known, when they aren't.
    pub permission_note: Option<String>,
    pub warnings: Vec<String>,
    /// Top-level commands, sorted by name; subcommands are nested.
    pub commands: Vec<CommandSpec>,
}

// ------------------------------------------------------------------ value helpers

fn text(v: &Value) -> Option<String> {
    match v {
        Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::SimpleString(s) => Some(s.clone()),
        Value::VerbatimString { text, .. } => Some(text.clone()),
        Value::Okay => Some("OK".into()),
        Value::Int(i) => Some(i.to_string()),
        _ => None,
    }
}

fn int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        other => text(other)?.trim().parse().ok(),
    }
}

fn items(v: &Value) -> &[Value] {
    match v {
        Value::Array(xs) | Value::Set(xs) => xs,
        _ => &[],
    }
}

fn strings(v: &Value) -> Vec<String> {
    items(v).iter().filter_map(text).collect()
}

/// Key/value pairs from a RESP3 map or a RESP2 flat `[k, v, k, v…]` array.
fn pairs(v: &Value) -> Vec<(String, &Value)> {
    match v {
        Value::Map(kv) => kv.iter().filter_map(|(k, v)| Some((text(k)?, v))).collect(),
        Value::Array(xs) if xs.len() % 2 == 0 => xs.chunks(2).filter_map(|c| Some((text(&c[0])?, &c[1]))).collect(),
        _ => vec![],
    }
}

fn field<'a>(p: &'a [(String, &'a Value)], key: &str) -> Option<&'a Value> {
    p.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
}

fn field_text(p: &[(String, &Value)], key: &str) -> Option<String> {
    field(p, key).and_then(text).filter(|s| !s.is_empty())
}

/// `config|get` → `CONFIG GET`; `json.get` → `JSON.GET`.
pub fn display_name(id: &str) -> String {
    id.replace('|', " ").to_ascii_uppercase()
}

// ------------------------------------------------------------------ COMMAND

/// By name, internal (`_…`) commands last.
fn order(a: &CommandSpec, b: &CommandSpec) -> std::cmp::Ordering {
    (a.id.starts_with('_'), &a.id).cmp(&(b.id.starts_with('_'), &b.id))
}

/// Parses one `COMMAND` / `COMMAND INFO` entry.
pub fn parse_command_entry(v: &Value) -> Option<CommandSpec> {
    let f = items(v);
    let id = text(f.first()?)?.to_ascii_lowercase();
    let name = display_name(&id);
    let args: Vec<Vec<u8>> = name.split(' ').map(|s| s.as_bytes().to_vec()).collect();
    Some(CommandSpec {
        arity: f.get(1).and_then(int).unwrap_or(0) as i32,
        flags: f.get(2).map(strings).unwrap_or_default(),
        first_key: f.get(3).and_then(int).unwrap_or(0) as i32,
        last_key: f.get(4).and_then(int).unwrap_or(0) as i32,
        key_step: f.get(5).and_then(int).unwrap_or(0) as i32,
        acl_categories: f.get(6).map(strings).unwrap_or_default(),
        tips: f.get(7).map(strings).unwrap_or_default(),
        key_specs: f
            .get(8)
            .map(|v| items(v).iter().map(parse_key_spec).collect())
            .unwrap_or_default(),
        subcommands: f
            .get(9)
            .map(|v| {
                let mut subs: Vec<CommandSpec> = items(v).iter().filter_map(parse_command_entry).collect();
                subs.sort_by(order);
                subs
            })
            .unwrap_or_default(),
        doc: None,
        syntax: None,
        source: SpecSource::Server,
        status: CommandStatus::Unknown,
        classification: catalog::classify(&args),
        id,
        name,
    })
}

fn parse_key_spec(v: &Value) -> KeySpec {
    let p = pairs(v);
    let describe = |key: &str| -> String {
        let Some(part) = field(&p, key) else {
            return String::new();
        };
        let pp = pairs(part);
        let kind = field_text(&pp, "type").unwrap_or_else(|| "unknown".into());
        let spec = field(&pp, "spec").map(pairs).unwrap_or_default();
        let n = |k: &str| {
            field(&spec, k)
                .and_then(int)
                .map(|i| i.to_string())
                .unwrap_or_else(|| "?".into())
        };
        match kind.as_str() {
            "index" => format!("index {}", n("index")),
            "keyword" => format!(
                "keyword {} (from {})",
                field_text(&spec, "keyword").unwrap_or_default(),
                n("startfrom")
            ),
            "range" => format!(
                "range: last {}, step {}, limit {}",
                n("lastkey"),
                n("keystep"),
                n("limit")
            ),
            "keynum" => format!(
                "keynum: count at +{}, first +{}, step {}",
                n("keynumidx"),
                n("firstkey"),
                n("keystep")
            ),
            other => other.to_string(),
        }
    };
    KeySpec {
        flags: field(&p, "flags").map(strings).unwrap_or_default(),
        begin_search: describe("begin_search"),
        find_keys: describe("find_keys"),
        notes: field_text(&p, "notes"),
    }
}

/// Parses a full `COMMAND` reply, sorted by name.
pub fn parse_command_reply(v: &Value) -> Vec<CommandSpec> {
    let mut out: Vec<CommandSpec> = items(v).iter().filter_map(parse_command_entry).collect();
    out.sort_by(order);
    out
}

// ------------------------------------------------------------------ COMMAND DOCS

fn parse_arg(v: &Value) -> ArgDoc {
    let p = pairs(v);
    let flags = field(&p, "flags").map(strings).unwrap_or_default();
    // 7.0 used `value` for the display string; 7.2+ uses `display_text`.
    let display = field_text(&p, "display_text").or_else(|| field(&p, "value").and_then(text));
    ArgDoc {
        name: field_text(&p, "name").unwrap_or_default(),
        kind: field_text(&p, "type").unwrap_or_else(|| "string".into()),
        display,
        token: field_text(&p, "token"),
        optional: flags.iter().any(|f| f == "optional"),
        multiple: flags.iter().any(|f| f == "multiple"),
        multiple_token: flags.iter().any(|f| f == "multiple_token"),
        since: field_text(&p, "since"),
        deprecated_since: field_text(&p, "deprecated_since"),
        summary: field_text(&p, "summary"),
        key_spec_index: field(&p, "key_spec_index").and_then(int).map(|i| i as i32),
        arguments: field(&p, "arguments")
            .map(|a| items(a).iter().map(parse_arg).collect())
            .unwrap_or_default(),
    }
}

/// `name → (doc, subcommand docs)` from a `COMMAND DOCS` reply.
pub type DocMap = HashMap<String, CommandDoc>;

pub fn parse_docs_reply(v: &Value) -> DocMap {
    let mut out = HashMap::new();
    collect_docs(v, &mut out);
    out
}

fn collect_docs(v: &Value, out: &mut DocMap) {
    for (name, d) in pairs(v) {
        let p = pairs(d);
        let history = field(&p, "history")
            .map(|h| {
                items(h)
                    .iter()
                    .filter_map(|e| {
                        let e = items(e);
                        Some(HistoryEntry {
                            version: text(e.first()?)?,
                            change: text(e.get(1)?)?,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let doc = CommandDoc {
            summary: field_text(&p, "summary"),
            since: field_text(&p, "since"),
            group: field_text(&p, "group"),
            complexity: field_text(&p, "complexity"),
            module: field_text(&p, "module"),
            doc_flags: field(&p, "doc_flags").map(strings).unwrap_or_default(),
            deprecated_since: field_text(&p, "deprecated_since"),
            replaced_by: field_text(&p, "replaced_by"),
            history,
            arguments: field(&p, "arguments")
                .map(|a| items(a).iter().map(parse_arg).collect())
                .unwrap_or_default(),
        };
        if let Some(subs) = field(&p, "subcommands") {
            collect_docs(subs, out);
        }
        out.insert(name.to_ascii_lowercase(), doc);
    }
}

// ------------------------------------------------------------------ syntax

fn render_arg(a: &ArgDoc) -> String {
    let core = match a.kind.as_str() {
        "pure-token" => a.token.clone().unwrap_or_else(|| a.name.to_ascii_uppercase()),
        "oneof" => {
            let alts = a.arguments.iter().map(render_arg).collect::<Vec<_>>().join(" | ");
            if a.optional {
                alts
            } else {
                format!("<{alts}>")
            }
        }
        "block" => a.arguments.iter().map(render_arg).collect::<Vec<_>>().join(" "),
        _ => a.display.clone().unwrap_or_else(|| a.name.clone()),
    };
    let with_token = match (&a.token, a.kind.as_str()) {
        (Some(t), k) if k != "pure-token" => format!("{t} {core}"),
        _ => core.clone(),
    };
    let s = if a.multiple {
        let rep = if a.multiple_token { &with_token } else { &core };
        format!("{with_token} [{rep} ...]")
    } else {
        with_token
    };
    if a.optional {
        format!("[{s}]")
    } else {
        s
    }
}

/// One-line syntax in the style of the Redis docs.
pub fn render_syntax(name: &str, args: &[ArgDoc]) -> String {
    std::iter::once(name.to_string())
        .chain(args.iter().map(render_arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Attaches docs and syntax to the specs (recursively for subcommands).
pub fn attach_docs(specs: &mut [CommandSpec], docs: &DocMap) {
    for s in specs {
        if let Some(d) = docs.get(&s.id) {
            s.syntax = Some(render_syntax(&s.name, &d.arguments));
            s.doc = Some(d.clone());
        }
        attach_docs(&mut s.subcommands, docs);
    }
}

// ------------------------------------------------------------------ ACL

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Perm {
    Allow,
    Deny,
    /// A first-argument rule (`+select|0`) or missing subcommand data.
    Partial,
}

/// Evaluates one canonical ACL command-rule string (as `ACL GETUSER` prints
/// it) for a command `id` (`get`, `config|set`). `categories` are the
/// command's own plus, for a subcommand, its parent's: Redis applies a
/// category rule to every matching command *and all its subcommands*.
/// Key and channel permissions are not part of this.
pub fn evaluate_rules(rules: &str, id: &str, categories: &[String]) -> Perm {
    let (parent, is_sub) = match id.split_once('|') {
        Some((p, _)) => (p, true),
        None => (id, false),
    };
    let mut allow = false;
    let mut partial = false;
    for tok in rules.split_whitespace() {
        let (sign, body) = match tok {
            "allcommands" => (true, "@all"),
            "nocommands" => (false, "@all"),
            t if t.starts_with('+') => (true, &t[1..]),
            t if t.starts_with('-') => (false, &t[1..]),
            _ => continue,
        };
        let body = body.to_ascii_lowercase();
        let hit_full = if body == "@all" {
            true
        } else if let Some(cat) = body.strip_prefix('@') {
            categories
                .iter()
                .any(|c| c.trim_start_matches('@').eq_ignore_ascii_case(cat))
        } else if let Some((p, _)) = body.split_once('|') {
            if is_sub {
                body == id
            } else {
                // First-argument rule on a plain command (or a container whose
                // subcommands we don't know): only some calls are affected.
                if p == parent && sign != allow {
                    partial = true;
                }
                false
            }
        } else {
            body == parent
        };
        if hit_full {
            allow = sign;
            partial = false;
        }
    }
    if partial {
        Perm::Partial
    } else if allow {
        Perm::Allow
    } else {
        Perm::Deny
    }
}

/// Command rules of the user: root rules plus selectors (Redis 7+).
#[derive(Debug, Clone, PartialEq)]
pub struct AclRules {
    pub root: String,
    pub selectors: Vec<String>,
}

pub fn parse_getuser(v: &Value) -> Option<AclRules> {
    let p = pairs(v);
    let root = field(&p, "commands").and_then(text)?;
    let selectors = field(&p, "selectors")
        .map(|s| {
            items(s)
                .iter()
                .filter_map(|sel| field(&pairs(sel), "commands").and_then(text))
                .collect()
        })
        .unwrap_or_default();
    Some(AclRules { root, selectors })
}

impl AclRules {
    pub fn evaluate(&self, id: &str, categories: &[String]) -> Perm {
        let all: Vec<Perm> = std::iter::once(&self.root)
            .chain(self.selectors.iter())
            .map(|r| evaluate_rules(r, id, categories))
            .collect();
        if all.contains(&Perm::Allow) {
            Perm::Allow
        } else if all.contains(&Perm::Partial) {
            Perm::Partial
        } else {
            Perm::Deny
        }
    }
}

/// The command named by a NOPERM "run the 'x' command" error (`config|set`),
/// not key/channel denials.
pub fn noperm_command(message: &str) -> Option<String> {
    let m = message.to_ascii_lowercase();
    let rest = m.split("permissions to run the '").nth(1)?;
    let name = rest.split('\'').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

// ------------------------------------------------------------------ status

/// How permissions are known for this catalog.
pub enum Permissions<'a> {
    /// The server has no ACL (Redis < 6): everything present may run.
    NoAcl,
    Rules(&'a AclRules),
    Unknown,
}

fn status_from(perm: Perm) -> CommandStatus {
    match perm {
        Perm::Allow => CommandStatus::Supported,
        Perm::Deny => CommandStatus::Forbidden,
        Perm::Partial => CommandStatus::Unknown,
    }
}

/// Sets `status` on server specs (recursively), applying runtime-observed
/// NOPERM refusals on top.
pub fn apply_status(specs: &mut [CommandSpec], perms: &Permissions<'_>, refused: &HashSet<String>) {
    apply_status_in(specs, perms, refused, &[]);
}

fn apply_status_in(
    specs: &mut [CommandSpec],
    perms: &Permissions<'_>,
    refused: &HashSet<String>,
    parent_cats: &[String],
) {
    for s in specs {
        apply_status_in(&mut s.subcommands, perms, refused, &s.acl_categories);
        s.status = if s.source == SpecSource::Local {
            CommandStatus::Unsupported
        } else if refused.contains(&s.id) {
            CommandStatus::Forbidden
        } else if !s.subcommands.is_empty() {
            // Containers run only through a subcommand.
            let st: Vec<CommandStatus> = s.subcommands.iter().map(|c| c.status).collect();
            if st.contains(&CommandStatus::Supported) {
                CommandStatus::Supported
            } else if st.iter().all(|x| *x == CommandStatus::Forbidden) {
                CommandStatus::Forbidden
            } else {
                CommandStatus::Unknown
            }
        } else {
            match perms {
                Permissions::NoAcl => CommandStatus::Supported,
                Permissions::Rules(r) => {
                    let cats: Vec<String> = s.acl_categories.iter().chain(parent_cats).cloned().collect();
                    status_from(r.evaluate(&s.id, &cats))
                }
                Permissions::Unknown => CommandStatus::Unknown,
            }
        };
    }
}

/// Adds KeyHarbor-known names the server doesn't have, as `unsupported`.
pub fn add_local_unsupported(specs: &mut Vec<CommandSpec>) {
    let present: HashSet<String> = specs.iter().map(|s| s.name.clone()).collect();
    for name in catalog::known_commands() {
        if !present.contains(name) {
            specs.push(local_spec(name));
        }
    }
    specs.sort_by(order);
}

fn local_spec(name: &str) -> CommandSpec {
    CommandSpec {
        id: name.to_ascii_lowercase(),
        name: name.to_string(),
        arity: 0,
        flags: vec![],
        acl_categories: vec![],
        first_key: 0,
        last_key: 0,
        key_step: 0,
        key_specs: vec![],
        tips: vec![],
        doc: None,
        syntax: None,
        source: SpecSource::Local,
        status: CommandStatus::Unsupported,
        classification: catalog::classify(&[name.as_bytes().to_vec()]),
        subcommands: vec![],
    }
}

/// Catalog from the local table only (`COMMAND` unavailable): every status
/// is `unknown`, because nothing says what the server has.
pub fn local_only() -> Vec<CommandSpec> {
    catalog::known_commands()
        .map(|n| CommandSpec {
            status: CommandStatus::Unknown,
            ..local_spec(n)
        })
        .collect()
}

/// Recomputes KeyHarbor's classification, upgrading commands the local table
/// does not know to `read` when the server flags them read-only (D25).
pub fn refresh_classification(specs: &mut [CommandSpec]) {
    for s in specs {
        let args: Vec<Vec<u8>> = s.name.split(' ').map(|p| p.as_bytes().to_vec()).collect();
        s.classification = classify_with_server(&args, Some(&ServerFlags::of(s)));
        refresh_classification(&mut s.subcommands);
    }
}

// ------------------------------------------------------------------ classification with server flags

/// What the server says about one command (or subcommand), kept per session
/// for the read-only gate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerFlags {
    pub flags: Vec<String>,
    pub categories: Vec<String>,
    /// Takes key arguments (key specs or first-key position).
    pub has_keys: bool,
    /// Internal command (`_FT.DEBUG …`): never trusted as a read.
    pub internal: bool,
}

impl ServerFlags {
    fn of(s: &CommandSpec) -> Self {
        ServerFlags {
            flags: s.flags.clone(),
            categories: s.acl_categories.clone(),
            has_keys: s.first_key > 0 || !s.key_specs.is_empty(),
            internal: s.id.starts_with('_'),
        }
    }

    /// The server declares it read-only and nothing says otherwise. Only
    /// keyed, non-internal commands qualify: for those Redis itself relies on
    /// the flag (replica reads, Cluster READONLY), while keyless module
    /// commands (debug/admin helpers) are known to carry it wrongly.
    pub fn is_read_only(&self) -> bool {
        if !self.has_keys || self.internal {
            return false;
        }
        let has = |f: &str| self.flags.iter().any(|x| x.eq_ignore_ascii_case(f));
        let cat = |c: &str| {
            self.categories
                .iter()
                .any(|x| x.trim_start_matches('@').eq_ignore_ascii_case(c))
        };
        has("readonly") && !has("write") && !has("admin") && !cat("write") && !cat("admin") && !cat("dangerous")
    }
}

/// Server flags by display name (`GET`, `CONFIG GET`), for the session.
pub fn flag_index(specs: &[CommandSpec]) -> HashMap<String, ServerFlags> {
    let mut m = HashMap::new();
    fn walk(specs: &[CommandSpec], m: &mut HashMap<String, ServerFlags>) {
        for s in specs {
            if s.source == SpecSource::Server {
                m.insert(s.name.clone(), ServerFlags::of(s));
            }
            walk(&s.subcommands, m);
        }
    }
    walk(specs, &mut m);
    m
}

/// Local classification first. Only when the local table does not know the
/// command (`unknown`) may the server's `readonly` flag make it a read.
pub fn classify_with_server(args: &[Vec<u8>], server: Option<&ServerFlags>) -> Classification {
    let mut c = catalog::classify(args);
    if c.risk == Risk::Unknown && server.is_some_and(ServerFlags::is_read_only) {
        c.risk = Risk::Read;
    }
    c
}

/// Looks up `NAME SUB` first, then `NAME`.
pub fn lookup<'a>(index: &'a HashMap<String, ServerFlags>, args: &[Vec<u8>]) -> Option<&'a ServerFlags> {
    let name = String::from_utf8_lossy(args.first()?).to_ascii_uppercase();
    if let Some(sub) = args.get(1) {
        let full = format!("{name} {}", String::from_utf8_lossy(sub).to_ascii_uppercase());
        if let Some(f) = index.get(&full) {
            return Some(f);
        }
    }
    index.get(&name)
}

// ------------------------------------------------------------------ engine

/// What is known about the user's command permissions.
enum AclState {
    NoAcl,
    Rules(AclRules),
    Unknown,
}

fn words(parts: &[&str]) -> Vec<Vec<u8>> {
    parts.iter().map(|p| p.as_bytes().to_vec()).collect()
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn major_version(v: &str) -> Option<u32> {
    v.split('.').next()?.parse().ok()
}

fn mark_refused(specs: &mut [CommandSpec], refused: &HashSet<String>) {
    for s in specs {
        if refused.contains(&s.id) && s.source == SpecSource::Server {
            s.status = CommandStatus::Forbidden;
        }
        mark_refused(&mut s.subcommands, refused);
    }
}

impl crate::Engine {
    /// One command on the connection's shared path (logged, read-only gate
    /// applies, Cluster routes it to any node). The outer error is transport.
    async fn catalog_query(&self, connection_id: &str, parts: &[&str]) -> EngineResult<EngineResult<Value>> {
        let rid = format!("catalog-{}", uuid::Uuid::new_v4());
        let (mut items, _) = self
            .pipeline_raw(&rid, connection_id, None, &[words(parts)], Some(20_000))
            .await?;
        Ok(items
            .pop()
            .unwrap_or_else(|| Err(EngineError::new(ErrorKind::Protocol, "empty reply"))))
    }

    /// Cache key for the server part of the catalog: profile, server, version
    /// and modules. `None` when the version is unknown (INFO refused): such
    /// catalogs are not cached.
    pub fn catalog_identity(&self, connection_id: &str) -> EngineResult<Option<String>> {
        let s = self.session(connection_id)?;
        let srv = s.server.lock().unwrap().clone();
        Ok(srv.version.map(|v| {
            format!(
                "{}|{}|{}|{}",
                s.profile.id,
                srv.server_name.as_deref().unwrap_or("redis"),
                v,
                srv.modules.join(",")
            )
        }))
    }

    /// `COMMAND` + `COMMAND DOCS`. Fails when `COMMAND` itself is unavailable;
    /// missing docs are a warning.
    pub async fn fetch_server_commands(&self, connection_id: &str) -> EngineResult<ServerCommands> {
        let commands = match self.catalog_query(connection_id, &["COMMAND"]).await? {
            Ok(v) => parse_command_reply(&v),
            Err(e) => return Err(e),
        };
        if commands.is_empty() {
            return Err(EngineError::new(ErrorKind::Protocol, "COMMAND returned no commands"));
        }
        let mut commands = commands;
        let mut warnings = vec![];
        let docs_available = match self.catalog_query(connection_id, &["COMMAND", "DOCS"]).await? {
            Ok(v) => {
                let docs = parse_docs_reply(&v);
                attach_docs(&mut commands, &docs);
                !docs.is_empty()
            }
            Err(e) if e.kind == ErrorKind::Unsupported => {
                warnings.push(
                    "This server has no COMMAND DOCS (Redis 7.0+): summaries and syntax help are unavailable; flags, key positions and ACL categories still are."
                        .into(),
                );
                false
            }
            Err(e) => {
                warnings.push(format!("COMMAND DOCS failed: {}", e.message));
                false
            }
        };
        Ok(ServerCommands {
            commands,
            docs_available,
            warnings,
            fetched_at_ms: now_ms(),
        })
    }

    async fn read_acl(&self, connection_id: &str) -> EngineResult<(AclState, Option<String>, Option<String>)> {
        let version = self.session(connection_id)?.server.lock().unwrap().version.clone();
        let pre_acl = version.as_deref().and_then(major_version).is_some_and(|m| m < 6);
        let denied = |what: &str, e: &EngineError| {
            format!(
                "{what} was refused ({}), so permissions can't be checked in advance. A command is marked forbidden once the server refuses it.",
                e.message
            )
        };
        let user = match self.catalog_query(connection_id, &["ACL", "WHOAMI"]).await? {
            Ok(v) => text(&v),
            Err(e) if e.kind == ErrorKind::Unsupported && pre_acl => return Ok((AclState::NoAcl, None, None)),
            Err(e) => return Ok((AclState::Unknown, None, Some(denied("ACL WHOAMI", &e)))),
        };
        let Some(user) = user else {
            return Ok((AclState::Unknown, None, Some("ACL WHOAMI returned no user name".into())));
        };
        match self.catalog_query(connection_id, &["ACL", "GETUSER", &user]).await? {
            Ok(v) => match parse_getuser(&v) {
                Some(r) => Ok((AclState::Rules(r), Some(user), None)),
                None => Ok((
                    AclState::Unknown,
                    Some(user),
                    Some("ACL GETUSER returned no command rules".into()),
                )),
            },
            Err(e) => Ok((AclState::Unknown, Some(user), Some(denied("ACL GETUSER", &e)))),
        }
    }

    /// Builds the catalog for this session from server data (fresh or cached)
    /// or, with `None`, from the local table. Reads the user's ACL rules and
    /// installs the server flags used by the read-only gate (D25).
    pub async fn build_catalog(
        &self,
        connection_id: &str,
        server: Option<ServerCommands>,
        from_cache: bool,
        mut warnings: Vec<String>,
    ) -> EngineResult<CommandCatalog> {
        let session = self.session(connection_id)?;
        let version = session.server.lock().unwrap().version.clone();
        let (origin, mut commands, docs_available, fetched_at_ms) = match server {
            Some(sc) => {
                warnings.extend(sc.warnings);
                let origin = if from_cache {
                    CatalogOrigin::Cache
                } else {
                    CatalogOrigin::Server
                };
                (origin, sc.commands, sc.docs_available, sc.fetched_at_ms)
            }
            None => (CatalogOrigin::Local, local_only(), false, 0.0),
        };
        let (acl_user, permission_note) = if origin == CatalogOrigin::Local {
            (
                None,
                Some(
                    "The server's command list is unavailable, so neither availability nor permissions are known."
                        .into(),
                ),
            )
        } else {
            add_local_unsupported(&mut commands);
            refresh_classification(&mut commands);
            let (acl, user, note) = self.read_acl(connection_id).await?;
            let perms = match &acl {
                AclState::NoAcl => Permissions::NoAcl,
                AclState::Rules(r) => Permissions::Rules(r),
                AclState::Unknown => Permissions::Unknown,
            };
            let refused = session.refused.lock().unwrap().clone();
            apply_status(&mut commands, &perms, &refused);
            *session.server_flags.write().unwrap() = Some(std::sync::Arc::new(flag_index(&commands)));
            (user, note)
        };
        let catalog = CommandCatalog {
            origin,
            fetched_at_ms,
            server_version: version,
            docs_available,
            acl_user,
            permission_note,
            warnings,
            commands,
        };
        *session.catalog.lock().unwrap() = Some(catalog.clone());
        Ok(catalog)
    }

    /// The last built catalog, with NOPERM refusals seen since then applied.
    pub fn current_catalog(&self, connection_id: &str) -> EngineResult<Option<CommandCatalog>> {
        let s = self.session(connection_id)?;
        let refused = s.refused.lock().unwrap().clone();
        let mut guard = s.catalog.lock().unwrap();
        if let Some(c) = guard.as_mut() {
            if c.origin != CatalogOrigin::Local {
                mark_refused(&mut c.commands, &refused);
            }
        }
        Ok(guard.clone())
    }

    /// Records a NOPERM "run the 'x' command" refusal for the catalog.
    pub(crate) fn note_error(&self, connection_id: &str, err: Option<&EngineError>) {
        let Some(e) = err.filter(|e| e.kind == ErrorKind::Permission) else {
            return;
        };
        let Some(name) = noperm_command(&e.message) else { return };
        if let Ok(s) = self.session(connection_id) {
            s.refused.lock().unwrap().insert(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bs(s: &str) -> Value {
        Value::BulkString(s.as_bytes().to_vec())
    }
    fn ss(s: &str) -> Value {
        Value::SimpleString(s.into())
    }
    fn map(kv: Vec<(&str, Value)>) -> Value {
        Value::Map(kv.into_iter().map(|(k, v)| (bs(k), v)).collect())
    }
    fn flat(kv: Vec<(&str, Value)>) -> Value {
        Value::Array(kv.into_iter().flat_map(|(k, v)| [bs(k), v]).collect())
    }
    fn arr(xs: Vec<Value>) -> Value {
        Value::Array(xs)
    }
    fn cats(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    fn set_entry(resp3: bool) -> Value {
        let m = if resp3 { map } else { flat };
        arr(vec![
            bs("set"),
            Value::Int(-3),
            Value::Set(vec![ss("write"), ss("denyoom")]),
            Value::Int(1),
            Value::Int(1),
            Value::Int(1),
            arr(vec![ss("@write"), ss("@string"), ss("@slow")]),
            arr(vec![]),
            arr(vec![m(vec![
                ("notes", bs("RW and ACCESS due to the optional `GET` argument")),
                ("flags", Value::Set(vec![ss("RW"), ss("access"), ss("update")])),
                (
                    "begin_search",
                    m(vec![("type", bs("index")), ("spec", m(vec![("index", Value::Int(1))]))]),
                ),
                (
                    "find_keys",
                    m(vec![
                        ("type", bs("range")),
                        (
                            "spec",
                            m(vec![
                                ("lastkey", Value::Int(0)),
                                ("keystep", Value::Int(1)),
                                ("limit", Value::Int(0)),
                            ]),
                        ),
                    ]),
                ),
            ])]),
            arr(vec![]),
        ])
    }

    #[test]
    fn parses_command_entry_in_resp2_and_resp3() {
        for resp3 in [false, true] {
            let s = parse_command_entry(&set_entry(resp3)).unwrap();
            assert_eq!(s.id, "set");
            assert_eq!(s.name, "SET");
            assert_eq!(s.arity, -3);
            assert_eq!(s.flags, cats(&["write", "denyoom"]));
            assert_eq!(s.acl_categories, cats(&["@write", "@string", "@slow"]));
            assert_eq!((s.first_key, s.last_key, s.key_step), (1, 1, 1));
            assert_eq!(s.key_specs.len(), 1, "resp3={resp3}");
            assert_eq!(s.key_specs[0].begin_search, "index 1");
            assert_eq!(s.key_specs[0].find_keys, "range: last 0, step 1, limit 0");
            assert_eq!(s.key_specs[0].flags, cats(&["RW", "access", "update"]));
            assert_eq!(s.classification.risk, Risk::Write);
        }
    }

    #[test]
    fn parses_old_six_field_entries_and_subcommands() {
        // Redis 2.8/3.x: six fields, no categories.
        let old = arr(vec![
            bs("get"),
            Value::Int(2),
            arr(vec![ss("readonly")]),
            Value::Int(1),
            Value::Int(1),
            Value::Int(1),
        ]);
        let s = parse_command_entry(&old).unwrap();
        assert_eq!(s.name, "GET");
        assert!(s.acl_categories.is_empty() && s.subcommands.is_empty());

        let sub = |n: &str, cat: &str| {
            arr(vec![
                bs(n),
                Value::Int(-3),
                arr(vec![]),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                arr(vec![ss(cat)]),
                arr(vec![]),
                arr(vec![]),
                arr(vec![]),
            ])
        };
        let config = arr(vec![
            bs("config"),
            Value::Int(-2),
            arr(vec![]),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            arr(vec![ss("@slow")]),
            arr(vec![]),
            arr(vec![]),
            arr(vec![sub("config|set", "@admin"), sub("config|get", "@admin")]),
        ]);
        let c = parse_command_entry(&config).unwrap();
        assert_eq!(
            c.subcommands.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["CONFIG GET", "CONFIG SET"]
        );
        assert_eq!(c.subcommands[0].classification.risk, Risk::Read);
        assert_eq!(c.subcommands[1].classification.risk, Risk::Admin);
    }

    fn arg(name: &str, kind: &str) -> ArgDoc {
        ArgDoc {
            name: name.into(),
            kind: kind.into(),
            display: Some(name.into()),
            ..Default::default()
        }
    }
    fn token(t: &str) -> ArgDoc {
        ArgDoc {
            name: t.to_ascii_lowercase(),
            kind: "pure-token".into(),
            token: Some(t.into()),
            ..Default::default()
        }
    }
    fn tok_arg(t: &str, name: &str, kind: &str) -> ArgDoc {
        ArgDoc {
            token: Some(t.into()),
            ..arg(name, kind)
        }
    }

    #[test]
    fn renders_set_syntax_like_the_redis_docs() {
        let args = vec![
            arg("key", "key"),
            arg("value", "string"),
            ArgDoc {
                name: "condition".into(),
                kind: "oneof".into(),
                optional: true,
                arguments: vec![token("NX"), token("XX")],
                ..Default::default()
            },
            ArgDoc {
                optional: true,
                ..token("GET")
            },
            ArgDoc {
                name: "expiration".into(),
                kind: "oneof".into(),
                optional: true,
                arguments: vec![
                    tok_arg("EX", "seconds", "integer"),
                    tok_arg("PX", "milliseconds", "integer"),
                    tok_arg("EXAT", "unix-time-seconds", "unix-time"),
                    tok_arg("PXAT", "unix-time-milliseconds", "unix-time"),
                    token("KEEPTTL"),
                ],
                ..Default::default()
            },
        ];
        assert_eq!(
            render_syntax("SET", &args),
            "SET key value [NX | XX] [GET] [EX seconds | PX milliseconds | EXAT unix-time-seconds | PXAT unix-time-milliseconds | KEEPTTL]"
        );
    }

    #[test]
    fn renders_multiple_blocks_required_oneof_and_multiple_token() {
        // ZADD key score member [score member ...]
        let zadd = vec![
            arg("key", "key"),
            ArgDoc {
                name: "data".into(),
                kind: "block".into(),
                multiple: true,
                arguments: vec![arg("score", "double"), arg("member", "string")],
                ..Default::default()
            },
        ];
        assert_eq!(render_syntax("ZADD", &zadd), "ZADD key score member [score member ...]");
        // BITOP <AND | OR> destkey key [key ...]
        let bitop = vec![
            ArgDoc {
                name: "operation".into(),
                kind: "oneof".into(),
                arguments: vec![token("AND"), token("OR")],
                ..Default::default()
            },
            arg("destkey", "key"),
            ArgDoc {
                multiple: true,
                ..arg("key", "key")
            },
        ];
        assert_eq!(render_syntax("BITOP", &bitop), "BITOP <AND | OR> destkey key [key ...]");
        // SORT … [GET pattern [GET pattern ...]] [LIMIT offset count]
        let sort = vec![
            ArgDoc {
                optional: true,
                multiple: true,
                multiple_token: true,
                ..tok_arg("GET", "pattern", "pattern")
            },
            ArgDoc {
                name: "limit".into(),
                kind: "block".into(),
                token: Some("LIMIT".into()),
                optional: true,
                arguments: vec![arg("offset", "integer"), arg("count", "integer")],
                ..Default::default()
            },
        ];
        assert_eq!(
            render_syntax("SORT", &sort),
            "SORT [GET pattern [GET pattern ...]] [LIMIT offset count]"
        );
    }

    #[test]
    fn parses_docs_with_nested_subcommands_both_shapes() {
        for resp3 in [false, true] {
            let m = if resp3 { map } else { flat };
            let reply = m(vec![
                (
                    "get",
                    m(vec![
                        ("summary", bs("Returns the string value of a key.")),
                        ("since", bs("1.0.0")),
                        ("group", bs("string")),
                        ("complexity", bs("O(1)")),
                        (
                            "arguments",
                            arr(vec![m(vec![
                                ("name", bs("key")),
                                ("type", bs("key")),
                                ("display_text", bs("key")),
                                ("key_spec_index", Value::Int(0)),
                            ])]),
                        ),
                    ]),
                ),
                (
                    "config",
                    m(vec![
                        ("summary", bs("A container for server configuration commands.")),
                        (
                            "subcommands",
                            m(vec![(
                                "config|get",
                                m(vec![
                                    (
                                        "summary",
                                        bs("Returns the effective values of configuration parameters."),
                                    ),
                                    (
                                        "history",
                                        arr(vec![arr(vec![
                                            bs("7.0.0"),
                                            bs("Added the ability to pass multiple pattern parameters in one call"),
                                        ])]),
                                    ),
                                    (
                                        "arguments",
                                        arr(vec![m(vec![
                                            ("name", bs("parameter")),
                                            ("type", bs("string")),
                                            ("display_text", bs("parameter")),
                                            ("flags", Value::Set(vec![ss("multiple")])),
                                        ])]),
                                    ),
                                ]),
                            )]),
                        ),
                    ]),
                ),
            ]);
            let docs = parse_docs_reply(&reply);
            assert_eq!(docs.len(), 3, "resp3={resp3}");
            assert_eq!(docs["get"].arguments[0].key_spec_index, Some(0));
            assert_eq!(docs["config|get"].history[0].version, "7.0.0");
            assert!(docs["config|get"].arguments[0].multiple);
            let mut specs = vec![local_spec("GET"), local_spec("CONFIG GET")];
            specs[1].id = "config|get".into();
            attach_docs(&mut specs, &docs);
            assert_eq!(specs[0].syntax.as_deref(), Some("GET key"));
            assert_eq!(specs[1].syntax.as_deref(), Some("CONFIG GET parameter [parameter ...]"));
        }
    }

    #[test]
    fn acl_rules_evaluate_in_order() {
        let adm = cats(&["@admin", "@slow", "@dangerous"]);
        let read = cats(&["@read", "@string", "@fast"]);
        let r = "+@all -@dangerous +info -config|set +select|0";
        assert_eq!(evaluate_rules(r, "get", &read), Perm::Allow);
        assert_eq!(
            evaluate_rules(r, "flushall", &cats(&["@keyspace", "@write", "@slow", "@dangerous"])),
            Perm::Deny
        );
        assert_eq!(evaluate_rules(r, "info", &cats(&["@slow", "@dangerous"])), Perm::Allow);
        assert_eq!(evaluate_rules(r, "config|set", &adm), Perm::Deny);
        assert_eq!(evaluate_rules(r, "config|get", &adm), Perm::Deny, "still dangerous");
        // select is allowed anyway (not dangerous), so the first-arg rule changes nothing
        assert_eq!(
            evaluate_rules(r, "select", &cats(&["@fast", "@connection"])),
            Perm::Allow
        );

        let reader = "-@all +@read +@connection";
        assert_eq!(evaluate_rules(reader, "get", &read), Perm::Allow);
        assert_eq!(evaluate_rules(reader, "set", &cats(&["@write", "@string"])), Perm::Deny);
        assert_eq!(evaluate_rules(reader, "select|0", &[]), Perm::Deny);

        // First-arg allow on an otherwise denied command: partial.
        assert_eq!(
            evaluate_rules("-@all +select|0", "select", &cats(&["@fast"])),
            Perm::Partial
        );
        // A later full rule settles it.
        assert_eq!(evaluate_rules("-@all +select|0 +select", "select", &[]), Perm::Allow);
        // Container: +config allows every subcommand; categories still apply after.
        assert_eq!(evaluate_rules("-@all +config", "config|get", &adm), Perm::Allow);
        assert_eq!(
            evaluate_rules("-@all +config -@dangerous", "config|get", &adm),
            Perm::Deny
        );
        assert_eq!(evaluate_rules("allcommands", "anything", &[]), Perm::Allow);
        assert_eq!(evaluate_rules("nocommands", "get", &read), Perm::Deny);
        assert_eq!(evaluate_rules("", "get", &read), Perm::Deny);
    }

    #[test]
    fn selectors_add_permissions() {
        let rules = AclRules {
            root: "-@all +ping".into(),
            selectors: vec!["-@all +get".into()],
        };
        assert_eq!(rules.evaluate("get", &[]), Perm::Allow);
        assert_eq!(rules.evaluate("set", &[]), Perm::Deny);
        let v = map(vec![
            ("flags", arr(vec![bs("on")])),
            ("commands", bs("-@all +ping")),
            (
                "selectors",
                arr(vec![map(vec![("commands", bs("-@all +get")), ("keys", bs("~foo*"))])]),
            ),
        ]);
        assert_eq!(parse_getuser(&v), Some(rules));
        let six = flat(vec![("flags", arr(vec![])), ("commands", bs("+@all"))]);
        assert_eq!(parse_getuser(&six).unwrap().selectors.len(), 0);
    }

    #[test]
    fn noperm_message_names_the_command_not_keys() {
        assert_eq!(
            noperm_command("User reader has no permissions to run the 'config|set' command").as_deref(),
            Some("config|set")
        );
        assert_eq!(
            noperm_command("this user has no permissions to run the 'set' command").as_deref(),
            Some("set")
        );
        assert_eq!(noperm_command("No permissions to access a key"), None);
        assert_eq!(noperm_command("No permissions to access a channel"), None);
    }

    #[test]
    fn status_containers_refusals_and_unsupported() {
        let mut specs = parse_command_reply(&arr(vec![set_entry(true)]));
        let mut get = local_spec("GET");
        get.source = SpecSource::Server;
        get.acl_categories = cats(&["@read"]);
        specs.push(get);
        add_local_unsupported(&mut specs);
        let rules = AclRules {
            root: "-@all +@read".into(),
            selectors: vec![],
        };
        apply_status(&mut specs, &Permissions::Rules(&rules), &HashSet::new());
        fn st(specs: &[CommandSpec], n: &str) -> CommandStatus {
            specs.iter().find(|s| s.name == n).unwrap().status
        }
        assert_eq!(st(&specs, "GET"), CommandStatus::Supported);
        assert_eq!(st(&specs, "SET"), CommandStatus::Forbidden);
        assert_eq!(
            st(&specs, "HGETALL"),
            CommandStatus::Unsupported,
            "not reported by this server"
        );

        apply_status(&mut specs, &Permissions::Unknown, &HashSet::from(["get".to_string()]));
        assert_eq!(st(&specs, "GET"), CommandStatus::Forbidden, "observed NOPERM wins");
        assert_eq!(st(&specs, "SET"), CommandStatus::Unknown);
        apply_status(&mut specs, &Permissions::NoAcl, &HashSet::new());
        assert_eq!(st(&specs, "SET"), CommandStatus::Supported);
    }

    #[test]
    fn server_readonly_flag_only_upgrades_unknown_commands() {
        let ro = ServerFlags {
            flags: cats(&["readonly"]),
            categories: cats(&["@read", "@json"]),
            has_keys: true,
            internal: false,
        };
        let a = |s: &str| s.split(' ').map(|p| p.as_bytes().to_vec()).collect::<Vec<_>>();
        assert_eq!(classify_with_server(&a("JSON.GET k"), Some(&ro)).risk, Risk::Read);
        assert_eq!(classify_with_server(&a("JSON.GET k"), None).risk, Risk::Unknown);
        // Local table stays authoritative even if a server mislabels it.
        assert_eq!(classify_with_server(&a("SET k v"), Some(&ro)).risk, Risk::Write);
        let w = ServerFlags {
            flags: cats(&["readonly", "write"]),
            has_keys: true,
            ..Default::default()
        };
        assert_eq!(classify_with_server(&a("MOD.X"), Some(&w)).risk, Risk::Unknown);
        let dangerous = ServerFlags {
            flags: cats(&["readonly"]),
            categories: cats(&["@dangerous"]),
            has_keys: true,
            internal: false,
        };
        assert_eq!(classify_with_server(&a("MOD.X"), Some(&dangerous)).risk, Risk::Unknown);
        // Keyless or internal module commands are not trusted (e.g. `_FT.DEBUG SET_MAX_INDEXES`).
        let keyless = ServerFlags {
            has_keys: false,
            ..ro.clone()
        };
        assert_eq!(classify_with_server(&a("FT._LIST"), Some(&keyless)).risk, Risk::Unknown);
        let internal = ServerFlags {
            internal: true,
            ..ro.clone()
        };
        assert_eq!(
            classify_with_server(&a("_FT.DEBUG SET_MAX_INDEXES 1"), Some(&internal)).risk,
            Risk::Unknown
        );

        let mut idx = HashMap::new();
        idx.insert("JSON.GET".to_string(), ro.clone());
        idx.insert("CONFIG GET".to_string(), ServerFlags::default());
        assert_eq!(lookup(&idx, &a("json.get k")), Some(&ro));
        assert_eq!(lookup(&idx, &a("config get x")), Some(&ServerFlags::default()));
        assert_eq!(lookup(&idx, &a("nope")), None);
    }
}
