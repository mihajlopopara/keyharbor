// Helpers for the key browser: byte <-> Arg, display names, TTL, type colors.
import type { Arg } from './bindings/Arg'
import type { Blob } from './bindings/Blob'
import { b64ToBytes, bytesToB64, escape, tryUtf8 } from './bytes'

export const argBytes = (b: Uint8Array): Arg => ({ b64: bytesToB64(b) })
export const argText = (s: string): Arg => ({ text: s })
export const argBlob = (b: Blob): Arg => ({ b64: b.b64 })

/** Readable single-line name: UTF-8 if printable, otherwise escaped bytes. */
export function displayBytes(blob: Blob): string {
  const bytes = b64ToBytes(blob.b64)
  const t = tryUtf8(bytes)
  // eslint-disable-next-line no-control-regex
  return t !== null && !/[\x00-\x1f\x7f]/.test(t) ? t : escape(bytes)
}

export const sameBlob = (a: Blob, b: Blob) => a.b64 === b.b64

/** SCAN MATCH pattern from a search box: plain text means "contains". */
export function toPattern(input: string): string {
  const s = input.trim()
  if (!s) return ''
  return /[*?[\]]/.test(s) ? s : `*${s.replace(/\\/g, '\\\\')}*`
}

export function formatTtl(ms: number): string {
  if (ms === -1) return '∞'
  if (ms < 0) return '—'
  const s = Math.round(ms / 1000)
  if (s < 60) return `${s}s`
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`
  if (s < 86400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`
  return `${Math.floor(s / 86400)}d ${Math.floor((s % 86400) / 3600)}h`
}

export function formatBytes(n: number | null | undefined): string {
  if (n == null) return '—'
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}

export const KEY_TYPES = ['string', 'hash', 'list', 'set', 'zset', 'stream'] as const
export type KeyType = (typeof KEY_TYPES)[number]

export function typeColor(t: string | null | undefined): string {
  return (KEY_TYPES as readonly string[]).includes(t ?? '') ? `var(--kh-t-${t})` : 'var(--kh-t-other)'
}
