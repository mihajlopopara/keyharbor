<script setup lang="ts">
// Export: .khsnap copy, RESP for redis-cli --pipe, or NDJSON. Rust
// opens the native save dialog; the webview never sees a path.
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import RadioButton from 'primevue/radiobutton'
import { useToast } from 'primevue/usetoast'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ExportFormat } from '@/lib/bindings/ExportFormat'
import type { ExportReport } from '@/lib/bindings/ExportReport'
import type { RespLevel } from '@/lib/bindings/RespLevel'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { ipc } from '@/lib/ipc'
import { displayBytes, formatBytes } from '@/lib/keys'
import { focusPrimary, useEnterKey } from '@/lib/dialogKeys'
import { fmt, OMIT_TEXT, omissionSummary, seconds, shortHash } from '@/lib/snapshots'
import { useProfiles } from '@/stores/profiles'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ snapshot: SnapshotSummary; format: ExportFormat }>()
const emit = defineEmits<{ close: [] }>()
const toast = useToast()
const profiles = useProfiles()

type Phase = 'options' | 'writing' | 'report' | 'error'
const phase = ref<Phase>('options')
const format = ref<ExportFormat>(props.format)
const level = ref<RespLevel>('r74')
const busy = ref(false)
const note = ref('')
const report = ref<ExportReport | null>(null)
const error = ref<EngineError | null>(null)
const progress = ref({ count: 0, total: 0, bytes: 0, bytesTotal: 0 })
let requestId = ''
let timer: ReturnType<typeof setInterval> | undefined
onBeforeUnmount(() => clearInterval(timer))

const formats: { value: ExportFormat; label: string }[] = [
  { value: 'khsnap', label: 'KeyHarbor snapshot (.khsnap)' },
  { value: 'resp', label: 'Redis commands for redis-cli --pipe (.resp)' },
  { value: 'ndjson', label: 'NDJSON, one key per line (.ndjson)' },
]
const levels = computed<{ value: RespLevel; label: string; hint: string; disabled?: string }[]>(() => [
  { value: 'r74', label: 'Redis 7.4 or newer', hint: 'includes hash-field TTLs' },
  { value: 'r70', label: 'Redis 7.0 – 7.2', hint: 'no hash-field TTLs' },
  { value: 'r62', label: 'Redis 6.2', hint: 'no hash-field TTLs; streams without ENTRIESREAD, ENTRIESADDED, MAXDELETEDID' },
  {
    value: 'same',
    label: `Same version as the source (Redis ${props.snapshot.server_version ?? '?'})`,
    hint: 'also writes module keys as RESTORE … REPLACE ABSTTL',
    disabled: props.snapshot.server_version ? undefined : 'The source server version is unknown',
  },
])
const isProdSource = computed(() => profiles.byId.get(props.snapshot.source_profile_id)?.environment === 'production')

// Module keys (DUMP records) are left out below the "same version" level.
const moduleKeys = ref(0)
onMounted(async () => {
  const r = await ipc.snapshotKeys({ snapshot_id: props.snapshot.id, search: null, type_filter: 'module', skipped: false, offset: 0, limit: 1 }).catch(() => null)
  moduleKeys.value = r?.matching ?? 0
})

async function run() {
  if (phase.value !== 'options' || busy.value) return
  busy.value = true
  note.value = ''
  requestId = crypto.randomUUID()
  timer = setInterval(async () => {
    const p = await ipc.snapshotProgress(requestId).catch(() => null)
    if (!p) return
    progress.value = { count: p.count, total: p.total, bytes: p.bytes, bytesTotal: p.bytes_total }
    if (phase.value === 'options') phase.value = 'writing'
  }, 200)
  try {
    const r = await ipc.snapshotExport({ request_id: requestId, snapshot_id: props.snapshot.id, format: format.value, resp_level: format.value === 'resp' ? level.value : null, strip_source: false })
    if (r) {
      report.value = r
      phase.value = 'report'
    } else phase.value = 'options' // native dialog cancelled: nothing to show
  } catch (e) {
    const err = e as EngineError
    if (err.kind === 'cancelled') {
      note.value = 'Export stopped. The partial file was deleted.'
      phase.value = 'options'
    } else {
      error.value = err
      phase.value = 'error'
    }
  } finally {
    clearInterval(timer)
    busy.value = false
  }
}
useEnterKey((e) => {
  if (phase.value === 'options') {
    e.preventDefault()
    run()
  }
})
watch(phase, (p) => focusPrimary(p))
const pct = computed(() => {
  const p = progress.value
  if (p.total) return Math.min(100, (p.count / p.total) * 100)
  return p.bytesTotal ? Math.min(100, (p.bytes / p.bytesTotal) * 100) : 0
})
function stop() {
  ipc.cancel(requestId)
}
function close() {
  if (phase.value === 'writing') return
  emit('close')
}
const reportText = computed(() => {
  const r = report.value
  if (!r) return ''
  const lines = [`Exported ${fmt(r.keys)} keys to ${r.file_name} (${formatBytes(r.size_bytes)}) in ${seconds(r.duration_ms)}.`]
  if (r.sha256_matches !== null) lines.push(r.sha256_matches ? 'SHA-256 matches the library file.' : 'SHA-256 does NOT match the library file.')
  const sum = omissionSummary(r)
  if (sum) lines.push(sum)
  for (const o of r.omitted) lines.push(`  ${displayBytes(o.key)} — ${OMIT_TEXT[o.reason]}`)
  return lines.join('\n')
})
async function copyReport() {
  try {
    await navigator.clipboard.writeText(reportText.value)
    toast.add({ severity: 'success', summary: 'Report copied', life: 1500 })
  } catch {
    toast.add({ severity: 'warn', summary: 'Clipboard not available', life: 3000 })
  }
}
</script>

<template>
  <Dialog
    :visible="true"
    modal
    :header="`Export · ${snapshot.name}`"
    :closable="phase !== 'writing'"
    :style="{ width: '560px', height: '460px' }"
    :pt="{ root: { 'data-kh-dialog-phase': phase }, content: { class: 'flex-1 min-h-0 overflow-y-auto' }, footer: { class: 'h-[52px] shrink-0' }, title: { class: 'truncate' } }"
    @update:visible="close"
  >
    <div class="flex flex-col gap-2.5 text-[12px]">
      <template v-if="phase === 'options'">
        <div class="flex gap-2">
          <span class="kh-label w-12 shrink-0 pt-0.5 text-left">Format</span>
          <div class="flex flex-col gap-1">
            <label v-for="f in formats" :key="f.value" class="flex items-center gap-2"><RadioButton v-model="format" :value="f.value" size="small" />{{ f.label }}</label>
          </div>
        </div>
        <div class="border-t kh-border pt-2">
          <p v-if="format === 'khsnap'">An exact copy of the snapshot file (SHA-256 <span class="kh-mono">{{ shortHash(snapshot.file_hash) }}</span>). Import it into KeyHarbor on any computer.</p>
          <div v-else-if="format === 'resp'" class="flex flex-col gap-1.5">
            <span class="kh-label text-left">Target server</span>
            <label v-for="l in levels" :key="l.value" class="flex items-start gap-2 text-[11.5px]" :class="{ 'opacity-50': l.disabled }" :title="l.disabled">
              <RadioButton v-model="level" :value="l.value" size="small" :disabled="!!l.disabled" class="mt-0.5" />
              <span>{{ l.label }} <span class="kh-muted">— {{ l.hint }}</span></span>
            </label>
            <p class="text-amber-600"><b>Each key is deleted (DEL) and then rewritten</b>, so running this file replaces these keys on the target.</p>
            <p class="kh-muted text-[11px]">Expiry is kept as the original expiry time (PEXPIREAT). Keys whose expiry has passed are left out and listed. Run it with: <span class="kh-mono kh-selectable">redis-cli -h &lt;host&gt; -p &lt;port&gt; -n &lt;db&gt; --pipe &lt; file.resp</span></p>
            <p v-if="moduleKeys > 0 && level !== 'same'" class="kh-muted text-[11px]">{{ fmt(moduleKeys) }} module keys are left out for this target level.</p>
          </div>
          <p v-else>Line 1 is a header, then one JSON object per key, then a trailer with counts and a SHA-256 of the lines before it. Bytes that are not valid UTF-8 are written as <span class="kh-mono">{"$b64": "…"}</span>.</p>
        </div>
        <div class="rounded border border-amber-500 px-2 py-1" role="alert">
          <i class="pi pi-exclamation-triangle mr-1 text-[10px] text-amber-600" /><b>This file contains your data in readable form.</b>
          <div v-if="isProdSource">It comes from a production connection.</div>
        </div>
      </template>
      <template v-else-if="phase === 'writing'">
        <div class="mt-6 h-2 overflow-hidden rounded-full" style="background: var(--kh-bar-track)"><div class="h-full rounded-full transition-[width]" :style="{ width: `${pct}%`, background: 'var(--kh-accent)' }" /></div>
        <span v-if="progress.total">Writing… {{ fmt(progress.count) }} of {{ fmt(progress.total) }} keys · {{ formatBytes(progress.bytes) }}</span>
        <span v-else>Writing… {{ formatBytes(progress.bytes) }}{{ progress.bytesTotal ? ` of ${formatBytes(progress.bytesTotal)}` : '' }}</span>
      </template>
      <template v-else-if="phase === 'report' && report">
        <p class="flex items-start gap-2 pt-2"><i class="pi pi-check-circle mt-0.5" style="color: var(--kh-env-dev)" /><span><b>Exported {{ fmt(report.keys) }} keys</b> to <span class="kh-mono">{{ report.file_name }}</span> ({{ formatBytes(report.size_bytes) }}) in {{ seconds(report.duration_ms) }}.</span></p>
        <p v-if="report.sha256_matches === true">SHA-256 matches the library file.</p>
        <p v-else-if="report.sha256_matches === false" style="color: var(--kh-danger)">SHA-256 does not match the library file.</p>
        <template v-if="report.omitted.length">
          <p>{{ omissionSummary(report) }}</p>
          <div class="max-h-40 overflow-y-auto rounded-md border kh-border">
            <div v-for="(o, i) in report.omitted" :key="i" class="kh-row">
              <span class="kh-muted w-48 shrink-0 truncate text-[10.5px]" :title="OMIT_TEXT[o.reason]">{{ OMIT_TEXT[o.reason] }}</span>
              <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(o.key)">{{ displayBytes(o.key) }}</span>
            </div>
          </div>
        </template>
      </template>
      <template v-else-if="phase === 'error' && error">
        <b class="pt-2">Export failed.</b>
        <ErrorBox :error="error" />
      </template>
    </div>
    <template #footer>
      <div class="flex w-full items-center gap-2">
        <span v-if="phase === 'options' && note" class="kh-muted min-w-0 truncate text-[11px]">{{ note }}</span>
        <Button v-if="phase === 'report'" label="Copy report" icon="pi pi-copy" size="small" text severity="secondary" @click="copyReport" />
        <span class="flex-1" />
        <template v-if="phase === 'options'">
          <Button label="Cancel" size="small" severity="secondary" text @click="emit('close')" />
          <Button label="Choose file and export…" icon="pi pi-file-export" size="small" autofocus :loading="busy" @click="run" />
        </template>
        <Button v-else-if="phase === 'writing'" label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
        <Button v-else label="Close" size="small" @click="emit('close')" />
      </div>
    </template>
  </Dialog>
</template>
