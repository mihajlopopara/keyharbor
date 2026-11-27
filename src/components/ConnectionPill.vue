<script setup lang="ts">
// One connection in the sidebar: colored pill, env badge, favorite/read-only marks.
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'
import { envMeta } from '@/lib/env'

const props = defineProps<{ profile: ConnectionProfile; selected: boolean; connecting: boolean; draggable: boolean }>()
const emit = defineEmits<{ select: [ConnectionProfile]; connect: [ConnectionProfile] }>()

function pillStyle(p: ConnectionProfile) {
  const c = p.color ?? (p.environment === 'production' ? 'var(--kh-env-prod)' : null)
  return c ? { background: `color-mix(in srgb, ${c} 75%, black 5%)`, color: '#fff' } : {}
}
const colored = () => !!props.profile.color || props.profile.environment === 'production'
</script>

<template>
  <li
    :draggable="draggable"
    tabindex="0"
    role="treeitem"
    :aria-selected="selected"
    class="flex h-[22px] cursor-default items-center gap-1.5 rounded-full px-2.5"
    :class="[selected ? 'ring-2 ring-[var(--kh-accent)]/70' : '', colored() ? '' : 'hover:bg-black/5 dark:hover:bg-white/5']"
    :style="pillStyle(profile)"
    @click="emit('select', profile)"
    @dblclick="emit('connect', profile)"
    @keydown.enter="emit('connect', profile)"
  >
    <i v-if="connecting" class="pi pi-spin pi-spinner text-[10px]" />
    <i v-else class="pi pi-database text-[10px] opacity-80" />
    <span class="truncate">{{ profile.name }}</span>
    <i v-if="profile.favorite" class="pi pi-star-fill text-[8px] opacity-80" />
    <i v-if="profile.read_only" class="pi pi-lock text-[9px] opacity-80" />
    <span
      class="ml-auto shrink-0 rounded px-1 text-[8.5px] font-bold"
      :style="{ color: colored() ? '#fff' : envMeta(profile.environment).color, border: '1px solid currentColor' }"
      >{{ envMeta(profile.environment).short }}</span
    >
  </li>
</template>
