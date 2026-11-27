import { describe, expect, it } from 'vitest'
import type { KeyEntry } from './bindings/KeyEntry'
import { bytesToB64 } from './bytes'
import { ancestorIds, buildRows, crc16, hashTag, keySlot, type TreeOptions, type TreeRow } from './keyTree'

const enc = (s: string) => new TextEncoder().encode(s)
const entry = (name: string | Uint8Array): KeyEntry => {
  const b = typeof name === 'string' ? enc(name) : name
  return { key: { b64: bytesToB64(b), len: b.length, truncated: false }, key_type: 'string', ttl_ms: -1, node: null }
}
const show = (rows: TreeRow[]) => rows.map((r) => `${'  '.repeat(r.depth)}${r.kind === 'folder' ? `[${r.label}] ${r.count}${r.open ? '' : ' +'}` : r.label}`)
const opts = (o: Partial<TreeOptions> = {}): TreeOptions => ({ mode: 'namespace', separator: ':', toggled: new Set(), defaultOpen: true, ...o })

const keys = ['user:2:profile', 'user:10:profile', 'user:2:orders', 'session:abc', 'plain', 'user:1'].map(entry)

describe('cluster slots', () => {
  it('matches the Redis Cluster spec', () => {
    expect(crc16(enc('123456789'))).toBe(0x31c3)
    expect(keySlot(enc('foo'))).toBe(12182)
    expect(keySlot(enc('{user1000}.following'))).toBe(keySlot(enc('{user1000}.followers')))
    expect(keySlot(enc('{user1000}.following'))).toBe(keySlot(enc('user1000')))
  })

  it('takes the first non-empty {…} only', () => {
    const tag = (s: string) => {
      const t = hashTag(enc(s))
      return t ? new TextDecoder().decode(t) : null
    }
    expect(tag('{user:1}:a')).toBe('user:1')
    expect(tag('a{b}{c}')).toBe('b')
    expect(tag('{}{x}')).toBeNull() // empty first tag: whole key is hashed
    expect(tag('{nope')).toBeNull()
    expect(tag('plain')).toBeNull()
  })
})

describe('key tree', () => {
  it('nests namespaces, folders before keys, numeric-aware order, loaded counts', () => {
    expect(show(buildRows(keys, opts()))).toEqual([
      '[session] 1',
      '  abc',
      '[user] 4',
      '  [2] 2',
      '    orders',
      '    profile',
      '  [10] 1',
      '    profile',
      '  1',
      'plain',
    ])
  })

  it('collapsed by default; toggles open single folders', () => {
    expect(show(buildRows(keys, opts({ defaultOpen: false })))).toEqual(['[session] 1 +', '[user] 4 +', 'plain'])
    expect(show(buildRows(keys, opts({ defaultOpen: false, toggled: new Set(ancestorIds('user:2:orders', opts())) })))).toEqual([
      '[session] 1 +',
      '[user] 4',
      '  [2] 2',
      '    orders',
      '    profile',
      '  [10] 1 +',
      '  1',
      'plain',
    ])
  })

  it('handles other separators, empty segments and an empty separator', () => {
    const rows = buildRows(['a/b', 'a//c', ':x'].map(entry), opts({ separator: '/' }))
    expect(show(rows)).toEqual(['[a] 2', '  [(empty)] 1', '    c', '  b', ':x'])
    expect(buildRows(keys, opts({ separator: '' })).every((r) => r.kind === 'key' && r.depth === 0)).toBe(true)
  })

  it('keeps binary names escaped and selectable by their bytes', () => {
    const bin = entry(new Uint8Array([0x62, 0x3a, 0xff, 0x00]))
    const rows = buildRows([bin], opts())
    expect(rows[0]).toMatchObject({ kind: 'folder', label: 'b' })
    expect(rows[1]).toMatchObject({ kind: 'key', id: bin.key.b64 })
  })

  it('groups by cluster hash tag with the shared slot; untagged last', () => {
    const rows = buildRows(['{user:1}:a', '{user:1}:b', '{cart:9}', 'loose', 'x{}y'].map(entry), opts({ mode: 'hashtag' }))
    expect(show(rows)).toEqual(['[{cart:9}] 1', '  {cart:9}', '[{user:1}] 2', '  {user:1}:a', '  {user:1}:b', '[No hash tag] 2', '  loose', '  x{}y'])
    const user = rows.find((r) => r.kind === 'folder' && r.label === '{user:1}')
    expect(user).toMatchObject({ slot: keySlot(enc('user:1')) })
    expect(rows.find((r) => r.kind === 'folder' && r.label === 'No hash tag')).not.toHaveProperty('slot', expect.any(Number))
    const tagged = entry('{user:1}:a')
    expect(ancestorIds('{user:1}:a', { mode: 'hashtag', separator: ':' }, tagged.key.b64)).toEqual([rows[2]!.id])
  })

  it('gives each folder an escaped SCAN pattern for bulk actions, none for binary names', () => {
    const rows = buildRows(['app:a*b:1', 'app:a*b:2', 'x[1]:k', 'plain'].map(entry).concat(entry(new Uint8Array([0x62, 0x3a, 0xff]))), opts())
    const folder = (label: string) => rows.find((r) => r.kind === 'folder' && r.label === label) as { pattern?: string | null }
    expect(folder('app').pattern).toBe('app:*')
    expect(folder('a*b').pattern).toBe('app:a\\*b:*')
    expect(folder('x[1]').pattern).toBe('x\\[1\\]:*')
    expect(folder('b').pattern).toBeNull()
    // Hash-tag groups have no folder pattern.
    expect(buildRows([entry('{t}:a')], opts({ mode: 'hashtag' }))[0]).not.toHaveProperty('pattern')
  })

  it('flat mode is the scan order unchanged', () => {
    expect(buildRows(keys, opts({ mode: 'flat' })).map((r) => (r as { name: string }).name)).toEqual(keys.map((_, i) => ['user:2:profile', 'user:10:profile', 'user:2:orders', 'session:abc', 'plain', 'user:1'][i]))
  })
})
