// Guarded write helpers for the key browser. Each edit of an existing element
// is a Lua compare-and-set: it only applies if the element still has the
// value that was loaded, so concurrent changes are detected, not overwritten.
import type { Arg } from './bindings/Arg'
import type { EngineError } from './bindings/EngineError'
import type { PipelineItem } from './bindings/PipelineItem'
import type { RValue } from './bindings/RValue'
import { ipc } from './ipc'
import { argBytes, argText } from './keys'

export const LUA = {
  /** ARGV: expected, new. Keeps TTL. */
  stringSet: `if redis.call('GET', KEYS[1]) == ARGV[1] then redis.call('SET', KEYS[1], ARGV[2], 'KEEPTTL') return 1 end return 0`,
  /** ARGV: old field, expected value, new field, new value. */
  hashSet: `local cur = redis.call('HGET', KEYS[1], ARGV[1])
if cur ~= ARGV[2] then return 0 end
if ARGV[1] ~= ARGV[3] then
  if redis.call('HEXISTS', KEYS[1], ARGV[3]) == 1 then return -1 end
  redis.call('HDEL', KEYS[1], ARGV[1])
end
redis.call('HSET', KEYS[1], ARGV[3], ARGV[4]) return 1`,
  /** ARGV: index, expected, new. */
  listSet: `if redis.call('LINDEX', KEYS[1], ARGV[1]) == ARGV[2] then redis.call('LSET', KEYS[1], ARGV[1], ARGV[3]) return 1 end return 0`,
  /** ARGV: index, expected, unique sentinel. Removes exactly that element. */
  listDel: `if redis.call('LINDEX', KEYS[1], ARGV[1]) == ARGV[2] then redis.call('LSET', KEYS[1], ARGV[1], ARGV[3]) redis.call('LREM', KEYS[1], 1, ARGV[3]) return 1 end return 0`,
  /** ARGV: old member, new member. */
  setReplace: `if redis.call('SISMEMBER', KEYS[1], ARGV[1]) == 0 then return 0 end
if redis.call('SISMEMBER', KEYS[1], ARGV[2]) == 1 and ARGV[1] ~= ARGV[2] then return -1 end
redis.call('SREM', KEYS[1], ARGV[1]) redis.call('SADD', KEYS[1], ARGV[2]) return 1`,
  /** ARGV: old member, new member, new score. */
  zsetReplace: `if redis.call('ZSCORE', KEYS[1], ARGV[1]) == false then return 0 end
if ARGV[1] ~= ARGV[2] then
  if redis.call('ZSCORE', KEYS[1], ARGV[2]) ~= false then return -1 end
  redis.call('ZREM', KEYS[1], ARGV[1])
end
redis.call('ZADD', KEYS[1], ARGV[3], ARGV[2]) return 1`,
}

export class WriteConflict extends Error {}

export function evalArgs(script: string, key: Arg, argv: (Uint8Array | string)[]): Arg[] {
  return [argText('EVAL'), argText(script), argText('1'), key, ...argv.map((a) => (typeof a === 'string' ? argText(a) : argBytes(a)))]
}

export interface RunTarget {
  connectionId: string
  db: number
}

/** Runs commands in order; throws the first error. Returns each reply. */
export async function runAll(t: RunTarget, commands: Arg[][]): Promise<RValue[]> {
  const res = await ipc.pipeline({ request_id: crypto.randomUUID(), connection_id: t.connectionId, db: t.db, commands, timeout_ms: null })
  return res.items.map((item: PipelineItem) => {
    if (item.status === 'err') throw item.error as EngineError
    return item.value
  })
}

/** Interprets a compare-and-set script reply. */
export function checkCas(v: RValue | undefined, what: string) {
  if (v?.t !== 'int') return
  if (v.v === '0') throw new WriteConflict(`${what} changed on the server since it was loaded. Refresh and try again.`)
  if (v.v === '-1') throw new WriteConflict(`${what}: the new name already exists.`)
}
