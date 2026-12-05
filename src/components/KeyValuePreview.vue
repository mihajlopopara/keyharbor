<script setup lang="ts">
// Compact read-only rendering of a loaded value (KeyDetails), used for the
// live side of the compare diff. Strings follow the shared byte view.
import { computed } from 'vue'
import type { Blob } from '@/lib/bindings/Blob'
import type { KeyDetails } from '@/lib/bindings/KeyDetails'
import { b64ToBytes, render, type ByteView } from '@/lib/bytes'
import { displayBytes } from '@/lib/keys'
import { fmt } from '@/lib/snapshots'

const props = defineProps<{ details: KeyDetails; view: ByteView }>()
const txt = (b: Blob) => displayBytes(b) + (b.truncated ? ' …' : '')
const rows = computed<string[][]>(() => {
  const v = props.details.value
  switch (v.kind) {
    case 'hash':
      return v.entries.map(([f, x]) => [txt(f), txt(x)])
    case 'list':
      return v.items.map((x, i) => [`${v.offset + i}`, txt(x)])
    case 'set':
      return v.members.map((m) => [txt(m)])
    case 'zset':
      return v.members.map(([m, sc]) => [sc, txt(m)])
    case 'stream':
      return v.entries.map((e) => [e.id, e.fields.map(([f, x]) => `${displayBytes(f)}=${displayBytes(x)}`).join('  ')])
    default:
      return []
  }
})
const text = computed(() => {
  const v = props.details.value
  if (v.kind !== 'string') return null
  return render(props.view, b64ToBytes(v.value.b64))
})
const more = computed(() => {
  const v = props.details.value
  return 'next' in v && v.next ? (props.details.len ?? 0) - rows.value.length : 0
})
</script>

<template>
  <div v-if="details.value.kind === 'string'" class="kh-mono kh-selectable p-2 break-all whitespace-pre-wrap">
    <template v-if="text !== null">{{ details.value.value.len === 0 ? '(empty string)' : text }}</template>
    <span v-else class="kh-muted italic">not valid UTF-8 — choose another view</span>
    <div v-if="details.value.value.truncated" class="kh-muted mt-1 font-sans text-[11px]">Showing the first part of {{ fmt(details.value.value.len) }} bytes.</div>
  </div>
  <div v-else-if="details.value.kind === 'missing'" class="kh-muted p-2">Missing.</div>
  <div v-else-if="details.value.kind === 'other'" class="kh-muted p-2">Type {{ details.value.type_name }}: no value body.</div>
  <div v-else>
    <div v-for="(r, i) in rows" :key="i" class="kh-row">
      <span v-for="(c, j) in r" :key="j" class="kh-mono truncate" :class="j === r.length - 1 ? 'min-w-0 flex-1' : 'w-28 shrink-0'" :title="c">{{ c }}</span>
    </div>
    <div v-if="!rows.length" class="kh-muted p-2">Empty.</div>
    <div v-if="more > 0" class="kh-muted px-2 py-0.5 text-[10.5px]">… and {{ fmt(more) }} more</div>
  </div>
</template>
