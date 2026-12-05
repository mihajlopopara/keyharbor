import { describe, expect, it, vi } from 'vitest'
import { reactive, ref } from 'vue'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
const { cloneProfile, newProfile } = await import('./ipc')

describe('cloneProfile', () => {
  it('copies reactive profiles (structuredClone cannot)', () => {
    const store = reactive({ items: [newProfile()] })
    const original = store.items[0]!
    expect(() => structuredClone({ ...original })).toThrow() // the bug this guards against
    const copy = cloneProfile(original)
    expect(copy).toEqual(JSON.parse(JSON.stringify(original)))
  })

  it('copies a ref-held form value and is fully detached', () => {
    const form = ref(newProfile())
    const copy = cloneProfile(form.value)
    copy.tls.verify = false
    copy.tags.push('x')
    if (copy.endpoint.kind === 'tcp') copy.endpoint.port = 1
    expect(form.value.tls.verify).toBe(true)
    expect(form.value.tags).toEqual([])
    expect(form.value.endpoint).toMatchObject({ port: 6379 })
  })
})

describe('snapshot IPC wrappers', () => {
  it('pass request DTOs as `req` and ids in camelCase, never a path', async () => {
    const { invoke } = await import('@tauri-apps/api/core')
    const { ipc } = await import('./ipc')
    const mock = vi.mocked(invoke)
    mock.mockResolvedValue(null)
    await ipc.snapshotProgress('r1')
    await ipc.snapshotImportWait('r2')
    await ipc.snapshotExport({ request_id: 'r3', snapshot_id: 's', format: 'resp', resp_level: 'r62', strip_source: false })
    await ipc.snapshotImport()
    await ipc.snapshotSetNote('s', null)
    expect(mock.mock.calls).toEqual([
      ['snapshot_progress', { requestId: 'r1' }],
      ['snapshot_import_wait', { requestId: 'r2' }],
      ['snapshot_export', { req: { request_id: 'r3', snapshot_id: 's', format: 'resp', resp_level: 'r62', strip_source: false } }],
      ['snapshot_import', undefined],
      ['snapshot_set_note', { id: 's', note: null }],
    ])
    expect(JSON.stringify(mock.mock.calls)).not.toMatch(/path/)
  })

  it('compare / restore / undo pass request DTOs as `req` and ids in camelCase', async () => {
    const { invoke } = await import('@tauri-apps/api/core')
    const { ipc } = await import('./ipc')
    const mock = vi.mocked(invoke)
    mock.mockReset()
    mock.mockResolvedValue(null)
    const key = { text: 'user:1' }
    await ipc.snapshotCompare({ request_id: 'r1', snapshot_id: 's', connection_id: 'c', db: 2 })
    await ipc.compareKeys({ compare_id: 'k', categories: ['value_differs'], search: null, type_filter: null, offset: 0, limit: 500 })
    await ipc.compareKey('k', key)
    await ipc.compareDiscard('k')
    await ipc.restorePlan({
      request_id: 'r2', snapshot_id: 's', connection_id: 'c', db: null, conflict: 'missing_only', ttl: 'original',
      mirror: false, field_ttl_fallback: 'skip', try_dump: false, undo_of: null, only: null,
    })
    await ipc.restorePlanKeys({ plan_id: 'p', categories: ['create'], search: null, type_filter: null, offset: 0, limit: 500 })
    await ipc.restoreSelect({ plan_id: 'p', op: 'deselect', filter: { categories: ['create'], search: null, type_filter: null, keys: [key] } })
    await ipc.undoCapture({ request_id: 'r3', connection_id: 'c', db: null, source: { kind: 'restore_plan', plan_id: 'p' }, operation_label: 'restore' })
    await ipc.restoreRun({ request_id: 'r4', connection_id: 'c', plan_id: 'p', undo_snapshot_id: 'u', accept_unavailable: false, confirmed_keys: 12, confirmed_deletes: null, batch_size: null })
    await ipc.restoreDiscard('p')
    const names = mock.mock.calls.map((c) => c[0])
    expect(names).toEqual([
      'snapshot_compare', 'compare_keys', 'compare_key', 'compare_discard', 'restore_plan',
      'restore_plan_keys', 'restore_select', 'undo_capture', 'restore_run', 'restore_discard',
    ])
    expect(mock.mock.calls[2]![1]).toEqual({ compareId: 'k', key })
    expect(mock.mock.calls[3]![1]).toEqual({ compareId: 'k' })
    expect(mock.mock.calls[9]![1]).toEqual({ planId: 'p' })
    for (const i of [0, 1, 4, 5, 6, 7, 8]) expect(Object.keys(mock.mock.calls[i]![1] as object)).toEqual(['req'])
    expect(JSON.stringify(mock.mock.calls)).not.toMatch(/path/)
  })
})
