<script setup lang="ts">
// Read-only value of one snapshot key: KeyDetail's layout without
// the edit controls, same limits (pages of 200 elements, 1 MiB per value).
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import Button from 'primevue/button'
import { useToast } from 'primevue/usetoast'
import type { Blob } from '@/lib/bindings/Blob'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { SnapshotKeyDetails } from '@/lib/bindings/SnapshotKeyDetails'
import type { SnapshotKeyRow } from '@/lib/bindings/SnapshotKeyRow'
import { ipc } from '@/lib/ipc'
import { b64ToBytes } from '@/lib/bytes'
import { argBlob, displayBytes, formatBytes, formatTtl, typeColor } from '@/lib/keys'
import { formatScore, SCORE_VIEWS, type ScoreView } from '@/lib/scoreTime'
import { fmt, longDateTime, skipText, typeLabel } from '@/lib/snapshots'
import ByteEditor from './ByteEditor.vue'
import BytesView from './BytesView.vue'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ snapshotId: string; row: SnapshotKeyRow | null; capturedMs: number; sourceVersion?: string | null; compact?: boolean }>()
const toast = useToast()
const PAGE = 200
const MAX_BYTES = 1024 * 1024

type Row = { id: string; cells: string[]; a: Blob; b?: Blob; score?: string; fields?: [Blob, Blob][]; fieldTtl?: number | null }
const d = ref<SnapshotKeyDetails | null>(null)
const rows = ref<Row[]>([])
const next = ref<string | null>(null)
const picked = ref<string | null>(null)
const loading = ref(false)
const error = ref<EngineError | null>(null)
let seq = 0
let timer: ReturnType<typeof setTimeout> | undefined
onBeforeUnmount(() => clearTimeout(timer))

const scoreView = ref<ScoreView>('auto')
ipc.settingsGet('ui.zset.scoreView').then((v) => {
  if (SCORE_VIEWS.some((o) => o.value === v)) scoreView.value = v as ScoreView
}).catch(() => undefined)

function toRows(x: SnapshotKeyDetails): Row[] {
  const v = x.details.value
  const txt = (b: Blob) => displayBytes(b) + (b.truncated ? ' …' : '')
  const fttl = new Map((x.field_expiries ?? []).map(([f, ms]) => [f.b64, ms]))
  switch (v.kind) {
    case 'hash':
      return v.entries.map(([f, val]) => ({ id: f.b64, cells: [txt(f), txt(val)], a: f, b: val, fieldTtl: fttl.get(f.b64) ?? null }))
    case 'list':
      return v.items.map((it, i) => ({ id: `${v.offset + i}`, cells: [`${v.offset + i}`, txt(it)], a: it }))
    case 'set':
      return v.members.map((m) => ({ id: m.b64, cells: [txt(m)], a: m }))
    case 'zset':
      return v.members.map(([m, s]) => ({ id: m.b64, cells: [s, txt(m)], a: m, score: s }))
    case 'stream':
      return v.entries.map((e) => ({ id: e.id, cells: [e.id, e.fields.map(([f, y]) => `${displayBytes(f)}=${displayBytes(y)}`).join('  ')], a: { b64: '', len: 0, truncated: false }, fields: e.fields }))
    default:
      return []
  }
}

async function load(append = false) {
  const r = props.row
  if (!r || r.skipped_reason) return
  const s = ++seq
  loading.value = true
  error.value = null
  try {
    const x = await ipc.snapshotValue({ snapshot_id: props.snapshotId, key: argBlob(r.key), cursor: append ? next.value : null, limit: PAGE, max_bytes: MAX_BYTES })
    if (s !== seq) return
    d.value = x
    const v = x.details.value
    next.value = 'next' in v ? v.next : null
    if (append) {
      const have = new Set(rows.value.map((y) => y.id))
      rows.value.push(...toRows(x).filter((y) => !have.has(y.id)))
    } else {
      rows.value = toRows(x)
      picked.value = null
    }
  } catch (e) {
    if (s === seq) error.value = e as EngineError
  } finally {
    if (s === seq) loading.value = false
  }
}
watch(
  () => [props.snapshotId, props.row?.key.b64],
  () => {
    d.value = null
    rows.value = []
    error.value = null
    clearTimeout(timer)
    timer = setTimeout(() => load(), 150) // ↑/↓ in the viewer: read once the selection settles
  },
  { immediate: true },
)

const type = computed(() => d.value?.details.key_type ?? props.row?.key_type ?? null)
const stringBytes = computed(() => (d.value?.details.value.kind === 'string' ? b64ToBytes(d.value.details.value.value.b64) : new Uint8Array()))
const hasFieldTtls = computed(() => type.value === 'hash' && rows.value.some((r) => r.fieldTtl != null))
const anyDate = computed(() => type.value === 'zset' && rows.value.some((r) => r.score !== undefined && formatScore(r.score, scoreView.value, 0).isDate))
const firstCol = computed(() => ({ list: 'w-14', zset: anyDate.value ? 'w-64' : 'w-24', stream: 'w-44', hash: 'w-56' })[type.value ?? ''] ?? 'w-56')
const columns = computed(() => ({ hash: ['Field', 'Value'], list: ['#', 'Element'], set: ['Member'], zset: ['Score', 'Member'], stream: ['ID', 'Fields'] })[type.value ?? ''] ?? [])
const pickedRow = computed(() => rows.value.find((r) => r.id === picked.value) ?? null)
const ttlAtCapture = computed(() => (props.row ? (props.row.ttl_ms_at_read < 0 ? '∞' : formatTtl(props.row.ttl_ms_at_read)) : ''))
const lenLabel = computed(() => (type.value === 'string' ? 'size' : 'length'))
const meta = computed(() => (d.value ? d.value.stream_meta : null))

async function copyName() {
  if (!props.row) return
  try {
    await navigator.clipboard.writeText(displayBytes(props.row.key))
    toast.add({ severity: 'success', summary: 'Key name copied', life: 1500 })
  } catch {
    toast.add({ severity: 'warn', summary: 'Clipboard not available', life: 3000 })
  }
}
</script>

<template>
  <div v-if="!row" class="kh-muted flex h-full items-center justify-center">Select a key to see its value.</div>
  <div v-else-if="row.skipped_reason" class="flex h-full flex-col">
    <div class="flex items-center gap-2 border-b kh-border px-2 py-1.5" style="background: var(--kh-toolbar)">
      <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(row.key)">{{ displayBytes(row.key) }}</span>
    </div>
    <div class="kh-muted p-4">This key was not captured: {{ skipText(row.skipped_reason, row.skipped_detail) }}.</div>
  </div>
  <div v-else class="flex h-full min-h-0 flex-col">
    <div v-if="!compact" class="flex items-center gap-2 border-b kh-border px-2 py-1.5" style="background: var(--kh-toolbar)">
      <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(row.key)">{{ displayBytes(row.key) }}</span>
      <span class="shrink-0 rounded px-1.5 text-[10px] font-bold uppercase text-white" :style="{ background: row.record === 'value' ? typeColor(type) : 'var(--kh-t-other)' }" :title="typeLabel(row).title">{{ row.record === 'value' ? type : typeLabel(row).text }}</span>
      <Button icon="pi pi-copy" size="small" text aria-label="Copy key name" v-tooltip.bottom="'Copy key name'" @click="copyName" />
    </div>
    <div class="kh-muted flex flex-wrap gap-x-4 border-b kh-border px-2 py-0.5 text-[10.5px]">
      <span v-if="d">{{ lenLabel }}: {{ d.details.len != null ? fmt(d.details.len) : '—' }}</span>
      <span>TTL at capture: {{ ttlAtCapture }}</span>
      <span v-if="row.expiry_ms !== null" :title="'Source server clock'">expires {{ longDateTime(row.expiry_ms) }}</span>
      <span>{{ formatBytes(row.size_bytes) }}</span>
      <b v-if="row.record === 'dump'">compared and restored by serialized form</b>
    </div>
    <div v-if="error" class="p-2"><ErrorBox :error="error" /></div>
    <div v-else-if="!d" class="kh-muted flex items-center gap-2 p-4"><i v-if="loading" class="pi pi-spin pi-spinner" />{{ loading ? 'Loading value…' : '' }}</div>
    <template v-else>
      <div v-if="d.record === 'absent'" class="kh-muted p-4">This key did not exist before the restore. Undo deletes it.</div>
      <div v-else-if="d.record === 'ttl_only'" class="kh-muted p-4">This undo copy holds only the key's TTL: the operation changed TTLs, not values. TTL before the change: {{ ttlAtCapture }}.</div>
      <div v-else-if="d.record === 'dump' && d.dump" class="p-4">
        Module type <b>{{ d.dump.type_name }}</b>{{ d.dump.module ? ` (${d.dump.module}${d.dump.module_version ? ` ${d.dump.module_version}` : ''})` : '' }}, captured as a DUMP payload of {{ formatBytes(d.dump.len) }} from Redis {{ d.dump.source_version ?? sourceVersion ?? '?' }}.
        It can be restored to Redis {{ d.dump.source_version ?? sourceVersion ?? '?' }} or newer with the module loaded.
      </div>
      <div v-else-if="d.details.value.kind === 'string'" class="flex min-h-0 flex-1 flex-col gap-1 p-2">
        <div v-if="d.details.value.value.truncated" class="rounded border border-amber-500 px-2 py-1 text-[11px]">Showing the first {{ formatBytes(MAX_BYTES) }} of {{ formatBytes(d.details.value.value.len) }}. Large values are shown in part.</div>
        <ByteEditor :model-value="stringBytes" class="min-h-0 flex-1" readonly :rows="compact ? 6 : 20" />
      </div>
      <div v-else-if="d.details.value.kind === 'missing' || d.details.value.kind === 'other'" class="kh-muted p-4">No value body.</div>
      <div v-else class="flex min-h-0 flex-1 flex-col">
        <div v-if="meta && type === 'stream'" class="kh-muted border-b kh-border px-2 py-0.5 text-[10.5px]">
          Last ID {{ meta.last_id }} · max deleted {{ meta.max_deleted_id ?? '—' }} · entries added {{ meta.entries_added != null ? fmt(meta.entries_added) : '—' }}
        </div>
        <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
          <span v-for="(c, i) in columns" :key="c" :class="i === columns.length - 1 ? 'min-w-0 flex-1' : [firstCol, 'shrink-0', type === 'zset' ? 'text-right pr-3' : '']">{{ c }}</span>
          <span v-if="hasFieldTtls" class="w-20 shrink-0 text-right">Field TTL</span>
        </div>
        <div class="min-h-0 flex-1 overflow-y-auto">
          <div v-for="r in rows" :key="r.id" class="kh-row" :class="{ 'kh-selected': r.id === picked }" @click="picked = r.id">
            <template v-for="(c, i) in r.cells" :key="i">
              <span v-if="type === 'zset' && i === 0" class="kh-mono shrink-0 truncate pr-3 text-right" :class="firstCol" :title="formatScore(c, scoreView, capturedMs).title">{{ formatScore(c, scoreView, capturedMs).text }}</span>
              <span v-else class="kh-mono truncate" :class="i === r.cells.length - 1 ? 'min-w-0 flex-1' : [firstCol, 'shrink-0', type === 'list' ? 'kh-muted text-right pr-3' : '']" :title="c">{{ c }}</span>
            </template>
            <span v-if="hasFieldTtls" class="kh-muted w-20 shrink-0 truncate text-right text-[10.5px] tabular-nums" :title="r.fieldTtl != null ? `Expires ${longDateTime(r.fieldTtl)}` : 'No field TTL'">{{ r.fieldTtl != null ? formatTtl(Math.max(0, r.fieldTtl - capturedMs)) : '' }}</span>
          </div>
          <div v-if="!rows.length" class="kh-muted p-3">Empty.</div>
          <button v-if="next" type="button" class="m-2 underline" :disabled="loading" @click="load(true)">{{ loading ? 'Loading…' : `Load more (${fmt(rows.length)} of ${d.details.len != null ? fmt(d.details.len) : '?'})` }}</button>
          <template v-if="meta && type === 'stream' && !compact">
            <div class="kh-section mt-2 px-2">Groups</div>
            <div class="flex h-[22px] items-center gap-2 px-2 text-[11px] font-semibold kh-muted">
              <span class="min-w-0 flex-1">Group</span><span class="w-28 shrink-0">Last delivered ID</span><span class="w-20 shrink-0 text-right">Entries read</span><span class="w-16 shrink-0 text-right">Pending</span><span class="w-20 shrink-0 text-right">Consumers</span>
            </div>
            <div v-for="g in meta.groups" :key="g.name.b64" class="kh-row">
              <span class="kh-mono min-w-0 flex-1 truncate">{{ displayBytes(g.name) }}</span>
              <span class="kh-mono w-28 shrink-0 truncate">{{ g.last_delivered }}</span>
              <span class="w-20 shrink-0 text-right tabular-nums">{{ g.entries_read != null ? fmt(g.entries_read) : '—' }}</span>
              <span class="w-16 shrink-0 text-right tabular-nums">{{ fmt(g.pending) }}</span>
              <span class="w-20 shrink-0 text-right tabular-nums">{{ fmt(g.consumers) }}</span>
            </div>
            <div v-if="!meta.groups.length" class="kh-muted px-2 text-[11px]">No groups.</div>
            <div class="kh-muted px-2 py-1 text-[10.5px]">Pending entries and consumers are counted only; they are not restored.</div>
          </template>
        </div>
        <div v-if="pickedRow" class="max-h-40 shrink-0 overflow-auto border-t kh-border p-2" style="background: var(--kh-toolbar)">
          <template v-if="pickedRow.fields">
            <div v-for="(fv, i) in pickedRow.fields" :key="i" class="kh-mono"><b>{{ displayBytes(fv[0]) }}</b> = <BytesView :blob="fv[1]" /></div>
          </template>
          <template v-else>
            <div v-if="pickedRow.b"><span class="kh-label mr-1">Field</span><BytesView :blob="pickedRow.a" /></div>
            <div><span class="kh-label mr-1">{{ pickedRow.b ? 'Value' : 'Element' }}</span><BytesView :blob="pickedRow.b ?? pickedRow.a" /></div>
          </template>
        </div>
      </div>
    </template>
  </div>
</template>
