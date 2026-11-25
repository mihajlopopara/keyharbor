<script setup lang="ts">
// Console on its own isolated session: MULTI/EXEC, WATCH, SELECT and blocking
// commands work here without affecting the key browser or other tabs.
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import Button from 'primevue/button'
import Select from 'primevue/select'
import type { ConsoleItem } from '@/lib/bindings/ConsoleItem'
import type { ConsoleInfo } from '@/lib/bindings/ConsoleInfo'
import type { EngineError } from '@/lib/bindings/EngineError'
import { ipc } from '@/lib/ipc'
import { FALLBACK_COMMANDS } from '@/lib/redisCommands'
import type { OpenTab } from '@/stores/connections'
import CodeEditor from './CodeEditor.vue'
import SplitPane from './SplitPane.vue'
import ValueView from './ValueView.vue'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ tab: OpenTab }>()

interface Entry {
  id: string
  at: Date
  items: ConsoleItem[]
  error: EngineError | null
  running: boolean
  text: string
}

const text = ref('')
const entries = ref<Entry[]>([])
const running = ref<Entry | null>(null)
const info = ref<ConsoleInfo | null>(null)
const openError = ref<EngineError | null>(null)
const commands = ref<string[]>(FALLBACK_COMMANDS)
const history = ref<string[]>([])
const isMac = navigator.userAgent.includes('Mac')
const editor = ref<InstanceType<typeof CodeEditor> | null>(null)

onMounted(async () => {
  try {
    info.value = await ipc.consoleOpen(props.tab.session.connection_id, props.tab.db)
  } catch (e) {
    openError.value = e as EngineError
  }
  // Server command list for autocomplete (Redis 7+: COMMAND LIST). Fallback stays otherwise.
  try {
    const r = await ipc.exec({ request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: null, args: [{ text: 'COMMAND' }, { text: 'LIST' }], timeout_ms: 5000 })
    if (r.value.t === 'array' || r.value.t === 'set') {
      const names = r.value.items.flatMap((v) => (v.t === 'bulk' ? [atob(v.v.b64).toUpperCase()] : v.t === 'simple' ? [v.v.toUpperCase()] : []))
      if (names.length) commands.value = [...new Set(names)].sort()
    }
  } catch {
    /* older server or forbidden: keep fallback list */
  }
})

onBeforeUnmount(() => {
  if (info.value) ipc.consoleClose(info.value.console_id).catch(() => undefined)
})

const SECRET_LINE = /^\s*(AUTH|HELLO\b.*\bAUTH|CONFIG\s+SET\s+\S*(pass|auth))/im

async function run() {
  const src = text.value.trim()
  if (!src || running.value || !info.value) return
  // Must be reactive: results are written into this object after the await.
  const entry = reactive<Entry>({ id: crypto.randomUUID(), at: new Date(), items: [], error: null, running: true, text: src })
  entries.value.unshift(entry)
  running.value = entry
  if (!SECRET_LINE.test(src)) history.value = [src, ...history.value.filter((h) => h !== src)].slice(0, 100)
  try {
    const res = await ipc.consoleExec(info.value.console_id, entry.id, src)
    entry.items = res.items
    info.value = res.info
  } catch (e) {
    entry.error = e as EngineError
  } finally {
    entry.running = false
    running.value = null
  }
}

async function cancel() {
  if (running.value) await ipc.cancel(running.value.id) // also cancels its per-line ops
}

const historyOptions = computed(() => history.value.map((h) => ({ label: h.split('\n')[0]!.slice(0, 80) + (h.includes('\n') ? ' …' : ''), value: h })))
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="kh-toolbar flex h-8 shrink-0 items-center gap-2 border-b px-2">
      <Button label="Run" icon="pi pi-play" size="small" :disabled="!text.trim() || !!running || !info" @click="run" />
      <Button v-if="running" label="Cancel" icon="pi pi-stop" size="small" severity="danger" outlined @click="cancel" />
      <Select
        :options="historyOptions"
        option-label="label"
        option-value="value"
        placeholder="History"
        size="small"
        class="w-44"
        :disabled="!history.length"
        @update:model-value="(v: string) => { text = v; editor?.focus() }"
      />
      <Button icon="pi pi-eraser" text size="small" aria-label="Clear results" v-tooltip.bottom="'Clear results'" :disabled="!entries.length" @click="entries = []" />
      <span class="flex-1" />
      <span v-if="info?.in_multi" class="rounded bg-amber-500 px-1.5 text-[10px] font-bold text-white">MULTI — queuing</span>
      <span class="kh-muted text-[11px]">session db {{ info?.db ?? '…' }} · {{ isMac ? '⌘' : 'Ctrl' }}+Enter runs</span>
    </div>
    <ErrorBox v-if="openError" :error="openError" class="m-2" />
    <div class="min-h-0 flex-1">
      <SplitPane direction="vertical" :initial="160" :min="60" storage-key="console">
        <template #first>
          <CodeEditor
            ref="editor"
            v-model="text"
            language="redis"
            :commands="commands"
            aria-label="Redis commands"
            placeholder="HGETALL user:1   ·   SCAN 0 MATCH user:* COUNT 100   ·   one command per line"
            @run="run"
          />
        </template>
        <template #second>
          <div class="h-full overflow-y-auto p-2">
            <p v-if="!entries.length" class="kh-muted p-4 text-center">
              Results appear here. This console has its own session: MULTI/EXEC, WATCH and SELECT only affect this tab.
            </p>
            <section v-for="e in entries" :key="e.id" class="kh-panel mb-2 overflow-hidden rounded-md border kh-border" :aria-busy="e.running">
              <header class="kh-toolbar flex items-center gap-2 border-b px-2 py-0.5 text-[10.5px]">
                <span class="kh-muted">{{ e.at.toLocaleTimeString() }}</span>
                <i v-if="e.running" class="pi pi-spin pi-spinner text-[10px]" />
              </header>
              <div class="flex flex-col gap-1 px-2 py-1.5">
                <ErrorBox v-if="e.error" :error="e.error" />
                <template v-for="(it, i) in e.items" :key="i">
                  <div class="kh-mono font-semibold" style="color: var(--kh-accent)">› {{ it.command }}</div>
                  <div v-if="it.reset" class="text-[11px] text-amber-600">The console session was re-created — MULTI/WATCH state from before is gone.</div>
                  <div class="pl-3">
                    <template v-if="it.result.status === 'ok'">
                      <ValueView :value="it.result.response.value" />
                      <div class="kh-muted mt-0.5 text-[10px]">
                        {{ it.result.response.duration_ms.toFixed(2) }} ms · {{ it.result.response.response_bytes }} B · db {{ it.result.response.db }}
                      </div>
                    </template>
                    <ErrorBox v-else :error="it.result.error" />
                  </div>
                </template>
              </div>
            </section>
          </div>
        </template>
      </SplitPane>
    </div>
  </div>
</template>
