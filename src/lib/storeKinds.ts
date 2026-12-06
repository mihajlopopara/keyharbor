// The kinds of store a connection can use: names, brand colors and what
// each one offers, for the store picker and the form header.
import type { StoreKind } from '@/lib/bindings/StoreKind'

export interface StoreKindInfo {
  kind: StoreKind
  title: string
  /** One line under the title. */
  tagline: string
  /** Servers that speak this protocol. */
  servers: string[]
  /** Main features, shown as a short list. */
  features: string[]
  /** Brand color of the logo. */
  color: string
  /** Port a new connection starts with. */
  defaultPort: number
}

export const STORE_KINDS: StoreKindInfo[] = [
  {
    kind: 'resp',
    title: 'Redis-compatible',
    tagline: 'Standalone, Cluster or Sentinel over TCP, a Unix socket or an SSH tunnel.',
    servers: ['Redis', 'Valkey', 'Dragonfly', 'KeyDB', 'Garnet'],
    features: ['All data types', 'Console', 'Pub/Sub', 'Lua', 'Snapshots'],
    color: '#FF4438',
    defaultPort: 6379,
  },
  {
    kind: 'upstash_rest',
    title: 'Upstash REST',
    tagline: 'Serverless Redis over HTTPS, with the host and token from the Upstash console.',
    servers: ['Upstash'],
    features: ['All data types', 'Lua', 'Memory usage'],
    color: '#00C98D',
    defaultPort: 443,
  },
  {
    kind: 'memcached',
    title: 'Memcached',
    tagline: 'String values with expiry; keys are listed by the LRU crawler.',
    servers: ['Memcached 1.6+'],
    features: ['Strings', 'TTL', 'Safe edits (CAS)'],
    color: '#2F8F5B',
    defaultPort: 11211,
  },
]

export function storeKindInfo(kind: StoreKind): StoreKindInfo {
  return STORE_KINDS.find((k) => k.kind === kind) ?? STORE_KINDS[0]!
}
