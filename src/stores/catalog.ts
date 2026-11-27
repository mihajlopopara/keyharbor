import { defineStore } from 'pinia'
import { shallowRef } from 'vue'
import { ipc } from '@/lib/ipc'
import type { CommandCatalog } from '@/lib/bindings/CommandCatalog'
import type { EngineError } from '@/lib/bindings/EngineError'

/**
 * Command catalog per open connection. Loaded once per tab (the backend
 * caches server data per profile/server/version), shared by the console and
 * the Commands tab. Catalogs are large and read-only, so they are kept
 * shallow (no deep reactivity).
 */
export const useCatalogs = defineStore('catalogs', () => {
  const byConnection = shallowRef<Record<string, CommandCatalog>>({})
  const errors = shallowRef<Record<string, EngineError>>({})
  const inflight = new Map<string, Promise<CommandCatalog | null>>()

  function load(connectionId: string, refresh = false): Promise<CommandCatalog | null> {
    const pending = inflight.get(connectionId)
    if (pending && !refresh) return pending
    const p = ipc
      .catalogGet(connectionId, refresh)
      .then((c) => {
        byConnection.value = { ...byConnection.value, [connectionId]: c }
        const { [connectionId]: _, ...rest } = errors.value
        errors.value = rest
        return c
      })
      .catch((e: EngineError) => {
        errors.value = { ...errors.value, [connectionId]: e }
        return null
      })
      .finally(() => inflight.delete(connectionId))
    inflight.set(connectionId, p)
    return p
  }

  /** Re-reads the session catalog so refusals seen since (NOPERM) show up. */
  function sync(connectionId: string) {
    if (byConnection.value[connectionId]) load(connectionId)
  }

  function forget(connectionId: string) {
    const { [connectionId]: _, ...rest } = byConnection.value
    byConnection.value = rest
  }

  return { byConnection, errors, load, sync, forget }
})
