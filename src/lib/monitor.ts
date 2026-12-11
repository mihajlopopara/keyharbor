// Monitor view: turns counter readings into rates and chart points, and
// tallies the live command stream. Pure functions, no IPC.
import type { ServerStats } from './bindings/ServerStats'

type CounterField = 'commands_total' | 'hits' | 'misses' | 'expired_keys' | 'evicted_keys' | 'net_in_bytes' | 'net_out_bytes' | 'cpu_s' | 'connections_total'

/** Per-second change of a counter between two readings. `null` when it is
 *  unknown or went backwards (the server restarted or its stats were reset). */
export function rate(prev: ServerStats | null | undefined, next: ServerStats, field: CounterField): number | null {
  const a = prev?.[field]
  const b = next[field]
  if (!prev || a == null || b == null) return null
  const dt = (next.at_ms - prev.at_ms) / 1000
  if (dt <= 0 || b < a) return null
  return (b - a) / dt
}

/** Share of key lookups that found the key between two readings (0–1);
 *  `null` when there were no lookups. */
export function hitRate(prev: ServerStats | null | undefined, next: ServerStats): number | null {
  const h = rate(prev, next, 'hits')
  const m = rate(prev, next, 'misses')
  if (h == null || m == null || h + m === 0) return null
  return h / (h + m)
}

/** One chart point per reading. */
export interface Point {
  at: number
  ops: number | null
  memory: number | null
  clients: number | null
  hitRate: number | null
  netIn: number | null
  netOut: number | null
  /** Share of one CPU core used by the server (0–1 per server). */
  cpu: number | null
  keys: number | null
  expired: number | null
  evicted: number | null
}

export function point(prev: ServerStats | null | undefined, next: ServerStats): Point {
  return {
    at: next.at_ms,
    // The server's own figure reacts within a second; the counter difference covers stores without it.
    ops: next.ops_per_sec ?? rate(prev, next, 'commands_total'),
    memory: next.memory_used,
    clients: next.clients,
    hitRate: hitRate(prev, next),
    netIn: rate(prev, next, 'net_in_bytes'),
    netOut: rate(prev, next, 'net_out_bytes'),
    cpu: rate(prev, next, 'cpu_s'),
    keys: next.keys,
    expired: rate(prev, next, 'expired_keys'),
    evicted: rate(prev, next, 'evicted_keys'),
  }
}

/** SVG paths of a sparkline in a `w`×`h` box, scaled from zero to the largest
 *  value. Gaps (`null`) break the line. */
export function sparkPaths(values: (number | null)[], w: number, h: number, pad = 2): { line: string; area: string; max: number } {
  const known = values.filter((v): v is number => v != null)
  const max = Math.max(0, ...known)
  const n = values.length
  if (!known.length || n < 2) return { line: '', area: '', max }
  const x = (i: number) => (i / (n - 1)) * w
  const y = (v: number) => h - pad - (max > 0 ? v / max : 0) * (h - 2 * pad)
  let line = ''
  let area = ''
  let runStart = -1
  values.forEach((v, i) => {
    if (v == null) {
      if (runStart >= 0) area += `L${x(i - 1).toFixed(1)},${h}L${x(runStart).toFixed(1)},${h}Z`
      runStart = -1
      return
    }
    const p = `${x(i).toFixed(1)},${y(v).toFixed(1)}`
    line += (runStart < 0 ? 'M' : 'L') + p
    area += (runStart < 0 ? 'M' : 'L') + p
    if (runStart < 0) runStart = i
  })
  if (runStart >= 0) area += `L${x(n - 1).toFixed(1)},${h}L${x(runStart).toFixed(1)},${h}Z`
  return { line, area, max }
}

/** Groups keys the way they are usually named: `user:42:cart` → `user:*`.
 *  A key without a separator stands for itself. */
export function keyPrefix(key: string): string {
  const i = key.search(/[:/.|]/)
  return i > 0 ? `${key.slice(0, i + 1)}*` : key
}

export function tally(counts: Map<string, number>, name: string, by = 1) {
  counts.set(name, (counts.get(name) ?? 0) + by)
}

/** The `n` largest counts, with their share of `total` (0–1). */
export function top(counts: Map<string, number>, n: number, total: number): { name: string; count: number; share: number }[] {
  return [...counts.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .slice(0, n)
    .map(([name, count]) => ({ name, count, share: total > 0 ? count / total : 0 }))
}

/** About three significant digits, without trailing zeros. */
const one = (n: number) => String(Number(n.toFixed(n >= 100 ? 0 : n >= 10 ? 1 : 2)))

/** Microseconds as µs / ms / s. */
export function formatMicros(us: number): string {
  if (us < 1000) return `${Math.round(us)} µs`
  if (us < 1_000_000) return `${one(us / 1000)} ms`
  return `${one(us / 1_000_000)} s`
}

/** Seconds as the two largest units: `42s`, `3m 5s`, `2h 10m`, `4d 3h`. */
export function formatAge(s: number): string {
  s = Math.max(0, Math.floor(s))
  if (s < 60) return `${s}s`
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`
}

const compact = new Intl.NumberFormat('en', { notation: 'compact', maximumFractionDigits: 1 })
/** A rate or count, short: `0.4`, `12`, `3.4K`. */
export function formatNumber(n: number): string {
  return n > 0 && n < 10 ? one(n) : compact.format(n)
}
export const formatPercent = (share: number) => `${(share * 100).toFixed(share >= 0.1 || share === 0 ? 0 : 1)}%`
