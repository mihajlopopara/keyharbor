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
