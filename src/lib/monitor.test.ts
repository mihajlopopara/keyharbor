import { describe, expect, it } from 'vitest'
import type { ServerStats } from './bindings/ServerStats'
import { formatAge, formatMicros, formatNumber, formatPercent, hitRate, keyPrefix, point, rate, sparkPaths, tally, top } from './monitor'

const stats = (over: Partial<ServerStats>): ServerStats => ({
  at_ms: 0,
  nodes: 1,
  uptime_s: null,
  ops_per_sec: null,
  commands_total: null,
  connections_total: null,
  rejected_connections: null,
  clients: null,
  blocked_clients: null,
  memory_used: null,
  memory_rss: null,
  memory_peak: null,
  memory_limit: null,
  eviction_policy: null,
  keys: null,
  keys_with_ttl: null,
  hits: null,
  misses: null,
  expired_keys: null,
  evicted_keys: null,
  net_in_bytes: null,
  net_out_bytes: null,
  cpu_s: null,
  ...over,
})

describe('rate', () => {
  const a = stats({ at_ms: 1000, commands_total: 100 })
  it('is the change per second', () => {
    expect(rate(a, stats({ at_ms: 3000, commands_total: 150 }), 'commands_total')).toBe(25)
  })
  it('is unknown without an earlier reading, a value, or elapsed time', () => {
    expect(rate(null, a, 'commands_total')).toBeNull()
    expect(rate(a, stats({ at_ms: 3000 }), 'commands_total')).toBeNull()
    expect(rate(a, stats({ at_ms: 1000, commands_total: 150 }), 'commands_total')).toBeNull()
  })
  it('is unknown after a counter reset', () => {
    expect(rate(a, stats({ at_ms: 3000, commands_total: 5 }), 'commands_total')).toBeNull()
  })
})

describe('hitRate', () => {
  const a = stats({ at_ms: 0, hits: 10, misses: 10 })
  it('covers only the lookups between the readings', () => {
    expect(hitRate(a, stats({ at_ms: 1000, hits: 40, misses: 20 }))).toBe(0.75)
  })
  it('is unknown when nothing was looked up', () => {
    expect(hitRate(a, stats({ at_ms: 1000, hits: 10, misses: 10 }))).toBeNull()
  })
})

describe('point', () => {
  it('prefers the server ops figure and falls back to the counter', () => {
    const a = stats({ at_ms: 0, commands_total: 0 })
    expect(point(a, stats({ at_ms: 1000, commands_total: 30, ops_per_sec: 7 })).ops).toBe(7)
    expect(point(a, stats({ at_ms: 1000, commands_total: 30 })).ops).toBe(30)
    expect(point(null, stats({ memory_used: 5 }))).toMatchObject({ memory: 5, ops: null, cpu: null })
  })
})

describe('sparkPaths', () => {
  it('scales from zero to the largest value', () => {
    const p = sparkPaths([0, 5, 10], 100, 20, 0)
    expect(p.max).toBe(10)
    expect(p.line).toBe('M0.0,20.0L50.0,10.0L100.0,0.0')
    expect(p.area.endsWith('L100.0,20L0.0,20Z')).toBe(true)
  })
  it('breaks the line at gaps', () => {
    expect(sparkPaths([1, null, 1], 100, 20, 0).line).toBe('M0.0,0.0M100.0,0.0')
  })
  it('draws nothing without two readings', () => {
    expect(sparkPaths([3], 100, 20).line).toBe('')
    expect(sparkPaths([null, null], 100, 20).line).toBe('')
  })
  it('keeps an all-zero series on the baseline', () => {
    expect(sparkPaths([0, 0], 10, 20, 0).line).toBe('M0.0,20.0L10.0,20.0')
  })
})

describe('keyPrefix', () => {
  it('cuts at the first separator', () => {
    expect(keyPrefix('user:42:cart')).toBe('user:*')
    expect(keyPrefix('cache/page/1')).toBe('cache/*')
    expect(keyPrefix('sess.abc')).toBe('sess.*')
  })
  it('keeps keys without a prefix whole', () => {
    expect(keyPrefix('counter')).toBe('counter')
    expect(keyPrefix(':odd')).toBe(':odd')
  })
})

describe('tally and top', () => {
  it('ranks by count, then name, with shares', () => {
    const m = new Map<string, number>()
    for (const n of ['GET', 'SET', 'GET', 'DEL', 'GET']) tally(m, n)
    expect(top(m, 2, 5)).toEqual([
      { name: 'GET', count: 3, share: 0.6 },
      { name: 'DEL', count: 1, share: 0.2 },
    ])
    expect(top(new Map(), 3, 0)).toEqual([])
  })
})

describe('formatting', () => {
  it('formats durations', () => {
    expect(formatMicros(950)).toBe('950 µs')
    expect(formatMicros(1500)).toBe('1.5 ms')
    expect(formatMicros(12_000)).toBe('12 ms')
    expect(formatMicros(2_340_000)).toBe('2.34 s')
  })
  it('formats ages', () => {
    expect(formatAge(42)).toBe('42s')
    expect(formatAge(185)).toBe('3m 5s')
    expect(formatAge(7800)).toBe('2h 10m')
    expect(formatAge(356_400)).toBe('4d 3h')
  })
  it('formats numbers and shares', () => {
    expect(formatNumber(0)).toBe('0')
    expect(formatNumber(0.42)).toBe('0.42')
    expect(formatNumber(3400)).toBe('3.4K')
    expect(formatPercent(0.5)).toBe('50%')
    expect(formatPercent(0.034)).toBe('3.4%')
    expect(formatPercent(0)).toBe('0%')
  })
})
