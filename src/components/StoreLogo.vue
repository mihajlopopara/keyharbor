<script setup lang="ts">
// Logo of a kind of store on a tinted tile. The Redis and Upstash marks come
// from Simple Icons (CC0); the Memcached mark is drawn here.
import { computed } from 'vue'
import type { StoreKind } from '@/lib/bindings/StoreKind'
import { storeKindInfo } from '@/lib/storeKinds'

const props = withDefaults(defineProps<{ kind: StoreKind; size?: number }>(), { size: 40 })
const info = computed(() => storeKindInfo(props.kind))

const PATHS: Record<StoreKind, string> = {
  resp: 'M22.71 13.145c-1.66 2.092-3.452 4.483-7.038 4.483-3.203 0-4.397-2.825-4.48-5.12.701 1.484 2.073 2.685 4.214 2.63 4.117-.133 6.94-3.852 6.94-7.239 0-4.05-3.022-6.972-8.268-6.972-3.752 0-8.4 1.428-11.455 3.685C2.59 6.937 3.885 9.958 4.35 9.626c2.648-1.904 4.748-3.13 6.784-3.744C8.12 9.244.886 17.05 0 18.425c.1 1.261 1.66 4.648 2.424 4.648.232 0 .431-.133.664-.365a100.49 100.49 0 0 0 5.54-6.765c.222 3.104 1.748 6.898 6.014 6.898 3.819 0 7.604-2.756 9.33-8.965.2-.764-.73-1.361-1.261-.73zm-4.349-5.013c0 1.959-1.926 2.922-3.685 2.922-.941 0-1.664-.247-2.235-.568 1.051-1.592 2.092-3.225 3.21-4.973 1.972.334 2.71 1.43 2.71 2.619z',
  upstash_rest:
    'M13.8027 0C11.193 0 8.583.9952 6.5918 2.9863c-3.9823 3.9823-3.9823 10.4396 0 14.4219 1.9911 1.9911 5.2198 1.9911 7.211 0 1.991-1.9911 1.991-5.2198 0-7.211L12 12c.9956.9956.9956 2.6098 0 3.6055-.9956.9955-2.6099.9955-3.6055 0-2.9866-2.9868-2.9866-7.8297 0-10.8164 2.9868-2.9868 7.8297-2.9868 10.8164 0l1.8028-1.8028C19.0225.9952 16.4125 0 13.8027 0zM12 12c-.9956-.9956-.9956-2.6098 0-3.6055.9956-.9955 2.6098-.9955 3.6055 0 2.9867 2.9868 2.9867 7.8297 0 10.8164-2.9867 2.9868-7.8297 2.9868-10.8164 0l-1.8028 1.8028c3.9823 3.9822 10.4396 3.9822 14.4219 0 3.9823-3.9824 3.9823-10.4396 0-14.4219-.9956-.9956-2.3006-1.4922-3.6055-1.4922-1.3048 0-2.6099.4966-3.6054 1.4922-1.9912 1.9912-1.9912 5.2198 0 7.211z',
  // A rounded "M" made of two arches.
  memcached:
    'M3 20V8.5a5.5 5.5 0 0 1 9-4.24A5.5 5.5 0 0 1 21 8.5V20h-3.6V8.5a1.9 1.9 0 0 0-3.8 0V17h-3.2V8.5a1.9 1.9 0 0 0-3.8 0V20Z',
}
</script>

<template>
  <span
    class="inline-flex shrink-0 items-center justify-center rounded-[22%]"
    :style="{ width: `${size}px`, height: `${size}px`, background: `color-mix(in srgb, ${info.color} 13%, transparent)` }"
    aria-hidden="true"
  >
    <svg viewBox="0 0 24 24" :width="size * 0.58" :height="size * 0.58" :fill="info.color"><path :d="PATHS[kind]" /></svg>
  </span>
</template>
