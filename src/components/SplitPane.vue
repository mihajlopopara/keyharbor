<script setup lang="ts">
// Two panes with a draggable divider. Size is remembered per `storageKey`
// (UI setting only). Double-click the divider to reset.
import { onMounted, ref } from 'vue'
import { ipc } from '@/lib/ipc'

const props = withDefaults(
  defineProps<{ direction?: 'horizontal' | 'vertical'; initial: number; min?: number; max?: number; storageKey?: string }>(),
  { direction: 'horizontal', min: 120, max: 2000, storageKey: '' },
)
const size = ref(props.initial)
const root = ref<HTMLDivElement | null>(null)
const dragging = ref(false)
const horizontal = props.direction === 'horizontal'

onMounted(async () => {
  if (!props.storageKey) return
  const v = await ipc.settingsGet(`ui.split.${props.storageKey}`).catch(() => null)
  if (typeof v === 'number') size.value = clamp(v)
})

function clamp(v: number) {
  const box = root.value?.getBoundingClientRect()
  const total = box ? (horizontal ? box.width : box.height) : Infinity
  return Math.max(props.min, Math.min(v, props.max, total - props.min))
}

function start(e: PointerEvent) {
  const box = root.value!.getBoundingClientRect()
  dragging.value = true
  ;(e.target as HTMLElement).setPointerCapture(e.pointerId)
  const move = (ev: PointerEvent) => {
    size.value = clamp(horizontal ? ev.clientX - box.left : ev.clientY - box.top)
  }
  const up = () => {
    dragging.value = false
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', up)
    if (props.storageKey) ipc.settingsSet(`ui.split.${props.storageKey}`, Math.round(size.value)).catch(() => undefined)
  }
  window.addEventListener('pointermove', move)
  window.addEventListener('pointerup', up)
}

function onKey(e: KeyboardEvent) {
  const step = e.shiftKey ? 40 : 10
  const dec = horizontal ? 'ArrowLeft' : 'ArrowUp'
  const inc = horizontal ? 'ArrowRight' : 'ArrowDown'
  if (e.key === dec) size.value = clamp(size.value - step)
  else if (e.key === inc) size.value = clamp(size.value + step)
  else return
  e.preventDefault()
}
</script>

<template>
  <div ref="root" class="flex h-full min-h-0 w-full min-w-0" :class="[horizontal ? 'flex-row' : 'flex-col', dragging ? 'select-none' : '']">
    <div class="min-h-0 min-w-0 shrink-0 overflow-hidden" :style="horizontal ? { width: `${size}px` } : { height: `${size}px` }">
      <slot name="first" />
    </div>
    <div
      role="separator"
      tabindex="0"
      :aria-orientation="horizontal ? 'vertical' : 'horizontal'"
      :aria-valuenow="Math.round(size)"
      aria-label="Resize"
      class="group relative shrink-0"
      :class="horizontal ? 'w-[5px] cursor-col-resize' : 'h-[5px] cursor-row-resize'"
      @pointerdown.prevent="start"
      @dblclick="size = initial"
      @keydown="onKey"
    >
      <div
        class="absolute transition-colors"
        :class="[horizontal ? 'inset-y-0 left-[2px] w-px' : 'inset-x-0 top-[2px] h-px', dragging ? 'bg-[var(--kh-accent)]' : 'bg-[var(--kh-border)] group-hover:bg-[var(--kh-accent)]']"
      />
    </div>
    <div class="min-h-0 min-w-0 flex-1 overflow-hidden"><slot name="second" /></div>
  </div>
</template>
