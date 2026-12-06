<script setup lang="ts">
// Key list: SCAN-based (never KEYS *), bounded pages, honest status.
// SCAN is not a snapshot: duplicates are removed, results are not globally sorted.
// Loaded keys can be shown flat, as namespace folders or grouped by Cluster hash tag.
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, toRaw, watch } from 'vue'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import Button from 'primevue/button'
import ContextMenu from 'primevue/contextmenu'
import BulkDialog, { type BulkKind } from './BulkDialog.vue'
import VirtualScroller from 'primevue/virtualscroller'
import type { KeyEntry } from '@/lib/bindings/KeyEntry'
import type { EngineError } from '@/lib/bindings/EngineError'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { argText, displayBytes, formatTtl, KEY_TYPES, toPattern, typeColor } from '@/lib/keys'
import type { OpenTab } from '@/stores/connections'
import type { CaptureScope } from '@/lib/bindings/CaptureScope'
import { useSnapshots } from '@/stores/snapshots'
import { ancestorIds, buildIndex, visibleRows, type GroupMode, type TreeRow } from '@/lib/keyTree'
import { liveTtl, useNow } from '@/lib/ttl'

const props = defineProps<{ tab: OpenTab; selected: string | null }>()
const emit = defineEmits<{ select: [KeyEntry]; add: []; delete: [KeyEntry]; bulkDone: [] }>()

const PAGE_TARGET = 500
// TTLs count down live: snapshot from the scan minus the time since it was read.
const now = useNow()
const loadedAt = new Map<string, number>()
function ttlText(e: KeyEntry): string {
  const ms = liveTtl(e.ttl_ms, loadedAt.get(e.key.b64) ?? now.value, now.value)
  return e.ttl_ms >= 0 && ms === 0 ? 'expired' : formatTtl(ms)
}
const keys = ref<KeyEntry[]>([])
const seen = new Set<string>()
const cursor = ref('0')
const complete = ref(false)
const topologyChanged = ref(false)
const isCluster = computed(() => props.tab.profile.topology === 'cluster')
const scanning = ref(false)
const stopRequested = ref(false)
const error = ref<EngineError | null>(null)
const search = ref('')
const typeFilter = ref<string>('all')
let generation = 0

// Grouping of the loaded keys (UI setting, remembered for all connections).
const groupMode = ref<GroupMode>('namespace')
const separator = ref(':')
const groupModes: { value: GroupMode; icon: string; label: string }[] = [
  { value: 'flat', icon: 'pi pi-list', label: 'List (scan order)' },
  { value: 'namespace', icon: 'pi pi-folder', label: 'Folders by separator' },
  { value: 'hashtag', icon: 'pi pi-hashtag', label: 'Group by Cluster hash tag {…}' },
]
/** Folders open by default while searching, closed otherwise; `toggled` holds the exceptions. */
const defaultOpen = ref(false)
const toggled = ref<Set<string>>(new Set())
function toggleFolder(id: string) {
  const s = new Set(toggled.value)
  s.has(id) ? s.delete(id) : s.add(id)
  toggled.value = s
}
function setAllOpen(open: boolean) {
  defaultOpen.value = open
  toggled.value = new Set()
}
onMounted(async () => {
  const v = (await ipc.settingsGet('ui.keys.grouping').catch(() => null)) as { mode?: GroupMode; separator?: string } | null
  if (v?.mode && groupModes.some((m) => m.value === v.mode)) groupMode.value = v.mode
  if (typeof v?.separator === 'string') separator.value = v.separator
})
watch([groupMode, separator], () => {
  toggled.value = new Set()
  ipc.settingsSet('ui.keys.grouping', { mode: groupMode.value, separator: separator.value }).catch(() => undefined)
})
watch(search, (q) => setAllOpen(!!q.trim()))

const caps = computed(() => props.tab.session.capabilities)
const typeOptions = computed(() => [
  { label: 'All types', value: 'all' },
  ...KEY_TYPES.filter((t) => caps.value.data_types.includes(t)).map((t) => ({ label: t, value: t })),
])

async function scan(target: number) {
  const gen = generation
  scanning.value = true
  stopRequested.value = false
  error.value = null
  const goal = keys.value.length + target
  try {
    while (!complete.value && keys.value.length < goal && !stopRequested.value && gen === generation) {
      const page = await ipc.keysScan({
        request_id: crypto.randomUUID(),
        connection_id: props.tab.session.connection_id,
        db: props.tab.db,
        cursor: cursor.value,
        pattern: search.value.trim() ? argText(toPattern(search.value)) : null,
        count: 1000,
        type_filter: typeFilter.value === 'all' ? null : typeFilter.value,
      })
      if (gen !== generation) return
      const at = Date.now()
      for (const k of page.keys) {
        if (!seen.has(k.key.b64)) {
          seen.add(k.key.b64)
          loadedAt.set(k.key.b64, at)
          keys.value.push(k)
        }
      }
      scheduleIndex()
            cursor.value = page.cursor
      complete.value = page.complete
      topologyChanged.value ||= page.topology_changed
    }
  } catch (e) {
    if (gen === generation) error.value = e as EngineError
  } finally {
    if (gen === generation) scanning.value = false
    scheduleIndex()
  }
}

function restart() {
  generation++
  keys.value = []
  seen.clear()
  loadedAt.clear()
  cursor.value = '0'
    complete.value = false
  topologyChanged.value = false
  scanning.value = false
  scheduleIndex()
  scan(PAGE_TARGET)
}

let searchTimer: ReturnType<typeof setTimeout> | undefined
watch(search, () => {
  clearTimeout(searchTimer)
  searchTimer = setTimeout(restart, 300)
})
watch(typeFilter, restart)
watch(() => props.tab.db, restart)
onMounted(restart)

/** Update or remove a single entry after an edit, without rescanning. */
function patch(entry: KeyEntry | null, removedB64?: string) {
  if (removedB64) {
    keys.value = keys.value.filter((k) => k.key.b64 !== removedB64)
    seen.delete(removedB64)
  }
  if (entry) {
    loadedAt.set(entry.key.b64, Date.now())
    const i = keys.value.findIndex((k) => k.key.b64 === entry.key.b64)
    if (i >= 0) keys.value[i] = entry
    else {
      keys.value.unshift(entry)
      seen.add(entry.key.b64)
    }
  }
  scheduleIndex()
}
defineExpose({ restart, patch, currentScope: () => currentScope() })

/** Short node label: strip the prefix/suffix all node addresses share
 *  (redis-cluster-1:6379, -2:6379 → "1", "2"). Full address on hover. */
const nodeLabel = computed(() => {
  const nodes = [...new Set(keys.value.map((k) => k.node).filter((n): n is string => !!n))]
  if (nodes.length < 2) return (n: string) => n
  let pre = nodes[0]!
  for (const n of nodes) while (!n.startsWith(pre)) pre = pre.slice(0, -1)
  let suf = nodes[0]!
  for (const n of nodes) while (!n.endsWith(suf)) suf = suf.slice(1)
  return (n: string) => n.slice(pre.length, n.length - suf.length) || n
})
// Grouping is rebuilt when keys/mode/separator change (at most every 300 ms while a scan
// is loading pages: ~100 ms per rebuild at 100k keys); folder clicks only re-walk open folders.
const indexedKeys = shallowRef<KeyEntry[]>([])
let lastIndexAt = 0
let indexTimer: ReturnType<typeof setTimeout> | undefined
function scheduleIndex() {
  clearTimeout(indexTimer)
  const wait = scanning.value ? Math.max(0, 300 - (Date.now() - lastIndexAt)) : 0
  indexTimer = setTimeout(() => {
    lastIndexAt = Date.now()
    indexedKeys.value = toRaw(keys.value).slice()
  }, wait)
}
onBeforeUnmount(() => clearTimeout(indexTimer))
const treeIndex = computed(() => buildIndex(indexedKeys.value, groupMode.value, separator.value))
const rows = computed<TreeRow[]>(() => visibleRows(treeIndex.value, toggled.value, defaultOpen.value))
const folderCount = computed(() => rows.value.filter((r) => r.kind === 'folder').length)
const nodeOf = (r: TreeRow) => (r.kind === 'key' ? r.entry.node : null)
const selectedEntry = computed(() => keys.value.find((k) => k.key.b64 === props.selected) ?? null)

/** Tree indentation per level (px). */
const INDENT = 16

// Bulk actions: on a folder (its server-side pattern) or on everything matching the search.
const bulk = ref<{ pattern: string; source: string; action: BulkKind } | null>(null)
const folderMenu = ref<InstanceType<typeof ContextMenu> | null>(null)
const menuFolder = ref<{ pattern: string; label: string } | null>(null)
// Each action needs a capability of the store (bulk actions; snapshots).
const bulkItems = (open: (a: BulkKind) => void) =>
  caps.value.bulk
    ? [
        { label: 'Delete keys…', icon: 'pi pi-trash', command: () => open('delete') },
        { label: 'Set TTL…', icon: 'pi pi-clock', command: () => open('expire') },
        { label: 'Remove TTL…', icon: 'pi pi-eraser', command: () => open('persist') },
      ]
    : []
const snap = useSnapshots()
// New items go at the END of the menus so the existing UI-E2E coordinates hold.
const folderMenuItems = computed(() => [
  ...bulkItems((action) => {
    if (menuFolder.value) bulk.value = { pattern: menuFolder.value.pattern, source: `folder ${menuFolder.value.label}`, action }
  }),
  ...(caps.value.bulk && caps.value.snapshots ? [{ separator: true }] : []),
  ...(!caps.value.snapshots ? [] : [{
    label: 'Snapshot folder…',
    icon: 'pi pi-camera',
    command: () => {
      const f = menuFolder.value
      if (f) snap.openCapture({ tabId: props.tab.tabId, scope: { kind: 'pattern', pattern: { text: f.pattern }, type_filter: typeFilter.value === 'all' ? null : typeFilter.value }, sourceLabel: `folder ${f.label}` })
    },
  }]),
])
/** Capture prefill for the toolbar camera and ⌘⇧S: the search (+ type filter), or the whole db. */
function currentScope(): { scope: CaptureScope; sourceLabel?: string } {
  const q = search.value.trim()
  if (!q) return { scope: { kind: 'db' } }
  return { scope: { kind: 'pattern', pattern: { text: toPattern(q) }, type_filter: typeFilter.value === 'all' ? null : typeFilter.value }, sourceLabel: `search "${q}"` }
}
function snapshotSearch() {
  snap.openCapture({ tabId: props.tab.tabId, ...currentScope() })
}
function openFolderMenu(e: MouseEvent, row: TreeRow) {
  if (row.kind !== 'folder' || !row.pattern || !folderMenuItems.value.length) return
  menuFolder.value = { pattern: row.pattern, label: row.path ?? row.label }
  folderMenu.value?.show(e)
}
const searchMenu = ref<InstanceType<typeof ContextMenu> | null>(null)
const searchMenuItems = computed(() => [
  ...bulkItems((action) => {
    bulk.value = { pattern: toPattern(search.value), source: `search "${search.value.trim()}"`, action }
  }),
  ...(caps.value.bulk && caps.value.snapshots ? [{ separator: true }] : []),
  ...(caps.value.snapshots ? [{ label: 'Snapshot matching keys…', icon: 'pi pi-camera', command: () => snapshotSearch() }] : []),
])
function onBulkClose(changed: boolean) {
  bulk.value = null
  if (changed) {
    restart()
    emit('bulkDone') // the workspace refreshes the per-db key counts
  }
}

// Reveal a key selected from outside (created, opened) inside closed folders.
watch(
  () => props.selected,
  () => {
    const e = selectedEntry.value
    if (!e) return
    const ids = ancestorIds(displayBytes(e.key), { mode: groupMode.value, separator: separator.value }, e.key.b64)
    const closed = ids.filter((id) => defaultOpen.value === toggled.value.has(id))
    if (closed.length) toggled.value = new Set([...toggled.value, ...closed])
  },
)
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="flex flex-col gap-1 border-b kh-border p-1.5">
      <span class="p-input-icon-left relative">
        <i class="pi pi-search kh-muted absolute top-1/2 left-2 -translate-y-1/2 text-[10px]" />
        <InputText v-model="search" size="small" class="w-full pl-6" placeholder="Search keys (text or glob: user:*)" aria-label="Search keys" spellcheck="false" />
      </span>
      <div class="flex items-center gap-1">
        <Button label="Add" icon="pi pi-plus" size="small" severity="secondary" @click="emit('add')" />
        <Button label="Delete" icon="pi pi-trash" size="small" severity="secondary" :disabled="!selectedEntry" @click="selectedEntry && emit('delete', selectedEntry)" />
        <span class="flex-1" />
        <Select v-model="typeFilter" :options="typeOptions" option-label="label" option-value="value" size="small" class="w-28" aria-label="Type filter" />
        <Button v-if="search.trim() && searchMenuItems.length" icon="pi pi-list-check" text size="small" aria-label="Bulk action on search results" v-tooltip.bottom="'Bulk action on every key matching the search (preview first)'" @click="searchMenu?.show($event)" />
        <Button v-if="caps.snapshots" icon="pi pi-camera" text size="small" aria-label="Snapshot" v-tooltip.bottom="'Snapshot… (whole database, or the keys matching the search)'" @click="snapshotSearch" />
        <Button icon="pi pi-refresh" text size="small" aria-label="Rescan" v-tooltip.bottom="'Rescan'" @click="restart" />
      </div>
    </div>
    <!-- The grouping switch sits over the key column (it replaces a "Key" label so the row fits next to Node + TTL). -->
    <div class="flex h-[24px] items-center gap-1.5 overflow-hidden border-b kh-border px-2 font-semibold kh-muted text-[11px]" style="background: var(--kh-toolbar)">
      <span v-if="groupMode === 'flat'" class="w-12 shrink-0">Type</span>
      <span class="flex shrink-0 items-center gap-px rounded p-px" style="background: var(--kh-badge-bg)" role="radiogroup" aria-label="Group keys">
        <button
          v-for="m in groupModes"
          :key="m.value"
          type="button"
          role="radio"
          :aria-checked="groupMode === m.value"
          :aria-label="m.label"
          v-tooltip.bottom="m.label"
          class="flex h-[18px] w-[22px] items-center justify-center rounded-[3px]"
          :class="groupMode === m.value ? 'bg-[var(--kh-panel)] shadow-sm' : 'hover:text-[var(--kh-text)]'"
          :style="groupMode === m.value ? { color: 'var(--kh-accent)' } : undefined"
          @click="groupMode = m.value"
        >
          <i :class="m.icon" class="text-[10px]" />
        </button>
      </span>
      <input
        v-if="groupMode === 'namespace'"
        v-model="separator"
        class="kh-mono h-[18px] w-7 rounded border kh-border text-center text-[11px] font-normal"
        style="background: var(--kh-panel); color: var(--kh-text)"
        maxlength="4"
        aria-label="Namespace separator"
        v-tooltip.bottom="'Namespace separator'"
        spellcheck="false"
      />
      <template v-if="groupMode !== 'flat' && folderCount">
        <button type="button" class="hover:text-[var(--kh-text)]" aria-label="Expand all" v-tooltip.bottom="'Expand all'" @click="setAllOpen(true)"><i class="pi pi-plus-circle text-[10px]" /></button>
        <button type="button" class="hover:text-[var(--kh-text)]" aria-label="Collapse all" v-tooltip.bottom="'Collapse all'" @click="setAllOpen(false)"><i class="pi pi-minus-circle text-[10px]" /></button>
      </template>
      <span class="flex-1" />
      <!-- Same 8 px gaps as the rows (kh-row) so the columns line up. -->
      <span class="flex shrink-0 items-center gap-2 pl-0.5">
        <span v-if="isCluster" class="w-12">Node</span>
        <span class="w-14 text-right">TTL</span>
      </span>
    </div>
    <div class="min-h-0 flex-1">
      <VirtualScroller v-if="rows.length" :items="rows" :item-size="22" class="h-full" scroll-height="100%" role="tree" aria-label="Keys" :pt="{ content: { style: 'width: 100%' } }">
        <template #item="{ item, options }">
          <div
            v-if="item.kind === 'folder'"
            class="kh-row w-full overflow-hidden"
            :style="{ background: options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
            role="treeitem"
            :aria-expanded="item.open"
            :aria-level="item.depth + 1"
            :title="`${item.count.toLocaleString()} loaded ${item.count === 1 ? 'key' : 'keys'}${complete ? '' : ' (scan not complete: more may exist)'}${item.slot !== undefined ? ` · slot ${item.slot}` : ''}`"
            @click="toggleFolder(item.id)"
            @contextmenu.prevent="openFolderMenu($event, item)"
          >
            <span class="flex min-w-0 flex-1 items-center gap-1">
              <span class="kh-indent shrink-0 self-stretch" :style="{ width: `${item.depth * INDENT}px` }" />
              <i class="pi kh-muted w-3 shrink-0 text-center text-[8px]" :class="item.open ? 'pi-chevron-down' : 'pi-chevron-right'" />
              <i class="pi shrink-0 text-[10.5px]" :class="groupMode === 'hashtag' ? 'pi-hashtag' : item.open ? 'pi-folder-open' : 'pi-folder'" style="color: var(--kh-t-string)" />
              <span class="kh-mono min-w-0 truncate font-semibold">{{ item.label }}</span>
              <span class="kh-muted shrink-0 rounded px-1 text-[9.5px] tabular-nums" style="background: var(--kh-badge-bg)">{{ item.count.toLocaleString() }}{{ complete ? '' : '+' }}</span>
              <span v-if="item.slot !== undefined" class="kh-muted shrink-0 text-[10px]">slot {{ item.slot }}</span>
            </span>
            <button
              v-if="item.pattern"
              type="button"
              class="kh-folder-actions kh-muted shrink-0 rounded px-1 hover:text-[var(--kh-text)]"
              :aria-label="`Bulk actions for ${item.label}`"
              v-tooltip.left="'Bulk actions on every key in this folder'"
              @click.stop="openFolderMenu($event, item)"
            >
              <i class="pi pi-ellipsis-h text-[10px]" />
            </button>
          </div>
          <div
            v-else
            class="kh-row w-full overflow-hidden"
            :class="{ 'kh-selected': item.id === selected }"
            :style="{ background: item.id === selected ? undefined : options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
            role="treeitem"
            :aria-level="item.depth + 1"
            :aria-selected="item.id === selected"
            @click="emit('select', item.entry)"
          >
            <!-- Flat list: Type column. Tree: indent, then the type beside the name (aligned with sibling folder icons). -->
            <template v-if="groupMode === 'flat'">
              <span class="w-12 shrink-0 text-[10px] font-semibold uppercase" :style="{ color: typeColor(item.entry.key_type) }">{{ item.entry.key_type ?? 'gone' }}</span>
              <span class="kh-mono min-w-0 flex-1 truncate" :title="item.name">{{ item.label }}</span>
            </template>
            <span v-else class="flex min-w-0 flex-1 items-center gap-1">
              <span class="kh-indent shrink-0 self-stretch" :style="{ width: `${item.depth * INDENT}px` }" />
              <span class="w-3 shrink-0" />
              <span class="w-12 shrink-0 text-[9.5px] font-semibold uppercase" :style="{ color: typeColor(item.entry.key_type) }">{{ item.entry.key_type ?? 'gone' }}</span>
              <span class="kh-mono min-w-0 flex-1 truncate" :title="item.name">{{ item.label }}</span>
            </span>
            <span v-if="isCluster" class="kh-mono kh-muted w-12 shrink-0 truncate text-[10.5px]" :title="nodeOf(item) ?? ''">{{ nodeOf(item) ? nodeLabel(nodeOf(item)!) : '' }}</span>
            <span class="w-14 shrink-0 text-right text-[10.5px] tabular-nums" :class="ttlText(item.entry) === 'expired' ? 'text-amber-600' : 'kh-muted'">{{ ttlText(item.entry) }}</span>
          </div>
        </template>
      </VirtualScroller>
      <div v-else-if="!scanning && !error" class="kh-muted p-4 text-center">{{ search || typeFilter !== 'all' ? 'No matching keys.' : 'This database is empty.' }}</div>
      <div v-if="error" class="m-2 rounded border border-red-400 p-2 text-[11px]" style="color: var(--kh-danger)">
        {{ errorKindLabel[error.kind] }}: {{ error.message }}
      </div>
    </div>
    <div class="flex h-[24px] items-center gap-2 border-t kh-border px-2 text-[11px]" style="background: var(--kh-toolbar)">
      <i v-if="scanning" class="pi pi-spin pi-spinner text-[10px]" />
      <span class="kh-muted">
        {{ keys.length.toLocaleString() }} key{{ keys.length === 1 ? '' : 's' }}<template v-if="groupMode !== 'flat' && keys.length"> loaded</template>
                · {{ complete ? 'scan complete' : scanning ? 'scanning…' : 'more available' }}
        <template v-if="isCluster"> · all primaries</template>
      </span>
      <span v-if="topologyChanged" class="text-amber-600" title="Primaries changed during the scan; some keys may be missing or listed twice. Rescan for a full list.">topology changed</span>
      <span class="flex-1" />
      <button v-if="scanning" type="button" class="underline" @click="stopRequested = true">Stop</button>
      <template v-else-if="!complete">
        <button type="button" class="underline" @click="scan(PAGE_TARGET)">Load more</button>
        <button type="button" class="underline" @click="scan(Number.MAX_SAFE_INTEGER)">Load all</button>
      </template>
    </div>
    <ContextMenu ref="folderMenu" :model="folderMenuItems" />
    <ContextMenu ref="searchMenu" :model="searchMenuItems" />
    <BulkDialog v-if="bulk" :tab="tab" :pattern="bulk.pattern" :source="bulk.source" :type-filter="typeFilter === 'all' ? null : typeFilter" :initial-action="bulk.action" @close="onBulkClose" />
  </div>
</template>

<style scoped>
/* Tree guides: one faint vertical line per ancestor level, like a file tree. */
.kh-indent {
  background-image: repeating-linear-gradient(to right, transparent 0 5px, var(--kh-border) 5px 6px, transparent 6px 16px);
}
/* Folder actions appear on hover/focus only, so rows stay quiet. */
.kh-folder-actions { opacity: 0; }
.kh-row:hover .kh-folder-actions, .kh-folder-actions:focus-visible { opacity: 1; }
</style>
