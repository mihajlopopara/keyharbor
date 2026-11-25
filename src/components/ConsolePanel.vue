<script setup lang="ts">
// Phase 2 console: runs commands through the Rust parser and engine.
// The full workbench (CodeMirror, catalog autocomplete, isolated sessions,
// pipelines, history persistence) is Phase 3.
import { computed, ref } from 'vue'
import Button from 'primevue/button'
import Textarea from 'primevue/textarea'
import Select from 'primevue/select'
import InputNumber from 'primevue/inputnumber'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ScriptItem } from '@/lib/bindings/ScriptItem'
import { ipc } from '@/lib/ipc'
import type { OpenTab } from '@/stores/connections'
import ValueView from './ValueView.vue'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ tab: OpenTab }>()

interface Entry {
  id: string
  text: string
  db: number
  at: Date
  items: ScriptItem[] | null
  error: EngineError | null
  running: boolean
}

const input = ref('')
const entries = ref<Entry[]>([])
const running = ref<Entry | null>(null)
const isMac = navigator.userAgent.includes('Mac')

const dbCount = computed(() => props.tab.session.server.databases)
const dbOptions = computed(() => (dbCount.value ? Array.from({ length: dbCount.value }, (_, i) => i) : []))

async function run() {
  const text = input.value.trim()
  if (!text || running.value) return
  const entry: Entry = { id: crypto.randomUUID(), text, db: props.tab.db, at: new Date(), items: null, error: null, running: true }
  entries.value.unshift(entry)
  running.value = entry
  try {
    entry.items = await ipc.execScript(entry.id, props.tab.session.connection_id, props.tab.db, text)
  } catch (e) {
    entry.error = e as EngineError
  } finally {
    entry.running = false
    running.value = null
  }
}

async function cancel() {
  if (running.value) await ipc.cancel(running.value.id)
}

function onKey(e: KeyboardEvent) {
  if (e.key === 'Enter' && (isMac ? e.metaKey : e.ctrlKey)) {
    e.preventDefault()
    run()
  }
}

function commandLines(text: string) {
  return text.split('\n').filter((l) => l.trim() && !l.trim().startsWith('#'))
}
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="flex items-center gap-3 border-b px-3 py-2" style="border-color: var(--kh-border)">
      <label class="flex items-center gap-2">
        <span class="kh-muted">Database</span>
        <Select v-if="dbOptions.length" v-model="tab.db" :options="dbOptions" size="small" class="w-24" aria-label="Database" />
        <InputNumber v-else v-model="tab.db" :min="0" :use-grouping="false" size="small" input-class="w-16" aria-label="Database" />
      </label>
      <span v-if="!dbOptions.length" class="kh-muted text-[11px]">database count unknown</span>
      <span class="flex-1" />
      <span class="kh-muted text-[11px]">{{ isMac ? '⌘' : 'Ctrl' }}+Enter to run · one command per line</span>
    </div>

    <div class="flex gap-2 border-b p-3" style="border-color: var(--kh-border)">
      <Textarea
        v-model="input"
        rows="3"
        auto-resize
        class="kh-mono flex-1 text-[13px]"
        placeholder='GET "key with spaces"   ·   SET k "\x00\xff"   ·   HGETALL user:1'
        spellcheck="false"
        aria-label="Command input"
        @keydown="onKey"
      />
      <div class="flex flex-col gap-2">
        <Button label="Run" icon="pi pi-play" :disabled="!input.trim() || !!running" @click="run" />
        <Button v-if="running" label="Cancel" icon="pi pi-stop" severity="danger" outlined @click="cancel" />
      </div>
    </div>

    <div class="min-h-0 flex-1 overflow-y-auto p-3">
      <div v-if="entries.length === 0" class="kh-muted p-6 text-center">
        Run a command to see typed results. Values are binary-safe: switch any value between text, escaped, hex and base64.
      </div>
      <section v-for="e in entries" :key="e.id" class="kh-panel mb-3 rounded border" :aria-busy="e.running">
        <header class="flex items-center gap-2 border-b px-3 py-1.5 text-[11px]" style="border-color: var(--kh-border)">
          <span class="kh-muted">{{ e.at.toLocaleTimeString() }}</span>
          <span class="kh-muted">db {{ e.db }}</span>
          <i v-if="e.running" class="pi pi-spin pi-spinner" />
        </header>
        <div class="flex flex-col gap-2 px-3 py-2">
          <ErrorBox v-if="e.error" :error="e.error" />
          <template v-for="(line, i) in commandLines(e.text)" :key="i">
            <div class="kh-mono font-semibold">› {{ line }}</div>
            <div v-if="e.items && e.items[i]" class="pl-4">
              <template v-if="e.items[i]!.status === 'ok'">
                <ValueView :value="(e.items[i] as Extract<ScriptItem, { status: 'ok' }>).response.value" />
                <div class="kh-muted mt-1 text-[10px]">
                  {{ (e.items[i] as Extract<ScriptItem, { status: 'ok' }>).response.duration_ms.toFixed(2) }} ms ·
                  {{ (e.items[i] as Extract<ScriptItem, { status: 'ok' }>).response.response_bytes }} B ·
                  {{ (e.items[i] as Extract<ScriptItem, { status: 'ok' }>).response.target }} ·
                  {{ (e.items[i] as Extract<ScriptItem, { status: 'ok' }>).response.classification.risk }}
                </div>
              </template>
              <ErrorBox v-else :error="(e.items[i] as Extract<ScriptItem, { status: 'err' }>).error" />
            </div>
            <div v-else-if="e.items && !e.items[i]" class="kh-muted pl-4 italic">not run (stopped after previous result)</div>
          </template>
        </div>
      </section>
    </div>
  </div>
</template>
