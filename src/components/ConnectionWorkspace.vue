<script setup lang="ts">
// One open connection: Keys · Console · Lua · Pub/Sub · Log.
// The header carries the connection color so production is unmistakable.
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import Select from 'primevue/select'
import { useToast } from 'primevue/usetoast'
import type { KeyEntry } from '@/lib/bindings/KeyEntry'
import { ipc } from '@/lib/ipc'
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

const props = defineProps<{ tab: OpenTab; visible: boolean }>()
const toast = useToast()

const views: { id: WorkspaceView; label: string; icon: string }[] = [
  { id: 'keys', label: 'Keys', icon: 'pi pi-key' },
  { id: 'console', label: 'Console', icon: 'pi pi-code' },
  { id: 'lua', label: 'Lua', icon: 'pi pi-file-edit' },
  { id: 'pubsub', label: 'Pub/Sub', icon: 'pi pi-bell' },
    { id: 'log', label: 'Log', icon: 'pi pi-list' },
  { id: 'topology', label: 'Topology', icon: 'pi pi-sitemap' },
]
// Panels are created on first visit and then kept alive.
const visited = ref(new Set<WorkspaceView>(['keys']))
function show(v: WorkspaceView) {
  props.tab.view = v
  visited.value = new Set(visited.value).add(v)
}

// ⌘1–⌘5 (Ctrl on Windows/Linux) switch views in the visible workspace.
const isMac = navigator.userAgent.includes('Mac')
function onKey(e: KeyboardEvent) {
  if (!props.visible || !(isMac ? e.metaKey : e.ctrlKey) || e.altKey || e.shiftKey) return
  const i = Number(e.key) - 1
  if (Number.isInteger(i) && i >= 0 && i < views.length) {
    e.preventDefault()
    show(views[i]!.id)
  }
}
onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))

const color = computed(() => connectionColor(props.tab.profile))
const env = computed(() => envMeta(props.tab.profile.environment))
const isProd = computed(() => props.tab.profile.environment === 'production')

// Databases with key counts from INFO keyspace.
const dbCounts = ref<Record<number, number>>({})
async function loadKeyspace() {
  if (isCluster.value) {
    try {
      const r = await ipc.exec({ request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: null, args: [{ text: 'DBSIZE' }], timeout_ms: 5000, target: { kind: 'all_primaries' } })
      if (r.value.t === 'map') dbCounts.value = { 0: r.value.entries.reduce((n, [, v]) => n + (v.t === 'int' ? Number(v.v) : 0), 0) }
    } catch {
      /* counts are optional */
    }
    return
  }
  try {
    const r = await ipc.exec({ request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: null, args: [{ text: 'INFO' }, { text: 'keyspace' }], timeout_ms: 5000 })
    const text = r.value.t === 'bulk' ? atob(r.value.v.b64) : r.value.t === 'verbatim' ? r.value.text : ''
    const counts: Record<number, number> = {}
    for (const m of text.matchAll(/^db(\d+):keys=(\d+)/gm)) counts[Number(m[1])] = Number(m[2])
    dbCounts.value = counts
  } catch {
    /* INFO may be forbidden; selector still works without counts */
  }
}
onMounted(loadKeyspace)
const isCluster = computed(() => props.tab.profile.topology === 'cluster')
const dbOptions = computed(() => {
  if (isCluster.value) return [{ value: 0, label: 'db0 (cluster)' }]
  const n = props.tab.session.server.databases ?? Math.max(16, ...Object.keys(dbCounts.value).map((k) => Number(k) + 1))
  return Array.from({ length: n }, (_, i) => ({ value: i, label: dbCounts.value[i] ? `db${i} · ${dbCounts.value[i]!.toLocaleString()} keys` : `db${i}` }))
})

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
          class="flex items-center gap-1.5 rounded px-2.5 py-0.5 text-[11.5px]"
          :class="tab.view === v.id ? 'bg-[var(--kh-panel)] font-semibold shadow-sm' : 'kh-muted hover:text-[var(--kh-text)]'"
          @click="show(v.id)"
        >
          <i :class="v.icon" class="text-[10px]" />{{ v.label }}
        </button>
      </nav>
      <span class="flex-1" />
      <span v-if="tab.profile.topology !== 'standalone'" class="rounded border px-1.5 text-[9.5px] font-bold uppercase kh-border">{{ tab.profile.topology }}</span>
      <Select v-model="tab.db" :options="dbOptions" option-label="label" option-value="value" size="small" class="w-44" aria-label="Database" :disabled="isCluster" @change="onDbChange" @show="loadKeyspace" />
    </div>
    <div v-if="isProd && !tab.session.read_only" class="shrink-0 py-0.5 text-center text-[10.5px] font-bold tracking-wide text-white" style="background: var(--kh-env-prod)" role="status">
      PRODUCTION — changes affect live data · every write asks for confirmation
    </div>

    <div class="min-h-0 flex-1">
      <div v-show="tab.view === 'keys'" class="h-full">
        <SplitPane :initial="340" :min="220" storage-key="keys">
          <template #first>
            <div class="h-full border-r kh-border" style="background: var(--kh-sidebar)">
              <KeyList ref="list" :tab="tab" :selected="selected?.key.b64 ?? null" @select="onSelect" @add="creating = true; selected = null" @delete="onDeleteRequest" />
            </div>
          </template>
          <template #second>
            <div class="kh-panel h-full">
              <KeyDetail ref="detail" :tab="tab" :entry="selected" :creating="creating" @changed="onChanged" @removed="onRemoved" @created="onCreated" @cancel-create="creating = false" />
            </div>
          </template>
        </SplitPane>
      </div>
      <div v-if="visited.has('console')" v-show="tab.view === 'console'" class="h-full"><ConsolePanel :tab="tab" /></div>
      <div v-if="visited.has('lua')" v-show="tab.view === 'lua'" class="h-full"><LuaPanel :tab="tab" /></div>
      <div v-if="visited.has('pubsub')" v-show="tab.view === 'pubsub'" class="h-full"><PubSubPanel :tab="tab" :active="visible && tab.view === 'pubsub'" /></div>
            <div v-if="visited.has('log')" v-show="tab.view === 'log'" class="h-full"><LogPanel :tab="tab" :active="visible && tab.view === 'log'" /></div>
      <div v-if="visited.has('topology')" v-show="tab.view === 'topology'" class="h-full"><TopologyPanel :tab="tab" :active="visible && tab.view === 'topology'" /></div>
    </div>
  </div>
</template>
