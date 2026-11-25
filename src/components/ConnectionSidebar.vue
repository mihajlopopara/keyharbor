<script setup lang="ts">
import { computed, ref } from 'vue'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import Textarea from 'primevue/textarea'
import InputText from 'primevue/inputtext'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'
import type { EngineError } from '@/lib/bindings/EngineError'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { useProfiles } from '@/stores/profiles'
import { useConnections } from '@/stores/connections'
import ProfileEditor from './ProfileEditor.vue'

const profiles = useProfiles()
const connections = useConnections()
const confirm = useConfirm()
const toast = useToast()

const editorOpen = ref(false)
const editing = ref<ConnectionProfile | null>(null)
const connecting = ref<string | null>(null)
const filter = ref('')

const passwordPrompt = ref<{ profile: ConnectionProfile; value: string } | null>(null)
const transfer = ref<{ mode: 'export' | 'import'; text: string } | null>(null)

const visible = computed(() => {
  const f = filter.value.trim().toLowerCase()
  return profiles.sorted.filter(
    (s) =>
      !f ||
      s.profile.name.toLowerCase().includes(f) ||
      s.profile.tags.some((t) => t.toLowerCase().includes(f)) ||
      (s.profile.folder ?? '').toLowerCase().includes(f),
  )
})

function endpointLabel(p: ConnectionProfile) {
  return p.endpoint.kind === 'tcp' ? `${p.endpoint.host}:${p.endpoint.port}` : p.endpoint.path
}

function edit(p: ConnectionProfile | null) {
  editing.value = p
  editorOpen.value = true
}

async function connect(p: ConnectionProfile, password: string | null = null) {
  connecting.value = p.id
  try {
    await connections.open(p, password)
    await profiles.refresh()
  } catch (e) {
    const err = e as EngineError
    if (err.kind === 'auth' && !password) {
      passwordPrompt.value = { profile: p, value: '' }
    } else {
      toast.add({ severity: 'error', summary: `${p.name}: ${errorKindLabel[err.kind]}`, detail: err.message, life: 8000 })
    }
  } finally {
    connecting.value = null
  }
}

function remove(p: ConnectionProfile) {
  confirm.require({
    header: 'Delete connection profile',
    message: `Delete "${p.name}" (${endpointLabel(p)}) and its stored secrets? Open connections stay open until closed.`,
    acceptProps: { label: 'Delete', severity: 'danger' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true },
    accept: async () => {
      await ipc.profileDelete(p.id)
      await profiles.refresh()
    },
  })
}

async function duplicate(p: ConnectionProfile) {
  await ipc.profileDuplicate(p.id)
  await profiles.refresh()
}

async function openExport() {
  transfer.value = { mode: 'export', text: await ipc.profilesExport([]) }
}

async function doImport() {
  if (!transfer.value) return
  try {
    const imported = await ipc.profilesImport(transfer.value.text)
    toast.add({ severity: 'success', summary: `Imported ${imported.length} profile(s)`, detail: 'Passwords are never included in exports; enter them when connecting.', life: 6000 })
    transfer.value = null
    await profiles.refresh()
  } catch (e) {
    toast.add({ severity: 'error', summary: 'Import failed', detail: (e as EngineError).message, life: 8000 })
  }
}
</script>

<template>
  <aside class="kh-panel flex h-full w-72 shrink-0 flex-col border-r">
    <div class="flex items-center gap-2 border-b px-3 py-2" style="border-color: var(--kh-border)">
      <img src="/logo.png" alt="" class="h-6 w-6" />
      <span class="text-sm font-bold tracking-tight">KeyHarbor</span>
    </div>
    <div class="flex items-center gap-2 border-b p-2" style="border-color: var(--kh-border)">
      <span class="flex-1 text-sm font-semibold">Connections</span>
      <Button v-tooltip.bottom="'Import profiles'" icon="pi pi-download" text size="small" aria-label="Import profiles" @click="transfer = { mode: 'import', text: '' }" />
      <Button v-tooltip.bottom="'Export profiles (no secrets)'" icon="pi pi-upload" text size="small" aria-label="Export profiles" @click="openExport" />
      <Button v-tooltip.bottom="'New connection'" icon="pi pi-plus" size="small" aria-label="New connection" @click="edit(null)" />
    </div>
    <div class="p-2">
      <InputText v-model="filter" placeholder="Filter by name, tag, folder" class="w-full" size="small" aria-label="Filter connections" />
    </div>
    <ul class="flex-1 overflow-y-auto" role="list">
      <li v-if="visible.length === 0" class="kh-muted p-4 text-center">
        {{ profiles.items.length === 0 ? 'No connections yet. Create one to get started.' : 'No match.' }}
      </li>
      <li
        v-for="s in visible"
        :key="s.profile.id"
        class="group flex cursor-pointer items-center gap-2 px-3 py-2 hover:bg-black/5 dark:hover:bg-white/5"
        tabindex="0"
        @dblclick="connect(s.profile)"
        @keydown.enter="connect(s.profile)"
      >
        <span class="h-2.5 w-2.5 shrink-0 rounded-full" :style="{ background: s.profile.color ?? 'var(--kh-muted)' }" />
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-1 truncate font-medium">
            <i v-if="s.profile.favorite" class="pi pi-star-fill text-[10px] text-amber-500" />
            {{ s.profile.name }}
            <span v-if="s.profile.environment === 'production'" class="rounded bg-red-600 px-1 text-[9px] font-bold uppercase text-white">prod</span>
            <span v-else-if="s.profile.environment === 'staging'" class="rounded bg-amber-500 px-1 text-[9px] font-bold uppercase text-white">stg</span>
            <i v-if="s.profile.read_only" class="pi pi-lock kh-muted text-[10px]" title="Read-only" />
          </div>
          <div class="kh-muted kh-mono truncate text-[11px]">
            <span v-if="s.profile.folder">{{ s.profile.folder }} / </span>{{ endpointLabel(s.profile) }}
          </div>
        </div>
        <div class="hidden gap-0.5 group-focus-within:flex group-hover:flex">
          <Button icon="pi pi-play" text rounded size="small" :loading="connecting === s.profile.id" aria-label="Connect" @click.stop="connect(s.profile)" />
          <Button icon="pi pi-pencil" text rounded size="small" aria-label="Edit" @click.stop="edit(s.profile)" />
          <Button icon="pi pi-clone" text rounded size="small" aria-label="Duplicate" @click.stop="duplicate(s.profile)" />
          <Button icon="pi pi-trash" text rounded size="small" severity="danger" aria-label="Delete" @click.stop="remove(s.profile)" />
        </div>
      </li>
    </ul>

    <ProfileEditor v-model:visible="editorOpen" :initial="editing" @saved="profiles.refresh()" />

    <Dialog :visible="passwordPrompt !== null" modal header="Password required" class="w-96" @update:visible="passwordPrompt = null">
      <form v-if="passwordPrompt" class="flex flex-col gap-3" @submit.prevent="connect(passwordPrompt.profile, passwordPrompt.value); passwordPrompt = null">
        <p>No stored password for <b>{{ passwordPrompt.profile.name }}</b>. It will be used for this session only.</p>
        <InputText v-model="passwordPrompt.value" type="password" autofocus autocomplete="off" aria-label="Password" />
        <Button type="submit" label="Connect" />
      </form>
    </Dialog>

    <Dialog :visible="transfer !== null" modal :header="transfer?.mode === 'export' ? 'Export profiles' : 'Import profiles'" class="w-[600px]" @update:visible="transfer = null">
      <div v-if="transfer" class="flex flex-col gap-2">
        <p class="kh-muted">
          {{ transfer.mode === 'export' ? 'Copy this JSON. Passwords and keys are never included.' : 'Paste a KeyHarbor profile export. Profiles are added as new entries.' }}
        </p>
        <Textarea v-model="transfer.text" rows="14" class="kh-mono w-full text-[12px]" :readonly="transfer.mode === 'export'" />
        <div v-if="transfer.mode === 'import'" class="flex justify-end">
          <Button label="Import" :disabled="!transfer.text.trim()" @click="doImport" />
        </div>
      </div>
    </Dialog>
  </aside>
</template>
