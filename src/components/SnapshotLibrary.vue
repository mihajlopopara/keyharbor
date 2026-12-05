<script setup lang="ts">
// Snapshot library: two-line rows, newest first, filtered by
// This connection / All connections / Automatic. Selection is kept by id.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import Button from 'primevue/button'
import ContextMenu from 'primevue/contextmenu'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import VirtualScroller from 'primevue/virtualscroller'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ExportFormat } from '@/lib/bindings/ExportFormat'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { ipc } from '@/lib/ipc'
import { formatBytes } from '@/lib/keys'
import { ageTitle, fmt, formatAge, GiB, kindLabel, scopeLabel, stateOf, summaryLine } from '@/lib/snapshots'
import { useNow } from '@/lib/ttl'
import type { OpenTab } from '@/stores/connections'
import { useSnapshots } from '@/stores/snapshots'
import ErrorBox from './ErrorBox.vue'
import SnapshotStateBadge from './SnapshotStateBadge.vue'

export type LibraryFilter = 'this' | 'all' | 'auto'
export type LibraryAction = 'compare' | 'restore' | 'rename' | 'note' | 'delete' | 'remove'

const props = defineProps<{ tab: OpenTab; selectedId: string | null }>()
const emit = defineEmits<{
  select: [SnapshotSummary | null]
  take: []
  import: []
  action: [LibraryAction, SnapshotSummary]
  export: [ExportFormat, SnapshotSummary]
}>()
const snap = useSnapshots()
const now = useNow()

const all = ref<SnapshotSummary[]>([])
const loading = ref(true)
const error = ref<EngineError | null>(null)
const rebuilding = ref(false)
const filter = ref<LibraryFilter>('this')
const text = ref('')
const query = ref('')
let textTimer: ReturnType<typeof setTimeout> | undefined
watch(text, (t) => {
  clearTimeout(textTimer)
  textTimer = setTimeout(() => (query.value = t.trim().toLowerCase()), 150)
})
onBeforeUnmount(() => clearTimeout(textTimer))

const profileId = computed(() => props.tab.profile.id)
const byFilter = computed<Record<LibraryFilter, SnapshotSummary[]>>(() => {
  const manual = all.value.filter((s) => s.kind === 'manual')
  return {
    this: manual.filter((s) => s.source_profile_id === profileId.value),
    all: manual,
    auto: all.value.filter((s) => s.kind === 'automatic' && s.source_profile_id === profileId.value),
  }
})
const filterOptions = computed(() => [
  { value: 'this', label: `This connection (${fmt(byFilter.value.this.length)})` },
  { value: 'all', label: `All connections (${fmt(byFilter.value.all.length)})` },
  { value: 'auto', label: `Automatic (${fmt(byFilter.value.auto.length)})` },
])
const rows = computed(() => {
  const q = query.value
  const list = byFilter.value[filter.value]
  if (!q) return list
  return list.filter((s) => s.name.toLowerCase().includes(q) || (s.note ?? '').toLowerCase().includes(q) || scopeLabel(s).toLowerCase().includes(q))
})
const totalBytes = computed(() => byFilter.value[filter.value].reduce((n, s) => n + s.size_bytes, 0))
const footer = computed(() => {
  const list = byFilter.value[filter.value]
  if (filter.value === 'auto') {
    const a = snap.settings?.auto
    const keep = a ? ` · keeps the newest ${fmt(a.keep_count)} and at most ${+(a.keep_bytes / GiB).toFixed(1)} GiB` : ''
    return `${fmt(list.length)} undo ${list.length === 1 ? 'copy' : 'copies'} · ${formatBytes(totalBytes.value)}${keep}`
  }
  return `${fmt(list.length)} ${list.length === 1 ? 'snapshot' : 'snapshots'} · ${formatBytes(totalBytes.value)}`
})

async function load() {
  error.value = null
  try {
    all.value = (await ipc.snapshotList({ profile_id: null, kind: null })).sort((a, b) => b.created_ms - a.created_ms)
  } catch (e) {
    error.value = e as EngineError
  } finally {
    loading.value = false
  }
  // Keep the selection by id; fall back to the newest row (a selected row is an open row).
  const sel = rows.value.find((s) => s.id === props.selectedId)
  if (sel) emit('select', sel)
  else if (!pendingSelect) emit('select', rows.value[0] ?? null)
  applyPending()
}
let pendingSelect: { snapshotId: string; allConnections?: boolean } | null = null
function applyPending() {
  if (!pendingSelect) return
  const s = all.value.find((x) => x.id === pendingSelect!.snapshotId)
  if (!s) return
  const want: LibraryFilter = s.kind === 'automatic' ? 'auto' : s.source_profile_id === profileId.value && !pendingSelect.allConnections ? 'this' : 'all'
  if (!byFilter.value[filter.value].some((x) => x.id === s.id)) filter.value = want
  text.value = ''
  query.value = ''
  pendingSelect = null
  emit('select', s)
  nextTick(() => scrollTo(s.id))
}
watch(
  () => snap.selectRequest,
  (r) => {
    if (!r || r.tabId !== props.tab.tabId) return
    pendingSelect = { snapshotId: r.snapshotId, allConnections: r.allConnections }
    snap.selectRequest = null
    if (all.value.some((s) => s.id === r.snapshotId)) applyPending()
    else load()
  },
  { immediate: true },
)
watch(() => snap.libraryVersion, load)
onMounted(async () => {
  const f = await ipc.settingsGet('ui.snapshots.libraryFilter').catch(() => null)
  if (f === 'this' || f === 'all' || f === 'auto') filter.value = f
  if (!snap.settings) snap.loadSettings()
  load()
})
watch(filter, (f) => {
  ipc.settingsSet('ui.snapshots.libraryFilter', f).catch(() => undefined)
  if (!rows.value.some((s) => s.id === props.selectedId)) emit('select', rows.value[0] ?? null)
})

async function rebuild() {
  rebuilding.value = true
  try {
    await ipc.snapshotRebuildIndex()
    await load()
  } catch (e) {
    error.value = e as EngineError
  } finally {
    rebuilding.value = false
  }
}

// ---- keyboard: ↑/↓ Home/End move and open; F2 rename; Delete/Backspace delete; Enter → viewer search.
const scroller = ref<InstanceType<typeof VirtualScroller> | null>(null)
function scrollTo(id: string) {
  const i = rows.value.findIndex((s) => s.id === id)
  if (i < 0) return
  const s = scroller.value as unknown as { scrollInView?: (i: number, to: string) => void } | null
  s?.scrollInView?.(i, 'to-start')
}
function move(to: number) {
  const r = rows.value
  if (!r.length) return
  const i = Math.max(0, Math.min(r.length - 1, to))
  emit('select', r[i]!)
  nextTick(() => scrollTo(r[i]!.id))
}
const index = computed(() => rows.value.findIndex((s) => s.id === props.selectedId))
const selected = computed(() => rows.value[index.value] ?? null)
const focusViewer = defineModel<number>('focusViewer', { default: 0 })
function onKey(e: KeyboardEvent) {
  if (e.key === 'ArrowDown') move(index.value + 1)
  else if (e.key === 'ArrowUp') move(index.value - 1)
  else if (e.key === 'Home') move(0)
  else if (e.key === 'End') move(rows.value.length - 1)
  else if (e.key === 'F2' && selected.value) emit('action', 'rename', selected.value)
  else if ((e.key === 'Delete' || e.key === 'Backspace') && selected.value) emit('action', selected.value.file_status === 'missing' ? 'remove' : 'delete', selected.value)
  else if (e.key === 'Enter') focusViewer.value++
  else return
  e.preventDefault()
}

// ---- context menu: same items as the detail header.
const menu = ref<InstanceType<typeof ContextMenu> | null>(null)
const menuRow = ref<SnapshotSummary | null>(null)
const menuItems = computed(() => {
  const s = menuRow.value
  if (!s) return []
  const missing = s.file_status === 'missing'
  const auto = s.kind === 'automatic'
  return [
    { label: 'Compare…', icon: 'pi pi-arrow-right-arrow-left', disabled: missing, command: () => emit('action', 'compare', s) },
    { label: auto ? 'Undo…' : 'Restore…', icon: auto ? 'pi pi-undo' : 'pi pi-replay', disabled: missing, command: () => emit('action', 'restore', s) },
    {
      label: 'Export',
      icon: 'pi pi-file-export',
      disabled: missing,
      items: [
        { label: 'KeyHarbor snapshot (.khsnap)…', icon: 'pi pi-file', command: () => emit('export', 'khsnap', s) },
        { label: 'Redis commands for redis-cli --pipe (.resp)…', icon: 'pi pi-code', command: () => emit('export', 'resp', s) },
        { label: 'NDJSON, one key per line (.ndjson)…', icon: 'pi pi-align-left', command: () => emit('export', 'ndjson', s) },
      ],
    },
    { separator: true },
    { label: 'Rename', icon: 'pi pi-pencil', disabled: missing, command: () => emit('action', 'rename', s) },
    { label: 'Edit note', icon: 'pi pi-file-edit', disabled: missing, command: () => emit('action', 'note', s) },
    { separator: true },
    missing
      ? { label: 'Remove from list', icon: 'pi pi-times', command: () => emit('action', 'remove', s) }
      : { label: 'Delete…', icon: 'pi pi-trash', class: 'kh-menu-danger', command: () => emit('action', 'delete', s) },
  ]
})
function openMenu(e: MouseEvent, s: SnapshotSummary) {
  menuRow.value = s
  emit('select', s)
  menu.value?.show(e)
}
const connected = computed(() => props.tab.session.state !== 'disconnected')
defineExpose({ reload: load })
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="flex flex-col gap-1 border-b kh-border p-1.5">
      <span class="relative">
        <i class="pi pi-search kh-muted absolute top-1/2 left-2 -translate-y-1/2 text-[10px]" />
        <InputText v-model="text" size="small" class="w-full pl-6" placeholder="Filter snapshots by name or scope" aria-label="Filter snapshots" spellcheck="false" />
      </span>
      <div class="flex items-center gap-1">
        <span v-tooltip.bottom="connected ? '' : 'Not connected'">
          <Button label="Take snapshot" icon="pi pi-camera" size="small" severity="secondary" :disabled="!connected" data-kh-snap-take @click="emit('take')" />
        </span>
        <Button label="Import…" icon="pi pi-file-import" size="small" severity="secondary" text data-kh-snap-import @click="emit('import')" />
        <span class="flex-1" />
        <Select v-model="filter" :options="filterOptions" option-label="label" option-value="value" size="small" class="w-44" aria-label="Show snapshots" />
      </div>
    </div>

    <div class="min-h-0 flex-1">
      <div v-if="loading" class="kh-muted flex items-center justify-center gap-2 p-6"><i class="pi pi-spin pi-spinner" />Loading snapshots…</div>
      <div v-else-if="error" class="flex flex-col gap-2 p-2">
        <ErrorBox :error="error" />
        <Button label="Rebuild index" icon="pi pi-refresh" size="small" severity="secondary" class="self-start" :loading="rebuilding" @click="rebuild" />
      </div>
      <VirtualScroller
        v-else-if="rows.length"
        ref="scroller"
        :items="rows"
        :item-size="36"
        class="h-full outline-none"
        scroll-height="100%"
        role="listbox"
        tabindex="0"
        aria-label="Snapshots"
        :pt="{ content: { style: 'width: 100%' } }"
        @keydown="onKey"
      >
        <template #item="{ item, options }">
          <div
            class="flex h-[36px] w-full cursor-default flex-col justify-center gap-px overflow-hidden px-2"
            :class="item.id === selectedId ? 'bg-[var(--kh-row-sel)]' : options.index % 2 ? 'bg-[var(--kh-row-alt)] hover:bg-[var(--kh-row-hover)]' : 'hover:bg-[var(--kh-row-hover)]'"
            role="option"
            :aria-selected="item.id === selectedId"
            data-kh-snap-row
            :data-kh-snap-id="item.id"
            :data-kh-snap-state="stateOf(item)"
            @click="emit('select', item)"
            @contextmenu.prevent="openMenu($event, item)"
          >
            <div class="flex items-center gap-2">
              <SnapshotStateBadge :summary="item" fixed />
              <span class="min-w-0 flex-1 truncate font-semibold" :title="item.name">{{ item.name }}</span>
              <span class="kh-muted w-16 shrink-0 text-right text-[10.5px] tabular-nums" :title="ageTitle(item.created_ms)">{{ formatAge(item.created_ms, now) }}</span>
            </div>
            <div class="flex items-center gap-2">
              <span class="w-[5.25rem] shrink-0 text-[9.5px] font-bold uppercase" :style="{ color: kindLabel(item)?.color }" :title="kindLabel(item)?.title">{{ kindLabel(item)?.text }}</span>
              <span
                class="min-w-0 flex-1 truncate text-[10.5px]"
                :class="item.file_status === 'missing' ? '' : 'kh-muted'"
                :style="item.file_status === 'missing' ? { color: 'var(--kh-danger)' } : undefined"
                :title="summaryLine(item, { allConnections: filter === 'all' })"
              >{{ summaryLine(item, { allConnections: filter === 'all' }) }}</span>
            </div>
          </div>
        </template>
      </VirtualScroller>
      <div v-else-if="query" class="kh-muted p-6 text-center">No snapshots match "{{ text.trim() }}".</div>
      <div v-else-if="filter === 'auto'" class="kh-muted flex flex-col items-center gap-2 p-6 text-center">
        <i class="pi pi-history text-[24px]" />
        <template v-if="snap.settings && !snap.settings.auto.enabled">
          <b style="color: var(--kh-text)">Automatic undo copies are off.</b>
          <Button label="Open Settings" size="small" text @click="snap.settingsOpen = true" />
        </template>
        <template v-else>
          <b style="color: var(--kh-text)">No undo copies yet.</b>
          <span>KeyHarbor saves one automatically before bulk Delete, Set TTL and Remove TTL, key Delete, and restores that overwrite or delete keys.</span>
        </template>
      </div>
      <div v-else class="kh-muted flex flex-col items-center gap-2 p-6 text-center">
        <i class="pi pi-camera text-[24px]" />
        <b style="color: var(--kh-text)">{{ filter === 'this' ? `No snapshots of ${tab.profile.name} yet.` : 'No snapshots yet.' }}</b>
        <span>A snapshot saves keys and values to a file on this computer, so you can compare or restore them later.</span>
        <div class="flex gap-1">
          <Button label="Take snapshot" icon="pi pi-camera" size="small" :disabled="!connected" @click="emit('take')" />
          <Button label="Import…" icon="pi pi-file-import" size="small" text @click="emit('import')" />
        </div>
      </div>
    </div>
    <div class="flex h-[24px] shrink-0 items-center gap-2 border-t kh-border px-2 text-[11px]" style="background: var(--kh-toolbar)">
      <span class="kh-muted min-w-0 truncate" :title="footer">{{ footer }}</span>
    </div>
    <ContextMenu ref="menu" :model="menuItems" />
  </div>
</template>
