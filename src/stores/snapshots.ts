// Cross-component snapshot requests: the Keys tab, the Snapshots
// tab and the undo toast open the same dialogs, mounted once per workspace.
import { defineStore } from 'pinia'
import { ref } from 'vue'
import type { CaptureScope } from '@/lib/bindings/CaptureScope'
import type { CompareRestriction } from '@/lib/bindings/CompareRestriction'
import type { ExportFormat } from '@/lib/bindings/ExportFormat'
import type { ImportStart } from '@/lib/bindings/ImportStart'
import type { SnapshotSettings } from '@/lib/bindings/SnapshotSettings'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { ipc } from '@/lib/ipc'
import { useConnections } from './connections'

export interface CaptureReq { tabId: string; scope: CaptureScope; sourceLabel?: string; keyText?: string }
export interface RestoreReq { tabId: string; snapshotId: string; mode: 'restore' | 'undo'; only?: CompareRestriction | null; onlyCount?: number }
export interface CompareReq { tabId: string; snapshotId: string; target?: { tabId: string; db: number } }
type Toaster = (m: Record<string, unknown>) => void

export const useSnapshots = defineStore('snapshots', () => {
  const libraryVersion = ref(0)
  const capture = ref<CaptureReq | null>(null)
  const restore = ref<RestoreReq | null>(null)
  const exportReq = ref<{ tabId: string; snapshotId: string; format: ExportFormat } | null>(null)
  const importReq = ref<{ tabId: string; start: ImportStart } | null>(null)
  const selectRequest = ref<{ tabId: string; snapshotId: string; allConnections?: boolean } | null>(null)
  const compareReq = ref<CompareReq | null>(null)
  const settings = ref<SnapshotSettings | null>(null)
  const settingsOpen = ref(false)
  let toaster: Toaster | null = null

  const bump = () => libraryVersion.value++
  async function loadSettings(): Promise<SnapshotSettings | null> {
    try {
      settings.value = await ipc.snapshotSettingsGet()
    } catch {
      /* keep the cached value */
    }
    return settings.value
  }
  const undoOn = () => settings.value?.auto.enabled ?? true

  function openCapture(r: CaptureReq) {
    capture.value = r
  }
  function openRestore(r: RestoreReq) {
    restore.value = r
  }
  function openExport(tabId: string, snapshotId: string, format: ExportFormat) {
    exportReq.value = { tabId, snapshotId, format }
  }
  /** Shows a snapshot in the Snapshots tab of `tabId`. */
  function select(tabId: string, snapshotId: string, allConnections = false) {
    const tab = useConnections().tabs.find((t) => t.tabId === tabId)
    if (tab) tab.view = 'snapshots'
    selectRequest.value = { tabId, snapshotId, allConnections }
  }
  function openCompare(r: CompareReq) {
    const tab = useConnections().tabs.find((t) => t.tabId === r.tabId)
    if (tab) tab.view = 'snapshots'
    compareReq.value = r
  }

  function setToaster(t: Toaster) {
    toaster = t
  }
  /** Result toast: with Undo when an undo copy exists. */
  function resultToast(o: { summary: string; detail: string; snapshotId: string | null }) {
    if (!toaster) return
    if (o.snapshotId) toaster({ group: 'undo', severity: 'success', summary: o.summary, detail: o.detail, life: 20000, snapshotId: o.snapshotId })
    else toaster({ severity: 'success', summary: o.summary, detail: o.detail, life: 4000 })
  }

  /** Undo from the toast / a report / an automatic snapshot: the workspace of the operation's connection opens the Restore dialog in Undo mode. */
  async function requestUndo(snapshotId: string, known?: SnapshotSummary) {
    let s = known ?? null
    if (!s) {
      try {
        s = (await ipc.snapshotOpen(snapshotId)).summary
      } catch (e) {
        toaster?.({ severity: 'error', summary: 'Undo copy not available', detail: (e as { message?: string }).message ?? String(e), life: 8000 })
        return
      }
    }
    const conns = useConnections()
    const tabs = conns.tabs.filter((t) => t.profile.id === s!.source_profile_id)
    const tab = tabs.find((t) => t.tabId === conns.activeTabId) ?? tabs[0]
    if (!tab) {
      toaster?.({ severity: 'warn', summary: `Open ${s.source_name} to undo.`, detail: 'The undo copy is kept in Snapshots › Automatic.', life: 8000 })
      return
    }
    conns.activeTabId = tab.tabId
    restore.value = { tabId: tab.tabId, snapshotId, mode: 'undo' }
  }

  return {
    libraryVersion, capture, restore, exportReq, importReq, selectRequest, compareReq, settings, settingsOpen,
    bump, loadSettings, undoOn, openCapture, openRestore, openExport, select, openCompare, setToaster, resultToast, requestUndo,
  }
})
