<script setup lang="ts">
// Edits raw bytes through an explicit view (text / escaped / hex / base64).
// Bytes only change when the user edits; switching views never alters them.
import { computed, ref, watch } from 'vue'
import { defaultView, parseView, render, tryUtf8, type ByteView } from '@/lib/bytes'

const props = withDefaults(
  defineProps<{ modelValue: Uint8Array; readonly?: boolean; rows?: number; single?: boolean; placeholder?: string; label?: string }>(),
  { readonly: false, rows: 6, single: false, placeholder: '', label: 'Value' },
)
const emit = defineEmits<{ 'update:modelValue': [Uint8Array]; valid: [boolean] }>()

const view = ref<ByteView>(defaultView(props.modelValue))
const text = ref(render(view.value, props.modelValue) ?? '')
const parseError = ref<string | null>(null)
let internal = false

watch(
  () => props.modelValue,
  (b) => {
    if (internal) {
      internal = false
      return
    }
    view.value = defaultView(b)
    text.value = render(view.value, b) ?? ''
    parseError.value = null
  },
)

const views: ByteView[] = ['text', 'escaped', 'hex', 'base64']
const canText = computed(() => tryUtf8(props.modelValue) !== null)

function setView(v: ByteView) {
  if (parseError.value) return // keep the user's broken input visible until fixed
  const r = render(v, props.modelValue)
  if (r === null) return
  view.value = v
  text.value = r
}

function onInput(v: string) {
  text.value = v
  try {
    const bytes = parseView(view.value, v)
    parseError.value = null
    internal = true
    emit('update:modelValue', bytes)
    emit('valid', true)
  } catch (e) {
    parseError.value = (e as Error).message
    emit('valid', false)
  }
}
</script>

<template>
  <div class="flex min-h-0 flex-col gap-1">
    <div class="flex items-center gap-1 text-[10px] uppercase">
      <span class="kh-muted normal-case text-[11px]">{{ label }}</span>
      <span class="flex-1" />
      <button
        v-for="v in views"
        :key="v"
        type="button"
        class="rounded px-1.5 py-px"
        :class="v === view ? 'bg-[var(--kh-accent)] text-white' : 'kh-muted hover:underline'"
        :disabled="v === 'text' && !canText"
        :title="v === 'text' && !canText ? 'Not valid UTF-8' : `Show as ${v}`"
        @click="setView(v)"
      >
        {{ v }}
      </button>
      <span class="kh-muted ml-1 normal-case">{{ modelValue.length.toLocaleString() }} B</span>
    </div>
    <input
      v-if="single"
      :value="text"
      :readonly="readonly"
      :placeholder="placeholder"
      spellcheck="false"
      class="kh-mono rounded border kh-border px-1.5 py-0.5 outline-none focus:border-[var(--kh-accent)]"
      style="background: var(--kh-panel)"
      :aria-label="label"
      @input="onInput(($event.target as HTMLInputElement).value)"
    />
    <textarea
      v-else
      :value="text"
      :readonly="readonly"
      :rows="rows"
      :placeholder="placeholder"
      spellcheck="false"
      class="kh-mono min-h-0 flex-1 resize-none rounded border kh-border p-1.5 outline-none focus:border-[var(--kh-accent)]"
      style="background: var(--kh-panel)"
      :aria-label="label"
      @input="onInput(($event.target as HTMLTextAreaElement).value)"
    />
    <span v-if="parseError" class="text-[11px]" style="color: var(--kh-danger)">{{ parseError }}</span>
  </div>
</template>
