<script setup lang="ts">
// First step of a new connection: pick the kind of store. The connection
// form then shows only the settings that kind uses.
import type { StoreKind } from '@/lib/bindings/StoreKind'
import { STORE_KINDS } from '@/lib/storeKinds'
import StoreLogo from './StoreLogo.vue'

defineProps<{ current?: StoreKind | null }>()
const emit = defineEmits<{ pick: [StoreKind] }>()
</script>

<template>
  <div class="mx-auto flex w-full max-w-[760px] flex-col gap-5 py-10">
    <div class="text-center">
      <div class="text-[17px] font-semibold">What are you connecting to?</div>
      <div class="kh-muted mt-1 text-[12px]">Pick a kind of store, or choose a saved connection on the left.</div>
    </div>

    <div class="grid grid-cols-1 gap-3 md:grid-cols-3" role="list">
      <button
        v-for="s in STORE_KINDS"
        :key="s.kind"
        type="button"
        role="listitem"
        :data-kh-store="s.kind"
        :aria-label="`${s.title}: ${s.tagline}`"
        class="kh-store-card kh-panel group relative flex flex-col items-start gap-3 rounded-xl border kh-border p-4 text-left"
        :class="current === s.kind ? 'kh-store-card--current' : ''"
        :style="{ '--kh-store': s.color }"
        @click="emit('pick', s.kind)"
      >
        <i class="pi pi-arrow-right kh-store-arrow absolute top-3 right-3 text-[11px]" />
        <div class="flex w-full items-center gap-3">
          <StoreLogo :kind="s.kind" :size="44" />
          <div class="min-w-0 flex-1">
            <div class="whitespace-nowrap text-[14px] font-semibold">{{ s.title }}</div>
            <div class="kh-muted text-[11px]">port {{ s.defaultPort }}</div>
          </div>
        </div>

        <p class="kh-muted min-h-[44px] text-[11.5px] leading-snug">{{ s.tagline }}</p>

        <div class="flex flex-wrap gap-1">
          <span v-for="name in s.servers" :key="name" class="kh-store-chip rounded-full px-2 py-px text-[10.5px] font-medium">{{ name }}</span>
        </div>

        <ul class="mt-auto flex w-full flex-col gap-0.5 border-t kh-border pt-2.5 text-[11px]">
          <li v-for="f in s.features" :key="f" class="flex items-center gap-1.5">
            <i class="pi pi-check text-[9px]" :style="{ color: s.color }" />
            {{ f }}
          </li>
        </ul>
      </button>
    </div>
  </div>
</template>

<style scoped>
.kh-store-card {
  transition:
    transform 120ms ease,
    border-color 120ms ease,
    box-shadow 120ms ease;
}
.kh-store-card:hover,
.kh-store-card:focus-visible {
  transform: translateY(-2px);
  border-color: var(--kh-store);
  box-shadow: 0 6px 20px -8px color-mix(in srgb, var(--kh-store) 55%, transparent);
  outline: none;
}
.kh-store-card--current {
  border-color: var(--kh-store);
}
.kh-store-arrow {
  opacity: 0;
  transform: translateX(-4px);
  transition:
    opacity 120ms ease,
    transform 120ms ease;
  color: var(--kh-store);
}
.kh-store-card:hover .kh-store-arrow,
.kh-store-card:focus-visible .kh-store-arrow {
  opacity: 1;
  transform: none;
}
.kh-store-chip {
  background: color-mix(in srgb, var(--kh-store) 12%, transparent);
  color: color-mix(in srgb, var(--kh-store) 70%, var(--kh-text));
}
@media (prefers-reduced-motion: reduce) {
  .kh-store-card,
  .kh-store-arrow {
    transition: none;
  }
  .kh-store-card:hover {
    transform: none;
  }
}
</style>
