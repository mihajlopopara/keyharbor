<script setup lang="ts">
// The shared "Saving undo copy" body and the "Undo won't be available" box.
import { computed } from 'vue'
import Checkbox from 'primevue/checkbox'
import type { UndoUnavailable } from '@/lib/bindings/UndoUnavailable'
import { formatBytes } from '@/lib/keys'
import { fmt, undoUnavailableText } from '@/lib/snapshots'

const props = defineProps<{ progress: { count: number; total: number; bytes: number; bytesTotal: number }; unavailable: UndoUnavailable | null; stopText: string; byBytes?: boolean }>()
const accepted = defineModel<boolean>('accepted', { default: false })
const pct = computed(() => {
  const p = props.progress
  if (props.byBytes) return p.bytesTotal ? Math.min(100, (p.bytes / p.bytesTotal) * 100) : 0
  return p.total ? Math.min(100, (p.count / p.total) * 100) : 0
})
</script>

<template>
  <div v-if="unavailable" class="flex flex-col gap-1 rounded border px-2 py-1.5" style="border-color: var(--kh-env-stg); background: color-mix(in srgb, var(--kh-env-stg) 8%, transparent)" role="alert">
    <span><i class="pi pi-exclamation-triangle mr-1 text-[10px] text-amber-600" /><b>Undo won't be available:</b> {{ undoUnavailableText(unavailable) }}.</span>
    <label class="flex items-center gap-2"><Checkbox v-model="accepted" binary size="small" input-id="undo-accept" /><b>Continue without undo</b></label>
  </div>
  <div v-else class="flex flex-col gap-1.5">
    <div class="h-2 overflow-hidden rounded-full" style="background: var(--kh-bar-track)">
      <div class="h-full rounded-full transition-[width]" :style="{ width: `${pct}%`, background: 'var(--kh-accent)' }" />
    </div>
    <span v-if="byBytes"><b>Saving undo copy…</b> {{ formatBytes(progress.bytes) }}{{ progress.bytesTotal ? ` of ${formatBytes(progress.bytesTotal)}` : '' }}</span>
    <span v-else><b>Saving undo copy…</b> {{ fmt(progress.count) }} of {{ fmt(progress.total) }} keys</span>
    <span class="kh-muted text-[11px]">{{ stopText }}</span>
  </div>
</template>
