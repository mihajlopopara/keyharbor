<script setup lang="ts">
// Recursive renderer for the typed RESP model. Integers and doubles stay
// strings (no JS number conversion), maps keep server order.
import type { RValue } from '@/lib/bindings/RValue'
import BytesView from './BytesView.vue'

defineProps<{ value: RValue; depth?: number }>()
</script>

<template>
  <span v-if="value.t === 'nil'" class="kh-muted italic">(nil)</span>
  <span v-else-if="value.t === 'okay'" class="kh-mono text-emerald-600">OK</span>
  <span v-else-if="value.t === 'int'" class="kh-mono"><span class="kh-muted">(integer)</span> {{ value.v }}</span>
  <span v-else-if="value.t === 'double'" class="kh-mono"><span class="kh-muted">(double)</span> {{ value.v }}</span>
  <span v-else-if="value.t === 'big_number'" class="kh-mono"><span class="kh-muted">(big number)</span> {{ value.v }}</span>
  <span v-else-if="value.t === 'bool'" class="kh-mono"><span class="kh-muted">(boolean)</span> {{ value.v }}</span>
  <span v-else-if="value.t === 'simple'" class="kh-mono">{{ value.v }}</span>
  <BytesView v-else-if="value.t === 'bulk'" :blob="value.v" />
  <span v-else-if="value.t === 'verbatim'" class="kh-mono whitespace-pre-wrap">
    <span class="kh-muted">(verbatim {{ value.format }})</span>
    {{ value.text }}
  </span>
  <span v-else-if="value.t === 'error'" class="kh-mono text-red-600">(error) {{ value.code }} {{ value.message }}</span>
  <span v-else-if="value.t === 'unknown'" class="kh-mono text-amber-600">(unmodelled reply) {{ value.debug }}</span>
  <div v-else-if="value.t === 'array' || value.t === 'set' || value.t === 'push'">
    <div class="kh-muted text-[11px]">
      {{ value.t === 'push' ? `push ${value.kind}` : value.t }} · {{ value.items.length + value.omitted }} items
    </div>
    <div v-if="value.items.length === 0" class="kh-muted italic">(empty {{ value.t }})</div>
    <ol class="ml-1 border-l pl-3" style="border-color: var(--kh-border)">
      <li v-for="(item, i) in value.items" :key="i" class="flex gap-2 py-0.5">
        <span class="kh-muted kh-mono w-8 shrink-0 text-right">{{ value.t === 'set' ? '·' : `${i + 1})` }}</span>
        <ValueView :value="item" :depth="(depth ?? 0) + 1" />
      </li>
    </ol>
    <div v-if="value.omitted > 0" class="text-[11px] text-amber-600">… {{ value.omitted }} more not shown (display limit)</div>
  </div>
  <div v-else-if="value.t === 'map'">
    <div class="kh-muted text-[11px]">map · {{ value.entries.length + value.omitted }} entries</div>
    <div v-if="value.entries.length === 0" class="kh-muted italic">(empty map)</div>
    <div class="ml-1 border-l pl-3" style="border-color: var(--kh-border)">
      <div v-for="(entry, i) in value.entries" :key="i" class="flex flex-wrap gap-2 py-0.5">
        <ValueView :value="entry[0]" :depth="(depth ?? 0) + 1" />
        <span class="kh-muted">→</span>
        <ValueView :value="entry[1]" :depth="(depth ?? 0) + 1" />
      </div>
    </div>
    <div v-if="value.omitted > 0" class="text-[11px] text-amber-600">… {{ value.omitted }} more not shown (display limit)</div>
  </div>
  <div v-else-if="value.t === 'attribute'">
    <ValueView :value="value.data" :depth="(depth ?? 0) + 1" />
    <div class="kh-muted text-[11px]">with {{ value.attributes.length }} attribute(s)</div>
  </div>
</template>
