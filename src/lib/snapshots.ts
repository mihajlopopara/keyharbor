// Pure helpers for the Snapshots UI: labels, colors,
// formats, the restore report text, typed-count confirmation rules and
// selection math. No IPC and no Vue here, so everything is unit-tested.
import type { BulkAction } from './bindings/BulkAction'
import type { CaptureScope } from './bindings/CaptureScope'
import type { CompareCategory } from './bindings/CompareCategory'
import type { CompareRow } from './bindings/CompareRow'
import type { CategoryCount } from './bindings/CategoryCount'
import type { ExportReport } from './bindings/ExportReport'
import type { OmitReason } from './bindings/OmitReason'
import type { PlanCategory } from './bindings/PlanCategory'
import type { PlanNote } from './bindings/PlanNote'
import type { RestoreCounts } from './bindings/RestoreCounts'
import type { RestoreReport } from './bindings/RestoreReport'
import type { RestoreWarning } from './bindings/RestoreWarning'
import type { SnapshotHeader } from './bindings/SnapshotHeader'
import type { SnapshotKeyRow } from './bindings/SnapshotKeyRow'
import type { SnapshotScope } from './bindings/SnapshotScope'
import type { SnapshotSummary } from './bindings/SnapshotSummary'
import type { UndoUnavailable } from './bindings/UndoUnavailable'
import type { SkipReason } from './bindings/SkipReason'
import { displayBytes, formatBytes, formatTtl, KEY_TYPES, typeColor } from './keys'

export const fmt = (n: number) => n.toLocaleString()
export const MiB = 1024 * 1024
export const GiB = 1024 * MiB
/** "6.4 s" */
export const seconds = (ms: number) => `${(ms / 1000).toFixed(1)} s`
const plural = (n: number, one: string, many = `${one}s`) => `${fmt(n)} ${n === 1 ? one : many}`

// ------------------------------------------------------------------ dates

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']
const pad = (n: number) => String(n).padStart(2, '0')
/** "28 Nov 14:03" (local time). */
export function shortDateTime(ms: number): string {
  const d = new Date(ms)
  return `${d.getDate()} ${MONTHS[d.getMonth()]} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}
/** "28 Nov 2026 14:03:11" (local time). */
export function longDateTime(ms: number): string {
  const d = new Date(ms)
  return `${d.getDate()} ${MONTHS[d.getMonth()]} ${d.getFullYear()} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}
/** "14:03:11" */
export function timeOfDay(ms: number): string {
  const d = new Date(ms)
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}
/** Library age column: now · 5m · 3h · 2d · 28 Nov · 28 Nov 2025. */
export function formatAge(ms: number, now: number): string {
  const s = Math.max(0, (now - ms) / 1000)
  if (s < 60) return 'now'
  if (s < 3600) return `${Math.floor(s / 60)}m`
  if (s < 86400) return `${Math.floor(s / 3600)}h`
  if (s < 7 * 86400) return `${Math.floor(s / 86400)}d`
  const d = new Date(ms)
  const same = d.getFullYear() === new Date(now).getFullYear()
  return `${d.getDate()} ${MONTHS[d.getMonth()]}${same ? '' : ` ${d.getFullYear()}`}`
}
/** Age tooltip: local date and time + UTC ISO. */
export const ageTitle = (ms: number) => `${longDateTime(ms)} · ${new Date(ms).toISOString()}`
/** "3h ago" for the detail header. */
export function agoText(ms: number, now: number): string {
  const a = formatAge(ms, now)
  return a === 'now' ? 'just now' : /^\d+[mhd]$/.test(a) ? `${a} ago` : a
}

// ------------------------------------------------------------------ state badges

export type BadgeState = SnapshotSummary['state'] | 'file_missing'
export const STATE_META: Record<BadgeState, { label: string; color: string; icon: string }> = {
  complete: { label: 'Complete', color: 'var(--kh-env-dev)', icon: 'pi-check-circle' },
  incomplete: { label: 'Incomplete', color: 'var(--kh-env-stg)', icon: 'pi-exclamation-triangle' },
  stopped: { label: 'Stopped', color: 'var(--kh-muted)', icon: 'pi-stop-circle' },
  truncated: { label: 'Truncated', color: 'var(--kh-env-stg)', icon: 'pi-ellipsis-h' },
  file_missing: { label: 'File missing', color: 'var(--kh-danger)', icon: 'pi-exclamation-circle' },
}
/** Precedence: FILE MISSING > STOPPED > TRUNCATED > INCOMPLETE > COMPLETE (the engine orders the rest). */
export function stateOf(s: Pick<SnapshotSummary, 'state' | 'file_status'>): BadgeState {
  return s.file_status === 'missing' ? 'file_missing' : s.state
}
export function stateTooltip(s: SnapshotSummary): string {
  switch (stateOf(s)) {
    case 'complete':
      return 'Every key in scope was captured'
    case 'stopped':
      return `Stopped — ${fmt(s.key_count)} of ${fmt(s.planned_keys)} keys`
    case 'truncated':
      return `Stopped at the limit of ${fmt(s.planned_keys)} keys`
    case 'file_missing':
      return 'The snapshot file is missing'
    case 'incomplete': {
      const skipped = s.planned_keys - s.key_count
      return skipped > 0 ? `${plural(skipped, 'key')} skipped` : 'Key list incomplete'
    }
  }
}
/** AUTO / IMPORTED label (text only, next to the badge). */
export function kindLabel(s: Pick<SnapshotSummary, 'kind' | 'imported'>): { text: string; color: string; title: string } | null {
  if (s.kind === 'automatic') return { text: 'AUTO', color: 'var(--kh-accent)', title: 'Automatic undo copy' }
  if (s.imported) return { text: 'IMPORTED', color: 'var(--kh-muted)', title: 'Imported from a file' }
  return null
}

// ------------------------------------------------------------------ scope labels

/** Short scope for names and the library: "Whole db" · "user:*" · "key user:1" · operation. */
export function scopeLabel(s: Pick<SnapshotSummary, 'scope' | 'operation'>): string {
  const sc = s.scope
  switch (sc.kind) {
    case 'db':
      return 'Whole db'
    case 'pattern':
      return `${sc.pattern ? displayBytes(sc.pattern) : '*'}${sc.type_filter ? ` · ${sc.type_filter}` : ''}`
    case 'key':
      return `key ${sc.key ? displayBytes(sc.key) : ''}`
    case 'key_list':
      return s.operation?.label ?? 'key list'
  }
}
/** Detail header line 2 scope text. */
export function scopeText(s: Pick<SnapshotSummary, 'scope' | 'operation'>): string {
  const sc = s.scope
  switch (sc.kind) {
    case 'db':
      return 'whole database'
    case 'pattern':
      return `keys matching ${sc.pattern ? displayBytes(sc.pattern) : '*'}${sc.type_filter ? ` · type ${sc.type_filter}` : ''}`
    case 'key':
      return `key ${sc.key ? displayBytes(sc.key) : ''}`
    case 'key_list':
      return `keys changed by ${s.operation?.label ?? 'an operation'}`
  }
}
/** Mirror and only-live need a scope that can be scanned live. */
export const scannableScope = (sc: SnapshotScope) => sc.kind === 'db' || sc.kind === 'pattern'

/** The count part of a library row. */
export function countText(s: SnapshotSummary): string {
  switch (s.state) {
    case 'complete':
      return plural(s.key_count, 'key')
    case 'stopped':
      return `Stopped — ${fmt(s.key_count)} of ${fmt(s.planned_keys)} keys`
    case 'truncated':
      return `Truncated at ${plural(s.planned_keys, 'key')}`
    case 'incomplete': {
      const skipped = s.planned_keys - s.key_count
      return skipped > 0 ? `${plural(s.key_count, 'key')} · ${fmt(skipped)} skipped` : `${plural(s.key_count, 'key')} · key list incomplete`
    }
  }
}
/** Library row line 2. */
export function summaryLine(s: SnapshotSummary, opts: { allConnections?: boolean } = {}): string {
  const scope = scopeLabel(s)
  if (s.file_status === 'missing') return `${scope} · db ${s.db} · file missing`
  let prefix = ''
  if (!s.source_profile_exists) prefix = `from deleted connection ${s.source_name} · `
  else if (opts.allConnections) prefix = `${s.source_name} · `
  return `${prefix}${scope} · db ${s.db} · ${countText(s)} · ${formatBytes(s.size_bytes)}`
}

/** Prefilled capture name: "user:* · db 2 · 28 Nov 14:03". */
export function defaultName(scope: CaptureScope, db: number, now: number, cluster = false, keyText = ''): string {
  const when = shortDateTime(now)
  if (scope.kind === 'db') return cluster ? `Whole cluster · ${when}` : `Whole db ${db} · ${when}`
  const where = cluster ? 'cluster' : `db ${db}`
  if (scope.kind === 'key') return `Key ${keyText} · ${where} · ${when}`
  const p = 'text' in scope.pattern ? scope.pattern.text : keyText
  return `${p}${scope.type_filter ? ` · ${scope.type_filter}` : ''} · ${where} · ${when}`
}

// ------------------------------------------------------------------ key viewer

/** Type column: core types by name; DUMP = MODULE; TTL-only = TTL; absent = ABSENT. */
export function typeLabel(row: Pick<SnapshotKeyRow, 'key_type' | 'record' | 'module'>): { text: string; color: string; title: string } {
  if (row.record === 'dump') return { text: 'MODULE', color: 'var(--kh-t-other)', title: `${row.key_type}${row.module ? `, module ${row.module}` : ''}` }
  if (row.record === 'ttl_only') return { text: 'TTL', color: 'var(--kh-muted)', title: `TTL only (${row.key_type})` }
  if (row.record === 'absent') return { text: 'ABSENT', color: 'var(--kh-muted)', title: 'Did not exist before the change' }
  if ((KEY_TYPES as readonly string[]).includes(row.key_type)) return { text: row.key_type, color: typeColor(row.key_type), title: row.key_type }
  return { text: 'MODULE', color: 'var(--kh-t-other)', title: row.key_type }
}
/** TTL column: static TTL at capture, "~" when approximate, "expired" when past. */
export function ttlCell(row: Pick<SnapshotKeyRow, 'expiry_ms' | 'ttl_ms_at_read' | 'ttl_approximate'>, now: number): { text: string; expired: boolean; title: string } {
  if (row.expiry_ms === null || row.ttl_ms_at_read < 0) return { text: '∞', expired: false, title: 'No expiry' }
  const left = formatTtl(row.ttl_ms_at_read)
  const title = `Expires ${longDateTime(row.expiry_ms)} (source server clock) · ${left} left at capture`
  if (row.expiry_ms < now) return { text: 'expired', expired: true, title }
  return { text: `${row.ttl_approximate ? '~' : ''}${left}`, expired: false, title }
}
export const SKIP_META: Record<SkipReason, { text: string; color: string }> = {
  too_large: { text: 'too large', color: 'var(--kh-env-stg)' },
  forbidden: { text: 'forbidden (NOPERM)', color: 'var(--kh-env-stg)' },
  unsupported: { text: 'unsupported', color: 'var(--kh-muted)' },
  error: { text: 'error', color: 'var(--kh-danger)' },
}
export function skipText(reason: SkipReason | null, detail: string | null): string {
  if (!reason) return ''
  if (reason === 'too_large') return detail ? `too large (${detail})` : 'too large'
  if (reason === 'error') return `error: ${detail ?? 'server error'}`
  return SKIP_META[reason].text
}

/** One completeness line. `tone` maps to a color in the component. */
export interface CompletenessLine { icon: string; text: string; tone: 'warn' | 'muted' | 'amber'; showSkipped?: boolean }
export function completenessLines(h: SnapshotHeader): { lines: CompletenessLine[]; muted: CompletenessLine[] } {
  const c = h.completeness
  const sk = c.skipped
  const lines: CompletenessLine[] = []
  if (c.stopped) lines.push({ icon: 'pi-stop-circle', text: `Stopped by you after ${fmt(c.captured)} of ${fmt(c.planned_keys)} keys.`, tone: 'warn' })
  if (c.truncated) lines.push({ icon: 'pi-ellipsis-h', text: `Truncated: the key list stopped at the limit of ${fmt(h.limits.max_keys)} keys. More keys matched.`, tone: 'warn' })
  if (!c.key_list_complete && !c.truncated && !c.stopped) {
    const where = h.nodes.length > 1 ? h.nodes.map(([a]) => a).join(', ') : 'the server'
    lines.push({ icon: 'pi-exclamation-triangle', text: `Key list incomplete: the scan did not reach the end on ${where}.`, tone: 'warn' })
  }
  if (sk.too_large > 0) lines.push({ icon: 'pi-exclamation-triangle', text: `${plural(sk.too_large, 'key')} skipped: larger than ${formatBytes(h.limits.max_value_bytes)}.`, tone: 'warn' })
  if (sk.forbidden > 0) lines.push({ icon: 'pi-shield', text: `${plural(sk.forbidden, 'key')} skipped: forbidden by ACL (NOPERM).`, tone: 'warn' })
  if (sk.unsupported > 0) lines.push({ icon: 'pi-ban', text: `${plural(sk.unsupported, 'key')} skipped: no typed form and DUMP was refused.`, tone: 'warn' })
  if (sk.error > 0) lines.push({ icon: 'pi-times-circle', text: `${plural(sk.error, 'key')} skipped: server error.`, tone: 'warn' })
  if (skippedTotal(h) > 0) lines.push({ icon: 'pi-list', text: 'Show skipped keys', tone: 'warn', showSkipped: true })
  if (h.warnings.includes('topology_changed')) lines.push({ icon: 'pi-sitemap', text: 'Cluster topology changed during the capture.', tone: 'warn' })
  if (h.warnings.includes('failover')) lines.push({ icon: 'pi-sync', text: 'A failover happened during the capture. No key appears twice.', tone: 'warn' })
  const muted: CompletenessLine[] = []
  if (c.vanished > 0) muted.push({ icon: 'pi-minus-circle', text: `${plural(c.vanished, 'key')} vanished before their value was read (deleted or expired meanwhile).`, tone: 'muted' })
  if (c.read_in_pages > 0) muted.push({ icon: 'pi-clone', text: `${plural(c.read_in_pages, 'key')} read in pages.`, tone: 'muted' })
  if (c.changed_while_reading > 0) muted.push({ icon: 'pi-sync', text: `${plural(c.changed_while_reading, 'key')} changed while being read.`, tone: 'amber' })
  return { lines, muted }
}
export function skippedTotal(h: SnapshotHeader): number {
  const s = h.completeness.skipped
  return s.too_large + s.forbidden + s.unsupported + s.error
}

// ------------------------------------------------------------------ compare

export const COMPARE_ORDER: CompareCategory[] = ['value_differs', 'type_differs', 'ttl_differs', 'only_in_snapshot', 'only_live', 'identical']
export const COMPARE_META: Record<CompareCategory, { chip: string; row: string; color: string; icon: string; title: string }> = {
  value_differs: { chip: 'Value differs', row: 'VALUE', color: 'var(--kh-env-stg)', icon: 'pi-pencil', title: 'Same key and type, different value' },
  type_differs: { chip: 'Type differs', row: 'TYPE', color: 'var(--kh-env-stg)', icon: 'pi-sync', title: 'The key has another type live' },
  ttl_differs: { chip: 'TTL differs', row: 'TTL', color: 'var(--kh-env-stg)', icon: 'pi-clock', title: 'Only presence or expiry more than 1 s apart' },
  only_in_snapshot: { chip: 'Only in snapshot', row: 'SNAP ONLY', color: 'var(--kh-accent)', icon: 'pi-minus-circle', title: 'Deleted since the snapshot' },
  only_live: { chip: 'Only live', row: 'LIVE ONLY', color: 'var(--kh-env-dev)', icon: 'pi-plus-circle', title: 'Added since the snapshot' },
  identical: { chip: 'Identical', row: 'SAME', color: 'var(--kh-muted)', icon: 'pi-equals', title: 'No difference' },
}
export const DIFF_CATEGORIES = COMPARE_ORDER.filter((c) => c !== 'identical')

const ttlOf = (expiry: number | null, now: number) => (expiry === null ? '∞' : formatTtl(Math.max(0, expiry - now)))
/** Change column text. */
export function changeText(r: Pick<CompareRow, 'category' | 'snap_type' | 'live_type' | 'snap_expiry_ms' | 'live_expiry_ms' | 'change'>, now: number): string {
  const c = r.change
  switch (r.category) {
    case 'only_in_snapshot':
      return 'deleted since'
    case 'only_live':
      return 'added since'
    case 'identical':
      return ''
    case 'type_differs':
      return `${r.snap_type ?? '?'} → ${r.live_type ?? '?'}`
    case 'ttl_differs':
      return `${ttlOf(r.snap_expiry_ms, now)} → ${ttlOf(r.live_expiry_ms, now)}`
    case 'value_differs': {
      if (c.serialized) return 'serialized form'
      const t = r.snap_type
      if (t === 'string') return `${formatBytes(c.snap_len ?? 0)} → ${formatBytes(c.live_len ?? 0)}`
      if (t === 'list') return c.first_diff_index !== null ? `from #${c.first_diff_index}` : `${c.snap_len ?? '?'} → ${c.live_len ?? '?'} items`
      if (t === 'stream') return c.added ? `+${fmt(c.added)} entries` : c.removed ? `−${fmt(c.removed)} entries` : 'metadata'
      if (t === 'zset' && !c.added && !c.removed && c.changed) return `~${fmt(c.changed)} scores`
      const unit = t === 'hash' ? 'fields' : 'members'
      const parts = `+${fmt(c.added)} −${fmt(c.removed)} ~${fmt(c.changed)} ${unit}`
      return c.field_ttls ? `${parts} · ${fmt(c.field_ttls)} field TTLs` : parts
    }
  }
}

// ------------------------------------------------------------------ restore plan

export const PLAN_ORDER: PlanCategory[] = ['create', 'overwrite', 'ttl_only', 'delete', 'identical', 'skip', 'expired', 'not_restorable']
export const WRITE_CATEGORIES: PlanCategory[] = ['create', 'overwrite', 'ttl_only', 'delete']
export const PLAN_META: Record<PlanCategory, { label: string; row: string; color: string; icon: string; write: boolean }> = {
  create: { label: 'Create', row: 'CREATE', color: 'var(--kh-env-dev)', icon: 'pi-plus-circle', write: true },
  overwrite: { label: 'Overwrite', row: 'OVERWRITE', color: 'var(--kh-env-stg)', icon: 'pi-pencil', write: true },
  ttl_only: { label: 'TTL only', row: 'TTL ONLY', color: 'var(--kh-env-stg)', icon: 'pi-clock', write: true },
  delete: { label: 'Delete', row: 'DELETE', color: 'var(--kh-danger)', icon: 'pi-trash', write: true },
  identical: { label: 'Identical', row: 'SAME', color: 'var(--kh-muted)', icon: 'pi-equals', write: false },
  skip: { label: 'Skip (exists)', row: 'SKIP', color: 'var(--kh-muted)', icon: 'pi-angle-double-right', write: false },
  expired: { label: 'Expired since capture', row: 'EXPIRED', color: 'var(--kh-muted)', icon: 'pi-hourglass', write: false },
  not_restorable: { label: 'Not restorable here', row: 'NOT HERE', color: 'var(--kh-env-stg)', icon: 'pi-ban', write: false },
}
export const TTL_POLICIES = [
  { value: 'original', label: 'Original expiry time', hint: 'Keys whose expiry has passed are not restored' },
  { value: 'remaining', label: 'Remaining TTL at capture', hint: 'The clock restarts from the TTL each key had at capture' },
  { value: 'none', label: 'No expiry', hint: 'Restored keys never expire' },
] as const
export const CONFLICT_POLICIES = [
  { value: 'missing_only', label: 'Missing only', hint: 'Keys that already exist are left alone. A key created after the preview is skipped too (RENAMENX).' },
  { value: 'overwrite_different', label: 'Overwrite different', hint: 'Existing keys that differ are replaced in full (value and TTL). Identical keys are never written.' },
] as const

/** Checkbox state of a write category. */
export function categoryCheck(c: CategoryCount): 'all' | 'none' | 'some' {
  if (c.total === 0 || c.selected === 0) return 'none'
  return c.selected >= c.total ? 'all' : 'some'
}
/** Changes that could be selected (writes). */
export const actionable = (c: RestoreCounts) => WRITE_CATEGORIES.reduce((n, k) => n + c[k].total, 0)
/** Selected writes / deletes, as the confirm step counts them. */
export function selectedSplit(c: RestoreCounts): { writes: number; deletes: number; create: number; overwrite: number; ttl: number } {
  return { writes: c.create.selected + c.overwrite.selected + c.ttl_only.selected, deletes: c.delete.selected, create: c.create.selected, overwrite: c.overwrite.selected, ttl: c.ttl_only.selected }
}
/** Selection changes existing keys: an undo copy is needed (or "without undo"). */
export const needsUndo = (c: RestoreCounts) => c.overwrite.selected + c.ttl_only.selected + c.delete.selected > 0
/** "99 of 103 changes selected · 3 deletes" */
export function selectionText(c: RestoreCounts): string {
  const d = c.delete.selected
  return `${fmt(c.selected)} of ${fmt(actionable(c))} changes selected${d ? ` · ${plural(d, 'delete')}` : ''}`
}
export function continueLabel(c: RestoreCounts): string {
  return `Continue (${plural(c.selected, 'change')}) ›`
}
/** Primary button on the confirm step. */
export function restoreButtonLabel(c: RestoreCounts, mode: 'restore' | 'undo'): { label: string; danger: boolean } {
  const { writes, deletes } = selectedSplit(c)
  const del = deletes > 0 ? `, delete ${fmt(deletes)}` : ''
  if (mode === 'undo') return { label: `Undo: restore ${plural(writes, 'key')}${del}`, danger: deletes > 0 }
  if (deletes > 0 && writes === 0) return { label: `Delete ${plural(deletes, 'key')}`, danger: true }
  return { label: `Restore ${plural(writes, 'key')}${del}`, danger: deletes > 0 }
}

/** Typed-count rule shared with BulkDialog: spaces, commas and dots are ignored. */
export function confirmMatches(typed: string, n: number): boolean {
  return typed.replace(/[\s,.]/g, '') === String(n)
}
/** The typed count as the engine checks it (`null`: nothing typed or not a number). */
export function typedCount(typed: string | undefined): number | null {
  const s = (typed ?? '').replace(/[\s,.]/g, '')
  return /^\d+$/.test(s) ? Number(s) : null
}
export interface ConfirmNeed { kind: 'production' | 'mirror'; n: number; label: string }
/**
 * Which typed confirmations a restore needs:
 * production → writes + deletes; mirror deletions → their count on every environment.
 * Undo deletions of created keys are not mirror deletions (production only).
 */
export function confirmNeeds(o: { production: boolean; mirror: boolean; undo: boolean; writes: number; deletes: number }): ConfirmNeed[] {
  const out: ConfirmNeed[] = []
  const total = o.writes + o.deletes
  if (o.production && total > 0) out.push({ kind: 'production', n: total, label: `Type ${fmt(total)} to confirm on production` })
  if (o.mirror && !o.undo && o.deletes > 0) out.push({ kind: 'mirror', n: o.deletes, label: `Type ${fmt(o.deletes)} to confirm deleting ${plural(o.deletes, 'key')} that ${o.deletes === 1 ? "isn't" : "aren't"} in the snapshot` })
  return out
}
export function confirmsSatisfied(needs: ConfirmNeed[], typed: Partial<Record<ConfirmNeed['kind'], string>>): boolean {
  return needs.every((n) => confirmMatches(typed[n.kind] ?? '', n.n))
}

export function planNoteMeta(n: PlanNote | null): { icon: string; color: string; title: string } | null {
  if (!n) return null
  switch (n.kind) {
    case 'field_ttls_dropped':
      return { icon: 'pi-stopwatch', color: 'var(--kh-env-stg)', title: 'field TTLs dropped' }
    case 'stream_meta_dropped':
      return { icon: 'pi-info-circle', color: 'var(--kh-muted)', title: 'stream metadata dropped' }
    case 'dump_may_fail':
      return { icon: 'pi-box', color: 'var(--kh-muted)', title: 'RESTORE may fail per key' }
    case 'expired_since_change':
      return { icon: 'pi-hourglass', color: 'var(--kh-env-stg)', title: 'original expiry has passed: deleted, as it would have expired' }
    case 'not_restorable':
      return { icon: 'pi-ban', color: 'var(--kh-env-stg)', title: n.reason }
  }
}
/** "∞", "1h 0m", "—" (TTL after the restore). */
export function ttlAfterText(category: PlanCategory, ttlAfterMs: number | null): string {
  if (!PLAN_META[category].write || category === 'delete') return '—'
  return ttlAfterMs === null ? '∞' : formatTtl(ttlAfterMs)
}

/** One line per warning. `control` names the inline control the dialog renders. */
export function warningLine(w: RestoreWarning, server: string): { text: string; icon: string; tone: 'warn' | 'info'; control?: 'field_ttls' | 'try_dump' | 'use_remaining' } {
  switch (w.kind) {
    case 'field_ttls_unsupported':
      return { text: `${plural(w.keys, 'hash', 'hashes')} ${w.keys === 1 ? 'has' : 'have'} field TTLs; ${server} ${w.target_version ?? ''} supports them from 7.4.`.replace(/ {2}/g, ' '), icon: 'pi-exclamation-triangle', tone: 'warn', control: 'field_ttls' }
    case 'stream_meta_dropped':
      return { text: `${plural(w.keys, 'stream')}: ENTRIESREAD, ENTRIESADDED and MAXDELETEDID need Redis 7.0; they are dropped and reported.`, icon: 'pi-exclamation-triangle', tone: 'warn' }
    case 'stream_pending':
      return { text: `${displayBytes(w.key)}: ${plural(w.pending, 'pending entry', 'pending entries')} and ${plural(w.consumers, 'consumer')} are not restored (counts only).`, icon: 'pi-info-circle', tone: 'info' }
    case 'dump_not_restorable':
      return { text: `${plural(w.keys, 'module key')} can't be restored here (${w.reason}).`, icon: 'pi-exclamation-triangle', tone: 'warn', control: 'try_dump' }
    case 'dump_may_fail':
      return { text: `${plural(w.keys, 'module key')} will be tried with RESTORE; it may fail per key.`, icon: 'pi-box', tone: 'info', control: 'try_dump' }
    case 'restore_forbidden':
      return { text: `RESTORE is forbidden for this user (ACL): ${plural(w.keys, 'module key')} can't be restored.`, icon: 'pi-shield', tone: 'warn' }
    case 'cluster_target':
      return { text: 'Cluster targets use db 0. Keys are written to the node that owns their slot.', icon: 'pi-info-circle', tone: 'info' }
    case 'snapshot_not_complete':
      return { text: `This snapshot is ${STATE_META[w.state].label.toLowerCase()}. Only captured keys are in the plan.`, icon: 'pi-exclamation-triangle', tone: 'warn' }
    case 'undo_expired': {
      const one = w.keys === 1
      return { text: `${plural(w.keys, 'key')}: the original expiry has passed since the change. Undo deletes ${one ? 'it' : 'them'}, as ${one ? 'it' : 'they'} would have expired.`, icon: 'pi-hourglass', tone: 'warn' }
    }
    case 'expired':
      return { text: `${plural(w.keys, 'key')}' original expiry has passed; they are not restored.`.replace("1 key' ", "1 key's "), icon: 'pi-hourglass', tone: 'info', control: 'use_remaining' }
    case 'read_failed':
      return { text: `${plural(w.keys, 'key')} could not be read on the target: ${w.message}`, icon: 'pi-exclamation-triangle', tone: 'warn' }
  }
}

// ------------------------------------------------------------------ restore report

export interface ReportRow { key: string; label: string; n: number; color: string }
export function reportRows(r: RestoreReport): ReportRow[] {
  const rows: ReportRow[] = [
    { key: 'created', label: 'Created', n: r.created, color: 'var(--kh-env-dev)' },
    { key: 'overwritten', label: 'Overwritten', n: r.overwritten, color: 'var(--kh-env-stg)' },
    { key: 'ttl_updated', label: 'TTL updated', n: r.ttl_updated, color: 'var(--kh-env-stg)' },
    { key: 'deleted', label: 'Deleted', n: r.deleted, color: 'var(--kh-danger)' },
    { key: 'already_gone', label: 'Already gone', n: r.already_gone, color: 'var(--kh-muted)' },
    { key: 'identical', label: 'Identical (not written)', n: r.identical, color: 'var(--kh-muted)' },
    { key: 'skipped', label: 'Skipped (existed)', n: r.skipped, color: 'var(--kh-muted)' },
    { key: 'skipped_created_after_preview', label: 'Skipped (created after the preview)', n: r.skipped_created_after_preview, color: 'var(--kh-muted)' },
    { key: 'expired', label: 'Expired since capture', n: r.expired, color: 'var(--kh-muted)' },
    { key: 'not_restorable', label: 'Not restorable here', n: r.not_restorable, color: 'var(--kh-muted)' },
    { key: 'failed', label: 'Failed', n: r.failed, color: 'var(--kh-danger)' },
    { key: 'outcome_unknown', label: 'Outcome unknown', n: r.outcome_unknown, color: 'var(--kh-env-stg)' },
    { key: 'not_attempted', label: 'Not attempted', n: r.not_attempted, color: 'var(--kh-muted)' },
  ]
  return rows.filter((x) => x.n > 0 || x.key === 'created')
}
/** Sum of every outcome; must equal `planned`. */
export function reportTotal(r: RestoreReport): number {
  return (
    r.created + r.overwritten + r.ttl_updated + r.deleted + r.already_gone + r.identical + r.skipped + r.skipped_created_after_preview +
    r.expired + r.not_restorable + r.failed + r.outcome_unknown + r.not_attempted
  )
}
export function reportTitle(r: RestoreReport): { text: string; icon: string; color: string } {
  const s = seconds(r.duration_ms)
  if (r.aborted) return { text: `Ended early after ${s}`, icon: 'pi-exclamation-triangle', color: 'var(--kh-env-stg)' }
  if (r.stopped) return { text: `Stopped after ${s}`, icon: 'pi-stop-circle', color: 'var(--kh-muted)' }
  return { text: `Finished in ${s}`, icon: 'pi-check-circle', color: 'var(--kh-env-dev)' }
}
export interface ReportContext {
  snapshot: string
  source: string
  sourceVersion: string | null
  target: string
  targetVersion: string | null
  policy: string
  errorLabel: (kind: string) => string
}
/** Plain-text report for the clipboard. */
export function reportText(r: RestoreReport, ctx: ReportContext): string {
  const total = reportTotal(r)
  const lines = [
    'KeyHarbor restore report',
    `Snapshot: ${ctx.snapshot} (${ctx.source}${ctx.sourceVersion ? `, redis ${ctx.sourceVersion}` : ''})`,
    `Target:   ${ctx.target}${ctx.targetVersion ? ` (redis ${ctx.targetVersion})` : ''}`,
    `Policy:   ${ctx.policy}`,
    `Result:   ${reportTitle(r).text}`,
    [
      `Created ${r.created}`,
      `Overwritten ${r.overwritten}`,
      `TTL updated ${r.ttl_updated}`,
      `Deleted ${r.deleted}`,
      `Already gone ${r.already_gone}`,
      `Identical ${r.identical}`,
      `Skipped ${r.skipped + r.skipped_created_after_preview}`,
      `Expired ${r.expired}`,
      `Not restorable ${r.not_restorable}`,
      `Failed ${r.failed}`,
      `Outcome unknown ${r.outcome_unknown}`,
      `Not attempted ${r.not_attempted}`,
    ].join(' · '),
    `Total ${total} = planned ${r.planned}${total === r.planned ? '' : ' (does not match the plan)'}`,
  ]
  if (r.aborted) lines.push(`Ended by: ${ctx.errorLabel(r.aborted.kind)}: ${r.aborted.message}`)
  if (r.failures.length) {
    lines.push('Failures:')
    for (const f of r.failures) lines.push(`  ${displayBytes(f.key)} — ${ctx.errorLabel(f.error.kind)}: ${f.error.message}`)
  }
  return lines.join('\n')
}
export function policyText(o: { conflict: string; ttl: string; mirror: boolean; undo?: boolean }): string {
  const c = CONFLICT_POLICIES.find((x) => x.value === o.conflict)?.label ?? o.conflict
  const t = TTL_POLICIES.find((x) => x.value === o.ttl)?.label ?? o.ttl
  return `${c} · TTL: ${t}${o.undo ? ' · Undo' : ` · Mirror: ${o.mirror ? 'on' : 'off'}`}`
}

// ------------------------------------------------------------------ undo copies

/** "Undo won't be available: {reason}." text from the engine's reason. */
export function undoUnavailableText(u: UndoUnavailable): string {
  switch (u.reason) {
    case 'disabled':
      return 'automatic undo copies are off (Settings › Snapshots)'
    case 'too_many_keys':
      return `${fmt(u.keys)} keys is more than the undo limit of ${fmt(u.limit_keys)} keys`
    case 'too_large':
      return `the keys are larger than ${formatBytes(u.limit_bytes)} in total, the undo limit`
    case 'incomplete': {
      const s = u.skipped
      const parts = [s.forbidden && `forbidden by ACL: ${s.forbidden}`, s.unsupported && `unsupported: ${s.unsupported}`, s.error && `errors: ${s.error}`, s.too_large && `too large: ${s.too_large}`].filter(Boolean)
      const n = s.forbidden + s.unsupported + s.error + s.too_large
      return `${plural(n, 'key')} could not be saved${parts.length ? ` (${parts.join(', ')})` : ''}`
    }
    case 'write_failed':
      return `the undo copy could not be written: ${u.message}`
  }
}
/** Operation label for an undo copy, e.g. "bulk delete of user:* — 1,204 keys". */
export function bulkOperationLabel(action: BulkAction, pattern: string, n: number): string {
  const keys = plural(n, 'key')
  switch (action.kind) {
    case 'delete':
      return `bulk delete of ${pattern} — ${keys}`
    case 'expire':
      return `bulk Set TTL ${formatTtl(action.ttl_ms)} on ${pattern} — ${keys}`
    case 'persist':
      return `bulk Remove TTL on ${pattern} — ${keys}`
  }
}
/** Result toast summary. */
export function bulkToastSummary(action: BulkAction, done: number): string {
  switch (action.kind) {
    case 'delete':
      return `Deleted ${plural(done, 'key')}`
    case 'expire':
      return `Set TTL ${formatTtl(action.ttl_ms)} on ${plural(done, 'key')}`
    case 'persist':
      return `Removed TTL from ${plural(done, 'key')}`
  }
}
export function restoreToastSummary(r: RestoreReport): string {
  const n = r.created + r.overwritten + r.ttl_updated
  return `Restored ${plural(n, 'key')}${r.deleted ? `, deleted ${fmt(r.deleted)}` : ''}`
}

/** Automatic snapshots the retention limits would delete now (mirrors kh-storage). Input: newest first. */
export function retentionExcess<T extends { size_bytes: number }>(autosNewestFirst: T[], keepCount: number, keepBytes: number): T[] {
  let kept = 0
  let bytes = 0
  const out: T[] = []
  for (const s of autosNewestFirst) {
    if (kept < keepCount && bytes + s.size_bytes <= keepBytes) {
      kept++
      bytes += s.size_bytes
    } else out.push(s)
  }
  return out.reverse()
}

// ------------------------------------------------------------------ export

export const OMIT_TEXT: Record<OmitReason, string> = {
  module_key: 'module key (needs the same version)',
  expired: 'expired since capture',
  field_ttls_dropped: 'hash-field TTLs dropped',
  stream_meta_dropped: 'stream metadata dropped (target 6.2)',
  no_value: 'no value (TTL-only or absent record)',
}
/** "Left out: 3 module keys, 2 expired keys. Exported without field TTLs: 1 key." */
export function omissionSummary(r: Pick<ExportReport, 'counts_by_reason'>): string {
  const left: string[] = []
  const kept: string[] = []
  for (const [reason, n] of r.counts_by_reason) {
    if (!n) continue
    if (reason === 'module_key') left.push(plural(n, 'module key'))
    else if (reason === 'expired') left.push(plural(n, 'expired key'))
    else if (reason === 'no_value') left.push(plural(n, 'key without a value', 'keys without a value'))
    else if (reason === 'field_ttls_dropped') kept.push(`Exported without field TTLs: ${plural(n, 'key')}.`)
    else if (reason === 'stream_meta_dropped') kept.push(`Exported without stream metadata: ${plural(n, 'stream')}.`)
  }
  return [left.length ? `Left out: ${left.join(', ')}.` : '', ...kept].filter(Boolean).join(' ')
}
/** "3f9a…c21e" */
export const shortHash = (h: string) => (h.length > 8 ? `${h.slice(0, 4)}…${h.slice(-4)}` : h)

/** "42%" while a library file's checksum is checked before compare / restore. */
export function checkedPct(p: { bytes: number; bytesTotal: number }): string {
  return p.bytesTotal > 0 ? `${Math.min(100, Math.floor((p.bytes / p.bytesTotal) * 100))}%` : ''
}
