<script setup lang="ts">
// Topology: Cluster nodes + slot coverage, Sentinel master/replicas/sentinels,
// or replication info for a standalone server. Failovers need confirmation.
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import Button from 'primevue/button'
import ToggleButton from 'primevue/togglebutton'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { TopologyInfo } from '@/lib/bindings/TopologyInfo'
import type { ClusterNode } from '@/lib/bindings/ClusterNode'
import { errorKindLabel, ipc } from '@/lib/ipc'
import type { OpenTab } from '@/stores/connections'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ tab: OpenTab; active: boolean }>()
const confirm = useConfirm()
const toast = useToast()
const info = ref<TopologyInfo | null>(null)
const error = ref<EngineError | null>(null)
const loading = ref(false)
const autoRefresh = ref(true)
const updated = ref<Date | null>(null)
let timer: ReturnType<typeof setInterval> | undefined

async function load() {
  loading.value = true
  try {
    info.value = await ipc.topology(props.tab.session.connection_id)
    error.value = null
    updated.value = new Date()
  } catch (e) {
    error.value = e as EngineError
  } finally {
    loading.value = false
  }
}

watch(
  () => [props.active, autoRefresh.value] as const,
  ([a, auto]) => {
    clearInterval(timer)
    if (a) {
      load()
      if (auto) timer = setInterval(load, 3000)
    }
  },
  { immediate: true },
)
onBeforeUnmount(() => clearInterval(timer))

const PALETTE = ['#ea580c', '#2563eb', '#16a34a', '#9333ea', '#db2777', '#0891b2', '#ca8a04', '#64748b']
const primaries = computed(() => (info.value?.kind === 'cluster' ? info.value.nodes.filter((n) => n.role === 'primary') : []))
const colorOf = (id: string) => PALETTE[Math.max(0, primaries.value.findIndex((p) => p.id === id)) % PALETTE.length]!
const shortId = (id: string) => id.slice(0, 8)
const slotsText = (n: ClusterNode) => n.slots.map(([a, b]) => (a === b ? `${a}` : `${a}-${b}`)).join(', ')
const slotCount = (n: ClusterNode) => n.slots.reduce((acc, [a, b]) => acc + b - a + 1, 0)
const healthy = (n: ClusterNode) => n.link_state === 'connected' && !n.flags.some((f) => f === 'fail' || f === 'fail?' || f === 'noaddr')

const isProd = computed(() => props.tab.profile.environment === 'production')

function failoverReplica(n: ClusterNode) {
  const primary = info.value?.kind === 'cluster' ? info.value.nodes.find((x) => x.id === n.primary_id) : undefined
  confirm.require({
    header: isProd.value ? 'Cluster failover on PRODUCTION' : 'Cluster failover',
    message: `Promote replica ${n.address} to primary${primary ? `, replacing ${primary.address} (slots ${slotsText(primary)})` : ''}?\n\nRuns CLUSTER FAILOVER on that replica. Clients are redirected; writes pause briefly during the switch.`,
    acceptProps: { label: 'Promote replica', severity: 'danger', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: async () => {
      try {
        await ipc.exec({
          request_id: crypto.randomUUID(),
          connection_id: props.tab.session.connection_id,
          db: null,
          args: [{ text: 'CLUSTER' }, { text: 'FAILOVER' }],
          timeout_ms: 10000,
          target: { kind: 'node', address: n.address },
        })
        toast.add({ severity: 'success', summary: 'Failover started', detail: `${n.address} is taking over.`, life: 4000 })
        setTimeout(load, 1000)
      } catch (e) {
        toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 8000 })
      }
    },
  })
}

function sentinelFailover() {
  if (info.value?.kind !== 'sentinel') return
  confirm.require({
    header: isProd.value ? 'Sentinel failover on PRODUCTION' : 'Sentinel failover',
    message: `Ask the sentinels to fail over master group "${info.value.master_name}" (current master ${info.value.master_address ?? '?'})?\n\nA replica is promoted; KeyHarbor follows the new master automatically.`,
    acceptProps: { label: 'Start failover', severity: 'danger', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: async () => {
      try {
        const msg = await ipc.sentinelFailover(props.tab.session.connection_id)
        toast.add({ severity: 'success', summary: 'Failover started', detail: msg, life: 6000 })
        setTimeout(load, 1500)
      } catch (e) {
        toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 8000 })
      }
    },
  })
}

const get = (kv: [string, string][], k: string) => kv.find(([a]) => a === k)?.[1] ?? '—'
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="kh-toolbar flex h-8 shrink-0 items-center gap-2 border-b px-2">
      <span class="font-semibold">{{ info?.kind === 'cluster' ? 'Redis Cluster' : info?.kind === 'sentinel' ? 'Sentinel' : 'Replication' }}</span>
      <Button icon="pi pi-refresh" text size="small" aria-label="Refresh" :loading="loading" @click="load" />
      <ToggleButton v-model="autoRefresh" on-label="Auto refresh 3s" off-label="Auto refresh off" size="small" class="text-[11px]" />
      <span class="flex-1" />
      <span v-if="updated" class="kh-muted text-[11px]">updated {{ updated.toLocaleTimeString() }}</span>
      <Button v-if="info?.kind === 'sentinel'" label="Failover…" icon="pi pi-sync" size="small" severity="danger" outlined :disabled="tab.session.read_only" @click="sentinelFailover" />
    </div>
    <ErrorBox v-if="error" :error="error" class="m-2" />

    <div v-if="info" class="min-h-0 flex-1 overflow-auto p-3">
      <!-- Cluster -->
      <template v-if="info.kind === 'cluster'">
        <div class="mb-3 flex flex-wrap gap-4 text-[12px]">
          <span>State <b :style="{ color: get(info.info, 'cluster_state') === 'ok' ? 'var(--kh-env-dev)' : 'var(--kh-danger)' }">{{ get(info.info, 'cluster_state') }}</b></span>
          <span>Primaries <b>{{ primaries.length }}</b></span>
          <span>Replicas <b>{{ info.nodes.length - primaries.length }}</b></span>
          <span>Slots covered <b>{{ info.slots_covered.toLocaleString() }}</b> / 16,384</span>
          <span>Slots pfail <b>{{ get(info.info, 'cluster_slots_pfail') }}</b> · fail <b>{{ get(info.info, 'cluster_slots_fail') }}</b></span>
          <span>Epoch <b>{{ get(info.info, 'cluster_current_epoch') }}</b></span>
        </div>
        <div class="mb-1 kh-section">Slot map</div>
        <div class="relative mb-4 h-4 w-full overflow-hidden rounded border kh-border" style="background: var(--kh-row-alt)" role="img" aria-label="Slot ownership">
          <template v-for="p in primaries" :key="p.id">
            <div
              v-for="([a, b], i) in p.slots"
              :key="i"
              class="absolute inset-y-0"
              :style="{ left: `${(a / 16384) * 100}%`, width: `${((b - a + 1) / 16384) * 100}%`, background: colorOf(p.id) }"
              :title="`${p.address}: ${a}-${b}`"
            />
          </template>
        </div>
        <table class="w-full text-[11.5px]">
          <thead class="kh-muted text-left">
            <tr><th class="py-1 pr-3">Node</th><th class="pr-3">Role</th><th class="pr-3">Id</th><th class="pr-3">Slots</th><th class="pr-3">Link</th><th class="pr-3">Flags</th><th /></tr>
          </thead>
          <tbody>
            <tr v-for="n in info.nodes" :key="n.id" class="border-t kh-border">
              <td class="kh-mono py-1 pr-3">
                <span class="mr-1 inline-block h-2 w-2 rounded-full" :style="{ background: colorOf(n.role === 'primary' ? n.id : (n.primary_id ?? n.id)) }" />{{ n.address }}
                <div class="kh-muted text-[10px]">{{ n.announced }}</div>
              </td>
              <td class="pr-3">
                <span class="rounded px-1.5 text-[10px] font-bold uppercase" :class="n.role === 'primary' ? 'bg-[var(--kh-accent)] text-white' : 'border kh-border'">{{ n.role }}</span>
                <div v-if="n.primary_id" class="kh-muted kh-mono text-[10px]">of {{ shortId(n.primary_id) }}</div>
              </td>
              <td class="kh-mono kh-muted pr-3">{{ shortId(n.id) }}</td>
              <td class="kh-mono pr-3">
                {{ slotsText(n) || '—' }}<span v-if="n.slots.length" class="kh-muted"> ({{ slotCount(n).toLocaleString() }})</span>
                <div v-if="n.migrating.length" class="text-[10px] text-amber-600">migrating: {{ n.migrating.join(' ') }}</div>
              </td>
              <td class="pr-3"><i class="pi pi-circle-fill text-[7px]" :style="{ color: healthy(n) ? 'var(--kh-env-dev)' : 'var(--kh-danger)' }" /> {{ n.link_state }}</td>
              <td class="kh-mono kh-muted pr-3 text-[10.5px]">{{ n.flags.filter((f) => f !== 'myself').join(', ') }}</td>
              <td class="text-right">
                <Button v-if="n.role === 'replica'" label="Promote" size="small" text severity="danger" :disabled="tab.session.read_only" v-tooltip.left="'CLUSTER FAILOVER on this replica'" @click="failoverReplica(n)" />
              </td>
            </tr>
          </tbody>
        </table>
        <p class="kh-muted mt-3 text-[11px]">
          Keys are routed by hash slot; commands without keys need a target in the Console. Resharding / adding nodes: use the console with a node target
          (CLUSTER MEET, SETSLOT, MIGRATE) — a guided planner is not built yet.
        </p>
      </template>

      <!-- Sentinel -->
      <template v-else-if="info.kind === 'sentinel'">
        <div class="mb-3 grid grid-cols-[140px_1fr] gap-x-3 gap-y-1 text-[12px]">
          <span class="kh-label">Master group</span><b class="kh-mono">{{ info.master_name }}</b>
          <span class="kh-label">Current master</span><b class="kh-mono">{{ info.master_address ?? 'unknown' }}</b>
          <span class="kh-label">Flags</span><span class="kh-mono">{{ get(info.master, 'flags') }}</span>
          <span class="kh-label">Quorum</span><span>{{ get(info.master, 'quorum') }} of {{ info.sentinels.length + 1 }} sentinels</span>
          <span class="kh-label">Failover timeout</span><span>{{ get(info.master, 'failover-timeout') }} ms</span>
          <span class="kh-label">Asked sentinel</span><span class="kh-mono">{{ info.queried_sentinel }}</span>
        </div>
        <div class="kh-section mb-1">Replicas</div>
        <table class="mb-4 w-full text-[11.5px]">
          <thead class="kh-muted text-left"><tr><th class="py-1 pr-3">Address</th><th class="pr-3">Flags</th><th class="pr-3">Link</th><th class="pr-3">Offset</th><th>Priority</th></tr></thead>
          <tbody>
            <tr v-for="(r, i) in info.replicas" :key="i" class="border-t kh-border">
              <td class="kh-mono py-1 pr-3">{{ get(r, 'ip') }}:{{ get(r, 'port') }}</td>
              <td class="kh-mono pr-3">{{ get(r, 'flags') }}</td>
              <td class="pr-3">{{ get(r, 'master-link-status') }}</td>
              <td class="kh-mono pr-3">{{ get(r, 'slave-repl-offset') }}</td>
              <td>{{ get(r, 'slave-priority') }}</td>
            </tr>
            <tr v-if="!info.replicas.length"><td class="kh-muted py-1" colspan="5">No replicas reported.</td></tr>
          </tbody>
        </table>
        <div class="kh-section mb-1">Other sentinels</div>
        <table class="w-full text-[11.5px]">
          <thead class="kh-muted text-left"><tr><th class="py-1 pr-3">Address</th><th class="pr-3">Flags</th><th>Last ping reply</th></tr></thead>
          <tbody>
            <tr v-for="(s, i) in info.sentinels" :key="i" class="border-t kh-border">
              <td class="kh-mono py-1 pr-3">{{ get(s, 'ip') }}:{{ get(s, 'port') }}</td>
              <td class="kh-mono pr-3">{{ get(s, 'flags') }}</td>
              <td>{{ get(s, 'last-ok-ping-reply') }} ms ago</td>
            </tr>
          </tbody>
        </table>
      </template>

      <!-- Standalone -->
      <template v-else>
        <div class="grid grid-cols-[160px_1fr] gap-x-3 gap-y-1 text-[12px]">
          <span class="kh-label">Role</span><b>{{ info.replication.role ?? '—' }}</b>
          <template v-if="info.replication.master_address">
            <span class="kh-label">Master</span><span class="kh-mono">{{ info.replication.master_address }}</span>
            <span class="kh-label">Link</span><span :style="{ color: info.replication.master_link_status === 'up' ? 'var(--kh-env-dev)' : 'var(--kh-danger)' }">{{ info.replication.master_link_status ?? '—' }}</span>
          </template>
          <span class="kh-label">Replication offset</span><span class="kh-mono">{{ info.replication.master_repl_offset ?? '—' }}</span>
        </div>
        <div class="kh-section mt-4 mb-1">Replicas</div>
        <table class="w-full text-[11.5px]">
          <thead class="kh-muted text-left"><tr><th class="py-1 pr-3">Address</th><th class="pr-3">State</th><th class="pr-3">Offset</th><th>Lag (s)</th></tr></thead>
          <tbody>
            <tr v-for="r in info.replication.replicas" :key="r.address" class="border-t kh-border">
              <td class="kh-mono py-1 pr-3">{{ r.address }}</td>
              <td class="pr-3">{{ r.state }}</td>
              <td class="kh-mono pr-3">{{ r.offset ?? '—' }}</td>
              <td :class="(r.lag ?? 0) > 5 ? 'text-amber-600' : ''">{{ r.lag ?? '—' }}</td>
            </tr>
            <tr v-if="!info.replication.replicas.length"><td class="kh-muted py-1" colspan="4">No replicas connected.</td></tr>
          </tbody>
        </table>
      </template>
    </div>
  </div>
</template>
