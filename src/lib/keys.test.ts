import { describe, expect, it } from 'vitest'
import { displayBytes, formatTtl, toPattern } from './keys'
import { bytesToB64 } from './bytes'

const blob = (b: Uint8Array) => ({ b64: bytesToB64(b), len: b.length, truncated: false })

describe('key helpers', () => {
  it('turns plain search text into a contains-pattern', () => {
    expect(toPattern('user')).toBe('*user*')
    expect(toPattern('user:*')).toBe('user:*')
    expect(toPattern('  ')).toBe('')
  })
  it('shows binary key names escaped', () => {
    expect(displayBytes(blob(new TextEncoder().encode('user:1')))).toBe('user:1')
    expect(displayBytes(blob(new Uint8Array([0x61, 0x00, 0xff])))).toBe('a\\x00\\xff')
  })
  it('formats TTLs and distinguishes no-expiry from missing', () => {
    expect(formatTtl(-1)).toBe('∞')
    expect(formatTtl(-2)).toBe('—')
    expect(formatTtl(90_000)).toBe('1m 30s')
    expect(formatTtl(3 * 86400_000)).toBe('3d 0h')
  })
})
