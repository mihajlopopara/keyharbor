<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import Button from 'primevue/button'
import Toast from 'primevue/toast'
import ConfirmDialog from 'primevue/confirmdialog'
import { ipc } from '@/lib/ipc'
import type { AppInfo } from '@/lib/bindings/AppInfo'
import { useProfiles } from '@/stores/profiles'
import { useConnections } from '@/stores/connections'
import ConnectionSidebar from '@/components/ConnectionSidebar.vue'
import ConsolePanel from '@/components/ConsolePanel.vue'

type Theme = 'system' | 'light' | 'dark'

const profiles = useProfiles()
const connections = useConnections()
const info = ref<AppInfo | null>(null)
const theme = ref<Theme>('system')
const media = window.matchMedia('(prefers-color-scheme: dark)')

function applyTheme() {
  const dark = theme.value === 'dark' || (theme.value === 'system' && media.matches)
  document.documentElement.classList.toggle('kh-dark', dark)
}
media.addEventListener('change', applyTheme)
watch(theme, (t) => {
  applyTheme()
  ipc.settingsSet('ui.theme', t).catch(() => undefined)
})

function cycleTheme() {
  theme.value = theme.value === 'system' ? 'light' : theme.value === 'light' ? 'dark' : 'system'
}

onMounted(async () => {
  applyTheme()
  const [i, t] = await Promise.all([ipc.appInfo(), ipc.settingsGet('ui.theme').catch(() => null)])
  info.value = i
  if (t === 'light' || t === 'dark' || t === 'system') theme.value = t
  await profiles.refresh()
})

const active = computed(() => connections.active)
const isProd = computed(() => active.value?.profile.environment === 'production')
</script>

<template>
  <div class="flex h-full flex-col">
    <div class="flex min-h-0 flex-1">
      <ConnectionSidebar />
      <main class="flex min-w-0 flex-1 flex-col">
        <nav class="kh-panel flex items-end gap-1 border-b px-2 pt-2" role="tablist" aria-label="Open connections">
          <button
            v-for="t in connections.tabs"
            :key="t.tabId"
            role="tab"
            :aria-selected="t.tabId === connections.activeTabId"
            class="flex items-center gap-2 rounded-t border border-b-0 px-3 py-1.5"
            :class="t.tabId === connections.activeTabId ? 'bg-[var(--kh-bg)] font-semibold' : 'kh-muted'"
            :style="{ borderColor: 'var(--kh-border)', borderTop: `2px solid ${t.profile.environment === 'production' ? 'var(--kh-prod)' : (t.profile.color ?? 'transparent')}` }"
            @click="connections.activeTabId = t.tabId"
          >
            {{ t.profile.name }}
            <span v-if="t.profile.environment === 'production'" class="rounded bg-red-600 px-1 text-[9px] font-bold text-white">PROD</span>
            <i class="pi pi-times text-[10px] hover:text-red-600" role="button" aria-label="Close tab" @click.stop="connections.close(t.tabId)" />
          </button>
          <span class="flex-1" />
          <Button
            v-tooltip.left="`Theme: ${theme}`"
            :icon="theme === 'dark' ? 'pi pi-moon' : theme === 'light' ? 'pi pi-sun' : 'pi pi-desktop'"
            text
            size="small"
            aria-label="Toggle theme"
            @click="cycleTheme"
          />
        </nav>

        <div
          v-if="isProd"
          class="bg-red-600 px-3 py-1 text-center text-[12px] font-semibold text-white"
          role="status"
        >
          PRODUCTION — {{ active?.profile.name }}{{ active?.profile.read_only ? ' (read-only)' : ' — changes affect live data' }}
        </div>

        <div class="min-h-0 flex-1">
          <ConsolePanel v-if="active" :key="active.tabId" :tab="active" />
          <div v-else class="kh-muted flex h-full flex-col items-center justify-center gap-2">
            <i class="pi pi-database text-4xl" />
            <p>Double-click a connection (or press Enter on it) to open it.</p>
          </div>
        </div>
      </main>
    </div>

    <footer class="kh-panel kh-muted flex items-center gap-4 border-t px-3 py-1 text-[11px]" role="status">
      <template v-if="active">
        <span class="font-semibold" :style="{ color: isProd ? 'var(--kh-prod)' : 'var(--kh-text)' }">{{ active.profile.name }}</span>
        <span class="kh-mono">{{ active.profile.endpoint.kind === 'tcp' ? `${active.profile.endpoint.host}:${active.profile.endpoint.port}` : active.profile.endpoint.path }}</span>
        <span>db {{ active.db }}</span>
        <span>{{ active.session.server.server_name ?? 'redis' }} {{ active.session.server.version ?? '?' }}</span>
        <span>{{ active.session.server.role ?? 'role ?' }}</span>
        <span>{{ active.session.server.resp3 ? 'RESP3' : 'RESP2' }}</span>
        <span v-if="active.session.read_only" class="font-semibold text-amber-600"><i class="pi pi-lock text-[10px]" /> read-only</span>
        <span v-if="active.session.server.warnings.length" v-tooltip.top="active.session.server.warnings.join('\n')" class="text-amber-600">
          {{ active.session.server.warnings.length }} introspection warning(s)
        </span>
      </template>
      <span v-else>Not connected</span>
      <span class="flex-1" />
      <span v-if="info">KeyHarbor {{ info.version }}</span>
    </footer>
    <Toast position="bottom-right" />
    <ConfirmDialog />
  </div>
</template>
