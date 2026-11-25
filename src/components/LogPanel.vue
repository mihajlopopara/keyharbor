<script setup lang="ts">
// Activity log: every command KeyHarbor sent on this connection (secrets
// redacted by the backend). Polls only while visible.
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import ToggleButton from 'primevue/togglebutton'
import VirtualScroller from 'primevue/virtualscroller'
import { useToast } from 'primevue/usetoast'
import type { ActivityEntry } from '@/lib/bindings/ActivityEntry'
import { errorKindLabel, ipc } from '@/lib/ipc'
import type { OpenTab } from '@/stores/connections'

const props = defineProps<{ tab: OpenTab; active: boolean }>()
const toast = useToast()
const MAX = 5000
const entries = ref<ActivityEntry[]>([])
const filter = ref('')
const errorsOnly = ref(false)
const follow = ref(true)
const scroller = ref<InstanceType<typeof VirtualScroller> | null>(null)
let lastSeq = 0
let timer: ReturnType<typeof setInterval> | undefined

async function poll() {
  const fresh = await ipc.activitySince(props.tab.session.connection_id, lastSeq).catch(() => [])
  if (!fresh.length) return
  lastSeq = fresh[fresh.length - 1]!.seq
  entries.value.push(...fresh)
  if (entries.value.length > MAX) entries.value.splice(0, entries.value.length - MAX)
  if (follow.value) requestAnimationFrame(() => scroller.value?.scrollToIndex(rows.value.length - 1))
}

watch(
  () => props.active,
  (a) => {
    clearInterval(timer)
    if (a) {
      poll()
      timer = setInterval(poll, 1000)
    }
  },
  { immediate: true },
)
onBeforeUnmount(() => clearInterval(timer))

const rows = computed(() => {
  const f = filter.value.toLowerCase()
  return entries.value.filter((e) => (!errorsOnly.value || !e.ok) && (!f || e.command.toLowerCase().includes(f)))
})

function kindLabel(e: ActivityEntry) {
  return e.error_kind ? errorKindLabel[e.error_kind] : 'error'
}

function copy() {
  const text = rows.value
    .map((e) => `${new Date(e.at_ms).toISOString()}\tdb${e.db}\t${e.ok ? 'OK' : 'ERR ' + (e.error_kind ?? '')}\t${e.duration_ms.toFixed(2)}ms\t${e.command}${e.error ? '\t' + e.error : ''}`)
    .join('\n')
  navigator.clipboard.writeText(text)
  toast.add({ severity: 'info', summary: `Copied ${rows.value.length} log lines`, life: 2500 })
}
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="kh-toolbar flex h-8 shrink-0 items-center gap-1.5 border-b px-2">
      <InputText v-model="filter" size="small" class="kh-mono w-64" placeholder="Filter commands" aria-label="Filter log" />
      <ToggleButton v-model="errorsOnly" on-label="Errors only" off-label="All" size="small" class="text-[11px]" />
      <ToggleButton v-model="follow" on-label="Following" off-label="Follow" on-icon="pi pi-arrow-down" off-icon="pi pi-arrow-down" size="small" class="text-[11px]" />
      <Button icon="pi pi-copy" text size="small" aria-label="Copy log" v-tooltip.bottom="'Copy as text'" :disabled="!rows.length" @click="copy" />
      <Button icon="pi pi-eraser" text size="small" aria-label="Clear view" v-tooltip.bottom="'Clear view'" @click="entries = []" />
      <span class="flex-1" />
      <span class="kh-muted text-[11px]">{{ rows.length.toLocaleString() }} entries · commands sent by KeyHarbor on this connection · secrets redacted</span>
    </div>
    <div class="flex h-[22px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
      <span class="w-20">Time</span><span class="w-10">DB</span><span class="w-16 text-right">ms</span><span class="w-6" /><span class="flex-1">Command</span>
    </div>
    <div class="min-h-0 flex-1">
      <VirtualScroller v-if="rows.length" ref="scroller" :items="rows" :item-size="22" class="h-full" scroll-height="100%">
        <template #item="{ item, options }">
          <div class="kh-row" :style="{ background: options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }" :title="item.error ?? item.command">
            <span class="kh-mono kh-muted w-20 shrink-0 text-[10.5px]">{{ new Date(item.at_ms).toLocaleTimeString() }}</span>
            <span class="kh-muted w-10 shrink-0">{{ item.db }}</span>
            <span class="kh-mono w-16 shrink-0 text-right text-[10.5px]" :class="item.duration_ms > 100 ? 'text-amber-600' : 'kh-muted'">{{ item.duration_ms.toFixed(1) }}</span>
            <i class="pi w-6 shrink-0 text-[10px]" :class="item.ok ? 'pi-check text-emerald-500' : 'pi-times text-red-500'" />
            <span class="kh-mono min-w-0 flex-1 truncate">
              {{ item.command }}<span v-if="item.count > 1" class="kh-muted"> ({{ item.count }} commands)</span>
              <span v-if="!item.ok" style="color: var(--kh-danger)"> — {{ kindLabel(item) }}: {{ item.error }}</span>
            </span>
          </div>
        </template>
      </VirtualScroller>
      <p v-else class="kh-muted p-6 text-center">No activity yet.</p>
    </div>
  </div>
</template>
