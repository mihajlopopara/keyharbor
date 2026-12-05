<script setup lang="ts">
// Outlined state badge: FILE MISSING > STOPPED > TRUNCATED > INCOMPLETE > COMPLETE.
import { computed } from 'vue'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { STATE_META, stateOf, stateTooltip } from '@/lib/snapshots'

const props = defineProps<{ summary: SnapshotSummary; fixed?: boolean }>()
const state = computed(() => stateOf(props.summary))
const meta = computed(() => STATE_META[state.value])
</script>

<template>
  <span
    class="inline-flex shrink-0 items-center gap-1 overflow-hidden rounded text-[9.5px] leading-[16px] font-bold whitespace-nowrap uppercase"
    :class="fixed ? 'w-[5.25rem] justify-center px-1' : 'w-auto px-1.5'"
    :style="{ border: `1px solid ${meta.color}`, color: meta.color }"
    :title="stateTooltip(summary)"
    :data-kh-snap-state="state"
  >
    <i v-if="!fixed" class="pi text-[8.5px]" :class="meta.icon" />{{ meta.label }}
  </span>
</template>
