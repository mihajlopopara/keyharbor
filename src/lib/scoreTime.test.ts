import { describe, expect, it } from 'vitest'
import { formatDate, formatScore, relative, scoreUnit } from './scoreTime'

describe('sorted-set scores as dates', () => {
  it('auto detects Unix seconds and milliseconds only in plausible ranges', () => {
    expect(scoreUnit('1795811841', 'auto')).toBe('seconds')
    expect(scoreUnit('1795811841.5', 'auto')).toBe('seconds')
    expect(scoreUnit('1795811841000', 'auto')).toBe('ms')
    expect(scoreUnit('42', 'auto')).toBeNull()
    expect(scoreUnit('250', 'auto')).toBeNull()
    expect(scoreUnit('inf', 'auto')).toBeNull()
    expect(scoreUnit('-inf', 'seconds')).toBeNull()
    expect(scoreUnit('1795811841', 'number')).toBeNull()
    // Forced views apply to any finite number.
    expect(scoreUnit('42', 'seconds')).toBe('seconds')
    expect(scoreUnit('42', 'ms')).toBe('ms')
  })

  it('formats local dates, with milliseconds only when present', () => {
    const at = new Date(2026, 10, 27, 17, 42, 5).getTime()
    expect(formatDate(at)).toBe('2026-11-27 17:42:05')
    expect(formatDate(at + 7)).toBe('2026-11-27 17:42:05.007')
  })

  it('relative hints', () => {
    expect(relative(10_000, 10_000)).toBe('now')
    expect(relative(10_000 + 300_000, 10_000)).toBe('in 5m')
    expect(relative(10_000, 10_000 + 3 * 3600_000)).toBe('3h ago')
    expect(relative(2 * 86400_000, 0)).toBe('in 2d')
  })

  it('keeps the raw score on hover', () => {
    const at = new Date(2026, 10, 27, 17, 42, 5).getTime()
    const f = formatScore(String(at / 1000), 'auto', at + 60_000)
    expect(f).toEqual({ text: '2026-11-27 17:42:05', hint: '1m ago', title: `${at / 1000} (Unix seconds)`, isDate: true })
    expect(formatScore('100', 'auto', 0)).toEqual({ text: '100', hint: '', title: '100', isDate: false })
  })
})
