import { describe, expect, it } from 'vitest'
import { b64ToBytes, bytesToB64, defaultView, parseView, render, tryUtf8, type ByteView } from './bytes'

const samples: Uint8Array[] = [
  new Uint8Array(),
  new TextEncoder().encode('hello'),
  new TextEncoder().encode('naïve café 🥙'),
  Uint8Array.from({ length: 256 }, (_, i) => i),
  new Uint8Array([0xff, 0xfe, 0x61, 0x80]),
  new TextEncoder().encode('\\x41 "quoted"\n'),
]

describe('byte views', () => {
  it('roundtrip binary-safe views', () => {
    for (const s of samples) {
      for (const v of ['escaped', 'hex', 'base64'] as ByteView[]) {
        expect(parseView(v, render(v, s)!), `${v}`).toEqual(s)
      }
    }
  })

  it('text view refuses invalid utf-8', () => {
    expect(tryUtf8(new Uint8Array([0xff]))).toBeNull()
    expect(render('text', new TextEncoder().encode('crème'))).toBe('crème')
  })

  it('base64 handles large buffers', () => {
    const big = Uint8Array.from({ length: 200_000 }, (_, i) => i % 251)
    expect(b64ToBytes(bytesToB64(big))).toEqual(big)
  })

  it('picks escaped view for control bytes', () => {
    expect(defaultView(new TextEncoder().encode('plain'))).toBe('text')
    expect(defaultView(new Uint8Array([0x61, 0x00]))).toBe('escaped')
    expect(defaultView(new Uint8Array([0xff]))).toBe('escaped')
  })

  it('matches Rust escape format', () => {
    expect(render('escaped', new Uint8Array([0x61, 0x00, 0x62, 0x0a, 0xff]))).toBe('a\\x00b\\n\\xff')
  })
})
