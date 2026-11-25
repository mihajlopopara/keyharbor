<script setup lang="ts">
// Shows raw bytes in a chosen view. Never interprets content as HTML/JS:
// everything is rendered as text nodes.
import { computed, ref } from 'vue'
import type { Blob } from '@/lib/bindings/Blob'
import { b64ToBytes, defaultView, render, type ByteView } from '@/lib/bytes'

const props = defineProps<{ blob: Blob }>()
const bytes = computed(() => b64ToBytes(props.blob.b64))
const chosen = ref<ByteView | null>(null)
const view = computed<ByteView>(() => chosen.value ?? defaultView(bytes.value))
const shown = computed(() => render(view.value, bytes.value))
const views: ByteView[] = ['text', 'escaped', 'hex', 'base64']
</script>

<template>
  <span class="inline-flex flex-wrap items-baseline gap-2">
    <span
      v-if="shown !== null"
      class="kh-mono whitespace-pre-wrap break-all"
      :class="{ 'kh-muted italic': blob.len === 0 }"
      >{{ blob.len === 0 ? '(empty string)' : view === 'text' ? `"${shown}"` : shown }}</span
    >
    <span v-else class="kh-muted italic">not valid UTF-8 — choose another view</span>
    <span class="inline-flex gap-1 text-[10px] uppercase tracking-wide">
      <button
        v-for="v in views"
        :key="v"
        type="button"
        class="rounded px-1"
        :class="v === view ? 'bg-teal-700 text-white' : 'kh-muted hover:underline'"
        :aria-pressed="v === view"
        @click="chosen = v"
      >
        {{ v }}
      </button>
    </span>
    <span class="kh-muted text-[11px]">{{ blob.len }} B</span>
    <span v-if="blob.truncated" class="text-[11px] text-amber-600">
      showing first {{ bytes.length }} of {{ blob.len }} bytes
    </span>
  </span>
</template>
