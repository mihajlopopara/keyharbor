<script setup lang="ts">
// One open connection: Keys · Console · Lua · Pub/Sub · Log · Topology · Commands · Snapshots · Monitor,
// limited to what the session's store can do (its capabilities).
// The header carries the connection color so production is unmistakable.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import Button from 'primevue/button'
import Select, { type SelectFilterEvent } from 'primevue/select'
import { useToast } from 'primevue/usetoast'
import type { KeyEntry } from '@/lib/bindings/KeyEntry'
import { ipc } from '@/lib/ipc'
import { describeDb, formatCount, parseKeyspace, type DbStats } from '@/lib/keys'
import { envMeta } from '@/lib/env'
import { connectionColor } from '@/lib/color'
import type { OpenTab, WorkspaceView } from '@/stores/connections'
import KeyList from './KeyList.vue'
import KeyDetail from './KeyDetail.vue'
import SplitPane from './SplitPane.vue'
import ConsolePanel from './ConsolePanel.vue'
import LuaPanel from './LuaPanel.vue'
import PubSubPanel from './PubSubPanel.vue'
import LogPanel from './LogPanel.vue'
import TopologyPanel from './TopologyPanel.vue'
import CommandsPanel from './CommandsPanel.vue'
import SnapshotsPanel from './SnapshotsPanel.vue'
import MonitorPanel from './MonitorPanel.vue'
import CaptureDialog from './CaptureDialog.vue'
import RestoreDialog from './RestoreDialog.vue'
import ExportDialog from './ExportDialog.vue'
import ImportDialog from './ImportDialog.vue'
import { useCatalogs } from '@/stores/catalog'
import { useSnapshots } from '@/stores/snapshots'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import type { Capabilities } from '@/lib/bindings/Capabilities'

const props = defineProps<{ tab: OpenTab; visible: boolean }>()
const toast = useToast()
const snap = useSnapshots()

// Each view needs a capability of the session's store; views without one are always there.
const allViews: { id: WorkspaceView; label: string; icon: string; needs?: keyof Capabilities }[] = [
  { id: 'keys', label: 'Keys', icon: 'pi pi-key' },
  { id: 'console', label: 'Console', icon: 'pi pi-code', needs: 'console' },
  { id: 'lua', label: 'Lua', icon: 'pi pi-file-edit', needs: 'scripting' },
  { id: 'pubsub', label: 'Pub/Sub', icon: 'pi pi-bell', needs: 'pubsub' },
  { id: 'log', label: 'Log', icon: 'pi pi-list' },
  { id: 'topology', label: 'Topology', icon: 'pi pi-sitemap', needs: 'topology' },
  { id: 'commands', label: 'Commands', icon: 'pi pi-book', needs: 'command_catalog' },
  { id: 'snapshots', label: 'Snapshots', icon: 'pi pi-history', needs: 'snapshots' },
  { id: 'monitor', label: 'Monitor', icon: 'pi pi-chart-line', needs: 'monitoring' },
]
const caps = computed(() => props.tab.session.capabilities)
const views = computed(() => allViews.filter((v) => !v.needs || caps.value[v.needs]))
// Panels are created on first visit and then kept alive.
const visited = ref(new Set<WorkspaceView>(['keys']))
// A view this store lacks (e.g. restored from another session) falls back to Keys.
if (!views.value.some((v) => v.id === props.tab.view)) props.tab.view = 'keys'
function show(v: WorkspaceView) {
  if (!views.value.some((x) => x.id === v)) return
  props.tab.view = v
  visited.value = new Set(visited.value).add(v)
}

// ⌘1–⌘9 (Ctrl on Windows/Linux) switch views, ⌘⇧D opens the db selector and ⌘⇧S takes a snapshot, in the visible workspace only.
const isMac = navigator.userAgent.includes('Mac')
function onKey(e: KeyboardEvent) {
  if (!props.visible || !(isMac ? e.metaKey : e.ctrlKey) || e.altKey) return
  if (e.shiftKey) {
    if (e.key.toLowerCase() === 'd' && !singleDb.value) {
      e.preventDefault()
      dbSelect.value?.show(true)
    } else if (e.key.toLowerCase() === 's' && caps.value.snapshots && !document.querySelector('.p-dialog-mask')) {
      e.preventDefault()
      const cur = props.tab.view === 'keys' ? list.value?.currentScope() : null
      snap.openCapture({ tabId: props.tab.tabId, ...(cur ?? { scope: { kind: 'db' } }) })
    }
    return
  }
  const i = Number(e.key) - 1
  if (Number.isInteger(i) && i >= 0 && i < views.value.length) {
    e.preventDefault()
    show(views.value[i]!.id)
  }
}
onMounted(() => window.addEventListener('keydown', onKey))
// Load the command catalog in the background: console help, and the read-only
// gate can then admit commands the server flags read-only.
onMounted(() => useCatalogs().load(props.tab.session.connection_id))
function openCommand(name: string) {
  props.tab.commandFocus = name
  show('commands')
}
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))

const color = computed(() => connectionColor(props.tab.profile))
const env = computed(() => envMeta(props.tab.profile.environment))
const isProd = computed(() => props.tab.profile.environment === 'production')

// Databases with key counts from INFO keyspace (DBSIZE summed over primaries in cluster).
// `stats` null = not loaded yet; `countsUnavailable` = INFO failed (e.g. ACL), which is not the same as "no keys".
const stats = ref<Record<number, DbStats> | null>(null)
const countsUnavailable = ref(false)
const refreshing = ref(false)
let keyspaceSeq = 0
async function fetchKeyspace(): Promise<Record<number, DbStats> | null> {
  const req = { request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: null, timeout_ms: 5000 }
  if (isCluster.value) {
    const r = await ipc.exec({ ...req, args: [{ text: 'DBSIZE' }], target: { kind: 'all_primaries' } })
    if (r.value.t !== 'map') return null
    return { 0: { keys: r.value.entries.reduce((n, [, v]) => n + (v.t === 'int' ? Number(v.v) : 0), 0), expires: 0, avgTtlMs: 0 } }
  }
  const r = await ipc.exec({ ...req, args: [{ text: 'INFO' }, { text: 'keyspace' }] })
  if (r.value.t === 'bulk') return parseKeyspace(atob(r.value.v.b64))
  if (r.value.t === 'verbatim') return parseKeyspace(r.value.text)
  return null
}
async function loadKeyspace() {
  const seq = ++keyspaceSeq
  refreshing.value = true
  let next: Record<number, DbStats> | null = null
  try {
    next = await fetchKeyspace()
  } catch {
    /* INFO may be forbidden; the selector still works without counts */
  }
  if (seq !== keyspaceSeq) return // a newer request is in flight; it owns the state
  stats.value = next ?? {}
  countsUnavailable.value = next === null
  refreshing.value = false
}
onMounted(loadKeyspace)
const isCluster = computed(() => props.tab.profile.topology === 'cluster')
/** Only db0: a Cluster, a one-database server, or a store without numbered databases. */
const singleDb = computed(() => !caps.value.databases)
const dbCountAssumed = computed(() => !isCluster.value && props.tab.session.server.databases == null)
const dbOptions = computed(() => {
  if (singleDb.value) return [{ value: 0, label: 'db0' }]
  const n = props.tab.session.server.databases ?? Math.max(16, ...Object.keys(stats.value ?? {}).map((k) => Number(k) + 1))
  const ids = Array.from({ length: n }, (_, i) => i)
  if (props.tab.db >= n) ids.push(props.tab.db) // the profile db stays listed even beyond the count
  // Ascending order matters: with "contains" filtering, the exact numeric match (7 -> db7) always comes
  // before every other match (db17, db70…), so focusing the first match is enough for Enter.
  return ids.map((i) => ({ value: i, label: `db${i}` }))
})
const counted = computed(() => stats.value !== null && !countsUnavailable.value)
/** Counts for db i, or undefined when empty or unknown (loading / INFO denied). */
const dbStats = (i: number) => (counted.value ? stats.value?.[i] : undefined)
const isEmptyDb = (i: number) => counted.value && !dbStats(i)?.keys
const maxKeys = computed(() => Math.max(1, ...Object.values(stats.value ?? {}).map((s) => s.keys)))
const footerText = computed(() => {
  const assumed = dbCountAssumed.value ? ' · db count assumed' : ''
  if (countsUnavailable.value) return `Counts unavailable (INFO not permitted)${assumed}`
  if (stats.value === null) return 'Loading counts…'
  const used = dbOptions.value.filter((o) => dbStats(o.value)?.keys).length
  const total = Object.values(stats.value).reduce((n, s) => n + s.keys, 0)
  return `${used} of ${dbOptions.value.length} used · ${formatCount(total)} ${total === 1 ? 'key' : 'keys'}${assumed}`
})

// Type-to-jump: PrimeVue clears the focused row on every filter keystroke, so Enter would select nothing.
// Focus the first (= exact) match instead. The Select exposes no API for this, hence the instance field.
const dbSelect = ref<InstanceType<typeof Select> | null>(null)
async function onDbFilter(e: SelectFilterEvent) {
  await nextTick()
  const s = dbSelect.value as unknown as { focusedOptionIndex: number; visibleOptions: unknown[] } | null
  if (s && e.value && s.visibleOptions.length) s.focusedOptionIndex = 0
}
// Row states live in pt because the overlay is teleported to <body> (no scoped styles there).
const dbSelectPt = {
  label: 'kh-no-ring',
  overlay: 'border kh-border',
  header: 'px-1.5 pt-1.5 pb-1 border-b kh-border',
  pcFilter: { root: 'kh-mono kh-no-ring h-6 w-full' },
  list: 'p-1 gap-0',
  option: ({ context }: { context: { selected: boolean; focused: boolean } }) => ({
    class: [
      'h-7 px-2 py-0 rounded-[4px]',
      context.selected
        ? `${context.focused ? 'bg-[var(--kh-sel-bg-focus)]' : 'bg-[var(--kh-sel-bg)]'} shadow-[inset_2px_0_0_var(--kh-accent)]`
        : context.focused ? 'bg-[var(--kh-row-hover)]' : 'hover:bg-[var(--kh-row-hover)]',
    ],
  }),
}

// Key browser state.
const selected = ref<KeyEntry | null>(null)
const creating = ref(false)
const list = ref<InstanceType<typeof KeyList> | null>(null)
const detail = ref<InstanceType<typeof KeyDetail> | null>(null)

function onSelect(k: KeyEntry) {
  creating.value = false
  selected.value = k
}
function onChanged(k: KeyEntry) {
  list.value?.patch(k)
}
function onRemoved(b64: string) {
  list.value?.patch(null, b64)
  if (selected.value?.key.b64 === b64) selected.value = null
  loadKeyspace()
}
function onCreated(k: KeyEntry) {
  list.value?.patch(k)
  creating.value = false
  selected.value = k
  loadKeyspace()
  toast.add({ severity: 'success', summary: 'Key created', life: 2000 })
}
async function onDeleteRequest(k: KeyEntry) {
  selected.value = k
  await nextTick()
  detail.value?.removeKey()
}
function onDbChange() {
  selected.value = null
  creating.value = false
}

// Snapshot dialogs, mounted once per workspace and opened through the store.
const mine = (r: { tabId: string } | null) => !!r && r.tabId === props.tab.tabId
// Views switched from outside (Open snapshot, Compare now) are mounted on first visit too.
watch(
  () => props.tab.view,
  (v) => {
    if (!visited.value.has(v)) visited.value = new Set(visited.value).add(v)
  },
)
function onCaptureClose(id: string | null) {
  snap.capture = null
  if (id) snap.bump()
}
function onCaptureOpen(id: string) {
  snap.capture = null
  snap.bump()
  visited.value = new Set(visited.value).add('snapshots')
  snap.select(props.tab.tabId, id)
}
function onRestoreClose() {
  snap.restore = null
  loadKeyspace()
  if (props.tab.view === 'keys') list.value?.restart()
}
const exportSummary = ref<SnapshotSummary | null>(null)
watch(
  () => snap.exportReq,
  async (r) => {
    exportSummary.value = null
    if (!mine(r)) return
    try {
      exportSummary.value = (await ipc.snapshotOpen(r!.snapshotId)).summary
    } catch (e) {
      snap.exportReq = null
      toast.add({ severity: 'error', summary: 'Export not available', detail: (e as { message?: string }).message, life: 6000 })
    }
  },
)
function onExportClose() {
  snap.exportReq = null
  exportSummary.value = null
}
function onImportOpen(id: string, all: boolean) {
  snap.importReq = null
  snap.bump()
  snap.select(props.tab.tabId, id, all)
}
async function importAgain() {
  snap.importReq = null
  const start = await ipc.snapshotImport().catch(() => null)
  if (start) snap.importReq = { tabId: props.tab.tabId, start }
}
function onImportClose() {
  snap.importReq = null
  snap.bump()
}
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <!-- Connection header, tinted with the connection color -->
    <div
      class="flex h-9 shrink-0 items-center gap-2 border-b kh-border px-2"
      :style="color ? { background: `linear-gradient(90deg, color-mix(in srgb, ${color} 38%, var(--kh-toolbar)) 0%, color-mix(in srgb, ${color} 14%, var(--kh-toolbar)) 100%)` } : { background: 'var(--kh-toolbar)' }"
    >
      <span class="h-3 w-3 shrink-0 rounded-full ring-2 ring-white/40" :style="{ background: color ?? 'var(--kh-muted)' }" />
      <span class="font-semibold">{{ tab.profile.name }}</span>
      <span class="rounded px-1.5 text-[9.5px] font-bold text-white" :style="{ background: env.color }">{{ env.short }}</span>
      <span v-if="tab.session.read_only" class="rounded border px-1.5 text-[9.5px] font-bold" style="border-color: var(--kh-env-stg); color: var(--kh-env-stg)"><i class="pi pi-lock text-[8px]" /> READ-ONLY</span>
      <nav class="ml-3 flex items-center gap-0.5 rounded-md p-0.5" style="background: color-mix(in srgb, var(--kh-bg) 70%, transparent)" role="tablist">
        <button
          v-for="(v, i) in views"
          :key="v.id"
          type="button"
          role="tab"
          :title="`${v.label} (${isMac ? '⌘' : 'Ctrl+'}${i + 1})`"
          :aria-selected="tab.view === v.id"
          :data-kh-tab="v.id"
          class="flex items-center gap-1.5 rounded px-2.5 py-0.5 text-[11.5px]"
          :class="tab.view === v.id ? 'bg-[var(--kh-panel)] font-semibold shadow-sm' : 'kh-muted hover:text-[var(--kh-text)]'"
          @click="show(v.id)"
        >
          <i :class="v.icon" class="text-[10px]" />{{ v.label }}
        </button>
      </nav>
      <span class="flex-1" />
      <span v-if="tab.profile.topology !== 'standalone'" class="rounded border px-1.5 text-[9.5px] font-bold uppercase kh-border">{{ tab.profile.topology }}</span>
      <!-- Wrapper carries the tooltip: a disabled Select doesn't fire hover reliably. -->
      <span v-tooltip.bottom="isCluster ? 'Cluster supports only db0' : singleDb ? 'This server has one database' : ''" class="flex">
        <Select
          ref="dbSelect"
          v-model="tab.db"
          :options="dbOptions"
          option-label="label"
          option-value="value"
          size="small"
          class="w-44"
          aria-label="Database"
          :disabled="singleDb"
          :filter="dbOptions.length > 1"
          filter-placeholder="Jump to db…"
          :filter-fields="['label']"
          auto-filter-focus
          reset-filter-on-hide
          :highlight-on-select="false"
          overlay-class="w-[18rem]"
          :virtual-scroller-options="dbOptions.length > 64 ? { itemSize: 28 } : undefined"
          :pt="dbSelectPt"
          @change="onDbChange"
          @show="loadKeyspace"
          @filter="onDbFilter"
        >
          <template #value="{ value }">
            <span class="flex min-w-0 items-center gap-1.5">
              <i class="pi pi-database text-[10px] kh-muted" />
              <span class="kh-mono font-semibold">db{{ value }}</span>
              <span v-if="isCluster" class="text-[10.5px] kh-muted">· cluster</span>
              <span v-if="dbStats(value)?.keys" class="rounded px-1 text-[9.5px] font-semibold leading-[14px] tabular-nums kh-muted" style="background: var(--kh-badge-bg)" :title="describeDb(dbStats(value))">{{ formatCount(dbStats(value)!.keys) }}</span>
            </span>
          </template>
          <template #option="{ option, selected }">
            <div class="flex h-7 w-full items-center gap-2" :class="{ 'opacity-50': isEmptyDb(option.value) && !selected }" :title="counted ? describeDb(dbStats(option.value)) : undefined">
              <i class="pi pi-database w-3 text-[10px]" :class="{ 'kh-muted': !selected }" :style="selected ? { color: 'var(--kh-accent)' } : undefined" />
              <div class="flex w-16 flex-col justify-center gap-[3px]">
                <span class="kh-mono leading-none" :class="{ 'font-semibold': selected }" :style="selected ? { color: 'var(--kh-accent-text)' } : undefined">{{ option.label }}</span>
                <div v-if="dbStats(option.value)?.keys" class="h-[2px] w-12 rounded-full" style="background: var(--kh-bar-track)">
                  <div
                    class="h-full min-w-[2px] rounded-full"
                    :class="{ 'opacity-70': !selected }"
                    :style="{ width: `${(dbStats(option.value)!.keys / maxKeys) * 100}%`, background: selected ? 'var(--kh-accent)' : 'var(--kh-muted)' }"
                  />
                </div>
              </div>
              <span class="flex-1" />
              <span v-if="dbStats(option.value)?.expires" class="flex items-center gap-0.5 text-[10px] tabular-nums kh-muted"><i class="pi pi-clock text-[9px]" />{{ formatCount(dbStats(option.value)!.expires) }}</span>
              <span class="flex w-10 justify-end text-[11px] tabular-nums kh-muted">
                <span v-if="stats === null" class="h-1.5 w-6 animate-pulse rounded-full" style="background: var(--kh-bar-track)" />
                <template v-else-if="dbStats(option.value)?.keys">{{ formatCount(dbStats(option.value)!.keys) }}</template>
              </span>
              <span class="w-3 text-center"><i v-if="selected" class="pi pi-check text-[10px]" style="color: var(--kh-accent)" /></span>
            </div>
          </template>
          <template #footer>
            <div class="flex min-h-7 items-center gap-2 border-t kh-border px-2 py-1 text-[10.5px] kh-muted">
              <i v-if="countsUnavailable" class="pi pi-info-circle text-[10px]" />
              <span class="leading-tight">{{ footerText }}</span>
              <Button icon="pi pi-refresh" text size="small" class="ml-auto h-5 w-5 shrink-0 p-0" :loading="refreshing" aria-label="Refresh counts" v-tooltip.top="'Refresh counts'" @click.stop="loadKeyspace" />
            </div>
          </template>
        </Select>
      </span>
    </div>
    <div v-if="isProd && !tab.session.read_only" class="shrink-0 py-0.5 text-center text-[10.5px] font-bold tracking-wide text-white" style="background: var(--kh-env-prod)" role="status">
      PRODUCTION — changes affect live data · every write asks for confirmation
    </div>

    <div class="min-h-0 flex-1">
      <div v-show="tab.view === 'keys'" class="h-full">
        <SplitPane :initial="340" :min="220" storage-key="keys">
          <template #first>
            <div class="h-full border-r kh-border" style="background: var(--kh-sidebar)">
              <KeyList ref="list" :tab="tab" :selected="selected?.key.b64 ?? null" @select="onSelect" @add="creating = true; selected = null" @delete="onDeleteRequest" @bulk-done="loadKeyspace" />
            </div>
          </template>
          <template #second>
            <div class="kh-panel h-full">
              <KeyDetail ref="detail" :tab="tab" :entry="selected" :creating="creating" @changed="onChanged" @removed="onRemoved" @created="onCreated" @cancel-create="creating = false" />
            </div>
          </template>
        </SplitPane>
      </div>
      <div v-if="visited.has('console')" v-show="tab.view === 'console'" class="h-full"><ConsolePanel :tab="tab" @open-command="openCommand" /></div>
      <div v-if="visited.has('lua')" v-show="tab.view === 'lua'" class="h-full"><LuaPanel :tab="tab" /></div>
      <div v-if="visited.has('pubsub')" v-show="tab.view === 'pubsub'" class="h-full"><PubSubPanel :tab="tab" :active="visible && tab.view === 'pubsub'" /></div>
            <div v-if="visited.has('log')" v-show="tab.view === 'log'" class="h-full"><LogPanel :tab="tab" :active="visible && tab.view === 'log'" /></div>
      <div v-if="visited.has('topology')" v-show="tab.view === 'topology'" class="h-full"><TopologyPanel :tab="tab" :active="visible && tab.view === 'topology'" /></div>
      <div v-if="visited.has('commands')" v-show="tab.view === 'commands'" class="h-full"><CommandsPanel :tab="tab" /></div>
      <div v-if="visited.has('snapshots')" v-show="tab.view === 'snapshots'" class="h-full"><SnapshotsPanel :tab="tab" :active="visible && tab.view === 'snapshots'" /></div>
      <div v-if="visited.has('monitor')" v-show="tab.view === 'monitor'" class="h-full"><MonitorPanel :tab="tab" :active="visible && tab.view === 'monitor'" /></div>
    </div>
    <CaptureDialog v-if="snap.capture && mine(snap.capture)" :tab="tab" :scope="snap.capture.scope" :source-label="snap.capture.sourceLabel" :key-text="snap.capture.keyText" @close="onCaptureClose" @open="onCaptureOpen" />
    <RestoreDialog v-if="snap.restore && mine(snap.restore)" :key="snap.restore.snapshotId + snap.restore.mode" :tab="tab" :snapshot-id="snap.restore.snapshotId" :mode="snap.restore.mode" :only="snap.restore.only ?? null" :only-count="snap.restore.onlyCount" @close="onRestoreClose" />
    <ExportDialog v-if="snap.exportReq && mine(snap.exportReq) && exportSummary" :snapshot="exportSummary" :format="snap.exportReq.format" @close="onExportClose" />
    <ImportDialog v-if="snap.importReq && mine(snap.importReq)" :key="snap.importReq.start.request_id" :pending="snap.importReq.start" @close="onImportClose" @open="onImportOpen" @again="importAgain" />
  </div>
</template>
