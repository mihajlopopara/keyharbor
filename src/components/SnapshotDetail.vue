<script setup lang="ts">
// Snapshot detail: header with state, source, caveat,
// completeness and note, then the key viewer and the read-only value.
import { computed, nextTick, ref, watch } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import Menu from 'primevue/menu'
import Textarea from 'primevue/textarea'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ExportFormat } from '@/lib/bindings/ExportFormat'
import type { SnapshotHeader } from '@/lib/bindings/SnapshotHeader'
import type { SnapshotKeyRow } from '@/lib/bindings/SnapshotKeyRow'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { envMeta } from '@/lib/env'
import { formatBytes } from '@/lib/keys'
import { agoText, completenessLines, fmt, kindLabel, longDateTime, scopeText, seconds } from '@/lib/snapshots'
import { useNow } from '@/lib/ttl'
import { useProfiles } from '@/stores/profiles'
import { useSnapshots } from '@/stores/snapshots'
import type { OpenTab } from '@/stores/connections'
import ErrorBox from './ErrorBox.vue'
import SnapshotKeyList from './SnapshotKeyList.vue'
import SnapshotStateBadge from './SnapshotStateBadge.vue'
import SnapshotValue from './SnapshotValue.vue'
import SplitPane from './SplitPane.vue'

const props = defineProps<{ tab: OpenTab; summary: SnapshotSummary }>()
const emit = defineEmits<{ compare: []; restore: []; export: [ExportFormat]; deleted: [string]; changed: [SnapshotSummary] }>()
const confirm = useConfirm()
const toast = useToast()
const snap = useSnapshots()
const profiles = useProfiles()
const now = useNow()

const header = ref<SnapshotHeader | null>(null)
const error = ref<EngineError | null>(null)
const missing = computed(() => props.summary.file_status === 'missing' || error.value?.code === 'SNAP_FILE_MISSING')
const row = ref<SnapshotKeyRow | null>(null)
let seq = 0
async function load() {
  const s = ++seq
  header.value = null
  error.value = null
  row.value = null
  if (props.summary.file_status === 'missing') return
  try {
    const h = await ipc.snapshotOpen(props.summary.id)
    if (s === seq) header.value = h
  } catch (e) {
    if (s === seq) error.value = e as EngineError
  }
}
watch(() => props.summary.id, load, { immediate: true })

const s = computed(() => header.value?.summary ?? props.summary)
const kind = computed(() => kindLabel(s.value))
const profile = computed(() => profiles.byId.get(s.value.source_profile_id) ?? null)
const env = computed(() => (profile.value ? envMeta(profile.value.environment) : null))
const isAuto = computed(() => s.value.kind === 'automatic')
const completeness = computed(() => (header.value ? completenessLines(header.value) : { lines: [], muted: [] }))
const nodeCounts = computed(() => (header.value?.nodes ?? []).map(([a, n]) => `${a} ${fmt(n)}`).join(' · '))
const ttlApprox = computed(() => header.value?.clock_basis === 'approximate')
const fromReplica = computed(() => header.value?.warnings.includes('from_replica'))

// ---- rename / note
const renaming = ref(false)
const nameInput = ref('')
const nameError = ref('')
const nameBox = ref<InstanceType<typeof InputText> | null>(null)
async function startRename() {
  if (missing.value) return
  nameInput.value = s.value.name
  nameError.value = ''
  renaming.value = true
  await nextTick()
  const el = (nameBox.value as unknown as { $el?: HTMLInputElement } | null)?.$el
  el?.focus()
  el?.select()
}
let renameBusy = false
async function saveRename() {
  if (!renaming.value || renameBusy) return
  const n = nameInput.value.trim()
  if (!n) {
    nameError.value = 'Enter a name.'
    return
  }
  if (n === s.value.name) {
    renaming.value = false
    return
  }
  renameBusy = true
  try {
    const r = await ipc.snapshotRename(s.value.id, n)
    if (header.value) header.value = { ...header.value, summary: r }
    renaming.value = false
    emit('changed', r)
    snap.bump()
  } catch (e) {
    nameError.value = (e as EngineError).message
  } finally {
    renameBusy = false
  }
}
const noting = ref(false)
const noteInput = ref('')
const noteMore = ref(false)
function startNote() {
  if (missing.value) return
  noteInput.value = s.value.note ?? ''
  noting.value = true
}
async function saveNote() {
  try {
    const r = await ipc.snapshotSetNote(s.value.id, noteInput.value.trim() ? noteInput.value : null)
    if (header.value) header.value = { ...header.value, summary: r }
    noting.value = false
    emit('changed', r)
    snap.bump()
  } catch (e) {
    toast.add({ severity: 'error', summary: 'Note not saved', detail: (e as EngineError).message, life: 6000 })
  }
}
function onNoteKey(e: KeyboardEvent) {
  if (e.key === 'Escape') noting.value = false
  else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) saveNote()
}

// ---- delete
function askDelete() {
  const x = s.value
  confirm.require({
    header: 'Delete snapshot',
    message: `Delete "${x.name}"?\n\nThe file is removed from disk (${formatBytes(x.size_bytes)}). This can't be undone.`,
    acceptProps: { label: 'Delete snapshot', severity: 'danger', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: () => remove(),
  })
}
async function remove() {
  const id = s.value.id
  try {
    await ipc.snapshotDelete(id)
    emit('deleted', id)
    snap.bump()
  } catch (e) {
    toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 8000 })
  }
}
// ---- menus
const exportMenu = ref<InstanceType<typeof Menu> | null>(null)
const moreMenu = ref<InstanceType<typeof Menu> | null>(null)
const exportItems = [
  { label: 'KeyHarbor snapshot (.khsnap)…', icon: 'pi pi-file', command: () => emit('export', 'khsnap') },
  { label: 'Redis commands for redis-cli --pipe (.resp)…', icon: 'pi pi-code', command: () => emit('export', 'resp') },
  { label: 'NDJSON, one key per line (.ndjson)…', icon: 'pi pi-align-left', command: () => emit('export', 'ndjson') },
]
const moreItems = computed(() =>
  missing.value
    ? [{ label: 'Remove from list', icon: 'pi pi-times', command: () => remove() }]
    : [
        { label: 'Rename', icon: 'pi pi-pencil', command: () => startRename() },
        { label: 'Edit note', icon: 'pi pi-file-edit', command: () => startNote() },
        { separator: true },
        { label: 'Delete…', icon: 'pi pi-trash', class: 'kh-menu-danger', command: () => askDelete() },
      ],
)
const missingReason = 'The snapshot file is missing'
const keyList = ref<InstanceType<typeof SnapshotKeyList> | null>(null)
const focusSearch = () => keyList.value?.focusSearch()
defineExpose({ startRename, startNote, askDelete, remove, focusSearch })
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <!-- A: header -->
    <div class="flex shrink-0 flex-col gap-0.5 border-b kh-border px-2 py-1.5 text-[11px]" style="background: var(--kh-toolbar)">
      <div class="flex min-w-0 items-center gap-2">
        <SnapshotStateBadge :summary="s" />
        <span v-if="kind" class="shrink-0 text-[9.5px] font-bold uppercase" :style="{ color: kind.color }" :title="kind.title">{{ kind.text }}</span>
        <template v-if="renaming">
          <InputText ref="nameBox" v-model="nameInput" size="small" class="min-w-0 flex-1" maxlength="200" aria-label="Snapshot name" @keydown.enter.prevent="saveRename" @keydown.esc.prevent="renaming = false" @blur="saveRename" />
          <span v-if="nameError" class="shrink-0 text-[10.5px]" style="color: var(--kh-danger)">{{ nameError }}</span>
        </template>
        <span v-else class="min-w-0 flex-1 truncate text-[12px] font-semibold" :title="`${s.name} (double-click to rename)`" @dblclick="startRename">{{ s.name }}</span>
        <span class="flex shrink-0 items-center gap-1">
          <span v-tooltip.bottom="missing ? missingReason : ''"><Button label="Compare…" icon="pi pi-arrow-right-arrow-left" size="small" severity="secondary" :disabled="missing" @click="emit('compare')" /></span>
          <span v-tooltip.bottom="missing ? missingReason : ''"><Button :label="isAuto ? 'Undo…' : 'Restore…'" :icon="isAuto ? 'pi pi-undo' : 'pi pi-replay'" size="small" outlined :disabled="missing" @click="emit('restore')" /></span>
          <span v-tooltip.bottom="missing ? missingReason : ''"><Button size="small" severity="secondary" text class="gap-1" :disabled="missing" aria-label="Export" aria-haspopup="true" @click="exportMenu?.toggle($event)"><i class="pi pi-file-export text-[11px]" /><span>Export</span><i class="pi pi-chevron-down text-[9px]" /></Button></span>
          <Button icon="pi pi-ellipsis-h" size="small" text severity="secondary" aria-label="More snapshot actions" aria-haspopup="true" @click="moreMenu?.toggle($event)" />
        </span>
      </div>
      <div class="kh-muted flex min-w-0 items-center gap-1.5 truncate">
        <span class="shrink-0">{{ s.source_name }}</span>
        <span v-if="env" class="shrink-0 rounded px-1 text-[9.5px] font-bold text-white" :style="{ background: env.color }">{{ env.short }}</span>
        <span>·</span>
        <span v-if="s.server_version" class="shrink-0">{{ header?.server_name ?? 'redis' }} {{ s.server_version }}</span>
        <b v-else class="shrink-0" title="INFO was not permitted for this user">version unknown</b>
        <span>·</span><span class="shrink-0">{{ s.topology }}</span><span>·</span>
        <span class="kh-mono shrink-0">{{ s.address }}</span><span>·</span><span class="shrink-0">db {{ s.db }}</span><span>·</span>
        <span class="min-w-0 truncate" :title="scopeText(s)">{{ scopeText(s) }}</span>
      </div>
      <div v-if="isAuto && s.operation" class="kh-muted flex min-w-0 items-center gap-1.5">
        <i class="pi pi-history text-[10px]" /><span class="min-w-0 truncate">Undo copy saved before <b style="color: var(--kh-text)">{{ s.operation.label }}</b> on {{ s.source_name }} · db {{ s.db }}</span>
      </div>
      <template v-if="missing">
        <div class="mt-0.5 rounded border border-red-400 bg-red-50 px-2 py-1 text-red-800 dark:bg-red-950 dark:text-red-200" role="alert">
          <b>The snapshot file is missing.</b> It was moved or deleted outside KeyHarbor{{ error ? `: ${error.message.replace(/^The snapshot file is missing: /, '')}` : '.' }}
        </div>
      </template>
      <ErrorBox v-else-if="error" :error="error" />
      <template v-else>
        <div class="kh-muted flex min-w-0 flex-wrap items-center gap-x-1.5">
          <span>{{ fmt(s.key_count) }} keys · {{ formatBytes(s.size_bytes) }} · captured in {{ seconds(s.duration_ms) }} · {{ longDateTime(s.created_ms) }} ({{ agoText(s.created_ms, now) }})</span>
          <span v-if="fromReplica" class="text-amber-600">· from replica, may lag</span>
          <span v-if="ttlApprox" class="text-amber-600" title="Redis < 7.0 has no PEXPIRETIME: expiry = server TIME at start + elapsed + PTTL">· TTL approximate ±RTT</span>
        </div>
        <div class="kh-muted flex items-center gap-1.5">
          <i class="pi pi-info-circle text-[10px]" />
          <b v-if="isAuto">Saved over {{ seconds(s.duration_ms) }} before the change; not a point-in-time copy across keys.</b>
          <b v-else>Captured over {{ seconds(s.duration_ms) }}; not a point-in-time copy across keys.</b>
        </div>
        <div v-if="completeness.lines.length" class="mt-0.5 flex flex-col rounded border px-2 py-1" style="border-color: var(--kh-env-stg)">
          <template v-for="l in completeness.lines" :key="l.text">
            <button v-if="l.showSkipped" type="button" class="self-start underline" @click="keyList?.showSkipped()">Show skipped keys</button>
            <span v-else class="flex items-center gap-1.5"><i class="pi text-[10px]" :class="l.icon" style="color: var(--kh-env-stg)" />{{ l.text }}</span>
          </template>
        </div>
        <div v-for="l in completeness.muted" :key="l.text" class="flex items-center gap-1.5" :class="l.tone === 'amber' ? 'text-amber-600' : 'kh-muted'"><i class="pi text-[10px]" :class="l.icon" />{{ l.text }}</div>
        <div v-if="header && header.nodes.length > 1" class="kh-muted flex min-w-0 items-center gap-1.5" :title="nodeCounts">
          <i class="pi pi-server text-[10px]" /><span class="kh-mono min-w-0 truncate text-[10.5px]">{{ nodeCounts }}</span>
        </div>
        <div v-if="noting" class="flex flex-col gap-1">
          <Textarea v-model="noteInput" auto-resize rows="2" maxlength="2000" class="w-full text-[11px]" aria-label="Note" autofocus @keydown="onNoteKey" />
          <div class="flex gap-1"><Button label="Save" size="small" @click="saveNote" /><Button label="Cancel" size="small" text severity="secondary" @click="noting = false" /></div>
        </div>
        <div v-else-if="s.note" class="flex min-w-0 items-start gap-1.5">
          <span class="kh-label pt-px">Note</span>
          <span class="min-w-0 flex-1 whitespace-pre-wrap" :class="noteMore ? '' : 'line-clamp-3'">{{ s.note }}</span>
          <button v-if="!noteMore && (s.note.split('\n').length > 3 || s.note.length > 240)" type="button" class="kh-muted shrink-0 underline" @click="noteMore = true">Show more</button>
          <Button icon="pi pi-pencil" size="small" text class="h-5 w-5 shrink-0 p-0" aria-label="Edit note" v-tooltip.left="'Edit note'" @click="startNote" />
        </div>
        <button v-else type="button" class="kh-muted self-start hover:underline" @click="startNote">Add note</button>
      </template>
    </div>

    <!-- B + C: key viewer | value -->
    <div class="min-h-0 flex-1">
      <div v-if="missing" class="kh-muted p-6 text-center">No keys to show: the file is missing.</div>
      <div v-else-if="!header && !error" class="kh-muted flex items-center justify-center gap-2 p-6"><i class="pi pi-spin pi-spinner" />Opening snapshot…</div>
      <SplitPane v-else-if="header" :initial="430" :min="300" storage-key="snapshot-keys">
        <template #first>
          <div class="h-full border-r kh-border" style="background: var(--kh-sidebar)">
            <SnapshotKeyList ref="keyList" :snapshot-id="s.id" :header="header" :selected="row?.key.b64 ?? null" @select="row = $event" />
          </div>
        </template>
        <template #second>
          <div class="kh-panel h-full"><SnapshotValue :snapshot-id="s.id" :row="row" :captured-ms="s.created_ms" :source-version="s.server_version" /></div>
        </template>
      </SplitPane>
    </div>
    <Menu ref="exportMenu" :model="exportItems" popup />
    <Menu ref="moreMenu" :model="moreItems" popup />
  </div>
</template>
