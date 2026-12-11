<script setup lang="ts">
// One headline number with its recent history as a sparkline. Hovering the
// line shows the reading at that moment.
import { computed, ref } from 'vue'
import { sparkPaths } from '@/lib/monitor'

const props = defineProps<{
  label: string
  /** Current value, already formatted; `null` = the store doesn't report it. */
  value: string | null
  unit?: string
  values: (number | null)[]
  times: number[]
  format: (n: number) => string
}>()

const W = 200
const H = 36
const paths = computed(() => sparkPaths(props.values, W, H))
const hover = ref<number | null>(null)
function onMove(e: MouseEvent) {
  const box = (e.currentTarget as HTMLElement).getBoundingClientRect()
  const n = props.values.length
  if (n < 2 || box.width <= 0) return
  hover.value = Math.min(n - 1, Math.max(0, Math.round(((e.clientX - box.left) / box.width) * (n - 1))))
}
const hovered = computed(() => {
  const i = hover.value
  if (i == null || i >= props.values.length) return null
  const v = props.values[i]
  return { left: `${(i / Math.max(1, props.values.length - 1)) * 100}%`, text: v == null ? 'no reading' : props.format(v), at: new Date(props.times[i] ?? 0).toLocaleTimeString() }
})
</script>

<template>
  <div class="kh-panel flex min-w-0 flex-col gap-1 rounded-md border kh-border p-2.5">
    <span class="kh-section">{{ label }}</span>
    <div class="flex items-baseline gap-1">
      <span class="text-[20px] font-semibold leading-none tabular-nums" :class="{ 'kh-muted': value === null }">{{ value ?? '—' }}</span>
      <span v-if="unit && value !== null" class="kh-muted text-[11px]">{{ unit }}</span>
    </div>
    <div class="relative h-9" @mousemove="onMove" @mouseleave="hover = null">
      <svg v-if="paths.line" :viewBox="`0 0 ${W} ${H}`" preserveAspectRatio="none" class="h-full w-full" role="img" :aria-label="`${label} over time`">
        <path :d="paths.area" fill="var(--kh-accent)" opacity="0.12" />
        <path :d="paths.line" fill="none" stroke="var(--kh-accent)" stroke-width="2" stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke" />
      </svg>
      <span v-else class="kh-muted absolute inset-0 flex items-end text-[10.5px]">{{ value === null ? 'not reported by this server' : 'collecting…' }}</span>
      <template v-if="hovered && paths.line">
        <span class="pointer-events-none absolute inset-y-0 w-px" :style="{ left: hovered.left, background: 'var(--kh-muted)' }" />
        <span
          class="kh-panel pointer-events-none absolute -top-5 z-10 whitespace-nowrap rounded border kh-border px-1.5 py-0.5 text-[10.5px] shadow"
          :style="{ left: hovered.left, transform: `translateX(${hover! > values.length / 2 ? '-100%' : '0'})` }"
        >
          <b class="tabular-nums">{{ hovered.text }}</b> <span class="kh-muted">{{ hovered.at }}</span>
        </span>
      </template>
    </div>
    <div class="kh-muted min-h-[14px] truncate text-[10.5px]"><slot /></div>
  </div>
</template>
