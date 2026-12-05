<script setup lang="ts">
// Virtualised key viewer of one snapshot: pages of 500 rows from
// the snapshot index, matched in the engine (text = contains, glob = glob).
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import SelectButton from 'primevue/selectbutton'
import VirtualScroller from 'primevue/virtualscroller'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { SnapshotHeader } from '@/lib/bindings/SnapshotHeader'
import type { SnapshotKeyRow } from '@/lib/bindings/SnapshotKeyRow'
import { ipc } from '@/lib/ipc'
import { displayBytes, formatBytes, KEY_TYPES } from '@/lib/keys'
import { fmt, SKIP_META, skippedTotal, skipText, ttlCell, typeLabel } from '@/lib/snapshots'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ snapshotId: string; header: SnapshotHeader; selected: string | null }>()
const emit = defineEmits<{ select: [SnapshotKeyRow | null] }>()

const PAGE = 500
const search = ref('')
const query = ref('')
const typeFilter = ref<string>('all')
const view = ref<'captured' | 'skipped'>('captured')
const rows = shallowRef<(SnapshotKeyRow | null)[]>([])
const total = ref(0)
const matching = ref(0)
const loading = ref(false)
const pageLoading = ref(0)
const error = ref<EngineError | null>(null)
let gen = 0
const loaded = new Set<number>()

const skipped = computed(() => skippedTotal(props.header))
const viewOptions = computed(() => [
  { value: 'captured', label: `Captured ${fmt(props.header.completeness.captured)}` },
  { value: 'skipped', label: `Skipped ${fmt(skipped.value)}` },
])
const typeOptions = [{ label: 'All types', value: 'all' }, ...KEY_TYPES.map((t) => ({ label: t, value: t })), { label: 'module', value: 'module' }]

async function fetchPage(p: number, g: number) {
  if (loaded.has(p)) return
  loaded.add(p)
  pageLoading.value++
  try {
    const r = await ipc.snapshotKeys({
      snapshot_id: props.snapshotId,
      search: query.value || null,
      type_filter: view.value === 'skipped' || typeFilter.value === 'all' ? null : typeFilter.value,
      skipped: view.value === 'skipped',
      offset: p * PAGE,
      limit: PAGE,
    })
    if (g !== gen) return
    total.value = r.total
    if (r.matching !== matching.value || rows.value.length !== r.matching) {
      matching.value = r.matching
      const next = new Array<SnapshotKeyRow | null>(r.matching).fill(null)
      for (let i = 0; i < Math.min(rows.value.length, next.length); i++) next[i] = rows.value[i] ?? null
      rows.value = next
    }
    const next = rows.value.slice()
    r.rows.forEach((row, i) => (next[p * PAGE + i] = row))
    rows.value = next
  } catch (e) {
    if (g === gen) error.value = e as EngineError
    loaded.delete(p)
  } finally {
    pageLoading.value--
  }
}
async function restart() {
  const g = ++gen
  loaded.clear()
  rows.value = []
  matching.value = 0
  error.value = null
  loading.value = true
  await fetchPage(0, g)
  if (g === gen) loading.value = false
}
let timer: ReturnType<typeof setTimeout> | undefined
watch(search, (s) => {
  clearTimeout(timer)
  timer = setTimeout(() => {
    query.value = s.trim()
    restart()
  }, 300)
})
onBeforeUnmount(() => clearTimeout(timer))
watch([typeFilter, view], restart)
watch(
  () => props.snapshotId,
  () => {
    search.value = ''
    query.value = ''
    view.value = 'captured'
    restart()
  },
  { immediate: true },
)
function onRange(e: { first: number; last: number }) {
  for (let p = Math.floor(e.first / PAGE); p <= Math.floor(Math.max(e.first, e.last - 1) / PAGE); p++) fetchPage(p, gen)
}

const now = Date.now()
const selIndex = computed(() => rows.value.findIndex((r) => r?.key.b64 === props.selected))
const scroller = ref<InstanceType<typeof VirtualScroller> | null>(null)
function move(i: number) {
  const n = rows.value.length
  if (!n) return
  const to = Math.max(0, Math.min(n - 1, i))
  const r = rows.value[to]
  if (r) emit('select', r)
  nextTick(() => (scroller.value as unknown as { scrollInView?: (i: number, to: string) => void } | null)?.scrollInView?.(to, 'to-start'))
}
function onKey(e: KeyboardEvent) {
  if (e.key === 'ArrowDown') move(selIndex.value + 1)
  else if (e.key === 'ArrowUp') move(selIndex.value - 1)
  else return
  e.preventDefault()
}
const searchBox = ref<InstanceType<typeof InputText> | null>(null)
function focusSearch() {
  ;(searchBox.value as unknown as { $el?: HTMLInputElement } | null)?.$el?.focus()
}
function showSkipped() {
  view.value = 'skipped'
}
defineExpose({ focusSearch, showSkipped })

const skipColor = (r: SnapshotKeyRow) => (r.skipped_reason ? SKIP_META[r.skipped_reason].color : undefined)
const flagIcons = (r: SnapshotKeyRow) =>
  [
    r.flags.read_in_pages && { icon: 'pi-clone', title: 'Read in pages', amber: false },
    r.flags.changed_while_reading && { icon: 'pi-sync', title: 'Changed while being read', amber: true },
    r.flags.field_ttls && { icon: 'pi-stopwatch', title: 'Has hash-field TTLs', amber: false },
    r.record === 'dump' && { icon: 'pi-box', title: 'Captured as DUMP (module type)', amber: false },
  ].filter(Boolean) as { icon: string; title: string; amber: boolean }[]
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="flex items-center gap-1 border-b kh-border p-1.5">
      <span class="relative min-w-0 flex-1">
        <i class="pi pi-search kh-muted absolute top-1/2 left-2 -translate-y-1/2 text-[10px]" />
        <InputText ref="searchBox" v-model="search" size="small" class="kh-mono w-full pl-6" placeholder="Search keys (text or glob: user:*)" aria-label="Search keys in the snapshot" spellcheck="false" @keydown.down.prevent="move(selIndex + 1)" />
      </span>
      <Select v-if="view === 'captured'" v-model="typeFilter" :options="typeOptions" option-label="label" option-value="value" size="small" class="w-28 shrink-0" aria-label="Type filter" />
      <SelectButton v-if="skipped > 0" v-model="view" :options="viewOptions" option-label="label" option-value="value" :allow-empty="false" size="small" class="shrink-0" />
    </div>
    <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
      <template v-if="view === 'captured'">
        <span class="w-12 shrink-0">Type</span>
        <span class="min-w-0 flex-1">Key</span>
        <span class="w-14 shrink-0 text-right">TTL</span>
        <span class="w-14 shrink-0 text-right">Size</span>
        <span class="w-10 shrink-0" />
      </template>
      <template v-else>
        <span class="w-32 shrink-0">Reason</span>
        <span class="min-w-0 flex-1">Key</span>
      </template>
    </div>
    <div class="min-h-0 flex-1">
      <div v-if="error" class="p-2"><ErrorBox :error="error" /></div>
      <div v-else-if="loading && !rows.length" class="kh-muted flex items-center justify-center gap-2 p-6"><i class="pi pi-spin pi-spinner" />Loading keys…</div>
      <VirtualScroller
        v-else-if="rows.length"
        ref="scroller"
        :items="rows"
        :item-size="22"
        class="h-full outline-none"
        scroll-height="100%"
        tabindex="0"
        role="listbox"
        aria-label="Snapshot keys"
        :pt="{ content: { style: 'width: 100%' } }"
        @scroll-index-change="onRange"
        @keydown="onKey"
      >
        <template #item="{ item, options }">
          <div v-if="!item" class="kh-row w-full"><span class="h-1.5 w-1/2 animate-pulse rounded-full" style="background: var(--kh-bar-track)" /></div>
          <div
            v-else-if="view === 'captured'"
            class="kh-row w-full overflow-hidden"
            :class="{ 'kh-selected': item.key.b64 === selected }"
            :style="{ background: item.key.b64 === selected ? undefined : options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
            role="option"
            :aria-selected="item.key.b64 === selected"
            @click="emit('select', item)"
          >
            <span class="w-12 shrink-0 truncate text-[10px] font-semibold uppercase" :style="{ color: typeLabel(item).color }" :title="typeLabel(item).title">{{ typeLabel(item).text }}</span>
            <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(item.key)">{{ displayBytes(item.key) }}</span>
            <span class="w-14 shrink-0 truncate text-right text-[10.5px] tabular-nums" :class="ttlCell(item, now).expired ? 'text-amber-600' : 'kh-muted'" :title="ttlCell(item, now).title">{{ ttlCell(item, now).text }}</span>
            <span class="kh-muted w-14 shrink-0 truncate text-right text-[10.5px] tabular-nums">{{ formatBytes(item.size_bytes) }}</span>
            <span class="flex w-10 shrink-0 justify-end gap-0.5 text-[9.5px]">
              <i v-for="f in flagIcons(item)" :key="f.icon" class="pi kh-muted" :class="[f.icon, f.amber ? '!text-amber-600' : '']" :title="f.title" />
            </span>
          </div>
          <div
            v-else
            class="kh-row w-full overflow-hidden"
            :class="{ 'kh-selected': item.key.b64 === selected }"
            :style="{ background: item.key.b64 === selected ? undefined : options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
            @click="emit('select', item)"
          >
            <span class="w-32 shrink-0 truncate text-[10.5px]" :style="{ color: skipColor(item) }" :title="skipText(item.skipped_reason, item.skipped_detail)">{{ skipText(item.skipped_reason, item.skipped_detail) }}</span>
            <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(item.key)">{{ displayBytes(item.key) }}</span>
          </div>
        </template>
      </VirtualScroller>
      <div v-else class="kh-muted p-6 text-center">{{ query || typeFilter !== 'all' ? 'No matching keys in this snapshot.' : view === 'skipped' ? 'No skipped keys.' : 'This snapshot holds no keys.' }}</div>
    </div>
    <div class="flex h-[24px] shrink-0 items-center gap-2 border-t kh-border px-2 text-[11px]" style="background: var(--kh-toolbar)">
      <i v-if="pageLoading > 0" class="pi pi-spin pi-spinner text-[10px]" />
      <span class="kh-muted">{{ fmt(total) }} keys · {{ fmt(matching) }} shown</span>
    </div>
  </div>
</template>
