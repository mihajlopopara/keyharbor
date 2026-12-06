// Display encodings for raw Redis bytes. Mirrors crates/domain/src/encoding.rs:
// every view must roundtrip back to identical bytes.

export type ByteView = 'text' | 'escaped' | 'hex' | 'base64'

export function b64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
  return out
}

export function bytesToB64(bytes: Uint8Array): string {
  let bin = ''
  const CHUNK = 0x8000
  for (let i = 0; i < bytes.length; i += CHUNK) {
    bin += String.fromCharCode(...bytes.subarray(i, i + CHUNK))
  }
  return btoa(bin)
}

const strictUtf8 = new TextDecoder('utf-8', { fatal: true })

/** Returns null when bytes are not valid UTF-8 (no silent replacement chars). */
export function tryUtf8(bytes: Uint8Array): string | null {
  try {
    return strictUtf8.decode(bytes)
  } catch {
    return null
  }
}

export function escape(bytes: Uint8Array): string {
  let out = ''
  for (const b of bytes) {
    if (b === 0x5c) out += '\\\\'
    else if (b === 0x22) out += '\\"'
    else if (b === 0x0a) out += '\\n'
    else if (b === 0x0d) out += '\\r'
    else if (b === 0x09) out += '\\t'
    else if (b >= 0x20 && b <= 0x7e) out += String.fromCharCode(b)
    else out += '\\x' + b.toString(16).padStart(2, '0')
  }
  return out
}

export function unescape(input: string): Uint8Array {
  const src = new TextEncoder().encode(input)
  const out: number[] = []
  for (let i = 0; i < src.length; i++) {
    const b = src[i]!
    if (b !== 0x5c) {
      out.push(b)
      continue
    }
    const n = src[i + 1]
    const map: Record<number, number> = { 0x5c: 0x5c, 0x22: 0x22, 0x27: 0x27, 0x6e: 0x0a, 0x72: 0x0d, 0x74: 0x09, 0x61: 0x07, 0x62: 0x08, 0x30: 0x00 }
    if (n === undefined) throw new Error(`invalid escape at position ${i}`)
    if (n === 0x78) {
      const hex = String.fromCharCode(src[i + 2] ?? 0, src[i + 3] ?? 0)
      if (!/^[0-9a-fA-F]{2}$/.test(hex)) throw new Error(`invalid escape at position ${i}`)
      out.push(parseInt(hex, 16))
      i += 3
    } else if (n in map) {
      out.push(map[n]!)
      i += 1
    } else {
      throw new Error(`invalid escape at position ${i}`)
    }
  }
  return new Uint8Array(out)
}

export function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
}

export function fromHex(input: string): Uint8Array {
  const s = input.replace(/\s+/g, '')
  if (s.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(s)) throw new Error('invalid hex input')
  const out = new Uint8Array(s.length / 2)
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16)
  return out
}

/** Render bytes in a view. Text view of non-UTF-8 data returns null. */
export function render(view: ByteView, bytes: Uint8Array): string | null {
  switch (view) {
    case 'text':
      return tryUtf8(bytes)
    case 'escaped':
      return escape(bytes)
    case 'hex':
      return toHex(bytes)
    case 'base64':
      return bytesToB64(bytes)
  }
}

export function parseView(view: ByteView, input: string): Uint8Array {
  switch (view) {
    case 'text':
      return new TextEncoder().encode(input)
    case 'escaped':
      return unescape(input)
    case 'hex':
      return fromHex(input)
    case 'base64':
      return b64ToBytes(input.trim())
  }
}

/** Best default view: text when valid UTF-8 without control chars, otherwise escaped. */
export function defaultView(bytes: Uint8Array): ByteView {
  const t = tryUtf8(bytes)
  // eslint-disable-next-line no-control-regex
  return t !== null && !/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/.test(t) ? 'text' : 'escaped'
}
