<script setup lang="ts">
// Sidebar connections. Folder mode: user-ordered folders (create, rename,
// delete empty ones, drag to reorder) with user-ordered connections; drag a
// connection onto another to place it there, onto a folder header to move it
// in, or onto the empty area below to take it out of its folder. Connections
// without a folder sit at the top level. Tag / environment modes group
// read-only (a connection appears under each of its tags). Double-click to connect.
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import InputText from 'primevue/inputtext'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import Textarea from 'primevue/textarea'
import { useToast } from 'primevue/usetoast'
import type { EngineError } from '@/lib/bindings/EngineError'
import { ipc } from '@/lib/ipc'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'
import { ENVIRONMENTS, envMeta } from '@/lib/env'
import { arrange, emptyLayout, moveFolder, moveInOrder, renameFolder, type Layout } from '@/lib/connectionLayout'
import { useProfiles } from '@/stores/profiles'
import ConnectionPill from './ConnectionPill.vue'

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
const UNGROUPED = '\u0000ungrouped'
const all = computed(() => profiles.items.map((s) => s.profile))
function matches(p: ConnectionProfile) {
  const f = filter.value.trim().toLowerCase()
  return !f || p.name.toLowerCase().includes(f) || (p.folder ?? '').toLowerCase().includes(f) || p.tags.some((t) => t.toLowerCase().includes(f))
}

type GroupBy = 'folder' | 'tag' | 'environment'
const groupBy = ref<GroupBy>('folder')
const groupByOptions: { value: GroupBy; icon: string; label: string }[] = [
  { value: 'folder', icon: 'pi pi-folder', label: 'Group by folder' },
  { value: 'tag', icon: 'pi pi-tag', label: 'Group by tag' },
  { value: 'environment', icon: 'pi pi-flag', label: 'Group by environment' },
]

// ---- folder layout (order + empty folders), a UI setting
const layout = ref<Layout>(emptyLayout())
onMounted(async () => {
  const [g, l] = await Promise.all([ipc.settingsGet('ui.connections.groupBy').catch(() => null), ipc.settingsGet('ui.connections.layout').catch(() => null)])
  if (groupByOptions.some((o) => o.value === g)) groupBy.value = g as GroupBy
  const v = l as Partial<Layout> | null
  if (v && Array.isArray(v.folders) && Array.isArray(v.order)) layout.value = { folders: v.folders.map(String), order: v.order.map(String) }
})
watch(groupBy, (v) => ipc.settingsSet('ui.connections.groupBy', v).catch(() => undefined))
function saveLayout(next: Layout) {
  layout.value = next
  ipc.settingsSet('ui.connections.layout', next).catch(() => undefined)
}
const arranged = computed(() => arrange(all.value, layout.value, matches))

// ---- tag / environment groups (read-only grouping)
function groupsOf(p: ConnectionProfile): string[] {
  if (groupBy.value === 'tag') {
    const tags = [...new Set(p.tags.map((t) => t.trim()).filter(Boolean))]
    return tags.length ? tags : [UNGROUPED]
  }
  return [p.environment]
}
const groups = computed(() => {
  const map = new Map<string, ConnectionProfile[]>()
  for (const s of profiles.sorted) {
    if (!matches(s.profile)) continue
    for (const g of groupsOf(s.profile)) {
      if (!map.has(g)) map.set(g, [])
      map.get(g)!.push(s.profile)
    }
  }
  const envOrder = (g: string) => ENVIRONMENTS.findIndex((e) => e.value === g)
  return [...map.entries()]
    .sort(([a], [b]) => (groupBy.value === 'environment' ? envOrder(a) - envOrder(b) : a === UNGROUPED ? 1 : b === UNGROUPED ? -1 : a.localeCompare(b)))
    .map(([name, items]) => ({
      name,
      label: name === UNGROUPED ? 'Untagged' : groupBy.value === 'environment' ? envMeta(name as ConnectionProfile['environment']).label : name,
      items,
    }))
})

/** Collapsed state per mode, so a folder and a tag with the same name don't share it. */
const collapseKey = (g: string) => `${groupBy.value}:${g}`
function toggle(g: string) {
  const s = new Set(collapsed.value)
  const k = collapseKey(g)
  s.has(k) ? s.delete(k) : s.add(k)
  collapsed.value = s
}
const isCollapsed = (g: string) => collapsed.value.has(collapseKey(g))

// ---- create / rename / delete folders
const editing = ref<{ from: string | null; name: string } | null>(null)
/** The folder-name input (only one is shown at a time). */
const editField = () => document.querySelector<HTMLInputElement>('[data-kh-folder-edit]')
async function startNewFolder() {
  groupBy.value = 'folder'
  editing.value = { from: null, name: '' }
  await nextTick()
  editField()?.focus()
}
async function startRename(name: string) {
  editing.value = { from: name, name }
  await nextTick()
  editField()?.select()
}
function commitFolder() {
  const e = editing.value
  editing.value = null
  const name = e?.name.trim()
  if (!e || !name) return
  if (e.from === null) {
    // Pin the order as shown, then add the new folder last.
    const shown = arrange(all.value, layout.value).folders.map((g) => g.name)
    if (!shown.includes(name)) saveLayout({ ...layout.value, folders: [...shown, name] })
    return
  }
  if (name === e.from) return
  saveLayout(renameFolder(layout.value, e.from, name))
  for (const p of all.value.filter((x) => x.folder?.trim() === e.from)) emit('move', p, name)
}
function deleteFolder(name: string) {
  saveLayout({ ...layout.value, folders: layout.value.folders.filter((f) => f !== name) })
}

// ---- drag and drop (folder mode)
type Drag = { kind: 'profile'; id: string } | { kind: 'folder'; name: string }
const drag = ref<Drag | null>(null)
/** Drop indicator: before/after a connection, into a folder, before a folder, or the top level. */
const hint = ref<{ target: string; pos: 'before' | 'after' | 'into' } | null>(null)

function startDragProfile(e: DragEvent, p: ConnectionProfile) {
  if (groupBy.value !== 'folder') return
  drag.value = { kind: 'profile', id: p.id }
  e.dataTransfer?.setData('text/plain', p.name)
  if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move'
}
function startDragFolder(e: DragEvent, name: string) {
  drag.value = { kind: 'folder', name }
  e.dataTransfer?.setData('text/plain', name)
  if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move'
}
function endDrag() {
  drag.value = null
  hint.value = null
}
function overProfile(e: DragEvent, p: ConnectionProfile) {
  if (drag.value?.kind !== 'profile' || drag.value.id === p.id) return
  const r = (e.currentTarget as HTMLElement).getBoundingClientRect()
  hint.value = { target: p.id, pos: e.clientY < r.top + r.height / 2 ? 'before' : 'after' }
}
function overFolder(name: string) {
  if (!drag.value) return
  hint.value = { target: `folder:${name}`, pos: drag.value.kind === 'profile' ? 'into' : 'before' }
}
function overRoot() {
  if (drag.value) hint.value = { target: 'root', pos: 'into' }
}

function placeProfile(id: string, folder: string | null, beforeId: string | null) {
  const p = profiles.byId.get(id)
  if (!p) return
  const moved = all.value.map((x) => (x.id === id ? { ...x, folder } : x))
  saveLayout({ ...layout.value, order: moveInOrder(moved, layout.value, id, folder, beforeId) })
  if ((p.folder?.trim() || null) !== folder) emit('move', p, folder)
}
function dropOnProfile(target: ConnectionProfile, list: ConnectionProfile[]) {
  const d = drag.value
  const h = hint.value
  endDrag()
  if (d?.kind !== 'profile' || !h || d.id === target.id) return
  const folder = target.folder?.trim() || null
  const i = list.findIndex((x) => x.id === target.id)
  const beforeId = h.pos === 'before' ? target.id : (list.slice(i + 1).find((x) => x.id !== d.id)?.id ?? null)
  placeProfile(d.id, folder, beforeId)
}
function dropOnFolder(name: string) {
  const d = drag.value
  endDrag()
  if (!d) return
  if (d.kind === 'profile') return placeProfile(d.id, name, null)
  if (d.name === name) return
  const names = arranged.value.folders.map((g) => g.name)
  saveLayout({ ...layout.value, folders: moveFolder(names, d.name, name) })
}
function dropOnRoot() {
  const d = drag.value
  endDrag()
  if (!d) return
  if (d.kind === 'profile') return placeProfile(d.id, null, null)
  // A folder dropped below everything goes last.
  saveLayout({ ...layout.value, folders: moveFolder(arranged.value.folders.map((g) => g.name), d.name, null) })
}
const lineClass = (id: string) =>
  hint.value?.target === id ? (hint.value.pos === 'before' ? 'shadow-[0_-2px_0_var(--kh-accent)]' : 'shadow-[0_2px_0_var(--kh-accent)]') : ''
</script>

<template>
  <aside class="flex h-full w-64 shrink-0 flex-col border-r kh-border" style="background: var(--kh-sidebar)">
    <div class="flex items-center gap-1 px-2 pt-2 pb-1">
      <span class="kh-section flex-1">Connections</span>
      <Button icon="pi pi-folder-plus" text size="small" aria-label="New folder" v-tooltip.bottom="'New folder'" @click="startNewFolder" />
      <Button icon="pi pi-download" text size="small" aria-label="Import connections" v-tooltip.bottom="'Import connections'" @click="transfer = { mode: 'import', text: '' }" />
      <Button icon="pi pi-upload" text size="small" aria-label="Export connections" v-tooltip.bottom="'Export connections (no secrets)'" @click="openExport" />
      <Button icon="pi pi-plus" text size="small" aria-label="New connection" v-tooltip.bottom="'New connection'" @click="emit('create')" />
    </div>
    <div class="flex items-center gap-1 px-2 pb-2">
      <InputText v-model="filter" data-kh-connection-filter size="small" class="min-w-0 flex-1" placeholder="Filter connections" aria-label="Filter connections" />
      <span class="flex shrink-0 items-center gap-px rounded p-px" style="background: var(--kh-badge-bg)" role="radiogroup" aria-label="Group connections">
        <button
          v-for="o in groupByOptions"
          :key="o.value"
          type="button"
          role="radio"
          :aria-checked="groupBy === o.value"
          :aria-label="o.label"
          v-tooltip.bottom="o.label"
          class="flex h-[22px] w-[22px] items-center justify-center rounded-[3px] kh-muted"
          :class="groupBy === o.value ? 'bg-[var(--kh-panel)] shadow-sm' : 'hover:text-[var(--kh-text)]'"
          :style="groupBy === o.value ? { color: 'var(--kh-accent)' } : undefined"
          @click="groupBy = o.value"
        >
          <i :class="o.icon" class="text-[10px]" />
        </button>
      </span>
    </div>

    <div class="flex flex-1 flex-col overflow-y-auto px-1 pb-2" role="tree" @dragend="endDrag">
      <p v-if="profiles.items.length === 0 && !editing" class="kh-muted p-3 text-center">No connections yet. Click + to add one.</p>

      <!-- New folder / rename input -->
      <div v-if="editing && editing.from === null" class="mb-1 flex items-center gap-1 px-1">
        <i class="pi pi-folder text-[11px]" style="color: var(--kh-t-string)" />
        <InputText data-kh-folder-edit v-model="editing.name" size="small" class="h-6 min-w-0 flex-1" placeholder="Folder name" aria-label="New folder name" @keydown.enter="commitFolder" @keydown.esc="editing = null" @blur="commitFolder" />
      </div>

      <!-- Folder mode -->
      <template v-if="groupBy === 'folder'">
        <section v-for="g in arranged.folders" :key="g.name" class="mb-0.5">
          <div
            class="group flex items-center gap-1 rounded px-1 py-0.5 font-semibold"
            :class="[hint?.target === `folder:${g.name}` ? (hint.pos === 'into' ? 'bg-[var(--kh-accent)]/20' : 'shadow-[0_-2px_0_var(--kh-accent)]') : '']"
            draggable="true"
            role="treeitem"
            :aria-expanded="!isCollapsed(g.name)"
            @dragstart="startDragFolder($event, g.name)"
            @dragover.prevent="overFolder(g.name)"
            @drop.prevent="dropOnFolder(g.name)"
          >
            <button type="button" class="flex min-w-0 flex-1 items-center gap-1 text-left" @click="toggle(g.name)" @dblclick.stop="startRename(g.name)">
              <i class="pi text-[9px] kh-muted" :class="isCollapsed(g.name) ? 'pi-chevron-right' : 'pi-chevron-down'" />
              <i class="pi text-[11px]" :class="isCollapsed(g.name) ? 'pi-folder' : 'pi-folder-open'" style="color: var(--kh-t-string)" />
              <InputText
                v-if="editing?.from === g.name"
                data-kh-folder-edit
                v-model="editing.name"
                size="small"
                class="h-5 min-w-0 flex-1 text-[12px]"
                aria-label="Folder name"
                @click.stop
                @keydown.enter="commitFolder"
                @keydown.esc="editing = null"
                @blur="commitFolder"
              />
              <span v-else class="truncate">{{ g.name }}</span>
            </button>
            <span class="flex shrink-0 items-center gap-0.5 opacity-0 group-hover:opacity-100">
              <button type="button" class="kh-muted rounded px-0.5 hover:text-[var(--kh-text)]" :aria-label="`Rename ${g.name}`" v-tooltip.bottom="'Rename'" @click.stop="startRename(g.name)"><i class="pi pi-pencil text-[9px]" /></button>
              <button v-if="!g.items.length" type="button" class="kh-muted rounded px-0.5 hover:text-[var(--kh-danger)]" :aria-label="`Delete folder ${g.name}`" v-tooltip.bottom="'Delete empty folder'" @click.stop="deleteFolder(g.name)"><i class="pi pi-trash text-[9px]" /></button>
            </span>
            <span class="kh-muted w-4 shrink-0 text-right text-[10px] font-normal">{{ g.items.length }}</span>
          </div>
          <ul v-show="!isCollapsed(g.name)" role="group" class="mt-0.5 flex flex-col gap-0.5 pl-3.5">
            <ConnectionPill
              v-for="p in g.items"
              :key="p.id"
              :profile="p"
              :selected="p.id === props.selectedId"
              :connecting="props.connectingId === p.id"
              :draggable="true"
              :class="lineClass(p.id)"
              @select="emit('select', $event)"
              @connect="emit('connect', $event)"
              @dragstart="startDragProfile($event, p)"
              @dragover.prevent.stop="overProfile($event, p)"
              @drop.prevent.stop="dropOnProfile(p, g.items)"
            />
            <li v-if="!g.items.length" class="kh-muted px-2.5 text-[10.5px] italic">Empty — drag connections here</li>
          </ul>
        </section>

        <!-- Top level: connections without a folder; the rest of the area takes drops to the top level. -->
        <ul class="mt-0.5 flex flex-col gap-0.5" role="group">
          <ConnectionPill
            v-for="p in arranged.root"
            :key="p.id"
            :profile="p"
            :selected="p.id === props.selectedId"
            :connecting="props.connectingId === p.id"
            :draggable="true"
            :class="lineClass(p.id)"
            @select="emit('select', $event)"
            @connect="emit('connect', $event)"
            @dragstart="startDragProfile($event, p)"
            @dragover.prevent.stop="overProfile($event, p)"
            @drop.prevent.stop="dropOnProfile(p, arranged.root)"
          />
        </ul>
        <div
          class="min-h-8 flex-1 rounded"
          :class="hint?.target === 'root' ? 'bg-[var(--kh-accent)]/10 outline-1 outline-dashed outline-[var(--kh-accent)]' : ''"
          @dragover.prevent="overRoot"
          @drop.prevent="dropOnRoot"
        >
          <p v-if="drag" class="kh-muted p-2 text-center text-[10.5px]">{{ drag.kind === 'profile' ? 'Drop here to take it out of its folder' : 'Drop here to move the folder last' }}</p>
        </div>
      </template>

      <!-- Tag / environment mode -->
      <template v-else>
        <section v-for="g in groups" :key="g.name" class="mb-1">
          <button type="button" class="flex w-full items-center gap-1 rounded px-1 py-0.5 text-left font-semibold" :aria-expanded="!isCollapsed(g.name)" @click="toggle(g.name)">
            <i class="pi text-[9px] kh-muted" :class="isCollapsed(g.name) ? 'pi-chevron-right' : 'pi-chevron-down'" />
            <span v-if="groupBy === 'environment'" class="h-2 w-2 shrink-0 rounded-full" :style="{ background: envMeta(g.name as ConnectionProfile['environment']).color }" />
            <i v-else class="pi pi-tag text-[11px]" style="color: var(--kh-t-string)" />
            <span class="truncate">{{ g.label }}</span>
            <span class="kh-muted ml-auto text-[10px] font-normal">{{ g.items.length }}</span>
          </button>
          <ul v-show="!isCollapsed(g.name)" role="group" class="mt-0.5 flex flex-col gap-0.5 pl-3.5">
            <ConnectionPill v-for="p in g.items" :key="p.id" :profile="p" :selected="p.id === props.selectedId" :connecting="props.connectingId === p.id" :draggable="false" @select="emit('select', $event)" @connect="emit('connect', $event)" />
          </ul>
        </section>
      </template>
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
