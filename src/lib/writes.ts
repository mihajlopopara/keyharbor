// Key editor writes, stated as intent (KeyCommand). The store's adapter turns
// each command into its own protocol; edits of existing elements are
// compare-and-set there, so a value changed by someone else since it was
// loaded is reported, not overwritten.
import type { KeyCommand } from './bindings/KeyCommand'
import type { KeyCommandResult } from './bindings/KeyCommandResult'
import { ipc } from './ipc'

export class WriteConflict extends Error {}

export interface RunTarget {
  connectionId: string
  db: number
}

/** Applies one key command; throws the store's error. */
export function applyKey(t: RunTarget, command: KeyCommand): Promise<KeyCommandResult> {
  return ipc.keyApply({ request_id: crypto.randomUUID(), connection_id: t.connectionId, db: t.db, command })
}

/** Turns an outcome other than `applied` into a WriteConflict about `what`. */
export function checkOutcome(r: KeyCommandResult, what: string) {
  if (r.outcome === 'changed') throw new WriteConflict(`${what} changed on the server since it was loaded. Refresh and try again.`)
  if (r.outcome === 'name_taken') throw new WriteConflict(`${what}: the new name already exists.`)
  if (r.outcome === 'key_exists') throw new WriteConflict(`${what} already exists.`)
}
