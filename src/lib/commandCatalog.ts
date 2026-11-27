// Helpers over the server command catalog (built in Rust, see
// crates/engine/src/commands.rs): lookup for the console, labels, routing and
// UI coverage for the Commands tab, and the Markdown coverage matrix.
import type { CommandCatalog } from './bindings/CommandCatalog'
import type { CommandSpec } from './bindings/CommandSpec'
import type { CommandStatus } from './bindings/CommandStatus'
import type { Risk } from './bindings/Risk'

export interface CatalogRow {
  spec: CommandSpec
  parent: CommandSpec | null
}

/** Top-level commands followed by their subcommands. */
export function flatten(cat: CommandCatalog): CatalogRow[] {
  const out: CatalogRow[] = []
  for (const s of cat.commands) {
    out.push({ spec: s, parent: null })
    for (const sub of s.subcommands) out.push({ spec: sub, parent: s })
  }
  return out
}

/** First two words of a console line (quotes don't matter for command names). */
export function leadingWords(line: string): string[] {
  return line.trim().split(/\s+/).filter(Boolean).slice(0, 2)
}

/** The command (or subcommand) a console line runs, if the catalog has it. */
export function lookupLine(cat: CommandCatalog | null, line: string): CatalogRow | null {
  if (!cat) return null
  const [first, second] = leadingWords(line)
  if (!first) return null
  const top = cat.commands.find((c) => c.name === first.toUpperCase())
  if (!top) return null
  if (top.subcommands.length && second) {
    const want = `${top.name} ${second.toUpperCase()}`
    const sub = top.subcommands.find((s) => s.name === want)
    if (sub) return { spec: sub, parent: top }
  }
  return { spec: top, parent: null }
}

/**
 * Search rank for the Commands tab (lower is better, null = no match):
 * exact name, name prefix, a later word of the name (subcommand), name
 * substring, then summary text. Internal `_` commands rank after the rest.
 */
export function searchRank(s: CommandSpec, query: string): number | null {
  const q = query.trim().toUpperCase()
  if (!q) return 0
  const n = s.name
  const internal = n.startsWith('_') ? 10 : 0
  if (n === q) return internal
  if (n.startsWith(q)) return 1 + internal
  if (n.split(' ').slice(1).some((w) => w.startsWith(q))) return 2 + internal
  if (n.includes(q)) return 3 + internal
  if (s.doc?.summary?.toUpperCase().includes(q)) return 4 + internal
  return null
}

/** Short subcommand word: `CONFIG GET` → `GET`. */
export function subWord(s: CommandSpec): string {
  return s.name.slice(s.name.indexOf(' ') + 1)
}

export const statusMeta: Record<CommandStatus, { label: string; color: string; hint: string }> = {
  supported: { label: 'Supported', color: 'var(--kh-env-dev)', hint: 'On this server and allowed for your user' },
  forbidden: { label: 'Forbidden', color: 'var(--kh-danger)', hint: 'On this server, but your ACL user may not run it' },
  unsupported: { label: 'Unsupported', color: 'var(--kh-muted)', hint: 'Not available on this server (version, build or module)' },
  unknown: { label: 'Unknown', color: 'var(--kh-env-stg)', hint: 'Availability or permission could not be determined' },
}

export const riskMeta: Record<Risk, { label: string; hint: string }> = {
  read: { label: 'Read', hint: 'Verified read: allowed in read-only mode' },
  write: { label: 'Write', hint: 'Changes data: blocked in read-only mode, never retried' },
  admin: { label: 'Admin', hint: 'Server administration: blocked in read-only mode' },
  unknown: { label: 'Unverified', hint: 'Not in KeyHarbor’s verified table and not flagged read-only by the server: treated as a write' },
}

/** Keyless commands the Cluster console sends to any node (mirrors topology.rs ANY_NODE). */
const ANY_NODE = new Set(['PING', 'ECHO', 'COMMAND', 'LOLWUT', 'TIME'])

/** How KeyHarbor routes the command on a Redis Cluster connection. */
export function clusterRouting(s: CommandSpec): string {
  const session = s.classification.session
  if (session === 'subscription') return 'Pub/Sub tab'
  if (session === 'blocking' || session === 'stateful') return 'Pinned node console'
  const top = s.name.split(' ')[0]!
  if (s.first_key > 0 || s.key_specs.length) return 'By key (slot owner)'
  if (ANY_NODE.has(top)) return 'Any node'
  if (s.tips.includes('request_policy:all_shards')) return 'Choose: all primaries'
  if (s.tips.includes('request_policy:all_nodes')) return 'Choose: all nodes'
  return 'Choose a node or fan-out'
}

/** KeyHarbor screens that run the command for you (besides the console). */
const UI_ACCESS: [string, string[]][] = [
  ['Key browser', ['SCAN', 'TYPE', 'TTL', 'PTTL', 'EXPIRE', 'PERSIST', 'UNLINK', 'RENAME', 'RENAMENX', 'EXISTS', 'MEMORY USAGE', 'OBJECT ENCODING', 'DBSIZE']],
  ['String editor', ['GET', 'GETRANGE', 'STRLEN', 'SET']],
  ['Hash editor', ['HSCAN', 'HLEN', 'HSET', 'HDEL']],
  ['List editor', ['LRANGE', 'LLEN', 'LPUSH', 'RPUSH', 'LSET', 'LREM']],
  ['Set editor', ['SSCAN', 'SCARD', 'SADD', 'SREM']],
  ['Sorted set editor', ['ZRANGE', 'ZCARD', 'ZADD', 'ZREM']],
  ['Stream viewer', ['XREVRANGE', 'XLEN', 'XADD', 'XDEL']],
  ['Lua tab', ['EVAL', 'EVAL_RO', 'EVALSHA', 'SCRIPT LOAD']],
  ['Pub/Sub tab', ['SUBSCRIBE', 'PSUBSCRIBE', 'UNSUBSCRIBE', 'PUNSUBSCRIBE', 'PUBLISH']],
  ['Topology tab', ['CLUSTER NODES', 'CLUSTER MYID', 'SENTINEL MASTER', 'SENTINEL REPLICAS', 'SENTINEL SENTINELS', 'SENTINEL FAILOVER', 'INFO']],
  ['Database selector', ['INFO']],
]

export function uiAccess(s: CommandSpec): string[] {
  return UI_ACCESS.filter(([, names]) => names.includes(s.name)).map(([ui]) => ui)
}

function cell(s: string): string {
  return s.replace(/\|/g, '\\|').replace(/\n/g, ' ')
}

/**
 * Per-command coverage matrix (spec §33) as Markdown: availability, routing,
 * KeyHarbor UI, risk, session handling and documentation for every command and
 * subcommand of the connected server.
 */
export function coverageMarkdown(cat: CommandCatalog, opts: { title: string; cluster: boolean }): string {
  const rows = flatten(cat).filter((r) => !r.spec.subcommands.length)
  const head = ['Command', 'Group', 'Status', 'Risk', 'Session', ...(opts.cluster ? ['Cluster routing'] : []), 'KeyHarbor UI', 'Since']
  const lines = [
    `# Command coverage — ${opts.title}`,
    '',
    `Server ${cat.server_version ?? 'version unknown'} · catalog from ${cat.origin}${cat.fetched_at_ms ? ` (${new Date(cat.fetched_at_ms).toISOString()})` : ''}` +
      ` · permissions: ${cat.acl_user ? `ACL rules of \`${cat.acl_user}\`` : (cat.permission_note ?? 'no ACL on this server')}`,
    '',
    `| ${head.join(' | ')} |`,
    `|${head.map(() => '---').join('|')}|`,
  ]
  for (const { spec: s } of rows) {
    const doc = s.doc
    lines.push(
      `| ${[
        `\`${s.name}\``,
        doc?.group ?? (s.source === 'local' ? '—' : ''),
        statusMeta[s.status].label,
        riskMeta[s.classification.risk].label,
        s.classification.session,
        ...(opts.cluster ? [clusterRouting(s)] : []),
        uiAccess(s).join(', ') || 'Console',
        doc?.since ?? '',
      ]
        .map(cell)
        .join(' | ')} |`,
    )
  }
  const counts = rows.reduce<Record<string, number>>((m, r) => ((m[r.spec.status] = (m[r.spec.status] ?? 0) + 1), m), {})
  lines.push('', Object.entries(counts).map(([k, n]) => `${statusMeta[k as CommandStatus].label}: ${n}`).join(' · '))
  return lines.join('\n')
}
