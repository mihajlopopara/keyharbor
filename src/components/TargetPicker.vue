<script setup lang="ts">
// Connection + database picker for Compare and Restore. It lists
// open tabs only and never opens connections; the parent explains a closed source.
import { computed, ref, watch } from 'vue'
import Select from 'primevue/select'
import { ipc } from '@/lib/ipc'
import { connectionColor } from '@/lib/color'
import { envMeta } from '@/lib/env'
import { fmt } from '@/lib/snapshots'
import { useConnections, type OpenTab } from '@/stores/connections'

export interface TargetValue { tabId: string; connectionId: string; db: number }
const props = withDefaults(defineProps<{ locked?: boolean; connWidth?: string; dbWidth?: string; showInfo?: boolean }>(), { locked: false, connWidth: 'w-48', dbWidth: 'w-24', showInfo: false })
const model = defineModel<TargetValue | null>({ required: true })
const conns = useConnections()

const tab = computed<OpenTab | null>(() => conns.tabs.find((t) => t.tabId === model.value?.tabId) ?? null)
const isCluster = computed(() => tab.value?.profile.topology === 'cluster')
const tabOptions = computed(() => conns.tabs.map((t) => ({ value: t.tabId, tab: t })))
const dbOptions = computed(() => {
  const t = tab.value
  if (!t) return []
  if (t.profile.topology === 'cluster') return [{ value: 0, label: 'db0' }]
  const n = Math.max(t.session.server.databases ?? 16, 1)
  const ids = Array.from({ length: n }, (_, i) => i)
  if (model.value && model.value.db >= n) ids.push(model.value.db)
  return ids.map((i) => ({ value: i, label: `db${i}` }))
})
function setTab(tabId: string) {
  const t = conns.tabs.find((x) => x.tabId === tabId)
  if (!t) return
  model.value = { tabId, connectionId: t.session.connection_id, db: t.profile.topology === 'cluster' ? 0 : t.db }
}
function setDb(db: number) {
  if (model.value) model.value = { ...model.value, db }
}

// Info line: "{server} {version} · {topology} · db N has M keys" (DBSIZE).
const keys = ref<number | null | 'unknown'>(null)
let seq = 0
watch(
  () => [model.value?.connectionId, model.value?.db, props.showInfo],
  async () => {
    if (!props.showInfo || !model.value || !tab.value) return
    const s = ++seq
    keys.value = null
    const req = { request_id: crypto.randomUUID(), connection_id: model.value.connectionId, db: isCluster.value ? null : model.value.db, args: [{ text: 'DBSIZE' }], timeout_ms: 5000 }
    try {
      const r = await ipc.exec(isCluster.value ? { ...req, target: { kind: 'all_primaries' } } : req)
      if (s !== seq) return
      if (r.value.t === 'int') keys.value = Number(r.value.v)
      else if (r.value.t === 'map') keys.value = r.value.entries.reduce((n, [, v]) => n + (v.t === 'int' ? Number(v.v) : 0), 0)
      else keys.value = 'unknown'
    } catch {
      if (s === seq) keys.value = 'unknown'
    }
  },
  { immediate: true },
)
const info = computed(() => {
  const t = tab.value
  if (!t || !model.value) return ''
  const srv = `${t.session.server.server_name ?? 'redis'} ${t.session.server.version ?? '?'} · ${t.profile.topology}`
  const k = keys.value
  if (k === null) return `${srv} · counting keys…`
  if (k === 'unknown') return `${srv} · key count unavailable`
  if (k === 0) return `${srv} · db ${model.value.db} is empty`
  return `${srv} · db ${model.value.db} has ${fmt(k)} keys`
})
defineExpose({ tab })
</script>

<template>
  <div class="flex flex-col gap-0.5">
    <div class="flex items-center gap-1" v-tooltip.bottom="locked ? 'Undo restores to where the change happened' : ''">
      <Select
        :model-value="model?.tabId ?? null"
        :options="tabOptions"
        option-value="value"
        option-label="tab.profile.name"
        size="small"
        :class="connWidth"
        :disabled="locked"
        placeholder="Choose a connection"
        aria-label="Target connection"
        @update:model-value="setTab"
      >
        <template #value="{ value }">
          <span v-if="conns.tabs.find((t) => t.tabId === value)" class="flex min-w-0 items-center gap-1.5">
            <template v-for="t in [conns.tabs.find((x) => x.tabId === value)!]" :key="t.tabId">
              <span class="h-2 w-2 shrink-0 rounded-full" :style="{ background: connectionColor(t.profile) ?? 'var(--kh-muted)' }" />
              <span class="min-w-0 truncate" :class="{ 'font-bold': t.profile.environment === 'production' }" :style="t.profile.environment === 'production' ? { color: 'var(--kh-env-prod)' } : undefined">{{ t.profile.name }}</span>
              <span class="shrink-0 rounded px-1 text-[8.5px] font-bold text-white" :style="{ background: envMeta(t.profile.environment).color }">{{ envMeta(t.profile.environment).short }}</span>
              <i v-if="t.session.read_only" class="pi pi-lock shrink-0 text-[9px] text-amber-600" />
            </template>
          </span>
          <span v-else class="kh-muted">Choose a connection</span>
        </template>
        <template #option="{ option }">
          <span class="flex min-w-0 items-center gap-1.5">
            <span class="h-2 w-2 shrink-0 rounded-full" :style="{ background: connectionColor(option.tab.profile) ?? 'var(--kh-muted)' }" />
            <span class="min-w-0 truncate" :class="{ 'font-bold': option.tab.profile.environment === 'production' }" :style="option.tab.profile.environment === 'production' ? { color: 'var(--kh-env-prod)' } : undefined">{{ option.tab.profile.name }}</span>
            <span class="shrink-0 rounded px-1 text-[8.5px] font-bold text-white" :style="{ background: envMeta(option.tab.profile.environment).color }">{{ envMeta(option.tab.profile.environment).short }}</span>
            <i v-if="option.tab.session.read_only" class="pi pi-lock shrink-0 text-[9px] text-amber-600" title="Read-only connection" />
          </span>
        </template>
      </Select>
      <span v-tooltip.bottom="isCluster ? 'Cluster supports only db0' : ''" class="flex">
        <Select :model-value="model?.db ?? null" :options="dbOptions" option-label="label" option-value="value" size="small" :class="dbWidth" :disabled="locked || isCluster || !tab" aria-label="Target database" @update:model-value="setDb" />
      </span>
    </div>
    <span v-if="showInfo && info" class="kh-muted truncate text-[10.5px]" :title="info">{{ info }}</span>
  </div>
</template>
