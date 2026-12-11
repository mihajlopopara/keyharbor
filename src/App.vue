<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import Button from 'primevue/button'
import Toast from 'primevue/toast'
import ConfirmDialog from 'primevue/confirmdialog'
import { useToast } from 'primevue/usetoast'
import { errorKindLabel, ipc, unknownHostFingerprint } from '@/lib/ipc'
import { useConfirm } from 'primevue/useconfirm'
import type { AppInfo } from '@/lib/bindings/AppInfo'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'
import type { EngineError } from '@/lib/bindings/EngineError'
import { connectionColor } from '@/lib/color'
import { envMeta } from '@/lib/env'
import { useProfiles } from '@/stores/profiles'
import { useConnections } from '@/stores/connections'
import ConnectionList from '@/components/ConnectionList.vue'
import ConnectionForm from '@/components/ConnectionForm.vue'
import ConnectionWorkspace from '@/components/ConnectionWorkspace.vue'
import BrandMark from '@/components/BrandMark.vue'
import SettingsDialog from '@/components/SettingsDialog.vue'
import { useSnapshots } from '@/stores/snapshots'

type Theme = 'system' | 'light' | 'dark'

const profiles = useProfiles()
const connections = useConnections()
const toast = useToast()
const confirm = useConfirm()
const snap = useSnapshots()
snap.setToaster((m) => toast.add(m))
function undoFromToast(message: { snapshotId?: string }, close: () => void) {
  close()
  if (message.snapshotId) snap.requestUndo(message.snapshotId)
}
const info = ref<AppInfo | null>(null)
const theme = ref<Theme>('system')
const media = window.matchMedia('(prefers-color-scheme: dark)')
const editing = ref<ConnectionProfile | null>(null)
/** Bumped by "New connection" so the form starts over even when it already shows a new one. */
const formKey = ref(0)
const connectingId = ref<string | null>(null)
const passwordPrompt = ref<{ profile: ConnectionProfile; value: string } | null>(null)

function applyTheme() {
  const dark = theme.value === 'dark' || (theme.value === 'system' && media.matches)
  document.documentElement.classList.toggle('kh-dark', dark)
}
media.addEventListener('change', applyTheme)
watch(theme, (t) => {
  applyTheme()
  ipc.settingsSet('ui.theme', t).catch(() => undefined)
})
const cycleTheme = () => (theme.value = theme.value === 'system' ? 'light' : theme.value === 'light' ? 'dark' : 'system')

onMounted(async () => {
  applyTheme()
  const [i, t] = await Promise.all([ipc.appInfo(), ipc.settingsGet('ui.theme').catch(() => null)])
  info.value = i
  if (t === 'light' || t === 'dark' || t === 'system') theme.value = t
  await profiles.refresh()
})

async function connect(p: ConnectionProfile, password: string | null = null, trustHostKey: string | null = null) {
  connectingId.value = p.id
  try {
    await connections.open(p, password, trustHostKey)
    await profiles.refresh()
  } catch (e) {
    const err = e as EngineError
    const fp = unknownHostFingerprint(err)
    if (fp && !trustHostKey) {
      confirm.require({
        header: 'Unknown SSH host',
        message: `${p.ssh.host}:${p.ssh.port} is not in your known hosts.\n\nFingerprint: ${fp}\n\nOnly continue if this matches the fingerprint your server administrator gave you. It will be remembered by KeyHarbor (not written to ~/.ssh/known_hosts).`,
        acceptProps: { label: 'Trust and connect', size: 'small' },
        rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
        accept: () => connect(p, password, fp),
      })
    } else if (err.kind === 'auth' && !password && err.message.includes('not stored')) {
      passwordPrompt.value = { profile: p, value: '' }
    } else {
      toast.add({ severity: 'error', summary: `${p.name}: ${errorKindLabel[err.kind]}`, detail: err.message, life: 12000 })
    }
  } finally {
    connectingId.value = null
  }
}

async function onSaved(p: ConnectionProfile) {
  await profiles.refresh()
  editing.value = profiles.byId.get(p.id) ?? p
}

async function onDeleted() {
  editing.value = null
  await profiles.refresh()
}

async function moveToGroup(p: ConnectionProfile, folder: string | null) {
  await ipc.profileSave({ ...p, folder }, null, true)
  await profiles.refresh()
}

const active = computed(() => connections.active)

// ⌘T (Ctrl+T on Windows/Linux): new tab. It opens the connection list with
// the filter focused; the connection picked there opens in its own tab.
const isMac = navigator.userAgent.includes('Mac')
const newTabKeys = isMac ? '⌘T' : 'Ctrl+T'
async function newTab() {
  connections.activeTabId = null
  await nextTick()
  const filter = document.querySelector<HTMLInputElement>('[data-kh-connection-filter]')
  filter?.focus()
  filter?.select()
}
function onKey(e: KeyboardEvent) {
  if (!(isMac ? e.metaKey : e.ctrlKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== 't') return
  e.preventDefault()
  // A dialog on top keeps the keyboard.
  if (document.querySelector('.p-dialog-mask') || passwordPrompt.value) return
  newTab()
}
onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))
</script>

<template>
  <div class="flex h-full flex-col">
    <!-- Tab strip -->
    <div class="flex h-[34px] shrink-0 items-end gap-px border-b kh-border px-1.5 pt-1" style="background: var(--kh-bg)">
      <button
        type="button"
        class="flex h-full items-center gap-1.5 rounded-t-md px-3"
        :class="connections.activeTabId === null ? 'kh-panel font-semibold shadow-[0_-1px_0_var(--kh-border)]' : 'kh-muted hover:bg-black/5 dark:hover:bg-white/5'"
        @click="connections.activeTabId = null"
      >
        <BrandMark :size="15" /> Connections
      </button>
      <button
        v-for="t in connections.tabs"
        :key="t.tabId"
        type="button"
        class="group relative flex h-full max-w-56 items-center gap-1.5 rounded-t-md px-3"
        :class="t.tabId === connections.activeTabId ? 'kh-panel font-semibold' : 'kh-muted hover:bg-black/5 dark:hover:bg-white/5'"
        :style="connectionColor(t.profile) ? { boxShadow: `inset 0 2px 0 ${connectionColor(t.profile)}`, background: t.tabId === connections.activeTabId ? `color-mix(in srgb, ${connectionColor(t.profile)} 16%, var(--kh-panel))` : undefined } : {}"
        @click="connections.activeTabId = t.tabId"
      >
        <span class="h-2 w-2 shrink-0 rounded-full" :style="{ background: connectionColor(t.profile) ?? 'var(--kh-muted)' }" />
        <span class="truncate">{{ t.profile.name }}</span>
        <span v-if="t.profile.environment !== 'development'" class="rounded px-1 text-[8.5px] font-bold text-white" :style="{ background: envMeta(t.profile.environment).color }">{{ envMeta(t.profile.environment).short }}</span>
        <i class="pi pi-times ml-1 text-[9px] opacity-0 group-hover:opacity-70 hover:!opacity-100" role="button" aria-label="Close tab" @click.stop="connections.close(t.tabId)" />
      </button>
      <button type="button" class="kh-muted mb-0.5 ml-0.5 flex h-6 w-6 items-center justify-center rounded hover:bg-black/5 hover:text-[var(--kh-text)] dark:hover:bg-white/5" :aria-label="`New tab (${newTabKeys})`" v-tooltip.bottom="`New tab (${newTabKeys})`" data-kh-new-tab @click="newTab">
        <i class="pi pi-plus text-[10px]" />
      </button>
      <span class="flex-1" />
      <Button v-tooltip.left="'Settings'" icon="pi pi-cog" text size="small" aria-label="Settings" class="mb-0.5" @click="snap.settingsOpen = true" />
      <Button
        v-tooltip.left="`Theme: ${theme}`"
        :icon="theme === 'dark' ? 'pi pi-moon' : theme === 'light' ? 'pi pi-sun' : 'pi pi-desktop'"
        text
        size="small"
        aria-label="Toggle theme"
        class="mb-0.5"
        @click="cycleTheme"
      />
    </div>

    <main class="min-h-0 flex-1">
      <!-- Home: connection list + inline form -->
      <div v-show="connections.activeTabId === null" class="flex h-full">
        <ConnectionList :selected-id="editing?.id ?? null" :connecting-id="connectingId" @select="editing = $event" @connect="connect($event)" @move="moveToGroup" @create="(editing = null), formKey++" />
        <div class="min-w-0 flex-1 overflow-y-auto px-6" style="background: var(--kh-bg)">
          <ConnectionForm :key="formKey" :initial="editing" :connecting="connectingId !== null" @saved="onSaved" @deleted="onDeleted" @connect="(p, pw) => connect(p, pw)" />
        </div>
      </div>
      <!-- Open connections (kept alive) -->
      <div v-for="t in connections.tabs" v-show="t.tabId === connections.activeTabId" :key="t.tabId" class="h-full">
        <ConnectionWorkspace :tab="t" :visible="t.tabId === connections.activeTabId" />
      </div>
    </main>

    <footer class="kh-toolbar kh-muted flex h-[22px] shrink-0 items-center gap-3 border-t px-2 text-[10.5px]" role="status">
      <template v-if="active">
        <span class="font-semibold" :style="{ color: connectionColor(active.profile) ?? 'var(--kh-text)' }">{{ active.profile.name }}</span>
        <span v-if="active.profile.topology === 'sentinel'" class="kh-mono">sentinel “{{ active.profile.sentinel.master_name }}” (current master: Topology tab)</span>
        <span v-else class="kh-mono">{{ active.profile.endpoint.kind === 'tcp' ? `${active.profile.endpoint.host}:${active.profile.endpoint.port}` : active.profile.endpoint.path }}{{ active.profile.topology === 'cluster' ? ' (seed)' : '' }}</span>
        <span v-if="active.profile.ssh.enabled">via SSH {{ active.profile.ssh.host }}</span>
        <span>db {{ active.db }}</span>
        <span>{{ active.session.server.server_name ?? 'redis' }} {{ active.session.server.version ?? '?' }}</span>
        <span>{{ active.session.server.role ?? '' }}</span>
        <span>{{ active.session.server.resp3 ? 'RESP3' : 'RESP2' }}</span>
        <span v-if="active.session.server.warnings.length" v-tooltip.top="active.session.server.warnings.join('\n')" class="text-amber-600">{{ active.session.server.warnings.length }} introspection warning(s)</span>
      </template>
      <span v-else>{{ profiles.items.length }} saved connection{{ profiles.items.length === 1 ? '' : 's' }} · {{ connections.tabs.length }} open</span>
      <span class="flex-1" />
      <span v-if="info">KeyHarbor {{ info.version }}</span>
    </footer>

    <div v-if="passwordPrompt" class="fixed inset-0 z-50 flex items-center justify-center bg-black/40" @click.self="passwordPrompt = null">
      <form class="kh-panel flex w-80 flex-col gap-2 rounded-lg border kh-border p-4 shadow-xl" @submit.prevent="connect(passwordPrompt.profile, passwordPrompt.value); passwordPrompt = null">
        <b>Password for {{ passwordPrompt.profile.name }}</b>
        <span class="kh-muted text-[11px]">Not stored. Used for this session only.</span>
        <input v-model="passwordPrompt.value" type="password" autofocus class="rounded border kh-border px-2 py-1" style="background: var(--kh-bg)" aria-label="Password" />
        <div class="flex justify-end gap-2"><Button label="Cancel" text size="small" severity="secondary" @click="passwordPrompt = null" /><Button type="submit" label="Connect" size="small" /></div>
      </form>
    </div>
    <Toast position="bottom-right" />
    <!-- Result toast with Undo; hovering pauses its life. -->
    <Toast position="bottom-right" group="undo">
      <template #container="{ message, closeCallback }">
        <div class="flex w-full items-start gap-2 rounded-md border kh-border p-3 shadow-lg" style="background: var(--kh-panel)">
          <i class="pi pi-check-circle mt-0.5" style="color: var(--kh-env-dev)" />
          <div class="flex min-w-0 flex-1 flex-col gap-1">
            <span class="font-semibold">{{ message.summary }}</span>
            <span class="kh-muted truncate text-[11px]" :title="message.detail">{{ message.detail }}</span>
            <span class="flex items-center gap-2">
              <Button label="Undo" icon="pi pi-undo" size="small" data-kh-undo @click="undoFromToast(message, closeCallback)" />
              <span class="kh-muted text-[11px]">Undo copy in Snapshots</span>
            </span>
          </div>
          <button type="button" class="kh-muted hover:text-[var(--kh-text)]" aria-label="Close" @click="closeCallback"><i class="pi pi-times text-[10px]" /></button>
        </div>
      </template>
    </Toast>
    <SettingsDialog v-if="snap.settingsOpen" @close="snap.settingsOpen = false" />
    <ConfirmDialog :pt="{ message: { style: 'white-space: pre-line' } }" />
  </div>
</template>
