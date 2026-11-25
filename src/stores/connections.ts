import { defineStore } from 'pinia'
import { ref, computed } from 'vue'
import { ipc } from '@/lib/ipc'
import type { SessionInfo } from '@/lib/bindings/SessionInfo'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'

export interface OpenTab {
  /** Stable UI id; one connection can later host several tabs. */
  tabId: string
  session: SessionInfo
  profile: ConnectionProfile
  /** Database selected in this tab only. Never changed by commands. */
  db: number
}

export const useConnections = defineStore('connections', () => {
  const tabs = ref<OpenTab[]>([])
  const activeTabId = ref<string | null>(null)

  const active = computed(() => tabs.value.find((t) => t.tabId === activeTabId.value) ?? null)

  async function open(profile: ConnectionProfile, password: string | null) {
    const session = await ipc.connectionOpen(profile.id, password)
    const tab: OpenTab = { tabId: crypto.randomUUID(), session, profile, db: profile.db }
    tabs.value.push(tab)
    activeTabId.value = tab.tabId
    return tab
  }

  async function close(tabId: string) {
    const tab = tabs.value.find((t) => t.tabId === tabId)
    if (!tab) return
    tabs.value = tabs.value.filter((t) => t.tabId !== tabId)
    if (activeTabId.value === tabId) activeTabId.value = tabs.value[tabs.value.length - 1]?.tabId ?? null
    // Closing a tab releases its connection and cancels its in-flight requests.
    await ipc.connectionClose(tab.session.connection_id).catch(() => undefined)
  }

  return { tabs, activeTabId, active, open, close }
})
