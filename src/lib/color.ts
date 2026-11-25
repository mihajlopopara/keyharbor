import type { ConnectionProfile } from './bindings/ConnectionProfile'

/** Color that identifies a connection: its own color, else red for production. */
export function connectionColor(p: ConnectionProfile): string | null {
  return p.color ?? (p.environment === 'production' ? '#c0392b' : null)
}
