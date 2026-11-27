import { describe, expect, it } from 'vitest'
import { describeDb, displayBytes, formatCount, formatTtl, parseKeyspace, toPattern } from './keys'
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
  it('parses INFO keyspace with expiry stats', () => {
    const info = '# Keyspace\r\ndb0:keys=2,expires=1,avg_ttl=12345,subexpiry=0\r\ndb2:keys=7,expires=0,avg_ttl=0\r\n'
    expect(parseKeyspace(info)).toEqual({ 0: { keys: 2, expires: 1, avgTtlMs: 12345 }, 2: { keys: 7, expires: 0, avgTtlMs: 0 } })
    expect(formatTtl(parseKeyspace(info)[0]!.avgTtlMs)).toBe('12s')
  })
  it('ignores garbage keyspace input without throwing', () => {
    expect(parseKeyspace('')).toEqual({})
    expect(parseKeyspace('garbage\ndb:keys=1\ndbx:keys=2\ndb3:keys=abc\ndb4:expires=1\nERR NOPERM')).toEqual({})
    expect(parseKeyspace('db5:keys=3,expires=oops')).toEqual({ 5: { keys: 3, expires: 0, avgTtlMs: 0 } })
  })
  it('formats counts compactly and describes a db exactly', () => {
    expect([999, 1234, 3_400_000, 1_100_000_000].map(formatCount)).toEqual(['999', '1.2K', '3.4M', '1.1B'])
    expect(describeDb({ keys: 2, expires: 1, avgTtlMs: 12345 })).toBe('2 keys · 1 with TTL · avg TTL 12s')
    expect(describeDb({ keys: 1, expires: 0, avgTtlMs: 0 })).toBe('1 key')
    expect(describeDb({ keys: 1234, expires: 0, avgTtlMs: 0 })).toBe(`${(1234).toLocaleString()} keys`)
    expect(describeDb(undefined)).toBe('empty')
  })
})

import { liveTtl } from './ttl'
describe('live TTL', () => {
  it('counts down from the snapshot, stops at 0, keeps -1/-2', () => {
    expect(liveTtl(10_000, 1_000, 4_000)).toBe(7_000)
    expect(liveTtl(10_000, 1_000, 20_000)).toBe(0)
    expect(liveTtl(10_000, 5_000, 4_000)).toBe(10_000) // clock before load: no negative elapsed
    expect(liveTtl(-1, 0, 99_999)).toBe(-1)
    expect(liveTtl(-2, 0, 99_999)).toBe(-2)
  })
})
