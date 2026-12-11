import { defineStore } from 'pinia'
import { ref, computed } from 'vue'
import { ipc } from '@/lib/ipc'
import { useCatalogs } from './catalog'
import type { SessionInfo } from '@/lib/bindings/SessionInfo'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'

export type WorkspaceView = 'keys' | 'console' | 'lua' | 'pubsub' | 'log' | 'topology' | 'commands' | 'snapshots' | 'monitor'

export interface OpenTab {
  tabId: string
  session: SessionInfo
  profile: ConnectionProfile
  /** Database used by this tab's key browser. Never changed by commands. */
  db: number
  view: WorkspaceView
  /** Command to show in the Commands tab (set by the console's help bar). */
  commandFocus?: string | null
}

/** `null` active tab = the Connections home screen. */
export const useConnections = defineStore('connections', () => {
  const tabs = ref<OpenTab[]>([])
  const activeTabId = ref<string | null>(null)
  const active = computed(() => tabs.value.find((t) => t.tabId === activeTabId.value) ?? null)

  async function open(profile: ConnectionProfile, password: string | null, trustHostKey: string | null = null) {
    const session = await ipc.connectionOpen(profile.id, password, trustHostKey)
    const tab: OpenTab = { tabId: crypto.randomUUID(), session, profile, db: profile.topology === 'cluster' ? 0 : profile.db, view: 'keys' }
    tabs.value.push(tab)
    activeTabId.value = tab.tabId
    return tab
  }

  async function close(tabId: string) {
    const tab = tabs.value.find((t) => t.tabId === tabId)
    if (!tab) return
    tabs.value = tabs.value.filter((t) => t.tabId !== tabId)
    if (activeTabId.value === tabId) activeTabId.value = tabs.value[tabs.value.length - 1]?.tabId ?? null
    useCatalogs().forget(tab.session.connection_id)
    // Releases the connection and cancels its requests, consoles and subscriptions.
    await ipc.connectionClose(tab.session.connection_id).catch(() => undefined)
  }

  return { tabs, activeTabId, active, open, close }
})
