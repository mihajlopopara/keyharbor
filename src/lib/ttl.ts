// Live TTL countdown: TTLs come from the server as a snapshot (PTTL at load
// time); the UI subtracts the time since then, so they count down without
// asking the server again. One shared clock ticks while anything uses it.
import { onBeforeUnmount, ref, type Ref } from 'vue'

const now = ref(Date.now())
let users = 0
let timer: ReturnType<typeof setInterval> | undefined

/** Current time in ms, updated every second while a component uses it. */
export function useNow(): Ref<number> {
  if (users++ === 0) {
    now.value = Date.now()
    timer = setInterval(() => (now.value = Date.now()), 1000)
  }
  onBeforeUnmount(() => {
    if (--users === 0) clearInterval(timer)
  })
  return now
}

/**
 * Remaining TTL in ms. Negative snapshot values keep their meaning
 * (-1 no expiry, -2 missing); a counting TTL stops at 0 (expired).
 */
export function liveTtl(ttlMs: number, loadedAt: number, nowMs: number): number {
  if (ttlMs < 0) return ttlMs
  return Math.max(0, ttlMs - Math.max(0, nowMs - loadedAt))
}
