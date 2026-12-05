<script setup lang="ts">
// Take snapshot: setup → listing → reading → (stopped) → result | error.
// Fixed 560×540 so the footer buttons never move (UI-E2E).
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import InputNumber from 'primevue/inputnumber'
import InputText from 'primevue/inputtext'
import Panel from 'primevue/panel'
import RadioButton from 'primevue/radiobutton'
import Select from 'primevue/select'
import Textarea from 'primevue/textarea'
import { useToast } from 'primevue/usetoast'
import type { CaptureScope } from '@/lib/bindings/CaptureScope'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { SnapshotHeader } from '@/lib/bindings/SnapshotHeader'
import type { SnapshotKeyRow } from '@/lib/bindings/SnapshotKeyRow'
import type { SnapshotSummary } from '@/lib/bindings/SnapshotSummary'
import { ipc } from '@/lib/ipc'
import { envMeta } from '@/lib/env'
import { displayBytes, formatBytes, KEY_TYPES } from '@/lib/keys'
import { completenessLines, defaultName, fmt, MiB, seconds, SKIP_META, skipText } from '@/lib/snapshots'
import type { OpenTab } from '@/stores/connections'
import { focusPrimary, useEnterKey } from '@/lib/dialogKeys'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ tab: OpenTab; scope: CaptureScope; sourceLabel?: string; keyText?: string }>()
const emit = defineEmits<{ close: [createdId: string | null]; open: [id: string] }>()
const toast = useToast()

type Phase = 'setup' | 'listing' | 'reading' | 'stopped' | 'result' | 'error'
const phase = ref<Phase>('setup')
const isCluster = computed(() => props.tab.profile.topology === 'cluster')
const isProd = computed(() => props.tab.profile.environment === 'production')
const env = computed(() => envMeta(props.tab.profile.environment))
const db = computed(() => (isCluster.value ? 0 : props.tab.db))

// ---- setup
type ScopeKind = 'db' | 'pattern' | 'key'
const scopeKind = ref<ScopeKind>(props.scope.kind)
const pattern = ref(props.scope.kind === 'pattern' && 'text' in props.scope.pattern ? props.scope.pattern.text : '')
const typeFilter = ref<string>(props.scope.kind === 'pattern' ? (props.scope.type_filter ?? 'all') : 'all')
const typeOptions = [{ label: 'All types', value: 'all' }, ...KEY_TYPES.map((t) => ({ label: t, value: t }))]
const scope = computed<CaptureScope>(() => {
  if (scopeKind.value === 'key' && props.scope.kind === 'key') return props.scope
  if (scopeKind.value === 'pattern') return { kind: 'pattern', pattern: { text: pattern.value }, type_filter: typeFilter.value === 'all' ? null : typeFilter.value }
  return { kind: 'db' }
})
const openedAt = Date.now()
const name = ref('')
const nameEdited = ref(false)
watch(
  scope,
  (s) => {
    if (!nameEdited.value) name.value = defaultName(s, db.value, openedAt, isCluster.value, props.keyText ?? '')
  },
  { immediate: true },
)
const note = ref('')
const maxKeys = ref<number | null>(100_000)
const maxMiB = ref<number | null>(64)
const perRead = ref<number | null>(10_000)
const limitsOk = computed(
  () => inRange(maxKeys.value, 1, 1_000_000) && inRange(maxMiB.value, 1, 512) && inRange(perRead.value, 1000, 100_000),
)
function inRange(v: number | null, lo: number, hi: number) {
  return v !== null && Number.isInteger(v) && v >= lo && v <= hi
}
const limitSummary = computed(() => `${fmt(maxKeys.value ?? 0)} keys · ${fmt(maxMiB.value ?? 0)} MiB per value · ${fmt(perRead.value ?? 0)} per read`)

// Estimate: DBSIZE (all primaries on Cluster), the same call as the db selector.
const estimate = ref<number | null>(null)
const estimateState = ref<'counting' | 'ok' | 'denied'>('counting')
const primaries = ref(1)
onMounted(async () => {
  const req = { request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: isCluster.value ? null : db.value, args: [{ text: 'DBSIZE' }], timeout_ms: 5000 }
  try {
    const r = await ipc.exec(isCluster.value ? { ...req, target: { kind: 'all_primaries' } } : req)
    if (r.value.t === 'int') estimate.value = Number(r.value.v)
    else if (r.value.t === 'map') {
      primaries.value = r.value.entries.length
      estimate.value = r.value.entries.reduce((n, [, v]) => n + (v.t === 'int' ? Number(v.v) : 0), 0)
    } else if (r.value.t === 'error') throw r.value
    estimateState.value = estimate.value === null ? 'denied' : 'ok'
  } catch {
    estimateState.value = 'denied'
  }
})
const estimateText = computed(() => {
  if (scopeKind.value === 'key') return '1 key.'
  if (estimateState.value === 'counting') return 'Counting keys…'
  if (estimateState.value === 'denied') return 'Key count unavailable (DBSIZE not permitted for this user).'
  const n = fmt(estimate.value ?? 0)
  if (scopeKind.value === 'pattern') return `Up to ${n} keys (the size of ${isCluster.value ? 'the cluster' : `db ${db.value}`}). The exact number is known once the key list is collected.`
  return isCluster.value ? `About ${n} keys on ${primaries.value} primaries (DBSIZE).` : `About ${n} keys in db ${db.value} (DBSIZE).`
})
const overLimit = computed(() => scopeKind.value === 'db' && estimate.value !== null && maxKeys.value !== null && estimate.value > maxKeys.value)
const startDisabled = computed(() => {
  if (!name.value.trim()) return 'Enter a name.'
  if (scopeKind.value === 'pattern' && !pattern.value.trim()) return 'Enter a pattern.'
  if (!limitsOk.value) return 'Limits out of range'
  return ''
})
const stoppedNote = ref('')

// ---- run
let requestId = ''
let timer: ReturnType<typeof setInterval> | undefined
const progress = ref({ count: 0, total: 0, bytes: 0 })
onBeforeUnmount(() => clearInterval(timer))
const result = ref<SnapshotSummary | null>(null)
const header = ref<SnapshotHeader | null>(null)
const skippedRows = ref<SnapshotKeyRow[]>([])
const error = ref<EngineError | null>(null)
async function start() {
  if (startDisabled.value || phase.value !== 'setup') return
  stoppedNote.value = ''
  requestId = crypto.randomUUID()
  phase.value = 'listing'
  progress.value = { count: 0, total: 0, bytes: 0 }
  timer = setInterval(async () => {
    const p = await ipc.snapshotProgress(requestId).catch(() => null)
    if (!p) return
    progress.value = { count: p.count, total: p.total, bytes: p.bytes }
    if (p.phase === 'reading' && phase.value === 'listing') phase.value = 'reading'
  }, 200)
  try {
    const s = await ipc.snapshotCapture({
      request_id: requestId,
      connection_id: props.tab.session.connection_id,
      db: isCluster.value ? null : db.value,
      scope: scope.value,
      name: name.value.trim(),
      note: note.value.trim() || null,
      limits: { max_keys: maxKeys.value!, max_value_bytes: maxMiB.value! * MiB, page_elements: perRead.value! },
    })
    result.value = s
    header.value = await ipc.snapshotOpen(s.id).catch(() => null)
    if (header.value && header.value.completeness.skipped && s.state === 'incomplete') {
      skippedRows.value = (await ipc.snapshotKeys({ snapshot_id: s.id, search: null, type_filter: null, skipped: true, offset: 0, limit: 200 }).catch(() => null))?.rows ?? []
    }
    phase.value = s.state === 'stopped' ? 'stopped' : 'result'
  } catch (e) {
    const err = e as EngineError
    if (err.kind === 'cancelled') {
      stoppedNote.value = 'Stopped before any values were read. Nothing was saved.'
      phase.value = 'setup'
    } else {
      error.value = err
      phase.value = 'error'
    }
  } finally {
    clearInterval(timer)
  }
}
function stop() {
  ipc.cancel(requestId)
}
async function discard() {
  if (!result.value) return
  await ipc.snapshotDelete(result.value.id).catch(() => undefined)
  toast.add({ severity: 'info', summary: 'Snapshot discarded', life: 3000 })
  result.value = null
  emit('close', null)
}
function keep() {
  phase.value = 'result'
}
function close() {
  if (phase.value === 'listing' || phase.value === 'reading') return
  if (phase.value === 'stopped') return keep() // Esc = Keep: nothing is lost
  emit('close', result.value?.id ?? null)
}
function retry() {
  error.value = null
  phase.value = 'setup'
}
function openIt() {
  if (result.value) emit('open', result.value.id)
}
useEnterKey((e) => {
  if (phase.value === 'setup') {
    e.preventDefault()
    start()
  } else if (phase.value === 'result') {
    e.preventDefault()
    openIt()
  } else if (phase.value === 'stopped') {
    e.preventDefault()
    keep()
  }
})
watch(phase, (p) => p !== 'setup' && focusPrimary(p))
const pct = computed(() => (progress.value.total ? Math.min(100, (progress.value.count / progress.value.total) * 100) : 0))
const scopeSummary = computed(() => {
  const s = scope.value
  const what = s.kind === 'db' ? (isCluster.value ? 'whole cluster' : 'whole database') : s.kind === 'key' ? `key ${props.keyText ?? ''}` : `keys matching ${pattern.value}${typeFilter.value !== 'all' ? ` · ${typeFilter.value}` : ''}`
  return `${name.value} · ${what} · ${isCluster.value ? 'all primaries' : `db ${db.value}`}`
})
const resultLines = computed(() => (header.value ? completenessLines(header.value) : { lines: [], muted: [] }))
const titleOf = computed(() => {
  const s = result.value
  if (!s) return null
  if (s.state === 'complete') return { icon: 'pi-check-circle', color: 'var(--kh-env-dev)', text: 'Snapshot saved' }
  if (s.state === 'incomplete') return { icon: 'pi-exclamation-triangle', color: 'var(--kh-env-stg)', text: 'Snapshot saved, incomplete' }
  if (s.state === 'truncated') return { icon: 'pi-ellipsis-h', color: 'var(--kh-env-stg)', text: `Snapshot saved, truncated at ${fmt(header.value?.limits.max_keys ?? s.planned_keys)} keys` }
  return { icon: 'pi-stop-circle', color: 'var(--kh-muted)', text: 'Stopped snapshot saved' }
})
const nameBox = ref<InstanceType<typeof InputText> | null>(null)
onMounted(() => {
  const el = (nameBox.value as unknown as { $el?: HTMLInputElement } | null)?.$el
  setTimeout(() => {
    el?.focus()
    el?.select()
  }, 150)
})
</script>

<template>
  <Dialog
    :visible="true"
    modal
    header="Take snapshot"
    :closable="phase !== 'listing' && phase !== 'reading'"
    :close-on-escape="phase !== 'listing' && phase !== 'reading'"
    :style="{ width: '560px', height: '540px' }"
    :pt="{ root: { 'data-kh-dialog-phase': phase }, content: { class: 'flex-1 min-h-0 overflow-y-auto' }, footer: { class: 'h-[52px] shrink-0' } }"
    @update:visible="close"
  >
    <div class="flex flex-col gap-2.5 text-[12px]">
      <div class="kh-muted flex flex-wrap items-center gap-1.5 text-[11px]">
        <span>{{ tab.profile.name }}</span>
        <span class="rounded px-1 text-[9.5px] font-bold text-white" :style="{ background: env.color }">{{ env.short }}</span>
        <span>· {{ isCluster ? 'all primaries' : `db ${db}` }} · {{ tab.session.server.server_name ?? 'redis' }} {{ tab.session.server.version ?? '?' }}</span>
        <template v-if="tab.session.read_only"><b class="text-amber-600">READ-ONLY</b><span>Capture works on read-only connections (it only reads).</span></template>
      </div>

      <!-- Setup -->
      <template v-if="phase === 'setup'">
        <label class="flex items-center gap-2">
          <span class="kh-label w-12 shrink-0 text-left">Name</span>
          <InputText ref="nameBox" v-model="name" size="small" class="min-w-0 flex-1" maxlength="200" autofocus aria-label="Snapshot name" @input="nameEdited = true" />
        </label>
        <div class="flex gap-2">
          <span class="kh-label w-12 shrink-0 pt-0.5 text-left">What</span>
          <div class="flex min-w-0 flex-1 flex-col gap-1.5">
            <label class="flex items-center gap-2"><RadioButton v-model="scopeKind" value="db" size="small" input-id="cap-db" />{{ isCluster ? 'Whole cluster (all primaries)' : `Whole database (db ${db})` }}</label>
            <div class="flex items-center gap-2">
              <RadioButton v-model="scopeKind" value="pattern" size="small" input-id="cap-pat" aria-label="Keys matching" />
              <label for="cap-pat" class="shrink-0">Keys matching</label>
              <InputText v-model="pattern" size="small" class="kh-mono min-w-0 flex-1" placeholder="user:*" aria-label="Pattern" spellcheck="false" @input="scopeKind = 'pattern'" />
              <Select v-model="typeFilter" :options="typeOptions" option-label="label" option-value="value" size="small" class="w-28 shrink-0" aria-label="Type" @change="scopeKind = 'pattern'" />
            </div>
            <span class="kh-muted pl-6 text-[10.5px]">SCAN MATCH glob. Plain search text becomes *text*.</span>
            <label v-if="props.scope.kind === 'key'" class="flex min-w-0 items-center gap-2"><RadioButton v-model="scopeKind" value="key" size="small" input-id="cap-key" />This key <span class="kh-mono min-w-0 truncate">{{ keyText }}</span></label>
          </div>
        </div>
        <div class="flex gap-2">
          <span class="kh-label w-12 shrink-0 text-left">Keys</span>
          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
            <span class="flex items-center gap-1.5"><i v-if="estimateState === 'counting' && scopeKind !== 'key'" class="pi pi-spin pi-spinner text-[10px]" />{{ estimateText }}</span>
            <span v-if="overLimit" class="text-amber-600">More keys than the limit ({{ fmt(maxKeys ?? 0) }}): the snapshot will be truncated. Raise the limit under Limits (at most 1,000,000).</span>
            <span class="kh-muted text-[11px]">Keys are read in batches over several seconds: the snapshot is not a point-in-time copy across keys.</span>
            <span v-if="tab.profile.topology === 'cluster' && tab.profile.cluster.read_from_replicas" class="kh-muted text-[11px]">Reads follow this connection's replica setting: the snapshot is labelled "from replica, may lag".</span>
          </div>
        </div>
        <Panel toggleable collapsed :pt="{ header: { class: 'py-1 px-2' }, content: { class: 'px-2 pb-2' }, root: { class: 'text-[11.5px]' } }">
          <template #header><span class="font-semibold">Limits</span><span class="kh-muted ml-2 truncate text-[11px]">{{ limitSummary }}</span></template>
          <div class="flex flex-col gap-1">
            <label class="flex items-center gap-2"><span class="kh-label w-40">Keys per snapshot</span><InputNumber v-model="maxKeys" size="small" :min="1" :max="1000000" :invalid="!inRange(maxKeys, 1, 1000000)" input-class="w-28" aria-label="Keys per snapshot" /></label>
            <label class="flex items-center gap-2"><span class="kh-label w-40">Largest value per key</span><InputNumber v-model="maxMiB" size="small" :min="1" :max="512" :invalid="!inRange(maxMiB, 1, 512)" input-class="w-28" aria-label="Largest value per key in MiB" /><span class="kh-muted">MiB</span></label>
            <label class="flex items-center gap-2"><span class="kh-label w-40">Elements per read command</span><InputNumber v-model="perRead" size="small" :min="1000" :max="100000" :invalid="!inRange(perRead, 1000, 100000)" input-class="w-28" aria-label="Elements per read command" /></label>
            <span class="kh-muted text-[10.5px]">Larger values are skipped and listed. Larger collections are read in pages of 1,000.</span>
          </div>
        </Panel>
        <label class="flex gap-2">
          <span class="kh-label w-12 shrink-0 pt-1 text-left">Note</span>
          <Textarea v-model="note" rows="2" auto-resize maxlength="2000" class="min-w-0 flex-1 text-[12px]" placeholder="Optional note, e.g. before deploy 412" aria-label="Note" />
        </label>
        <div v-if="isProd" class="border-l-[3px] px-2 py-1" style="border-color: var(--kh-env-prod); background: color-mix(in srgb, var(--kh-env-prod) 8%, transparent)">
          Capture only reads, but it reads every key in scope (about {{ fmt(scopeKind === 'key' ? 1 : (estimate ?? 0)) }} keys) and adds load to {{ tab.profile.name }} while it runs. You can stop it at any time.
        </div>
      </template>

      <!-- Listing / reading -->
      <template v-else-if="phase === 'listing' || phase === 'reading'">
        <div class="kh-muted truncate text-[11px]" :title="scopeSummary">{{ scopeSummary }}</div>
        <template v-if="phase === 'listing'">
          <div class="flex items-center gap-2 pt-4"><i class="pi pi-spin pi-spinner" /><span><b>Collecting the key list…</b> {{ fmt(progress.count) }} keys found{{ isCluster ? ` on ${primaries} primaries` : '' }}</span></div>
          <span class="kh-muted text-[11px]">Keys created after the list is collected are not captured.</span>
        </template>
        <template v-else>
          <div class="mt-4 h-2 overflow-hidden rounded-full" style="background: var(--kh-bar-track)"><div class="h-full rounded-full transition-[width]" :style="{ width: `${pct}%`, background: 'var(--kh-accent)' }" /></div>
          <span><b>Reading values…</b> {{ fmt(progress.count) }} of {{ fmt(progress.total) }} keys · {{ formatBytes(progress.bytes) }} written</span>
          <span class="kh-muted text-[11px]">Stop finishes the current batch, then asks whether to keep what was captured.</span>
        </template>
      </template>

      <!-- Stopped: keep or discard -->
      <template v-else-if="phase === 'stopped' && result">
        <div class="flex items-start gap-2 pt-4">
          <i class="pi pi-stop-circle mt-0.5" />
          <div class="flex flex-col gap-1">
            <b>Stopped after {{ fmt(result.key_count) }} of {{ fmt(result.planned_keys) }} keys.</b>
            <span class="kh-muted">What you keep is marked Stopped. It can be compared and restored, but not used to delete extra keys (mirror).</span>
          </div>
        </div>
      </template>

      <!-- Result -->
      <template v-else-if="phase === 'result' && result && titleOf">
        <p class="flex items-center gap-2 pt-2 text-[13px] font-semibold"><i class="pi" :class="titleOf.icon" :style="{ color: titleOf.color }" />{{ titleOf.text }}</p>
        <span v-if="result.state === 'complete'">{{ fmt(result.key_count) }} keys · {{ formatBytes(result.size_bytes) }} · {{ seconds(result.duration_ms) }}</span>
        <span v-else-if="result.state === 'truncated'">More keys matched than the limit. Take another snapshot with a narrower pattern or a higher limit (at most 1,000,000).</span>
        <span v-else-if="result.state === 'stopped'">Stopped — {{ fmt(result.key_count) }} of {{ fmt(result.planned_keys) }} keys.</span>
        <div v-if="result.state === 'incomplete' && resultLines.lines.length" class="flex flex-col rounded border px-2 py-1 text-[11px]" style="border-color: var(--kh-env-stg)">
          <span v-for="l in resultLines.lines.filter((x) => !x.showSkipped)" :key="l.text" class="flex items-center gap-1.5"><i class="pi text-[10px]" :class="l.icon" style="color: var(--kh-env-stg)" />{{ l.text }}</span>
        </div>
        <div v-for="l in resultLines.muted" :key="l.text" class="text-[11px]" :class="l.tone === 'amber' ? 'text-amber-600' : 'kh-muted'">{{ l.text }}</div>
        <template v-if="skippedRows.length">
          <div class="max-h-40 overflow-y-auto rounded-md border kh-border">
            <div v-for="r in skippedRows" :key="r.key.b64" class="kh-row">
              <span class="w-32 shrink-0 truncate text-[10.5px]" :style="{ color: r.skipped_reason ? SKIP_META[r.skipped_reason].color : undefined }" :title="skipText(r.skipped_reason, r.skipped_detail)">{{ skipText(r.skipped_reason, r.skipped_detail) }}</span>
              <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(r.key)">{{ displayBytes(r.key) }}</span>
            </div>
          </div>
          <span v-if="result.planned_keys - result.key_count > skippedRows.length" class="kh-muted text-[11px]">… and {{ fmt(result.planned_keys - result.key_count - skippedRows.length) }} more. The full list is in the snapshot.</span>
        </template>
      </template>

      <!-- Error -->
      <template v-else-if="phase === 'error' && error">
        <b class="pt-2">Capture failed. Nothing was saved.</b>
        <ErrorBox :error="error" />
      </template>
    </div>

    <template #footer>
      <div class="flex w-full items-center gap-2">
        <span v-if="phase === 'setup' && stoppedNote" class="kh-muted min-w-0 truncate text-[11px]">{{ stoppedNote }}</span>
        <span class="flex-1" />
        <template v-if="phase === 'setup'">
          <Button label="Cancel" size="small" severity="secondary" text @click="emit('close', null)" />
          <span v-tooltip.top="startDisabled"><Button label="Start capture" icon="pi pi-camera" size="small" :disabled="!!startDisabled" data-kh-capture-start @click="start" /></span>
        </template>
        <Button v-else-if="phase === 'listing' || phase === 'reading'" label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
        <template v-else-if="phase === 'stopped'">
          <Button label="Discard" size="small" severity="secondary" text data-kh-capture-discard @click="discard" />
          <Button label="Keep as incomplete snapshot" size="small" autofocus data-kh-capture-keep @click="keep" />
        </template>
        <template v-else-if="phase === 'result'">
          <Button label="Close" size="small" severity="secondary" text @click="emit('close', result?.id ?? null)" />
          <Button label="Open snapshot" size="small" autofocus @click="openIt" />
        </template>
        <template v-else-if="phase === 'error'">
          <Button label="Close" size="small" severity="secondary" text @click="emit('close', null)" />
          <Button label="Try again" size="small" @click="retry" />
        </template>
      </div>
    </template>
  </Dialog>
</template>
