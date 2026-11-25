<script setup lang="ts">
// Key list: SCAN-based (never KEYS *), bounded pages, honest status.
// SCAN is not a snapshot: duplicates are removed, results are not globally sorted.
import { computed, onMounted, ref, watch } from 'vue'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import Button from 'primevue/button'
import VirtualScroller from 'primevue/virtualscroller'
import type { KeyEntry } from '@/lib/bindings/KeyEntry'
import type { EngineError } from '@/lib/bindings/EngineError'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { argText, displayBytes, formatTtl, KEY_TYPES, toPattern, typeColor } from '@/lib/keys'
import type { OpenTab } from '@/stores/connections'

const props = defineProps<{ tab: OpenTab; selected: string | null }>()
const emit = defineEmits<{ select: [KeyEntry]; add: []; delete: [KeyEntry] }>()

const PAGE_TARGET = 500
const keys = ref<KeyEntry[]>([])
const seen = new Set<string>()
const cursor = ref('0')
const complete = ref(false)
const scanning = ref(false)
const stopRequested = ref(false)
const error = ref<EngineError | null>(null)
const search = ref('')
const typeFilter = ref<string>('all')
let generation = 0

const typeOptions = [{ label: 'All types', value: 'all' }, ...KEY_TYPES.map((t) => ({ label: t, value: t }))]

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
      for (const k of page.keys) {
        if (!seen.has(k.key.b64)) {
          seen.add(k.key.b64)
          keys.value.push(k)
        }
      }
      cursor.value = page.cursor
      complete.value = page.complete
    }
  } catch (e) {
    if (gen === generation) error.value = e as EngineError
  } finally {
    if (gen === generation) scanning.value = false
  }
}

function restart() {
  generation++
  keys.value = []
  seen.clear()
  cursor.value = '0'
  complete.value = false
  scanning.value = false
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
    const i = keys.value.findIndex((k) => k.key.b64 === entry.key.b64)
    if (i >= 0) keys.value[i] = entry
    else {
      keys.value.unshift(entry)
      seen.add(entry.key.b64)
    }
  }
}
defineExpose({ restart, patch })

const rows = computed(() => keys.value.map((k) => ({ k, name: displayBytes(k.key) })))
const selectedEntry = computed(() => keys.value.find((k) => k.key.b64 === props.selected) ?? null)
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
        <Button icon="pi pi-refresh" text size="small" aria-label="Rescan" v-tooltip.bottom="'Rescan'" @click="restart" />
      </div>
    </div>
    <div class="flex h-[22px] items-center gap-2 border-b kh-border px-2 font-semibold kh-muted text-[11px]" style="background: var(--kh-toolbar)">
      <span class="w-12">Type</span>
      <span class="flex-1">Key</span>
      <span class="w-14 text-right">TTL</span>
    </div>
    <div class="min-h-0 flex-1">
      <VirtualScroller v-if="rows.length" :items="rows" :item-size="22" class="h-full" scroll-height="100%">
        <template #item="{ item, options }">
          <div
            class="kh-row"
            :class="[{ 'kh-selected': item.k.key.b64 === selected }, options.odd ? '' : '']"
            :style="{ background: item.k.key.b64 === selected ? undefined : options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
            role="option"
            :aria-selected="item.k.key.b64 === selected"
            @click="emit('select', item.k)"
          >
            <span class="w-12 shrink-0 text-[10px] font-semibold uppercase" :style="{ color: typeColor(item.k.key_type) }">{{ item.k.key_type ?? 'gone' }}</span>
            <span class="kh-mono min-w-0 flex-1 truncate" :title="item.name">{{ item.name }}</span>
            <span class="kh-muted w-14 shrink-0 text-right text-[10.5px]">{{ formatTtl(item.k.ttl_ms) }}</span>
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
        {{ keys.length.toLocaleString() }} key{{ keys.length === 1 ? '' : 's' }}
        · {{ complete ? 'scan complete' : scanning ? 'scanning…' : 'more available' }}
      </span>
      <span class="flex-1" />
      <button v-if="scanning" type="button" class="underline" @click="stopRequested = true">Stop</button>
      <template v-else-if="!complete">
        <button type="button" class="underline" @click="scan(PAGE_TARGET)">Load more</button>
        <button type="button" class="underline" @click="scan(Number.MAX_SAFE_INTEGER)">Load all</button>
      </template>
    </div>
  </div>
</template>
