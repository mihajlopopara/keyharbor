<script setup lang="ts">
// Snapshots tab: library | detail, or the Compare view.
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useToast } from 'primevue/usetoast'
import type { CompareRestriction } from '@/lib/bindings/CompareRestriction'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ExportFormat } from '@/lib/bindings/ExportFormat'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { errorKindLabel, ipc } from '@/lib/ipc'
import type { OpenTab } from '@/stores/connections'
import { useSnapshots } from '@/stores/snapshots'
import CompareView from './CompareView.vue'
import SnapshotDetail from './SnapshotDetail.vue'
import SnapshotLibrary, { type LibraryAction } from './SnapshotLibrary.vue'
import SplitPane from './SplitPane.vue'

const props = defineProps<{ tab: OpenTab; active: boolean }>()
const snap = useSnapshots()
const toast = useToast()

const selected = ref<SnapshotSummary | null>(null)
const detail = ref<InstanceType<typeof SnapshotDetail> | null>(null)
const library = ref<InstanceType<typeof SnapshotLibrary> | null>(null)
const comparing = ref<{ summary: SnapshotSummary; target: { tabId: string; db: number } | null; key: number } | null>(null)
const focusViewer = ref(0)
watch(focusViewer, () => detail.value?.focusSearch())

function take() {
  snap.openCapture({ tabId: props.tab.tabId, scope: { kind: 'db' } })
}
async function importIt() {
  try {
    const start = await ipc.snapshotImport()
    if (start) snap.importReq = { tabId: props.tab.tabId, start }
  } catch (e) {
    toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 8000 })
  }
}
function compare(s: SnapshotSummary, target: { tabId: string; db: number } | null = null) {
  comparing.value = { summary: s, target, key: Date.now() }
}
function restore(s: SnapshotSummary, only: CompareRestriction | null = null, onlyCount = 0) {
  if (s.kind === 'automatic' && !only) snap.requestUndo(s.id, s)
  else snap.openRestore({ tabId: props.tab.tabId, snapshotId: s.id, mode: 'restore', only, onlyCount })
}
function exportIt(format: ExportFormat, s: SnapshotSummary) {
  snap.openExport(props.tab.tabId, s.id, format)
}
async function onAction(a: LibraryAction, s: SnapshotSummary) {
  selected.value = s
  await nextTick()
  if (a === 'compare') compare(s)
  else if (a === 'restore') restore(s)
  else if (a === 'rename') detail.value?.startRename()
  else if (a === 'note') detail.value?.startNote()
  else if (a === 'delete') detail.value?.askDelete()
  else if (a === 'remove') detail.value?.remove()
}
function onDeleted() {
  selected.value = null
}
function onChanged(s: SnapshotSummary) {
  selected.value = s
}
// "Compare now" from a restore report.
watch(
  () => snap.compareReq,
  async (r) => {
    if (!r || r.tabId !== props.tab.tabId) return
    snap.compareReq = null
    try {
      const h = await ipc.snapshotOpen(r.snapshotId)
      compare(h.summary, r.target ?? null)
    } catch {
      /* the snapshot is gone: nothing to compare */
    }
  },
  { immediate: true },
)
// ⌘F / Ctrl+F focuses the viewer search while this tab is visible.
const isMac = navigator.userAgent.includes('Mac')
function onKey(e: KeyboardEvent) {
  if (!props.active || comparing.value) return
  if ((isMac ? e.metaKey : e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') {
    e.preventDefault()
    detail.value?.focusSearch()
  }
}
onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))
</script>

<template>
  <div class="h-full" data-kh-tab="snapshots">
    <CompareView
      v-if="comparing"
      :key="comparing.key"
      :tab="tab"
      :summary="comparing.summary"
      :initial-target="comparing.target"
      @back="comparing = null"
      @restore="(only, n) => restore(comparing!.summary, only, n)"
    />
    <SplitPane v-show="!comparing" :initial="420" :min="320" :max="640" storage-key="snapshots">
      <template #first>
        <div class="h-full border-r kh-border" style="background: var(--kh-sidebar)">
          <SnapshotLibrary
            ref="library"
            v-model:focus-viewer="focusViewer"
            :tab="tab"
            :selected-id="selected?.id ?? null"
            @select="selected = $event"
            @take="take"
            @import="importIt"
            @action="onAction"
            @export="exportIt"
          />
        </div>
      </template>
      <template #second>
        <div class="kh-panel h-full">
          <SnapshotDetail
            v-if="selected"
            ref="detail"
            :key="selected.id"
            :tab="tab"
            :summary="selected"
            @compare="compare(selected!)"
            @restore="restore(selected!)"
            @export="(f) => exportIt(f, selected!)"
            @deleted="onDeleted"
            @changed="onChanged"
          />
          <div v-else class="kh-muted flex h-full items-center justify-center">Select a snapshot to see its keys.</div>
        </div>
      </template>
    </SplitPane>
  </div>
</template>
