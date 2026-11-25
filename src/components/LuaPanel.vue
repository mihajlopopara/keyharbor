<script setup lang="ts">
// Lua scripting: edit, run (EVAL / EVAL_RO / EVALSHA), SCRIPT LOAD, and a
// local library of saved scripts (SQLite, shared by all connections).
// A mutating script is never re-run automatically after an unknown outcome.
import { computed, onMounted, ref } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import Textarea from 'primevue/textarea'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ExecResponse } from '@/lib/bindings/ExecResponse'
import type { SavedScript } from '@/lib/bindings/SavedScript'
import { ipc } from '@/lib/ipc'
import type { OpenTab } from '@/stores/connections'
import CodeEditor from './CodeEditor.vue'
import SplitPane from './SplitPane.vue'
import ValueView from './ValueView.vue'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ tab: OpenTab }>()
const confirm = useConfirm()
const toast = useToast()

const scripts = ref<SavedScript[]>([])
const current = ref<SavedScript>(blank())
const keysText = ref('')
const argsText = ref('')
const result = ref<ExecResponse | null>(null)
const error = ref<EngineError | null>(null)
const running = ref(false)
const sha = ref<string | null>(null)
const filter = ref('')

function blank(): SavedScript {
  return { id: '', name: 'Untitled script', body: "-- KEYS[1], ARGV[1]\nreturn redis.call('GET', KEYS[1])\n", keys: [], args: [], updated_at: 0 }
}

const lines = (s: string) => s.split('\n').map((x) => x.trim()).filter((x) => x.length > 0)
const isProd = computed(() => props.tab.profile.environment === 'production')
const readOnly = computed(() => props.tab.session.read_only)
const visible = computed(() => scripts.value.filter((s) => s.name.toLowerCase().includes(filter.value.toLowerCase())))

async function refresh() {
  scripts.value = await ipc.scriptsList()
}
onMounted(refresh)

function open(s: SavedScript) {
  current.value = JSON.parse(JSON.stringify(s))
  keysText.value = s.keys.join('\n')
  argsText.value = s.args.join('\n')
  sha.value = null
  result.value = null
  error.value = null
}

async function save(asNew = false) {
  const s: SavedScript = { ...current.value, keys: lines(keysText.value), args: lines(argsText.value) }
  if (asNew) {
    s.id = ''
    s.name = `${s.name} (copy)`
  }
  try {
    current.value = await ipc.scriptSave(s)
    await refresh()
    toast.add({ severity: 'success', summary: `Saved “${current.value.name}”`, life: 2500 })
  } catch (e) {
    error.value = e as EngineError
  }
}

function remove(s: SavedScript) {
  confirm.require({
    header: 'Delete saved script',
    message: `Delete “${s.name}” from the local library? This does not affect any server.`,
    acceptProps: { label: 'Delete', severity: 'danger', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: async () => {
      await ipc.scriptDelete(s.id)
      if (current.value.id === s.id) current.value = blank()
      await refresh()
    },
  })
}

function confirmProd(what: string): Promise<boolean> {
  if (!isProd.value) return Promise.resolve(true)
  return new Promise((resolve) =>
    confirm.require({
      header: 'Run script on PRODUCTION',
      message: `${what} on ${props.tab.profile.name} (db ${props.tab.db}). A script can modify data.`,
      acceptProps: { label: 'Run on production', severity: 'danger', size: 'small' },
      rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
      accept: () => resolve(true),
      reject: () => resolve(false),
      onHide: () => resolve(false),
    }),
  )
}

async function exec(args: string[]) {
  running.value = true
  result.value = null
  error.value = null
  try {
    result.value = await ipc.exec({
      request_id: crypto.randomUUID(),
      connection_id: props.tab.session.connection_id,
      db: props.tab.db,
      args: args.map((text) => ({ text })),
      timeout_ms: null,
    })
  } catch (e) {
    error.value = e as EngineError
  } finally {
    running.value = false
  }
}

async function run(mode: 'eval' | 'ro' | 'sha') {
  const keys = lines(keysText.value)
  const argv = lines(argsText.value)
  const ro = mode === 'ro' || readOnly.value
  if (!ro && !(await confirmProd(mode === 'sha' ? 'EVALSHA' : 'EVAL'))) return
  if (mode === 'sha' && sha.value) {
    await exec([ro ? 'EVALSHA_RO' : 'EVALSHA', sha.value, String(keys.length), ...keys, ...argv])
  } else {
    await exec([ro ? 'EVAL_RO' : 'EVAL', current.value.body, String(keys.length), ...keys, ...argv])
  }
}

async function load() {
  await exec(['SCRIPT', 'LOAD', current.value.body])
  const v = result.value?.value
  if (v?.t === 'bulk') sha.value = atob(v.v.b64)
  else if (v?.t === 'simple') sha.value = v.v
}
</script>

<template>
  <SplitPane :initial="220" :min="160" storage-key="lua-library">
    <template #first>
      <div class="flex h-full flex-col border-r kh-border" style="background: var(--kh-sidebar)">
        <div class="flex items-center gap-1 p-1.5">
          <InputText v-model="filter" size="small" class="min-w-0 flex-1" placeholder="Saved scripts" aria-label="Filter saved scripts" />
          <Button icon="pi pi-plus" text size="small" aria-label="New script" v-tooltip.bottom="'New script'" @click="open(blank())" />
        </div>
        <ul class="flex-1 overflow-y-auto">
          <li v-if="!scripts.length" class="kh-muted p-3 text-center text-[11px]">No saved scripts yet. Write one and click Save.</li>
          <li
            v-for="s in visible"
            :key="s.id"
            class="kh-row group"
            :class="{ 'kh-selected': s.id === current.id }"
            @click="open(s)"
          >
            <i class="pi pi-code text-[10px]" style="color: var(--kh-accent)" />
            <span class="min-w-0 flex-1 truncate">{{ s.name }}</span>
            <button type="button" class="kh-muted hidden group-hover:inline" aria-label="Delete script" @click.stop="remove(s)"><i class="pi pi-trash text-[10px]" /></button>
          </li>
        </ul>
      </div>
    </template>
    <template #second>
      <div class="flex h-full min-h-0 flex-col">
        <div class="kh-toolbar flex h-8 shrink-0 items-center gap-1.5 border-b px-2">
          <InputText v-model="current.name" size="small" class="w-48" aria-label="Script name" />
          <Button label="Save" size="small" severity="secondary" @click="save()" />
          <Button label="Save as" size="small" severity="secondary" text :disabled="!current.id" @click="save(true)" />
          <span class="mx-1 h-4 w-px" style="background: var(--kh-border)" />
          <Button :label="readOnly ? 'Run (EVAL_RO)' : 'Run'" icon="pi pi-play" size="small" :loading="running" @click="run('eval')" />
          <Button v-if="!readOnly" label="Run read-only" size="small" severity="secondary" v-tooltip.bottom="'EVAL_RO (Redis 7+): the server rejects writes'" @click="run('ro')" />
          <Button label="SCRIPT LOAD" size="small" severity="secondary" text :disabled="readOnly" @click="load" />
          <Button v-if="sha" label="Run by SHA" size="small" severity="secondary" text @click="run('sha')" />
          <span v-if="sha" class="kh-mono kh-muted truncate text-[10.5px]">SHA {{ sha }}</span>
        </div>
        <div class="min-h-0 flex-1">
          <SplitPane direction="vertical" :initial="260" :min="80" storage-key="lua-editor">
            <template #first>
              <div class="flex h-full min-h-0">
                <div class="min-w-0 flex-1"><CodeEditor v-model="current.body" language="lua" aria-label="Lua script" @run="run('eval')" /></div>
                <div class="flex w-56 shrink-0 flex-col gap-1 border-l kh-border p-2" style="background: var(--kh-sidebar)">
                  <label class="kh-section" for="lua-keys">KEYS — one per line</label>
                  <Textarea id="lua-keys" v-model="keysText" rows="4" class="kh-mono text-[11.5px]" spellcheck="false" />
                  <label class="kh-section mt-1" for="lua-args">ARGV — one per line</label>
                  <Textarea id="lua-args" v-model="argsText" rows="4" class="kh-mono text-[11.5px]" spellcheck="false" />
                  <p class="kh-muted mt-1 text-[10.5px]">Saved with the script. ⌘/Ctrl+Enter runs.</p>
                </div>
              </div>
            </template>
            <template #second>
              <div class="h-full overflow-auto p-2">
                <ErrorBox v-if="error" :error="error" />
                <template v-else-if="result">
                  <ValueView :value="result.value" />
                  <div class="kh-muted mt-1 text-[10px]">{{ result.duration_ms.toFixed(2) }} ms · {{ result.response_bytes }} B</div>
                </template>
                <p v-else class="kh-muted p-3 text-center">Script output appears here.</p>
              </div>
            </template>
          </SplitPane>
        </div>
      </div>
    </template>
  </SplitPane>
</template>
