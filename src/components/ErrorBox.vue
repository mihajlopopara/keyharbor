<script setup lang="ts">
import type { EngineError } from '@/lib/bindings/EngineError'
import { errorKindLabel } from '@/lib/ipc'

defineProps<{ error: EngineError }>()
</script>

<template>
  <div
    class="rounded border px-2 py-1"
    :class="
      error.kind === 'outcome_unknown'
        ? 'border-amber-500 bg-amber-50 text-amber-900 dark:bg-amber-950 dark:text-amber-200'
        : 'border-red-400 bg-red-50 text-red-800 dark:bg-red-950 dark:text-red-200'
    "
    role="alert"
  >
    <div class="font-semibold">
      {{ errorKindLabel[error.kind] }}<span v-if="error.code" class="kh-mono font-normal"> · {{ error.code }}</span>
    </div>
    <div class="kh-mono whitespace-pre-wrap break-words">{{ error.message }}</div>
    <div v-if="error.kind === 'outcome_unknown'" class="mt-1 text-[12px]">
      The server may have executed this. KeyHarbor did not retry it — check the data before running it again.
    </div>
  </div>
</template>
