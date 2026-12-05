<script setup lang="ts">
// Compare a snapshot with a live database: category chips, a lazy
// key list and a side-by-side diff. The result is kept until a new compare.
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import VirtualScroller from 'primevue/virtualscroller'
import type { CompareCategory } from '@/lib/bindings/CompareCategory'
import type { CompareRestriction } from '@/lib/bindings/CompareRestriction'
import type { CompareRow } from '@/lib/bindings/CompareRow'
import type { CompareSummary } from '@/lib/bindings/CompareSummary'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { KeyDetails } from '@/lib/bindings/KeyDetails'
import type { KeyDiff } from '@/lib/bindings/KeyDiff'
import type { SnapshotKeyDetails } from '@/lib/bindings/SnapshotKeyDetails'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { ipc } from '@/lib/ipc'
import { b64ToBytes, defaultView, render, type ByteView } from '@/lib/bytes'
import { argBlob, displayBytes, formatBytes, formatTtl, KEY_TYPES, typeColor } from '@/lib/keys'
import { changeText, checkedPct, COMPARE_META, COMPARE_ORDER, DIFF_CATEGORIES, fmt, scannableScope, seconds, shortDateTime, timeOfDay } from '@/lib/snapshots'
import { liveTtl, useNow } from '@/lib/ttl'
import { useConnections, type OpenTab } from '@/stores/connections'
import ErrorBox from './ErrorBox.vue'
import KeyValuePreview from './KeyValuePreview.vue'
import SplitPane from './SplitPane.vue'
import TargetPicker, { type TargetValue } from './TargetPicker.vue'

const props = defineProps<{ tab: OpenTab; summary: SnapshotSummary; initialTarget?: { tabId: string; db: number } | null }>()
const emit = defineEmits<{ back: []; restore: [only: CompareRestriction, count: number] }>()
const conns = useConnections()
const now = useNow()

// ---- target (default: the snapshot's own connection and db when open)
const target = ref<TargetValue | null>(null)
const sourceTab = computed(() => conns.tabs.find((t) => t.profile.id === props.summary.source_profile_id) ?? null)
function defaultTarget() {
  const it = props.initialTarget && conns.tabs.find((t) => t.tabId === props.initialTarget!.tabId)
  if (it) return { tabId: it.tabId, connectionId: it.session.connection_id, db: props.initialTarget!.db }
  const src = sourceTab.value
  if (src) return { tabId: src.tabId, connectionId: src.session.connection_id, db: src.profile.topology === 'cluster' ? 0 : props.summary.db }
  return { tabId: props.tab.tabId, connectionId: props.tab.session.connection_id, db: props.tab.db }
}
target.value = defaultTarget()
const targetTab = computed(() => conns.tabs.find((t) => t.tabId === target.value?.tabId) ?? null)

// ---- run
const result = ref<CompareSummary | null>(null)
const running = ref(false)
const error = ref<EngineError | null>(null)
const progress = ref({ phase: 'comparing', count: 0, total: 0, bytes: 0, bytesTotal: 0 })
let requestId = ''
let timer: ReturnType<typeof setInterval> | undefined
function discard() {
  if (result.value) ipc.compareDiscard(result.value.compare_id).catch(() => undefined)
}
onBeforeUnmount(() => {
  clearInterval(timer)
  discard()
})
async function runCompare() {
  if (!target.value || running.value) return
  discard()
  result.value = null
  error.value = null
  selected.value = null
  running.value = true
  requestId = crypto.randomUUID()
  progress.value = { phase: 'comparing', count: 0, total: 0, bytes: 0, bytesTotal: 0 }
  timer = setInterval(async () => {
    const p = await ipc.snapshotProgress(requestId).catch(() => null)
    if (p) progress.value = { phase: p.phase, count: p.count, total: p.total, bytes: p.bytes, bytesTotal: p.bytes_total }
  }, 200)
  try {
    const tt = targetTab.value
    result.value = await ipc.snapshotCompare({ request_id: requestId, snapshot_id: props.summary.id, connection_id: target.value.connectionId, db: tt?.profile.topology === 'cluster' ? null : target.value.db })
    const c = result.value.counts
    const diffs = DIFF_CATEGORIES.reduce((n, k) => n + c[k], 0)
    pressed.value = new Set(diffs === 0 ? ['identical'] : DIFF_CATEGORIES)
    await resetList(true)
  } catch (e) {
    error.value = e as EngineError
  } finally {
    clearInterval(timer)
    running.value = false
  }
}
function stop() {
  ipc.cancel(requestId)
}
onMounted(() => {
  if (props.initialTarget) runCompare()
})

// ---- chips
const pressed = ref<Set<CompareCategory>>(new Set(DIFF_CATEGORIES))
const onlyLiveDisabled = computed(() => !scannableScope(props.summary.scope))
function toggle(c: CompareCategory) {
  if (c === 'only_live' && onlyLiveDisabled.value) return
  const s = new Set(pressed.value)
  s.has(c) ? s.delete(c) : s.add(c)
  pressed.value = s
}
watch(pressed, () => resetList())

// ---- list
const search = ref('')
const query = ref('')
const typeFilter = ref('all')
const typeOptions = [{ label: 'All types', value: 'all' }, ...KEY_TYPES.map((t) => ({ label: t, value: t })), { label: 'module', value: 'module' }]
const rows = shallowRef<(CompareRow | null)[]>([])
const matching = ref(0)
const loaded = new Set<number>()
let gen = 0
const PAGE = 500
const selected = ref<CompareRow | null>(null)
function filter() {
  return { categories: [...pressed.value], search: query.value || null, type_filter: typeFilter.value === 'all' ? null : typeFilter.value }
}
async function fetchPage(p: number, g: number) {
  if (!result.value || loaded.has(p) || !pressed.value.size) return
  loaded.add(p)
  try {
    const r = await ipc.compareKeys({ compare_id: result.value.compare_id, ...filter(), offset: p * PAGE, limit: PAGE })
    if (g !== gen) return
    let next: (CompareRow | null)[]
    if (r.matching !== rows.value.length) {
      matching.value = r.matching
      next = new Array<CompareRow | null>(r.matching).fill(null)
    } else next = rows.value.slice()
    r.rows.forEach((x, i) => (next[p * PAGE + i] = x))
    rows.value = next
  } catch {
    loaded.delete(p)
  }
}
async function resetList(selectFirst = false) {
  const g = ++gen
  loaded.clear()
  rows.value = []
  matching.value = 0
  await fetchPage(0, g)
  if (g !== gen) return
  const keep = selected.value && rows.value.find((r) => r?.key.b64 === selected.value!.key.b64)
  if (keep) selected.value = keep
  else if (selectFirst || selected.value) selected.value = rows.value[0] ?? null
  restoreCount()
}
let searchTimer: ReturnType<typeof setTimeout> | undefined
watch(search, (v) => {
  clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    query.value = v.trim()
    resetList()
  }, 300)
})
watch(typeFilter, () => resetList())
function onRange(e: { first: number; last: number }) {
  for (let p = Math.floor(e.first / PAGE); p <= Math.floor(Math.max(e.first, e.last - 1) / PAGE); p++) fetchPage(p, gen)
}
const selIndex = computed(() => rows.value.findIndex((r) => r?.key.b64 === selected.value?.key.b64))
const scroller = ref<InstanceType<typeof VirtualScroller> | null>(null)
function onListKey(e: KeyboardEvent) {
  if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return
  e.preventDefault()
  const i = Math.max(0, Math.min(rows.value.length - 1, selIndex.value + (e.key === 'ArrowDown' ? 1 : -1)))
  const r = rows.value[i]
  if (r) selected.value = r
  nextTick(() => (scroller.value as unknown as { scrollInView?: (i: number, to: string) => void } | null)?.scrollInView?.(i, 'to-start'))
}

// ---- Restore these N…
const restoreN = ref(0)
const restoreCats = computed(() => [...pressed.value].filter((c) => c !== 'only_live'))
async function restoreCount() {
  if (!result.value || !restoreCats.value.length) return (restoreN.value = 0)
  const r = await ipc.compareKeys({ compare_id: result.value.compare_id, categories: restoreCats.value, search: query.value || null, type_filter: typeFilter.value === 'all' ? null : typeFilter.value, offset: 0, limit: 1 }).catch(() => null)
  restoreN.value = r?.matching ?? 0
}
const restoreReason = computed(() => {
  if (running.value) return 'Wait for the compare to finish or stop it'
  if (!result.value || restoreN.value === 0) return 'Nothing to restore in the shown categories'
  if (pressed.value.has('only_live')) return 'Keys that exist only live are not part of a restore. To delete them, use the mirror option in the restore preview.'
  return ''
})
function restoreThese() {
  if (!result.value || restoreN.value === 0 || running.value) return
  emit('restore', { compare_id: result.value.compare_id, categories: restoreCats.value, search: query.value || null, type_filter: typeFilter.value === 'all' ? null : typeFilter.value }, restoreN.value)
}

// ---- diff pane
const diff = ref<KeyDiff | null>(null)
const snapVal = ref<SnapshotKeyDetails | null>(null)
const liveVal = ref<KeyDetails | null>(null)
const liveAt = ref(0)
const diffError = ref<EngineError | null>(null)
const view = ref<ByteView>('text')
let diffSeq = 0
async function loadDiff(liveOnly = false) {
  const r = selected.value
  const res = result.value
  if (!r || !res || !target.value) return
  const s = ++diffSeq
  diffError.value = null
  if (!liveOnly) {
    diff.value = null
    snapVal.value = null
  }
  liveVal.value = null
  const key = argBlob(r.key)
  try {
    const [d, sv, lv] = await Promise.all([
      ipc.compareKey(res.compare_id, key),
      liveOnly || r.category === 'only_live' ? Promise.resolve(snapVal.value) : ipc.snapshotValue({ snapshot_id: props.summary.id, key, cursor: null, limit: 200, max_bytes: 1 << 20 }).catch(() => null),
      r.category === 'only_in_snapshot' ? Promise.resolve(null) : ipc.keyLoad({ request_id: crypto.randomUUID(), connection_id: target.value.connectionId, db: targetTab.value?.profile.topology === 'cluster' ? null : target.value.db, key, cursor: null, limit: 200, max_bytes: 1 << 20 }).catch(() => null),
    ])
    if (s !== diffSeq) return
    diff.value = d
    snapVal.value = sv
    liveVal.value = lv
    liveAt.value = Date.now()
    const sb = sv?.details.value.kind === 'string' ? b64ToBytes(sv.details.value.value.b64) : lv?.value.kind === 'string' ? b64ToBytes(lv.value.value.b64) : null
    if (sb && !liveOnly) view.value = defaultView(sb)
  } catch (e) {
    if (s === diffSeq) diffError.value = e as EngineError
  }
}
let diffTimer: ReturnType<typeof setTimeout> | undefined
watch(() => selected.value?.key.b64, () => {
  clearTimeout(diffTimer)
  diff.value = null
  diffTimer = setTimeout(() => loadDiff(), 120)
})
onBeforeUnmount(() => clearTimeout(diffTimer))
const cat = computed(() => diff.value?.category ?? selected.value?.category ?? null)
const snapType = computed(() => diff.value?.snap_type ?? selected.value?.snap_type ?? null)
const liveType = computed(() => diff.value?.live_type ?? selected.value?.live_type ?? null)
const views: ByteView[] = ['text', 'escaped', 'hex', 'base64']
function bytesText(b64: string): string | null {
  return render(view.value, b64ToBytes(b64))
}
const snapString = computed(() => (snapVal.value?.details.value.kind === 'string' ? snapVal.value.details.value.value : null))
const liveString = computed(() => (liveVal.value?.value.kind === 'string' ? liveVal.value.value.value : null))
const lenLabel = (t: string | null) => (t === 'string' ? 'bytes' : t === 'hash' ? 'fields' : t === 'stream' ? 'entries' : 'elements')
const snapMeta = computed(() => {
  const d = diff.value
  if (!d || !d.snap_type) return ''
  const ttl = d.snap_expiry_ms === null ? '∞' : formatTtl(Math.max(0, d.snap_expiry_ms - props.summary.created_ms))
  const n = d.change.snap_len ?? snapVal.value?.details.len ?? null
  return `${d.snap_type}${n !== null ? ` · ${fmt(n)} ${lenLabel(d.snap_type)}` : ''} · TTL ${ttl}`
})
const liveMeta = computed(() => {
  const d = diff.value
  if (!d || !d.live_type) return ''
  const ttl = liveVal.value ? formatTtl(liveTtl(liveVal.value.ttl_ms, liveAt.value, now.value)) : d.live_expiry_ms === null ? '∞' : formatTtl(Math.max(0, d.live_expiry_ms - now.value))
  const n = d.change.live_len ?? liveVal.value?.len ?? null
  return `${d.live_type}${n !== null ? ` · ${fmt(n)} ${lenLabel(d.live_type)}` : ''} · TTL ${ttl}`
})
const ttlDiffers = computed(() => !!diff.value?.change.ttl_differs || cat.value === 'ttl_differs')
const CHANGE_META = {
  added: { text: 'added live', color: 'var(--kh-env-dev)' },
  removed: { text: 'removed live', color: 'var(--kh-accent)' },
  changed: { text: 'changed', color: 'var(--kh-env-stg)' },
  ttl_changed: { text: 'field TTL', color: 'var(--kh-env-stg)' },
} as const
const sourceNote = computed(() => (!sourceTab.value && targetTab.value ? `The source connection ${props.summary.source_name} isn't open; comparing with ${targetTab.value.profile.name}.` : ''))

// Esc = ‹ Snapshots (when no input has focus)
function onKey(e: KeyboardEvent) {
  if (e.key !== 'Escape' || document.querySelector('.p-dialog-mask')) return
  const t = e.target as HTMLElement | null
  if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA')) return
  emit('back')
}
const root = ref<HTMLElement | null>(null)
onMounted(() => window.addEventListener('keydown', onKeyIfVisible))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeyIfVisible))
function onKeyIfVisible(e: KeyboardEvent) {
  if (root.value && root.value.offsetParent !== null) onKey(e)
}
const statusText = computed(() => {
  if (running.value && progress.value.phase === 'validating') return `Checking the snapshot file… ${checkedPct(progress.value)}`
  if (running.value) return progress.value.phase === 'scanning_live' ? `Scanning ${targetTab.value?.profile.name ?? 'the target'} for keys added since… ${fmt(progress.value.count)} found` : `Comparing… ${fmt(progress.value.count)} of ${fmt(progress.value.total)} keys`
  if (result.value) return `${fmt(result.value.compared)} compared in ${seconds(result.value.duration_ms)}`
  return ''
})
const cmeta = (c: CompareCategory) => COMPARE_META[c]
const noDiffs = computed(() => !!result.value && DIFF_CATEGORIES.every((c) => result.value!.counts[c] === 0))
</script>

<template>
  <div ref="root" class="flex h-full min-h-0 flex-col">
    <!-- Toolbar -->
    <div class="flex h-9 shrink-0 items-center gap-2 border-b kh-border px-2" style="background: var(--kh-toolbar)">
      <Button label="Snapshots" icon="pi pi-chevron-left" size="small" text @click="emit('back')" />
      <span class="font-semibold">Compare</span>
      <span class="kh-muted min-w-0 max-w-[16rem] truncate" :title="summary.name">{{ summary.name }}</span>
      <span class="kh-muted">with</span>
      <TargetPicker v-model="target" :locked="running" />
      <Button v-if="running" label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
      <Button v-else :label="result ? 'Compare again' : 'Compare'" size="small" :disabled="!target" @click="runCompare" />
      <span v-if="sourceNote" class="kh-muted min-w-0 truncate text-[11px]" :title="sourceNote">{{ sourceNote }}</span>
      <span class="flex-1" />
      <span v-tooltip.bottom="restoreReason"><Button :label="`Restore these ${fmt(restoreN)}…`" icon="pi pi-replay" size="small" severity="secondary" :disabled="!result || running || restoreN === 0" @click="restoreThese" /></span>
    </div>
    <!-- Category bar -->
    <div class="flex h-8 shrink-0 items-center gap-1 overflow-hidden border-b kh-border px-2" style="background: var(--kh-sidebar)">
      <button
        v-for="c in COMPARE_ORDER"
        :key="c"
        type="button"
        class="flex h-6 shrink-0 items-center gap-1 rounded border px-2 text-[11px]"
        :class="[pressed.has(c) ? '' : 'kh-muted kh-border', c === 'only_live' && onlyLiveDisabled ? 'opacity-50' : '']"
        :style="pressed.has(c) ? { borderColor: COMPARE_META[c].color, color: COMPARE_META[c].color, background: 'var(--kh-sel-bg)' } : undefined"
        :aria-pressed="pressed.has(c)"
        :disabled="c === 'only_live' && onlyLiveDisabled"
        :title="c === 'only_live' && onlyLiveDisabled ? 'Only for pattern or whole-database snapshots (needs a scan of the same scope live)' : c === 'only_live' && result && !result.only_live_available ? (result.only_live_reason ?? COMPARE_META[c].title) : COMPARE_META[c].title"
        :data-kh-compare-cat="c"
        @click="toggle(c)"
      >
        <i class="pi text-[10px]" :class="COMPARE_META[c].icon" />{{ COMPARE_META[c].chip }}
        <span class="tabular-nums font-semibold">{{ result ? fmt(result.counts[c]) : '–' }}{{ c === 'only_live' && result?.only_live_truncated ? '+' : '' }}</span>
      </button>
      <span class="flex-1" />
      <span v-if="result?.stopped" class="shrink-0 rounded border px-1 text-[9.5px] font-bold" style="border-color: var(--kh-muted); color: var(--kh-muted)">STOPPED</span>
      <i v-if="running" class="pi pi-spin pi-spinner text-[10px]" />
      <span class="kh-muted min-w-0 shrink truncate text-[11px] tabular-nums">{{ statusText }}</span>
    </div>
    <div v-if="result?.stopped" class="shrink-0 border-b kh-border px-2 py-0.5 text-[11px] text-amber-600"><b>Stopped — compared {{ fmt(result.compared) }} of {{ fmt(result.total) }} keys.</b> Counts cover the compared keys only.</div>
    <div v-if="result && result.failed > 0" class="shrink-0 border-b kh-border px-2 py-0.5 text-[11px] text-amber-600">{{ fmt(result.failed) }} keys could not be read on the target (for example NOPERM); they are in no category.</div>
    <div v-if="error" class="shrink-0 p-2"><ErrorBox :error="error" /></div>
    <div v-if="noDiffs && !running" class="shrink-0 border-b kh-border px-2 py-1 text-[11.5px]"><i class="pi pi-check-circle mr-1 text-[10px]" style="color: var(--kh-env-dev)" /><b>Identical</b>: no differences in {{ fmt(result?.compared ?? 0) }} keys.</div>

    <div class="min-h-0 flex-1">
      <SplitPane :initial="440" :min="320" storage-key="compare">
        <template #first>
          <div class="flex h-full flex-col border-r kh-border" style="background: var(--kh-sidebar)">
            <div class="flex items-center gap-1 border-b kh-border p-1.5">
              <span class="relative min-w-0 flex-1">
                <i class="pi pi-search kh-muted absolute top-1/2 left-2 -translate-y-1/2 text-[10px]" />
                <InputText v-model="search" size="small" class="kh-mono w-full pl-6" placeholder="Search keys (text or glob)" aria-label="Search compared keys" spellcheck="false" />
              </span>
              <Select v-model="typeFilter" :options="typeOptions" option-label="label" option-value="value" size="small" class="w-28 shrink-0" aria-label="Type filter" />
            </div>
            <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
              <span class="w-16 shrink-0">Diff</span><span class="w-12 shrink-0">Type</span><span class="min-w-0 flex-1">Key</span><span class="w-28 shrink-0 text-right">Change</span>
            </div>
            <div class="min-h-0 flex-1">
              <div v-if="!result && !running" class="kh-muted p-6 text-center">Choose a connection and database, then Compare.</div>
              <div v-else-if="running && !result" class="kh-muted flex items-center justify-center gap-2 p-6"><i class="pi pi-spin pi-spinner" />{{ statusText }}</div>
              <div v-else-if="!pressed.size" class="kh-muted p-6 text-center">Select a category above.</div>
              <VirtualScroller
                v-else-if="rows.length"
                ref="scroller"
                :items="rows"
                :item-size="22"
                class="h-full outline-none"
                scroll-height="100%"
                tabindex="0"
                :pt="{ content: { style: 'width: 100%' } }"
                @scroll-index-change="onRange"
                @keydown="onListKey"
              >
                <template #item="{ item, options }">
                  <div v-if="!item" class="kh-row w-full"><span class="h-1.5 w-1/2 animate-pulse rounded-full" style="background: var(--kh-bar-track)" /></div>
                  <div
                    v-else
                    class="kh-row w-full overflow-hidden"
                    :class="{ 'kh-selected': item.key.b64 === selected?.key.b64 }"
                    :style="{ background: item.key.b64 === selected?.key.b64 ? undefined : options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
                    @click="selected = item"
                  >
                    <span class="w-16 shrink-0 truncate text-[9.5px] font-bold uppercase" :style="{ color: cmeta(item.category).color }">{{ cmeta(item.category).row }}</span>
                    <span class="w-12 shrink-0 truncate text-[10px] font-semibold uppercase" :style="{ color: typeColor(item.snap_type ?? item.live_type) }" :title="item.snap_type ?? item.live_type ?? ''">{{ item.snap_type ?? item.live_type }}</span>
                    <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(item.key)">{{ displayBytes(item.key) }}</span>
                    <span class="kh-muted w-28 shrink-0 truncate text-right text-[10.5px]" :title="changeText(item, now)">{{ changeText(item, now) }}</span>
                  </div>
                </template>
              </VirtualScroller>
              <div v-else-if="noDiffs" class="p-6 text-center"><i class="pi pi-check-circle mr-1" style="color: var(--kh-env-dev)" /><b>Identical</b>: no differences in {{ fmt(result?.compared ?? 0) }} keys.</div>
              <div v-else class="kh-muted p-6 text-center">No keys in the selected categories.</div>
            </div>
            <div class="flex h-[24px] shrink-0 items-center border-t kh-border px-2 text-[11px]" style="background: var(--kh-toolbar)"><span class="kh-muted">{{ fmt(matching) }} keys shown</span></div>
          </div>
        </template>
        <template #second>
          <div class="kh-panel flex h-full min-h-0 flex-col">
            <div v-if="!selected" class="kh-muted flex h-full items-center justify-center">Select a key to see what changed.</div>
            <template v-else>
              <div class="flex shrink-0 items-center gap-2 border-b kh-border px-2 py-1.5" style="background: var(--kh-toolbar)">
                <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(selected.key)">{{ displayBytes(selected.key) }}</span>
                <span v-if="snapType" class="shrink-0 rounded px-1.5 text-[10px] font-bold uppercase text-white" :style="{ background: typeColor(snapType) }">{{ snapType }}</span>
                <template v-if="liveType && liveType !== snapType"><i v-if="snapType" class="pi pi-arrow-right text-[9px]" /><span class="shrink-0 rounded px-1.5 text-[10px] font-bold uppercase text-white" :style="{ background: typeColor(liveType) }">{{ liveType }}</span></template>
                <span v-if="cat" class="shrink-0 text-[10.5px] font-semibold" :style="{ color: COMPARE_META[cat].color }">{{ COMPARE_META[cat].chip.toLowerCase() }}</span>
              </div>
              <ErrorBox v-if="diffError" :error="diffError" class="m-2" />
              <div class="grid shrink-0 grid-cols-2 border-b kh-border text-[11px]">
                <div class="px-2 py-1">
                  <div class="kh-section">Snapshot · {{ shortDateTime(summary.created_ms) }}</div>
                  <div :class="ttlDiffers || cat === 'type_differs' ? 'text-amber-600' : 'kh-muted'">{{ cat === 'only_live' ? 'Not in the snapshot' : snapMeta }}</div>
                </div>
                <div class="border-l kh-border px-2 py-1">
                  <div class="kh-section flex items-center gap-1">Live · {{ targetTab?.profile.name }} · db {{ target?.db }} · {{ liveAt ? timeOfDay(liveAt) : '' }}
                    <button type="button" class="kh-muted ml-auto hover:text-[var(--kh-text)]" aria-label="Read live value again" title="Read live value again" @click="loadDiff(true)"><i class="pi pi-refresh text-[10px]" /></button>
                  </div>
                  <div :class="ttlDiffers || cat === 'type_differs' ? 'text-amber-600' : 'kh-muted'">{{ cat === 'only_in_snapshot' ? 'Missing live' : liveMeta }}</div>
                </div>
              </div>
              <div v-if="!diff && !diffError" class="kh-muted flex items-center gap-2 p-4"><i class="pi pi-spin pi-spinner" />Reading both sides…</div>
              <div v-else-if="diff" class="min-h-0 flex-1 overflow-y-auto text-[12px]">
                <!-- DUMP -->
                <p v-if="diff.change.serialized && cat === 'value_differs'" class="p-2">Compared by serialized form: the DUMP payloads differ ({{ formatBytes(diff.change.snap_len) }} vs {{ formatBytes(diff.change.live_len) }}). Values of module types are not shown.</p>
                <!-- Strings (and any category where both sides are strings) -->
                <template v-else-if="snapString || liveString">
                  <div class="flex items-center gap-1 px-2 pt-1 text-[10px] uppercase">
                    <span v-if="diff.change.first_diff_index !== null && cat === 'value_differs'" class="kh-muted normal-case text-[11px]">Differs from byte {{ fmt(diff.change.first_diff_index) }}</span>
                    <span class="flex-1" />
                    <button v-for="v in views" :key="v" type="button" class="rounded px-1.5 py-px" :class="v === view ? 'bg-[var(--kh-accent)] text-white' : 'kh-muted hover:underline'" @click="view = v">{{ v }}</button>
                  </div>
                  <div class="grid grid-cols-2">
                    <div class="kh-mono kh-selectable min-w-0 p-2 break-all whitespace-pre-wrap">
                      <template v-if="snapString">{{ snapString.len === 0 ? '(empty string)' : (bytesText(snapString.b64) ?? 'not valid UTF-8 — choose another view') }}</template>
                      <span v-else-if="cat === 'only_live'" class="kh-muted font-sans"><b>Not in the snapshot</b>: added since.</span>
                      <span v-else class="kh-muted font-sans">{{ snapType }} value</span>
                    </div>
                    <div class="kh-mono kh-selectable min-w-0 border-l kh-border p-2 break-all whitespace-pre-wrap">
                      <template v-if="liveString">{{ liveString.len === 0 ? '(empty string)' : (bytesText(liveString.b64) ?? 'not valid UTF-8 — choose another view') }}</template>
                      <span v-else-if="cat === 'only_in_snapshot'" class="kh-muted font-sans"><b>Missing live</b>: deleted since the snapshot.</span>
                      <KeyValuePreview v-else-if="liveVal" :details="liveVal" :view="view" class="font-sans" />
                    </div>
                  </div>
                </template>
                <!-- Element differences (hash / set / zset) -->
                <template v-else-if="cat === 'value_differs' && diff.elements.length && snapType !== 'list' && snapType !== 'stream'">
                  <div class="kh-section px-2 pt-2">Element differences ({{ fmt(diff.elements.length) }}{{ diff.elements_truncated ? '+' : '' }})</div>
                  <div class="flex h-[22px] items-center gap-2 px-2 text-[11px] font-semibold kh-muted">
                    <span class="w-56 shrink-0">{{ snapType === 'hash' ? 'Field' : 'Member' }}</span><span class="w-20 shrink-0">Change</span><span class="min-w-0 flex-1">Snapshot</span><span class="min-w-0 flex-1">Live</span>
                  </div>
                  <div v-for="(el, i) in diff.elements" :key="i" class="kh-row">
                    <span class="kh-mono w-56 shrink-0 truncate" :title="displayBytes(el.name)">{{ displayBytes(el.name) }}</span>
                    <span class="w-20 shrink-0 truncate text-[10.5px]" :style="{ color: CHANGE_META[el.change].color }">{{ CHANGE_META[el.change].text }}</span>
                    <span class="kh-mono min-w-0 flex-1 truncate" :title="el.snapshot ? displayBytes(el.snapshot) : ''">{{ el.snapshot ? displayBytes(el.snapshot) : '—' }}</span>
                    <span class="kh-mono min-w-0 flex-1 truncate" :title="el.live ? displayBytes(el.live) : ''">{{ el.live ? displayBytes(el.live) : '—' }}</span>
                  </div>
                  <p v-if="diff.elements_truncated" class="kh-muted px-2 py-1 text-[11px]">The first 100 differences are listed.</p>
                </template>
                <!-- List window -->
                <template v-else-if="cat === 'value_differs' && diff.list_window">
                  <p class="px-2 pt-2">First difference at index {{ fmt(diff.list_window.start) }}.</p>
                  <div class="flex h-[22px] items-center gap-2 px-2 text-[11px] font-semibold kh-muted"><span class="w-14 shrink-0 text-right">#</span><span class="min-w-0 flex-1">Snapshot</span><span class="min-w-0 flex-1">Live</span></div>
                  <div v-for="i in Math.max(diff.list_window.snapshot.length, diff.list_window.live.length)" :key="i" class="kh-row">
                    <span class="kh-muted w-14 shrink-0 text-right tabular-nums">{{ diff.list_window.start + i - 1 }}</span>
                    <template v-for="side in [diff.list_window.snapshot[i - 1], diff.list_window.live[i - 1]]" :key="String(side?.b64)">
                      <span class="kh-mono min-w-0 flex-1 truncate" :class="diff.list_window.snapshot[i - 1]?.b64 !== diff.list_window.live[i - 1]?.b64 ? 'text-amber-600' : ''">{{ side ? displayBytes(side) : '—' }}</span>
                    </template>
                  </div>
                </template>
                <!-- Stream -->
                <template v-else-if="diff.stream">
                  <p class="p-2">Entries: {{ fmt(diff.stream.snap_entries) }} in the snapshot, {{ fmt(diff.stream.live_entries) }} live · {{ fmt(diff.change.added) }} added · {{ fmt(diff.change.removed) }} removed.</p>
                  <div class="flex h-[22px] items-center gap-2 px-2 text-[11px] font-semibold kh-muted"><span class="min-w-0 flex-1">Group</span><span class="w-44 shrink-0">Snapshot</span><span class="w-44 shrink-0">Live</span></div>
                  <div v-for="g in diff.stream.snapshot.groups" :key="g.name.b64" class="kh-row">
                    <span class="kh-mono min-w-0 flex-1 truncate">{{ displayBytes(g.name) }}</span>
                    <span class="kh-mono w-44 shrink-0 truncate text-[10.5px]">{{ g.last_delivered }} · {{ fmt(g.pending) }} pending · {{ fmt(g.consumers) }} c.</span>
                    <span class="kh-mono w-44 shrink-0 truncate text-[10.5px]">{{ diff.stream.live.groups.find((x) => x.name.b64 === g.name.b64) ? `${diff.stream.live.groups.find((x) => x.name.b64 === g.name.b64)!.last_delivered} · ${fmt(diff.stream.live.groups.find((x) => x.name.b64 === g.name.b64)!.pending)} pending` : '—' }}</span>
                  </div>
                </template>
                <!-- Both values side by side (identical, type/TTL differs, snap only, live only) -->
                <div v-else class="grid min-h-full grid-cols-2">
                  <div class="min-w-0">
                    <p v-if="cat === 'only_live'" class="kh-muted p-2"><b>Not in the snapshot</b>: added since.</p>
                    <KeyValuePreview v-else-if="snapVal" :details="snapVal.details" :view="view" />
                  </div>
                  <div class="min-w-0 border-l kh-border">
                    <p v-if="cat === 'only_in_snapshot'" class="kh-muted p-2"><b>Missing live</b>: deleted since the snapshot.</p>
                    <KeyValuePreview v-else-if="liveVal" :details="liveVal" :view="view" />
                  </div>
                </div>
                <p v-if="cat === 'identical'" class="kh-muted px-2 py-1">Identical.</p>
              </div>
            </template>
          </div>
        </template>
      </SplitPane>
    </div>
  </div>
</template>
