import { describe, expect, it } from 'vitest'
import type { RestoreCounts } from './bindings/RestoreCounts'
import type { RestoreReport } from './bindings/RestoreReport'
import type { SnapshotSummary } from './bindings/SnapshotSummary'
import type { SnapshotHeader } from './bindings/SnapshotHeader'
import {
  bulkOperationLabel,
  bulkToastSummary,
  categoryCheck,
  changeText,
  completenessLines,
  confirmMatches,
  typedCount,
  confirmNeeds,
  confirmsSatisfied,
  continueLabel,
  countText,
  defaultName,
  formatAge,
  kindLabel,
  omissionSummary,
  policyText,
  reportRows,
  reportText,
  reportTotal,
  restoreButtonLabel,
  retentionExcess,
  scopeLabel,
  selectionText,
  shortHash,
  stateOf,
  summaryLine,
  ttlCell,
  typeLabel,
  undoUnavailableText,
  warningLine,
  needsUndo,
} from './snapshots'

const blob = (s: string) => ({ b64: btoa(s), len: s.length, truncated: false })
function summary(over: Partial<SnapshotSummary> = {}): SnapshotSummary {
  return {
    id: 's1', name: 'user:* · db 2', note: null, kind: 'manual', imported: false, operation: null,
    source_profile_id: 'p', source_name: 'Orders', source_profile_exists: true, address: '127.0.0.1:6379',
    server_version: '8.2.1', topology: 'standalone', db: 2,
    scope: { kind: 'pattern', pattern: blob('user:*'), type_filter: null, key: null },
    created_ms: 0, duration_ms: 6400, key_count: 12431, planned_keys: 12431, size_bytes: 2048,
    state: 'complete', file_status: 'ok', file_hash: 'abcdef0123456789', file_name: 's1.khsnap', ...over,
  }
}
const cc = (total: number, selected = 0) => ({ total, selected })
function counts(over: Partial<RestoreCounts> = {}): RestoreCounts {
  const c: RestoreCounts = {
    create: cc(90, 90), overwrite: cc(6, 6), ttl_only: cc(2, 0), delete: cc(5, 3), identical: cc(4), skip: cc(10),
    expired: cc(1), not_restorable: cc(3), total: 121, selected: 99, planned: 117, ...over,
  }
  return c
}
function report(over: Partial<RestoreReport> = {}): RestoreReport {
  return {
    planned: 118, created: 90, overwritten: 6, ttl_updated: 0, deleted: 3, already_gone: 0, identical: 4, skipped: 10,
    skipped_created_after_preview: 1, expired: 1, not_restorable: 3, failed: 0, outcome_unknown: 0, not_attempted: 0,
    failures: [], stopped: false, aborted: null, dropped: { field_ttls: 0, stream_meta: 0, pending_groups: 0 },
    undo_snapshot_id: null, duration_ms: 4200, ...over,
  }
}

describe('ages and names', () => {
  const now = new Date(2026, 10, 28, 17, 0, 0).getTime()
  it('formats the library age column', () => {
    expect(formatAge(now - 30_000, now)).toBe('now')
    expect(formatAge(now - 5 * 60_000, now)).toBe('5m')
    expect(formatAge(now - 3 * 3600_000, now)).toBe('3h')
    expect(formatAge(now - 2 * 86400_000, now)).toBe('2d')
    expect(formatAge(new Date(2026, 9, 12).getTime(), now)).toBe('12 Oct')
    expect(formatAge(new Date(2025, 10, 28).getTime(), now)).toBe('28 Nov 2025')
  })
  it('prefills capture names per scope', () => {
    const at = new Date(2026, 10, 28, 14, 3).getTime()
    expect(defaultName({ kind: 'db' }, 2, at)).toBe('Whole db 2 · 28 Nov 14:03')
    expect(defaultName({ kind: 'db' }, 0, at, true)).toBe('Whole cluster · 28 Nov 14:03')
    expect(defaultName({ kind: 'pattern', pattern: { text: 'user:*' }, type_filter: null }, 2, at)).toBe('user:* · db 2 · 28 Nov 14:03')
    expect(defaultName({ kind: 'pattern', pattern: { text: 'user:*' }, type_filter: 'hash' }, 2, at)).toBe('user:* · hash · db 2 · 28 Nov 14:03')
    expect(defaultName({ kind: 'key', key: { text: 'user:1' } }, 2, at, false, 'user:1')).toBe('Key user:1 · db 2 · 28 Nov 14:03')
  })
})

describe('state badge and library rows', () => {
  it('applies the state precedence with file missing first', () => {
    expect(stateOf(summary())).toBe('complete')
    expect(stateOf(summary({ state: 'stopped', file_status: 'missing' }))).toBe('file_missing')
    expect(stateOf(summary({ state: 'truncated' }))).toBe('truncated')
  })
  it('labels kinds', () => {
    expect(kindLabel(summary())).toBeNull()
    expect(kindLabel(summary({ kind: 'automatic' }))?.text).toBe('AUTO')
    expect(kindLabel(summary({ imported: true }))?.text).toBe('IMPORTED')
  })
  it('builds count texts per state', () => {
    expect(countText(summary())).toBe('12,431 keys')
    expect(countText(summary({ state: 'stopped', key_count: 41200, planned_keys: 100000 }))).toBe('Stopped — 41,200 of 100,000 keys')
    expect(countText(summary({ state: 'truncated', key_count: 100000, planned_keys: 100000 }))).toBe('Truncated at 100,000 keys')
    expect(countText(summary({ state: 'incomplete', key_count: 12428, planned_keys: 12431 }))).toBe('12,428 keys · 3 skipped')
  })
  it('builds the line-2 summary with prefixes', () => {
    expect(summaryLine(summary())).toBe('user:* · db 2 · 12,431 keys · 2.0 KB')
    expect(summaryLine(summary(), { allConnections: true })).toBe('Orders · user:* · db 2 · 12,431 keys · 2.0 KB')
    expect(summaryLine(summary({ source_profile_exists: false }))).toMatch(/^from deleted connection Orders · /)
    expect(summaryLine(summary({ file_status: 'missing' }))).toBe('user:* · db 2 · file missing')
  })
  it('labels scopes', () => {
    expect(scopeLabel(summary({ scope: { kind: 'db', pattern: null, type_filter: null, key: null } }))).toBe('Whole db')
    expect(scopeLabel(summary({ scope: { kind: 'key', pattern: null, type_filter: null, key: blob('user:1') } }))).toBe('key user:1')
    expect(scopeLabel(summary({ scope: { kind: 'key_list', pattern: null, type_filter: null, key: null }, operation: { kind: 'bulk_delete', label: 'bulk delete of cart:*' } }))).toBe('bulk delete of cart:*')
  })
})

describe('key viewer cells', () => {
  it('keeps the type column to core names or MODULE / TTL / ABSENT', () => {
    expect(typeLabel({ key_type: 'hash', record: 'value', module: null }).text).toBe('hash')
    expect(typeLabel({ key_type: 'ReJSON-RL', record: 'dump', module: 'ReJSON' })).toMatchObject({ text: 'MODULE', title: 'ReJSON-RL, module ReJSON' })
    expect(typeLabel({ key_type: 'string', record: 'ttl_only', module: null }).text).toBe('TTL')
    expect(typeLabel({ key_type: 'none', record: 'absent', module: null }).text).toBe('ABSENT')
    for (const t of ['MODULE', 'ABSENT', 'string', 'stream']) expect(t.length).toBeLessThanOrEqual(6) // fits w-12 at 10px
  })
  it('shows static TTLs, approximate and expired', () => {
    expect(ttlCell({ expiry_ms: null, ttl_ms_at_read: -1, ttl_approximate: false }, 0).text).toBe('∞')
    expect(ttlCell({ expiry_ms: 10_000_000, ttl_ms_at_read: 3_600_000, ttl_approximate: true }, 0).text).toBe('~1h 0m')
    expect(ttlCell({ expiry_ms: 10, ttl_ms_at_read: 3_600_000, ttl_approximate: false }, 100)).toMatchObject({ text: 'expired', expired: true })
  })
  it('lists completeness reasons in order', () => {
    const h = {
      limits: { max_keys: 100000, max_value_bytes: 64 * 1024 * 1024, page_elements: 10000 },
      nodes: [],
      warnings: ['failover'],
      completeness: {
        key_list_complete: true, truncated: false, stopped: true, planned_keys: 100000, captured: 41200, vanished: 2,
        skipped: { too_large: 1, forbidden: 3, unsupported: 0, error: 0 }, read_in_pages: 0, changed_while_reading: 1, not_read: 0,
      },
    } as unknown as SnapshotHeader
    const { lines, muted } = completenessLines(h)
    expect(lines.map((l) => l.text)).toEqual([
      'Stopped by you after 41,200 of 100,000 keys.',
      '1 key skipped: larger than 64.0 MB.',
      '3 keys skipped: forbidden by ACL (NOPERM).',
      'Show skipped keys',
      'A failover happened during the capture. No key appears twice.',
    ])
    expect(muted.map((l) => l.text)).toEqual(['2 keys vanished before their value was read (deleted or expired meanwhile).', '1 key changed while being read.'])
  })
})

describe('compare change column', () => {
  const change = { added: 2, removed: 0, changed: 1, field_ttls: 0, first_diff_index: null, snap_len: 17, live_len: 19, serialized: false, stream_meta: false, ttl_differs: false }
  const row = { category: 'value_differs' as const, snap_type: 'hash', live_type: 'hash', snap_expiry_ms: null, live_expiry_ms: null, change }
  it('describes each category', () => {
    expect(changeText(row, 0)).toBe('+2 −0 ~1 fields')
    expect(changeText({ ...row, snap_type: 'string' }, 0)).toBe('17 B → 19 B')
    expect(changeText({ ...row, snap_type: 'list', change: { ...change, first_diff_index: 41 } }, 0)).toBe('from #41')
    expect(changeText({ ...row, change: { ...change, serialized: true } }, 0)).toBe('serialized form')
    expect(changeText({ ...row, category: 'type_differs', snap_type: 'list', live_type: 'string' }, 0)).toBe('list → string')
    expect(changeText({ ...row, category: 'ttl_differs', snap_expiry_ms: 3_600_000, live_expiry_ms: null }, 0)).toBe('1h 0m → ∞')
    expect(changeText({ ...row, category: 'only_in_snapshot' }, 0)).toBe('deleted since')
    expect(changeText({ ...row, category: 'only_live' }, 0)).toBe('added since')
  })
})

describe('restore selection and confirmation', () => {
  it('derives checkbox states and the footer text', () => {
    expect(categoryCheck(cc(5, 5))).toBe('all')
    expect(categoryCheck(cc(5, 3))).toBe('some')
    expect(categoryCheck(cc(5, 0))).toBe('none')
    expect(categoryCheck(cc(0, 0))).toBe('none')
    expect(selectionText(counts())).toBe('99 of 103 changes selected · 3 deletes')
    expect(continueLabel(counts())).toBe('Continue (99 changes) ›')
    expect(needsUndo(counts({ overwrite: cc(6, 0), ttl_only: cc(0), delete: cc(0) }))).toBe(false)
    expect(needsUndo(counts())).toBe(true)
  })
  it('labels the run button', () => {
    expect(restoreButtonLabel(counts(), 'restore')).toEqual({ label: 'Restore 96 keys, delete 3', danger: true })
    expect(restoreButtonLabel(counts({ delete: cc(0) }), 'restore')).toEqual({ label: 'Restore 96 keys', danger: false })
    expect(restoreButtonLabel(counts(), 'undo').label).toBe('Undo: restore 96 keys, delete 3')
  })
  it('matches typed counts like BulkDialog', () => {
    expect(confirmMatches('1,204', 1204)).toBe(true)
    expect([typedCount('1,204'), typedCount(' 12 '), typedCount(''), typedCount(undefined), typedCount('1e3')]).toEqual([1204, 12, null, null, null])
    expect(confirmMatches(' 1 204 ', 1204)).toBe(true)
    expect(confirmMatches('1204.', 1204)).toBe(true)
    expect(confirmMatches('', 3)).toBe(false)
    expect(confirmMatches('2', 3)).toBe(false)
  })
  it('asks for production and mirror counts separately', () => {
    expect(confirmNeeds({ production: true, mirror: true, undo: false, writes: 96, deletes: 3 }).map((n) => [n.kind, n.n])).toEqual([['production', 99], ['mirror', 3]])
    expect(confirmNeeds({ production: false, mirror: true, undo: false, writes: 96, deletes: 3 }).map((n) => n.kind)).toEqual(['mirror'])
    expect(confirmNeeds({ production: false, mirror: false, undo: true, writes: 5, deletes: 2 })).toEqual([])
    expect(confirmNeeds({ production: true, mirror: false, undo: true, writes: 5, deletes: 2 }).map((n) => n.n)).toEqual([7])
    const needs = confirmNeeds({ production: true, mirror: true, undo: false, writes: 1, deletes: 2 })
    expect(confirmsSatisfied(needs, { production: '3' })).toBe(false)
    expect(confirmsSatisfied(needs, { production: '3', mirror: '2' })).toBe(true)
    // Singular / plural wording of the mirror confirmation.
    expect(confirmNeeds({ production: false, mirror: true, undo: false, writes: 0, deletes: 1 })[0]?.label).toBe("Type 1 to confirm deleting 1 key that isn't in the snapshot")
    expect(confirmNeeds({ production: false, mirror: true, undo: false, writes: 0, deletes: 2 })[0]?.label).toBe("Type 2 to confirm deleting 2 keys that aren't in the snapshot")
  })
})

describe('restore report', () => {
  it('lists non-zero rows (Created always) and sums to planned', () => {
    const r = report()
    expect(reportRows(r).map((x) => x.label)).toEqual([
      'Created', 'Overwritten', 'Deleted', 'Identical (not written)', 'Skipped (existed)', 'Skipped (created after the preview)', 'Expired since capture', 'Not restorable here',
    ])
    expect(reportTotal(r)).toBe(r.planned)
    expect(reportRows(report({ created: 0, overwritten: 0, deleted: 0, identical: 0, skipped: 0, skipped_created_after_preview: 0, expired: 0, not_restorable: 0 })).map((x) => x.label)).toEqual(['Created'])
  })
  it('copies as text in the report format', () => {
    const r = report({ failed: 1, planned: 119, failures: [{ key: blob('user:9'), error: { kind: 'oom', code: 'OOM', message: 'out of memory' } }] })
    const text = reportText(r, {
      snapshot: 'user:* · db 2 · 28 Nov 14:03', source: 'Orders STG', sourceVersion: '8.2.1', target: 'Orders PROD · db 2', targetVersion: '8.2.1',
      policy: policyText({ conflict: 'overwrite_different', ttl: 'original', mirror: true }), errorLabel: (k) => k.toUpperCase(),
    })
    expect(text.split('\n')).toEqual([
      'KeyHarbor restore report',
      'Snapshot: user:* · db 2 · 28 Nov 14:03 (Orders STG, redis 8.2.1)',
      'Target:   Orders PROD · db 2 (redis 8.2.1)',
      'Policy:   Overwrite different · TTL: Original expiry time · Mirror: on',
      'Result:   Finished in 4.2 s',
      'Created 90 · Overwritten 6 · TTL updated 0 · Deleted 3 · Already gone 0 · Identical 4 · Skipped 11 · Expired 1 · Not restorable 3 · Failed 1 · Outcome unknown 0 · Not attempted 0',
      'Total 119 = planned 119',
      'Failures:',
      '  user:9 — OOM: out of memory',
    ])
    expect(reportText(report({ planned: 200 }), { snapshot: 's', source: 'a', sourceVersion: null, target: 't', targetVersion: null, policy: 'p', errorLabel: String })).toContain('(does not match the plan)')
  })
})

describe('undo copies, warnings, export', () => {
  it('renders unavailable reasons', () => {
    const u = { keys: 120000, limit_keys: 100000, limit_bytes: 512 * 1024 * 1024, skipped: { too_large: 0, forbidden: 3, unsupported: 0, error: 0 }, message: 'disk full' }
    expect(undoUnavailableText({ ...u, reason: 'too_many_keys' })).toBe('120,000 keys is more than the undo limit of 100,000 keys')
    expect(undoUnavailableText({ ...u, reason: 'too_large' })).toBe('the keys are larger than 512.0 MB in total, the undo limit')
    expect(undoUnavailableText({ ...u, reason: 'incomplete' })).toBe('3 keys could not be saved (forbidden by ACL: 3)')
    expect(undoUnavailableText({ ...u, reason: 'write_failed' })).toBe('the undo copy could not be written: disk full')
  })
  it('labels operations and toasts', () => {
    expect(bulkOperationLabel({ kind: 'delete' }, 'user:*', 1204)).toBe('bulk delete of user:* — 1,204 keys')
    expect(bulkOperationLabel({ kind: 'expire', ttl_ms: 3600_000 }, 'user:*', 500)).toBe('bulk Set TTL 1h 0m on user:* — 500 keys')
    expect(bulkToastSummary({ kind: 'persist' }, 1)).toBe('Removed TTL from 1 key')
  })
  it('keeps the retention algorithm of kh-storage', () => {
    const autos = [5, 4, 3, 2, 1, 0].map((i) => ({ id: `a${i}`, size_bytes: 100 }))
    expect(retentionExcess(autos, 4, 1e9).map((s) => s.id)).toEqual(['a0', 'a1'])
    expect(retentionExcess(autos, 50, 250).map((s) => s.id)).toEqual(['a0', 'a1', 'a2', 'a3'])
    expect(retentionExcess(autos, 50, 1e9)).toEqual([])
  })
  it('summarises export omissions and hashes', () => {
    expect(omissionSummary({ counts_by_reason: [['module_key', 3], ['expired', 2], ['field_ttls_dropped', 1]] })).toBe('Left out: 3 module keys, 2 expired keys. Exported without field TTLs: 1 key.')
    expect(omissionSummary({ counts_by_reason: [] })).toBe('')
    expect(shortHash('3f9a0000c21e')).toBe('3f9a…c21e')
  })
  it('renders plan warnings', () => {
    expect(warningLine({ kind: 'field_ttls_unsupported', keys: 1, target_version: '6.2.14' }, 'redis').text).toBe('1 hash has field TTLs; redis 6.2.14 supports them from 7.4.')
    expect(warningLine({ kind: 'expired', keys: 2 }, 'redis')).toMatchObject({ control: 'use_remaining' })
    expect(warningLine({ kind: 'undo_expired', keys: 1 }, 'redis').text).toBe('1 key: the original expiry has passed since the change. Undo deletes it, as it would have expired.')
    expect(warningLine({ kind: 'undo_expired', keys: 3 }, 'redis').text).toContain('Undo deletes them, as they would')
    expect(warningLine({ kind: 'stream_pending', key: blob('x:groups'), pending: 10, consumers: 2 }, 'redis').text).toBe('x:groups: 10 pending entries and 2 consumers are not restored (counts only).')
  })
})
