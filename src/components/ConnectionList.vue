<script setup lang="ts">
// Connections as colored pills in collapsible groups (folders). Drag a
// connection onto a group header to move it; double-click to connect.
import { computed, ref } from 'vue'
import InputText from 'primevue/inputtext'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import Textarea from 'primevue/textarea'
import { useToast } from 'primevue/usetoast'
import type { EngineError } from '@/lib/bindings/EngineError'
import { ipc } from '@/lib/ipc'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'
import { envMeta } from '@/lib/env'
import { useProfiles } from '@/stores/profiles'

const props = defineProps<{ selectedId: string | null; connectingId: string | null }>()
const emit = defineEmits<{
  select: [ConnectionProfile]
  connect: [ConnectionProfile]
  move: [ConnectionProfile, string | null]
  create: []
}>()

const profiles = useProfiles()
const toast = useToast()

// Profile import/export: JSON without any secrets.
const transfer = ref<{ mode: 'export' | 'import'; text: string } | null>(null)
async function openExport() {
  transfer.value = { mode: 'export', text: await ipc.profilesExport([]) }
}
async function doImport() {
  if (!transfer.value) return
  try {
    const imported = await ipc.profilesImport(transfer.value.text)
    toast.add({ severity: 'success', summary: `Imported ${imported.length} connection(s)`, detail: 'Passwords are never exported; enter them when connecting.', life: 6000 })
    transfer.value = null
    await profiles.refresh()
  } catch (e) {
    toast.add({ severity: 'error', summary: 'Import failed', detail: (e as EngineError).message, life: 8000 })
  }
}
const filter = ref('')
const collapsed = ref<Set<string>>(new Set())
const dragOver = ref<string | null>(null)
const UNGROUPED = '\u0000ungrouped'

const groups = computed(() => {
  const f = filter.value.trim().toLowerCase()
  const map = new Map<string, ConnectionProfile[]>()
  for (const s of profiles.sorted) {
    const p = s.profile
    const hit =
      !f ||
      p.name.toLowerCase().includes(f) ||
      (p.folder ?? '').toLowerCase().includes(f) ||
      p.tags.some((t) => t.toLowerCase().includes(f))
    if (!hit) continue
    const g = p.folder?.trim() || UNGROUPED
    if (!map.has(g)) map.set(g, [])
    map.get(g)!.push(p)
  }
  return [...map.entries()]
    .sort(([a], [b]) => (a === UNGROUPED ? 1 : b === UNGROUPED ? -1 : a.localeCompare(b)))
    .map(([name, items]) => ({ name, label: name === UNGROUPED ? 'Ungrouped' : name, items }))
})

function toggle(g: string) {
  const s = new Set(collapsed.value)
  s.has(g) ? s.delete(g) : s.add(g)
  collapsed.value = s
}

function onDragStart(e: DragEvent, p: ConnectionProfile) {
  e.dataTransfer?.setData('text/kh-profile', p.id)
}

function onDrop(e: DragEvent, group: string) {
  dragOver.value = null
  const id = e.dataTransfer?.getData('text/kh-profile')
  const p = id ? profiles.byId.get(id) : undefined
  if (p) emit('move', p, group === UNGROUPED ? null : group)
}

function pillStyle(p: ConnectionProfile) {
  const c = p.color ?? (p.environment === 'production' ? 'var(--kh-env-prod)' : null)
  return c ? { background: `color-mix(in srgb, ${c} 75%, black 5%)`, color: '#fff' } : {}
}
</script>

<template>
  <aside class="flex h-full w-64 shrink-0 flex-col border-r kh-border" style="background: var(--kh-sidebar)">
    <div class="flex items-center gap-1 px-2 pt-2 pb-1">
      <span class="kh-section flex-1">Connections</span>
      <Button icon="pi pi-download" text size="small" aria-label="Import connections" v-tooltip.bottom="'Import connections'" @click="transfer = { mode: 'import', text: '' }" />
      <Button icon="pi pi-upload" text size="small" aria-label="Export connections" v-tooltip.bottom="'Export connections (no secrets)'" @click="openExport" />
      <Button icon="pi pi-plus" text size="small" aria-label="New connection" v-tooltip.bottom="'New connection'" @click="emit('create')" />
    </div>
    <div class="px-2 pb-2">
      <InputText v-model="filter" size="small" class="w-full" placeholder="Filter connections" aria-label="Filter connections" />
    </div>
    <div class="flex-1 overflow-y-auto px-1 pb-2" role="tree">
      <p v-if="profiles.items.length === 0" class="kh-muted p-3 text-center">No connections yet. Click + to add one.</p>
      <section v-for="g in groups" :key="g.name" class="mb-1">
        <button
          type="button"
          class="flex w-full items-center gap-1 rounded px-1 py-0.5 text-left font-semibold"
          :class="dragOver === g.name ? 'bg-[var(--kh-accent)]/20' : ''"
          :aria-expanded="!collapsed.has(g.name)"
          @click="toggle(g.name)"
          @dragover.prevent="dragOver = g.name"
          @dragleave="dragOver = null"
          @drop.prevent="onDrop($event, g.name)"
        >
          <i class="pi text-[9px] kh-muted" :class="collapsed.has(g.name) ? 'pi-chevron-right' : 'pi-chevron-down'" />
          <i class="pi pi-folder text-[11px]" style="color: var(--kh-t-string)" />
          <span class="truncate">{{ g.label }}</span>
          <span class="kh-muted ml-auto text-[10px] font-normal">{{ g.items.length }}</span>
        </button>
        <ul v-show="!collapsed.has(g.name)" role="group" class="mt-0.5 flex flex-col gap-0.5 pl-3">
          <li
            v-for="p in g.items"
            :key="p.id"
            draggable="true"
            tabindex="0"
            role="treeitem"
            :aria-selected="p.id === props.selectedId"
            class="flex h-[22px] cursor-default items-center gap-1.5 rounded-full px-2.5"
            :class="[p.id === props.selectedId ? 'ring-2 ring-[var(--kh-accent)]/70' : '', p.color || p.environment === 'production' ? '' : 'hover:bg-black/5 dark:hover:bg-white/5']"
            :style="pillStyle(p)"
            @click="emit('select', p)"
            @dblclick="emit('connect', p)"
            @keydown.enter="emit('connect', p)"
            @dragstart="onDragStart($event, p)"
          >
            <i v-if="props.connectingId === p.id" class="pi pi-spin pi-spinner text-[10px]" />
            <i v-else class="pi pi-database text-[10px] opacity-80" />
            <span class="truncate">{{ p.name }}</span>
            <i v-if="p.favorite" class="pi pi-star-fill text-[8px] opacity-80" />
            <i v-if="p.read_only" class="pi pi-lock text-[9px] opacity-80" />
            <span
              class="ml-auto shrink-0 rounded px-1 text-[8.5px] font-bold"
              :style="{ color: p.color || p.environment === 'production' ? '#fff' : envMeta(p.environment).color, border: '1px solid currentColor' }"
              >{{ envMeta(p.environment).short }}</span
            >
          </li>
        </ul>
      </section>
    </div>
    <Dialog :visible="transfer !== null" modal :header="transfer?.mode === 'export' ? 'Export connections' : 'Import connections'" class="w-[560px]" @update:visible="transfer = null">
      <div v-if="transfer" class="flex flex-col gap-2">
        <p class="kh-muted">{{ transfer.mode === 'export' ? 'Copy this JSON. Passwords, passphrases and keys are never included.' : 'Paste a KeyHarbor connection export. Connections are added as new entries.' }}</p>
        <Textarea v-model="transfer.text" rows="14" class="kh-mono w-full text-[11.5px]" :readonly="transfer.mode === 'export'" />
        <div v-if="transfer.mode === 'import'" class="flex justify-end"><Button label="Import" size="small" :disabled="!transfer.text.trim()" @click="doImport" /></div>
      </div>
    </Dialog>
  </aside>
</template>
