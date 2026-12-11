<script setup lang="ts">
// Monitor: what the server is doing right now.
// Overview (counters over time) · Slow log · Clients · Commands (where the
// server's time goes) · Live (every command as it runs, with the busiest
// commands, key prefixes and clients).
// Readings are taken only while this view is on screen, and the live stream
// stops when you leave it: MONITOR slows the server down.
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import ToggleButton from 'primevue/togglebutton'
import VirtualScroller from 'primevue/virtualscroller'
import { useConfirm } from 'primevue/useconfirm'
import type { ClientRow } from '@/lib/bindings/ClientRow'
import type { CommandEvent } from '@/lib/bindings/CommandEvent'
import type { CommandStat } from '@/lib/bindings/CommandStat'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ServerStats } from '@/lib/bindings/ServerStats'
import type { SlowCommand } from '@/lib/bindings/SlowCommand'
import { ipc } from '@/lib/ipc'
import { formatBytes } from '@/lib/keys'
import { formatAge, formatMicros, formatNumber, formatPercent, keyPrefix, point, tally, top, type Point } from '@/lib/monitor'
import type { OpenTab } from '@/stores/connections'
import ErrorBox from './ErrorBox.vue'
import StatTile from './StatTile.vue'

const props = defineProps<{ tab: OpenTab; active: boolean }>()
const confirm = useConfirm()
const id = computed(() => props.tab.session.connection_id)

type Section = 'overview' | 'slow' | 'clients' | 'commands' | 'live'
const sections: { id: Section; label: string; icon: string }[] = [
  { id: 'overview', label: 'Overview', icon: 'pi pi-chart-line' },
  { id: 'slow', label: 'Slow log', icon: 'pi pi-hourglass' },
  { id: 'clients', label: 'Clients', icon: 'pi pi-users' },
  { id: 'commands', label: 'Commands', icon: 'pi pi-chart-bar' },
  { id: 'live', label: 'Live', icon: 'pi pi-bolt' },
]
const section = ref<Section>('overview')

// ---- Overview: one reading every few seconds, kept as chart points.
const MAX_POINTS = 150
const INTERVALS = [1, 2, 5, 10]
const everyS = ref(2)
const sampling = ref(true)
const stats = ref<ServerStats | null>(null)
const points = shallowRef<Point[]>([])
const statsError = ref<EngineError | null>(null)
let statsTimer: ReturnType<typeof setInterval> | undefined
let statsBusy = false
async function sample() {
  if (statsBusy) return
  statsBusy = true
  try {
    const next = await ipc.monitorStats(id.value)
    points.value = [...points.value, point(stats.value, next)].slice(-MAX_POINTS)
    stats.value = next
    statsError.value = null
  } catch (e) {
    statsError.value = e as EngineError
  } finally {
    statsBusy = false
  }
}
watch(
  () => [props.active, sampling.value, everyS.value] as const,
  ([a, on, s]) => {
    clearInterval(statsTimer)
    if (!a || !on) return
    sample()
    statsTimer = setInterval(sample, s * 1000)
  },
  { immediate: true },
)
const times = computed(() => points.value.map((p) => p.at))
const series = (f: keyof Omit<Point, 'at'>) => points.value.map((p) => p[f])
const last = computed(() => points.value[points.value.length - 1] ?? null)
const fmt = (v: number | null | undefined, f: (n: number) => string) => (v == null ? null : f(v))
const perSec = (n: number) => `${formatNumber(n)}/s`
const bytesPerSec = (n: number) => `${formatBytes(n)}/s`
const cpuPercent = (n: number) => `${(n * 100).toFixed(n < 0.1 ? 1 : 0)}%`
const memoryShare = computed(() => (stats.value?.memory_used != null && stats.value.memory_limit ? stats.value.memory_used / stats.value.memory_limit : null))
const span = computed(() => {
  const p = points.value
  return p.length > 1 ? formatAge((p[p.length - 1]!.at - p[0]!.at) / 1000) : null
})

// ---- Slow log, clients, command statistics: loaded when opened and on Refresh.
function loader<T>(fetch: () => Promise<T[]>) {
  const rows = shallowRef<T[]>([])
  const error = ref<EngineError | null>(null)
  const loading = ref(false)
  const loadedAt = ref<Date | null>(null)
  async function load() {
    loading.value = true
    try {
      rows.value = await fetch()
      error.value = null
      loadedAt.value = new Date()
    } catch (e) {
      error.value = e as EngineError
    } finally {
      loading.value = false
    }
  }
  return { rows, error, loading, loadedAt, load }
}
const slow = loader<SlowCommand>(() => ipc.monitorSlowLog(id.value, 128))
const clients = loader<ClientRow>(() => ipc.monitorClients(id.value))
const commands = loader<CommandStat>(() => ipc.monitorCommandStats(id.value))
const loaders = { slow, clients, commands }
watch(
  () => [props.active, section.value] as const,
  ([a, s]) => {
    if (a && s !== 'overview' && s !== 'live') loaders[s].load()
  },
  { immediate: true },
)
const current = computed(() => (section.value === 'overview' || section.value === 'live' ? null : loaders[section.value]))

const slowMax = computed(() => Math.max(1, ...slow.rows.value.map((r) => r.duration_us)))
const clientFilter = ref('')
const clientRows = computed(() => {
  const f = clientFilter.value.trim().toLowerCase()
  const rows = f ? clients.rows.value.filter((c) => [c.addr, c.name, c.user, c.command, c.node ?? ''].some((x) => x.toLowerCase().includes(f))) : clients.rows.value
  return [...rows].sort((a, b) => a.idle_s - b.idle_s)
})
const commandTime = computed(() => commands.rows.value.reduce((n, c) => n + c.total_us, 0))
const commandCalls = computed(() => commands.rows.value.reduce((n, c) => n + c.calls, 0))
const hasNodes = computed(() => (stats.value?.nodes ?? 1) > 1)

// ---- Live command stream.
const MAX_VIEW = 5000
const streamId = ref<string | null>(null)
const streamError = ref<EngineError | null>(null)
const starting = ref(false)
const events = shallowRef<CommandEvent[]>([])
const paused = ref(false)
const liveFilter = ref('')
const live = ref({ connected: false, source: '', dropped: 0, note: null as string | null, seen: 0, startedAt: 0, lastAt: 0 })
// Tallies cover every command seen since the stream started, not just the rows still shown.
const byCommand = new Map<string, number>()
const byPrefix = new Map<string, number>()
const byClient = new Map<string, number>()
const tallies = ref(0)
let backlog: CommandEvent[] = []
const waiting = ref(0)
let lastSeq = 0
let liveTimer: ReturnType<typeof setInterval> | undefined

function show(list: CommandEvent[]) {
  if (list.length) events.value = [...events.value, ...list].slice(-MAX_VIEW)
}
async function poll() {
  const sid = streamId.value
  if (!sid) return
  try {
    const p = await ipc.commandStreamPoll(sid, lastSeq)
    if (sid !== streamId.value) return
    for (const e of p.events) {
      tally(byCommand, e.name)
      tally(byClient, e.client)
      if (e.key != null) tally(byPrefix, keyPrefix(e.key))
    }
    if (p.events.length) {
      lastSeq = p.events[p.events.length - 1]!.seq
      tallies.value++
      if (paused.value) waiting.value = backlog.push(...p.events)
      else show(p.events)
    }
    live.value = { ...live.value, connected: p.connected, source: p.source, dropped: p.dropped, note: p.note, seen: live.value.seen + p.events.length, lastAt: Date.now() }
    if (!p.connected && !p.events.length) clearInterval(liveTimer)
  } catch (e) {
    streamError.value = e as EngineError
    clearInterval(liveTimer)
  }
}
watch(paused, (p) => {
  if (!p) {
    show(backlog)
    backlog = []
    waiting.value = 0
  }
})
async function start() {
  streamError.value = null
  starting.value = true
  try {
    streamId.value = await ipc.commandStreamOpen(id.value)
    events.value = []
    backlog = []
    waiting.value = 0
    lastSeq = 0
    byCommand.clear()
    byPrefix.clear()
    byClient.clear()
    tallies.value++
    live.value = { connected: true, source: '', dropped: 0, note: null, seen: 0, startedAt: Date.now(), lastAt: Date.now() }
    clearInterval(liveTimer)
    liveTimer = setInterval(poll, 300)
  } catch (e) {
    streamError.value = e as EngineError
  } finally {
    starting.value = false
  }
}
function askStart() {
  if (props.tab.profile.environment !== 'production') return start()
  confirm.require({
    header: 'Watch commands on PRODUCTION',
    message: `Start MONITOR on ${props.tab.profile.name}?\n\nThe server sends a copy of every command it runs, which can cut its throughput noticeably under load, and the commands of every client become visible here. It stops when you press Stop or leave this view.`,
    acceptProps: { label: 'Start watching', severity: 'danger', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: start,
  })
}
function stop(reason: string | null = null) {
  clearInterval(liveTimer)
  const sid = streamId.value
  if (!sid) return
  streamId.value = null
  live.value = { ...live.value, connected: false, note: reason }
  ipc.commandStreamClose(sid).catch(() => undefined)
}
// Never leave MONITOR running unattended.
watch(
  () => props.active && section.value === 'live',
  (on) => {
    if (!on && streamId.value) stop('Stopped when you left this view.')
  },
)
onBeforeUnmount(() => {
  clearInterval(statsTimer)
  stop()
})

const running = computed(() => streamId.value !== null && live.value.connected)
const liveRows = computed(() => {
  const f = liveFilter.value.trim().toLowerCase()
  return f ? events.value.filter((e) => e.text.toLowerCase().includes(f) || e.client.toLowerCase().includes(f)) : events.value
})
const liveRate = computed(() => {
  const s = (live.value.lastAt - live.value.startedAt) / 1000
  return s >= 1 ? live.value.seen / s : null
})
const topCommands = computed(() => (tallies.value, top(byCommand, 8, live.value.seen)))
const topPrefixes = computed(() => (tallies.value, top(byPrefix, 10, live.value.seen)))
const topClients = computed(() => (tallies.value, top(byClient, 6, live.value.seen)))
const readOnly = computed(() => props.tab.session.read_only)
const timeOf = (ms: number) => new Date(ms).toLocaleTimeString()
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="kh-toolbar flex h-8 shrink-0 items-center gap-1.5 border-b px-2">
      <nav class="flex items-center gap-0.5" role="tablist" aria-label="Monitor sections">
        <button
          v-for="s in sections"
          :key="s.id"
          type="button"
          role="tab"
          :aria-selected="section === s.id"
          :data-kh-monitor="s.id"
          class="flex items-center gap-1.5 rounded px-2 py-0.5 text-[11.5px]"
          :class="section === s.id ? 'bg-[var(--kh-panel)] font-semibold shadow-sm' : 'kh-muted hover:text-[var(--kh-text)]'"
          @click="section = s.id"
        >
          <i :class="s.icon" class="text-[10px]" />{{ s.label }}
          <i v-if="s.id === 'live' && running" class="pi pi-circle-fill text-[6px]" style="color: var(--kh-danger)" aria-label="running" />
        </button>
      </nav>
      <span class="flex-1" />
      <template v-if="section === 'overview'">
        <span v-if="stats && stats.nodes > 1" class="kh-muted text-[11px]">sum of {{ stats.nodes }} primaries ·</span>
        <span v-if="span" class="kh-muted text-[11px]">last {{ span }} · every</span>
        <select v-model.number="everyS" class="rounded border kh-border px-1 text-[11px]" style="background: var(--kh-bg)" aria-label="Reading interval">
          <option v-for="s in INTERVALS" :key="s" :value="s">{{ s }}s</option>
        </select>
        <ToggleButton v-model="sampling" on-label="Live" off-label="Paused" on-icon="pi pi-pause" off-icon="pi pi-play" size="small" class="h-[22px] text-[11px]" />
      </template>
      <template v-else-if="current">
        <span v-if="current.loadedAt.value" class="kh-muted text-[11px]">as of {{ current.loadedAt.value.toLocaleTimeString() }}</span>
        <Button icon="pi pi-refresh" label="Refresh" text size="small" :loading="current.loading.value" @click="current.load()" />
      </template>
    </div>

    <!-- Overview -->
    <div v-show="section === 'overview'" class="min-h-0 flex-1 overflow-y-auto p-3" style="background: var(--kh-bg)">
      <ErrorBox v-if="statsError" :error="statsError" class="mb-3" />
      <div class="grid gap-2.5" style="grid-template-columns: repeat(auto-fill, minmax(210px, 1fr))">
        <StatTile label="Commands" :value="fmt(last?.ops, formatNumber)" unit="per second" :values="series('ops')" :times="times" :format="perSec">
          <template v-if="stats?.commands_total != null">{{ formatNumber(stats.commands_total) }} since start</template>
        </StatTile>
        <StatTile label="Memory" :value="fmt(stats?.memory_used, formatBytes)" :values="series('memory')" :times="times" :format="formatBytes">
          <template v-if="stats?.memory_limit && memoryShare !== null">{{ formatPercent(memoryShare) }} of {{ formatBytes(stats.memory_limit) }} limit · {{ stats.eviction_policy }}</template>
          <template v-else-if="stats?.memory_peak != null">peak {{ formatBytes(stats.memory_peak) }}<template v-if="stats.memory_rss != null"> · {{ formatBytes(stats.memory_rss) }} from the OS</template></template>
        </StatTile>
        <StatTile label="Clients" :value="fmt(stats?.clients, formatNumber)" unit="connected" :values="series('clients')" :times="times" :format="formatNumber">
          <template v-if="stats?.blocked_clients != null">{{ stats.blocked_clients }} blocked<template v-if="stats.rejected_connections"> · {{ formatNumber(stats.rejected_connections) }} rejected</template></template>
        </StatTile>
        <StatTile label="Hit rate" :value="fmt(last?.hitRate, formatPercent)" unit="of lookups" :values="series('hitRate')" :times="times" :format="formatPercent">
          <template v-if="stats?.hits != null && stats.misses != null">{{ formatNumber(stats.hits) }} hits · {{ formatNumber(stats.misses) }} misses since start</template>
        </StatTile>
        <StatTile label="Network in" :value="fmt(last?.netIn, formatBytes)" unit="per second" :values="series('netIn')" :times="times" :format="bytesPerSec">
          <template v-if="stats?.net_in_bytes != null">{{ formatBytes(stats.net_in_bytes) }} since start</template>
        </StatTile>
        <StatTile label="Network out" :value="fmt(last?.netOut, formatBytes)" unit="per second" :values="series('netOut')" :times="times" :format="bytesPerSec">
          <template v-if="stats?.net_out_bytes != null">{{ formatBytes(stats.net_out_bytes) }} since start</template>
        </StatTile>
        <StatTile label="CPU" :value="fmt(last?.cpu, cpuPercent)" :unit="hasNodes ? 'of one core, all nodes' : 'of one core'" :values="series('cpu')" :times="times" :format="cpuPercent">
          <template v-if="stats?.uptime_s != null">up {{ formatAge(stats.uptime_s) }}</template>
        </StatTile>
        <StatTile label="Keys" :value="fmt(stats?.keys, formatNumber)" :values="series('keys')" :times="times" :format="formatNumber">
          <template v-if="stats?.keys_with_ttl != null">{{ formatNumber(stats.keys_with_ttl) }} with a TTL</template>
        </StatTile>
        <StatTile label="Expired" :value="fmt(last?.expired, formatNumber)" unit="keys per second" :values="series('expired')" :times="times" :format="perSec">
          <template v-if="stats?.expired_keys != null">{{ formatNumber(stats.expired_keys) }} since start</template>
        </StatTile>
        <StatTile label="Evicted" :value="fmt(last?.evicted, formatNumber)" unit="keys per second" :values="series('evicted')" :times="times" :format="perSec">
          <template v-if="stats?.evicted_keys != null">
            <span v-if="stats.evicted_keys > 0" class="text-amber-600"><i class="pi pi-exclamation-triangle text-[9px]" /> {{ formatNumber(stats.evicted_keys) }} removed to free memory since start</span>
            <template v-else>none since start</template>
          </template>
        </StatTile>
      </div>
      <p class="kh-muted mt-3 text-[10.5px]">Readings are taken while this view is open and are not written to the Log. Rates need two readings.</p>
    </div>

    <!-- Slow log -->
    <div v-show="section === 'slow'" class="flex min-h-0 flex-1 flex-col">
      <ErrorBox v-if="slow.error.value" :error="slow.error.value" class="m-2" />
      <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
        <span class="w-36">Time</span><span class="w-40">Duration</span><span class="flex-1">Command</span><span class="w-40">Client</span><span v-if="hasNodes" class="w-36">Node</span>
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto">
        <div v-for="r in slow.rows.value" :key="`${r.node}/${r.id}`" class="kh-row" :title="r.command">
          <span class="kh-mono kh-muted w-36 shrink-0 text-[10.5px]">{{ new Date(r.at_ms).toLocaleString() }}</span>
          <span class="flex w-40 shrink-0 items-center gap-1.5">
            <span class="kh-mono w-16 text-right tabular-nums">{{ formatMicros(r.duration_us) }}</span>
            <span class="h-1.5 flex-1 rounded-full" style="background: var(--kh-bar-track)"><span class="block h-full min-w-[2px] rounded-full" :style="{ width: `${(r.duration_us / slowMax) * 100}%`, background: 'var(--kh-accent)' }" /></span>
          </span>
          <span class="kh-mono kh-selectable min-w-0 flex-1 truncate">{{ r.command }}</span>
          <span class="kh-mono kh-muted w-40 shrink-0 truncate text-[10.5px]" :title="r.client_name ?? ''">{{ r.client_name ? `${r.client_name} · ` : '' }}{{ r.client ?? '' }}</span>
          <span v-if="hasNodes" class="kh-mono kh-muted w-36 shrink-0 truncate text-[10.5px]">{{ r.node }}</span>
        </div>
        <p v-if="!slow.rows.value.length && !slow.error.value && slow.loadedAt.value" class="kh-muted p-6 text-center">No slow commands logged. The server records commands slower than its <span class="kh-mono">slowlog-log-slower-than</span> setting.</p>
      </div>
      <div class="kh-muted shrink-0 border-t kh-border px-2 py-1 text-[10.5px]">{{ slow.rows.value.length }} most recent entries · time spent running the command on the server, without network or queueing · secrets redacted</div>
    </div>

    <!-- Clients -->
    <div v-show="section === 'clients'" class="flex min-h-0 flex-1 flex-col">
      <div class="flex h-[26px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px]">
        <InputText v-model="clientFilter" size="small" class="h-[20px] w-56 text-[11px]" placeholder="Filter by address, name, user, command" aria-label="Filter clients" />
        <span class="flex-1" />
        <span class="kh-muted">{{ clientRows.length }} of {{ clients.rows.value.length }} clients · most recently active first</span>
      </div>
      <ErrorBox v-if="clients.error.value" :error="clients.error.value" class="m-2" />
      <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
        <span class="w-44">Address</span><span class="w-36">Name</span><span class="w-24">User</span><span class="w-8">DB</span><span class="w-20 text-right">Connected</span><span class="w-20 text-right">Idle</span><span class="w-20 text-right">Memory</span><span class="w-12">Flags</span><span class="flex-1">Last command</span><span v-if="hasNodes" class="w-36">Node</span>
      </div>
      <div class="min-h-0 flex-1">
        <VirtualScroller v-if="clientRows.length" :items="clientRows" :item-size="22" class="h-full" scroll-height="100%">
          <template #item="{ item, options }: { item: ClientRow; options: { index: number } }">
            <div class="kh-row" :style="{ background: options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }">
              <span class="kh-mono kh-selectable w-44 shrink-0 truncate">{{ item.addr }}</span>
              <span class="kh-mono w-36 shrink-0 truncate" :title="item.name">{{ item.name }}</span>
              <span class="w-24 shrink-0 truncate">{{ item.user }}</span>
              <span class="kh-muted w-8 shrink-0">{{ item.db ?? '' }}</span>
              <span class="w-20 shrink-0 text-right tabular-nums">{{ formatAge(item.age_s) }}</span>
              <span class="w-20 shrink-0 text-right tabular-nums" :class="{ 'kh-muted': item.idle_s >= 60 }">{{ formatAge(item.idle_s) }}</span>
              <span class="kh-muted w-20 shrink-0 text-right tabular-nums">{{ item.memory != null ? formatBytes(item.memory) : '' }}</span>
              <span class="kh-mono kh-muted w-12 shrink-0">{{ item.flags }}</span>
              <span class="kh-mono min-w-0 flex-1 truncate">{{ item.command }}</span>
              <span v-if="hasNodes" class="kh-mono kh-muted w-36 shrink-0 truncate text-[10.5px]">{{ item.node }}</span>
            </div>
          </template>
        </VirtualScroller>
        <p v-else-if="!clients.error.value && clients.loadedAt.value" class="kh-muted p-6 text-center">No clients match.</p>
      </div>
    </div>

    <!-- Commands -->
    <div v-show="section === 'commands'" class="flex min-h-0 flex-1 flex-col">
      <ErrorBox v-if="commands.error.value" :error="commands.error.value" class="m-2" />
      <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
        <span class="w-52">Command</span><span class="w-64">Share of server time</span><span class="w-24 text-right">Total time</span><span class="w-24 text-right">Calls</span><span class="w-24 text-right">Avg per call</span><span class="w-20 text-right">Failed</span><span class="w-20 text-right">Rejected</span>
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto">
        <div v-for="c in commands.rows.value" :key="c.name" class="kh-row">
          <span class="kh-mono w-52 shrink-0 truncate font-semibold">{{ c.name }}</span>
          <span class="flex w-64 shrink-0 items-center gap-1.5">
            <span class="h-1.5 flex-1 rounded-full" style="background: var(--kh-bar-track)"><span class="block h-full rounded-full" :style="{ width: `${commandTime ? (c.total_us / commandTime) * 100 : 0}%`, background: 'var(--kh-accent)' }" /></span>
            <span class="w-10 text-right tabular-nums">{{ formatPercent(commandTime ? c.total_us / commandTime : 0) }}</span>
          </span>
          <span class="w-24 shrink-0 text-right tabular-nums">{{ formatMicros(c.total_us) }}</span>
          <span class="w-24 shrink-0 text-right tabular-nums">{{ formatNumber(c.calls) }}</span>
          <span class="w-24 shrink-0 text-right tabular-nums">{{ formatMicros(c.avg_us) }}</span>
          <span class="w-20 shrink-0 text-right tabular-nums" :class="c.failed ? 'text-amber-600' : 'kh-muted'">{{ formatNumber(c.failed) }}</span>
          <span class="w-20 shrink-0 text-right tabular-nums" :class="c.rejected ? 'text-amber-600' : 'kh-muted'">{{ formatNumber(c.rejected) }}</span>
        </div>
        <p v-if="!commands.rows.value.length && !commands.error.value && commands.loadedAt.value" class="kh-muted p-6 text-center">This server reports no per-command statistics.</p>
      </div>
      <div class="kh-muted shrink-0 border-t kh-border px-2 py-1 text-[10.5px]">{{ commands.rows.value.length }} commands · {{ formatNumber(commandCalls) }} calls · {{ formatMicros(commandTime) }} of server time, counted since the server started or its statistics were reset · sorted by total time</div>
    </div>

    <!-- Live -->
    <div v-show="section === 'live'" class="flex min-h-0 flex-1 flex-col">
      <div class="flex h-[30px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px]">
        <Button v-if="!running" label="Start watching" icon="pi pi-play" size="small" :loading="starting" :disabled="readOnly" data-kh-monitor-start @click="askStart" />
        <Button v-else label="Stop" icon="pi pi-stop" size="small" severity="danger" @click="stop('Stopped.')" />
        <span class="flex items-center gap-1">
          <i class="pi pi-circle-fill text-[7px]" :style="{ color: running ? 'var(--kh-danger)' : 'var(--kh-muted)' }" />
          {{ running ? `watching ${live.source}` : 'not watching' }}
        </span>
        <span v-if="readOnly" class="kh-muted"><i class="pi pi-lock text-[9px]" /> MONITOR is not a read-only command, so it is off for this read-only connection.</span>
        <span v-else-if="!running && live.note" class="kh-muted">{{ live.note }}</span>
        <span class="flex-1" />
        <InputText v-model="liveFilter" size="small" class="h-[20px] w-48 text-[11px]" placeholder="Filter shown commands" aria-label="Filter commands" />
        <ToggleButton v-model="paused" on-label="Paused" off-label="Pause view" on-icon="pi pi-play" off-icon="pi pi-pause" size="small" class="h-[20px] text-[11px]" />
        <Button icon="pi pi-eraser" text size="small" aria-label="Clear" v-tooltip.bottom="'Clear view'" @click="events = []" />
      </div>
      <ErrorBox v-if="streamError" :error="streamError" class="m-2" />
      <div class="flex min-h-0 flex-1">
        <div class="flex min-w-0 flex-1 flex-col">
          <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
            <span class="w-20">Time</span><span class="w-8">DB</span><span class="w-36">Client</span><span class="flex-1">Command</span>
          </div>
          <div class="min-h-0 flex-1">
            <VirtualScroller v-if="liveRows.length" :items="liveRows" :item-size="22" class="h-full" scroll-height="100%">
              <template #item="{ item, options }: { item: CommandEvent; options: { index: number } }">
                <div class="kh-row" :style="{ background: options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }" :title="item.text">
                  <span class="kh-mono kh-muted w-20 shrink-0 text-[10.5px]">{{ timeOf(item.at_ms) }}</span>
                  <span class="kh-muted w-8 shrink-0">{{ item.db ?? '' }}</span>
                  <span class="kh-mono kh-muted w-36 shrink-0 truncate text-[10.5px]">{{ item.client }}</span>
                  <span class="kh-mono kh-selectable min-w-0 flex-1 truncate">{{ item.text }}</span>
                </div>
              </template>
            </VirtualScroller>
            <div v-else class="kh-muted mx-auto max-w-md p-6 text-center">
              <p v-if="events.length">No shown command matches the filter.</p>
              <template v-else>
                <p>See every command the server runs, from every client, as it happens — and which commands, key prefixes and clients are busiest.</p>
                <p class="mt-2 text-[11px]">This uses <span class="kh-mono">MONITOR</span>, which slows the server down while it is on. It stops when you leave this view.</p>
              </template>
            </div>
          </div>
          <div class="kh-muted flex shrink-0 gap-1 border-t kh-border px-2 py-1 text-[10.5px]">
            <span>{{ live.seen.toLocaleString() }} commands seen</span>
            <span v-if="liveRate !== null">· {{ formatNumber(liveRate) }}/s</span>
            <span>· {{ liveRows.length.toLocaleString() }} shown (last {{ MAX_VIEW.toLocaleString() }} kept)</span>
            <span v-if="paused && waiting">· {{ waiting.toLocaleString() }} new while paused</span>
            <span v-if="live.dropped" class="text-amber-600">· {{ live.dropped.toLocaleString() }} dropped (buffer limit)</span>
            <span>· secrets redacted</span>
          </div>
        </div>
        <aside class="flex w-72 shrink-0 flex-col gap-3 overflow-y-auto border-l kh-border p-2.5" style="background: var(--kh-sidebar)">
          <section v-for="g in [{ title: 'Busiest commands', rows: topCommands, empty: 'Nothing seen yet.' }, { title: 'Busiest key prefixes', rows: topPrefixes, empty: 'No commands with keys seen yet.' }, { title: 'Busiest clients', rows: topClients, empty: 'Nothing seen yet.' }]" :key="g.title">
            <h3 class="kh-section mb-1">{{ g.title }}</h3>
            <div v-for="r in g.rows" :key="r.name" class="mb-1" :title="`${r.count.toLocaleString()} commands`">
              <div class="flex items-baseline gap-2">
                <span class="kh-mono min-w-0 flex-1 truncate">{{ r.name }}</span>
                <span class="kh-muted tabular-nums text-[10.5px]">{{ formatNumber(r.count) }}</span>
                <span class="w-9 text-right tabular-nums text-[10.5px]">{{ formatPercent(r.share) }}</span>
              </div>
              <div class="h-1 rounded-full" style="background: var(--kh-bar-track)"><div class="h-full rounded-full" :style="{ width: `${r.share * 100}%`, background: 'var(--kh-accent)' }" /></div>
            </div>
            <p v-if="!g.rows.length" class="kh-muted text-[11px]">{{ g.empty }}</p>
          </section>
          <p class="kh-muted text-[10.5px]">Shares of all commands seen since watching started.</p>
        </aside>
      </div>
    </div>
  </div>
</template>
