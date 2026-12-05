<script setup lang="ts">
// Bulk action on every key matching a pattern: preview first (the exact key
// list is stored by the engine), then run on that list only, with progress,
// a stop button and a report. Production asks to type the key count.
// Before the run an undo copy of the planned keys is saved.
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import InputNumber from 'primevue/inputnumber'
import InputText from 'primevue/inputtext'
import Checkbox from 'primevue/checkbox'
import Select from 'primevue/select'
import SelectButton from 'primevue/selectbutton'
import type { BulkAction } from '@/lib/bindings/BulkAction'
import type { BulkPlan } from '@/lib/bindings/BulkPlan'
import type { BulkReport } from '@/lib/bindings/BulkReport'
import type { EngineError } from '@/lib/bindings/EngineError'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { argText, displayBytes, formatTtl, typeColor } from '@/lib/keys'
import type { UndoUnavailable } from '@/lib/bindings/UndoUnavailable'
import { bulkOperationLabel, bulkToastSummary, confirmMatches, fmt as fmtN, typedCount } from '@/lib/snapshots'
import type { OpenTab } from '@/stores/connections'
import { useSnapshots } from '@/stores/snapshots'
import ErrorBox from './ErrorBox.vue'
import UndoCopyStep from './UndoCopyStep.vue'

export type BulkKind = BulkAction['kind']

const props = defineProps<{
  tab: OpenTab
  /** SCAN MATCH pattern (already escaped). */
  pattern: string
  /** What the user picked, for the header: "folder user:2" or "search …". */
  source: string
  typeFilter: string | null
  initialAction: BulkKind
}>()
const emit = defineEmits<{ close: [changed: boolean] }>()

const isProd = computed(() => props.tab.profile.environment === 'production')
const readOnly = computed(() => props.tab.session.read_only)
const isCluster = computed(() => props.tab.profile.topology === 'cluster')

type Phase = 'scanning' | 'preview' | 'saving' | 'undo_unavailable' | 'running' | 'report'
const phase = ref<Phase>('scanning')
const plan = ref<BulkPlan | null>(null)
const report = ref<BulkReport | null>(null)
const error = ref<EngineError | null>(null)
const progress = ref({ count: 0, total: 0 })
let requestId = ''
let timer: ReturnType<typeof setInterval> | undefined

function poll() {
  clearInterval(timer)
  timer = setInterval(async () => {
    const p = await ipc.bulkProgress(requestId).catch(() => null)
    if (p) progress.value = { count: p.count, total: p.total }
  }, 200)
}
onBeforeUnmount(() => clearInterval(timer))

async function preview() {
  phase.value = 'scanning'
  error.value = null
  progress.value = { count: 0, total: 0 }
  requestId = crypto.randomUUID()
  poll()
  try {
    plan.value = await ipc.bulkPlan({
      request_id: requestId,
      connection_id: props.tab.session.connection_id,
      db: props.tab.db,
      pattern: argText(props.pattern),
      type_filter: props.typeFilter,
      max_keys: null,
    })
    phase.value = 'preview'
  } catch (e) {
    error.value = e as EngineError
    phase.value = 'preview'
  } finally {
    clearInterval(timer)
  }
}
preview()

// ---- action
const action = ref<BulkKind>(props.initialAction)
const actionOptions = [
  { label: 'Delete', value: 'delete' },
  { label: 'Set TTL', value: 'expire' },
  { label: 'Remove TTL', value: 'persist' },
]
const ttlValue = ref<number | null>(1)
const ttlUnit = ref(3600)
const units = [
  { label: 'seconds', value: 1 },
  { label: 'minutes', value: 60 },
  { label: 'hours', value: 3600 },
  { label: 'days', value: 86400 },
]
const ttlMs = computed(() => Math.round((ttlValue.value ?? 0) * ttlUnit.value * 1000))
const bulkAction = computed<BulkAction>(() =>
  action.value === 'expire' ? { kind: 'expire', ttl_ms: ttlMs.value } : action.value === 'delete' ? { kind: 'delete' } : { kind: 'persist' },
)
const count = computed(() => plan.value?.total ?? 0)
const fmt = fmtN
const snap = useSnapshots()
snap.loadSettings()
const undoOn = computed(() => snap.undoOn())
const undoLimit = computed(() => snap.settings?.auto.max_keys ?? 100_000)
/** Known before the run: more keys than an undo copy may hold. */
const overUndoLimit = computed(() => undoOn.value && count.value > undoLimit.value)
const withoutUndo = ref(false)
const undoProgress = ref({ count: 0, total: 0, bytes: 0, bytesTotal: 0 })
const unavailable = ref<UndoUnavailable | null>(null)
const undoId = ref<string | null>(null)
const undoSkipped = ref(false)
const previewNote = ref('')
const verb = computed(() =>
  action.value === 'delete' ? `Delete ${fmt(count.value)} keys` : action.value === 'expire' ? `Set TTL ${formatTtl(ttlMs.value)} on ${fmt(count.value)} keys` : `Remove TTL from ${fmt(count.value)} keys`,
)
/** Production: type the number of keys to enable the button. */
const typed = ref('')
watch(action, () => (typed.value = ''))
const typedOk = computed(() => !isProd.value || confirmMatches(typed.value, count.value))
const canRun = computed(
  () =>
    phase.value === 'preview' &&
    !!plan.value &&
    count.value > 0 &&
    !readOnly.value &&
    (action.value !== 'expire' || ttlMs.value >= 1000) &&
    typedOk.value &&
    (!overUndoLimit.value || withoutUndo.value),
)
const runLabel = computed(() => (overUndoLimit.value ? `${verb.value} without undo` : verb.value))

async function runIt() {
  if (!plan.value || !canRun.value) return
  previewNote.value = ''
  undoId.value = null
  undoSkipped.value = false
  if (undoOn.value && !overUndoLimit.value) {
    phase.value = 'saving'
    unavailable.value = null
    withoutUndo.value = false
    undoProgress.value = { count: 0, total: count.value, bytes: 0, bytesTotal: 0 }
    requestId = crypto.randomUUID()
    clearInterval(timer)
    timer = setInterval(async () => {
      const p = await ipc.snapshotProgress(requestId).catch(() => null)
      if (p) undoProgress.value = { count: p.count, total: p.total || count.value, bytes: p.bytes, bytesTotal: p.bytes_total }
    }, 200)
    try {
      const r = await ipc.undoCapture({
        request_id: requestId,
        connection_id: props.tab.session.connection_id,
        db: null,
        source: { kind: 'bulk_plan', plan_id: plan.value.plan_id, action: bulkAction.value },
        operation_label: bulkOperationLabel(bulkAction.value, props.pattern, count.value),
      })
      clearInterval(timer)
      if (r.snapshot) {
        undoId.value = r.snapshot.id
        snap.bump()
      } else if (r.unavailable && r.unavailable.reason !== 'disabled') {
        unavailable.value = r.unavailable
        phase.value = 'undo_unavailable'
        return
      } else undoSkipped.value = false
    } catch (e) {
      clearInterval(timer)
      const err = e as EngineError
      phase.value = 'preview'
      if (err.kind === 'cancelled') previewNote.value = 'Stopped while saving the undo copy. Nothing was changed.'
      else error.value = err
      return
    }
  } else if (overUndoLimit.value) undoSkipped.value = true
  await doRun()
}
/** "Continue without undo" after the copy turned out unavailable. */
async function runWithoutUndo() {
  if (!withoutUndo.value) return
  undoSkipped.value = true
  await doRun()
}
async function doRun() {
  if (!plan.value) return
  phase.value = 'running'
  progress.value = { count: 0, total: count.value }
  requestId = crypto.randomUUID()
  poll()
  try {
    report.value = await ipc.bulkRun({
      request_id: requestId,
      connection_id: props.tab.session.connection_id,
      plan_id: plan.value.plan_id,
      action: bulkAction.value,
      confirmed_keys: isProd.value ? typedCount(typed.value) : null,
      batch_size: null,
    })
  } catch (e) {
    error.value = e as EngineError
  } finally {
    clearInterval(timer)
    phase.value = 'report'
  }
}

function again() {
  if (plan.value && !report.value) ipc.bulkDiscard(plan.value.plan_id).catch(() => undefined)
  plan.value = null
  report.value = null
  typed.value = ''
  withoutUndo.value = false
  previewNote.value = ''
  preview()
}

function stop() {
  ipc.cancel(requestId)
}

function close() {
  if (phase.value === 'scanning' || phase.value === 'running' || phase.value === 'saving') return // stop first
  if (plan.value && !report.value) ipc.bulkDiscard(plan.value.plan_id).catch(() => undefined)
  const r = report.value
  if (r && r.done > 0) {
    const where = `${props.source} · ${props.tab.profile.name} · ${isCluster.value ? 'all primaries' : `db ${props.tab.db}`}`
    snap.resultToast({ summary: bulkToastSummary(r.action, r.done), detail: where, snapshotId: undoId.value })
  }
  emit('close', !!r && r.done > 0)
}

const pct = computed(() => (progress.value.total ? Math.min(100, (progress.value.count / progress.value.total) * 100) : 0))
const reportRows = computed(() => {
  const r = report.value
  if (!r) return []
  const doneLabel = r.action.kind === 'delete' ? 'Deleted' : r.action.kind === 'expire' ? 'TTL set' : 'TTL removed'
  const unchangedLabel = r.action.kind === 'persist' ? 'Had no TTL / already gone' : 'Already gone'
  return [
    { label: doneLabel, n: r.done, color: 'var(--kh-env-dev)' },
    { label: unchangedLabel, n: r.unchanged, color: 'var(--kh-muted)' },
    { label: 'Failed', n: r.failed, color: 'var(--kh-danger)' },
    { label: 'Outcome unknown', n: r.outcome_unknown, color: 'var(--kh-env-stg)' },
    { label: 'Not attempted', n: r.not_attempted, color: 'var(--kh-muted)' },
  ].filter((x) => x.n > 0 || x.label === doneLabel)
})
</script>

<template>
  <Dialog :visible="true" modal :closable="phase !== 'scanning' && phase !== 'running' && phase !== 'saving'" :header="`Bulk action · ${source}`" class="w-[640px]" :pt="{ root: { 'data-kh-dialog-phase': phase } }" @update:visible="close">
    <div class="flex flex-col gap-3 text-[12px]">
      <div class="flex flex-wrap items-center gap-x-3 gap-y-1 kh-muted">
        <span>Pattern <span class="kh-mono kh-selectable" style="color: var(--kh-text)">{{ pattern }}</span></span>
        <span v-if="typeFilter">type <b>{{ typeFilter }}</b></span>
        <span>{{ tab.profile.name }} · {{ isCluster ? 'all primaries' : `db ${tab.db}` }}</span>
        <span v-if="isProd" class="rounded px-1.5 text-[10px] font-bold text-white" style="background: var(--kh-env-prod)">PRODUCTION</span>
      </div>

      <!-- Scanning -->
      <div v-if="phase === 'scanning'" class="flex items-center gap-2 py-6">
        <i class="pi pi-spin pi-spinner" />
        <span>Finding every matching key on the server… {{ fmt(progress.count) }} so far</span>
        <span class="flex-1" />
        <Button label="Stop" size="small" severity="secondary" @click="stop" />
      </div>

      <ErrorBox v-if="error" :error="error" />

      <!-- Preview -->
      <template v-if="plan && (phase === 'preview' || phase === 'running' || phase === 'saving' || phase === 'undo_unavailable')">
        <div class="rounded-md border kh-border p-2.5" style="background: var(--kh-sidebar)">
          <div class="flex items-baseline gap-2">
            <span class="text-[18px] font-bold tabular-nums">{{ fmt(plan.total) }}</span>
            <span>{{ plan.total === 1 ? 'key matches' : 'keys match' }} on the server now</span>
            <span class="kh-muted">({{ plan.duration_ms.toFixed(0) }} ms)</span>
          </div>
          <p v-if="plan.truncated" class="mt-1 text-amber-600">More keys match than one preview holds: this action covers the first {{ fmt(plan.total) }}. Run it again for the rest.</p>
          <p class="kh-muted mt-1">Only these keys are changed. Keys created after this preview are not touched; keys removed meanwhile are reported as already gone.</p>
          <div class="mt-2 flex flex-wrap gap-1.5">
            <span v-for="[t, n] in plan.by_type" :key="t" class="rounded px-1.5 text-[10.5px] font-semibold" :style="{ color: typeColor(t), border: `1px solid ${typeColor(t)}` }">{{ t }} {{ fmt(n) }}</span>
            <span class="kh-muted text-[10.5px]">· {{ fmt(plan.with_ttl) }} with TTL</span>
            <span v-for="[n, c] in plan.by_node" :key="n" class="kh-muted kh-mono text-[10.5px]">· {{ n }}: {{ fmt(c) }}</span>
          </div>
        </div>
        <div v-if="plan.samples.length" class="max-h-36 overflow-y-auto rounded-md border kh-border">
          <div v-for="(k, i) in plan.samples" :key="k.key.b64" class="kh-row" :style="{ background: i % 2 ? 'var(--kh-row-alt)' : 'transparent' }">
            <span class="w-12 shrink-0 text-[10px] font-semibold uppercase" :style="{ color: typeColor(k.key_type) }">{{ k.key_type }}</span>
            <span class="kh-mono min-w-0 flex-1 truncate">{{ displayBytes(k.key) }}</span>
            <span class="kh-muted w-14 shrink-0 text-right text-[10.5px]">{{ formatTtl(k.ttl_ms) }}</span>
          </div>
          <div v-if="plan.total > plan.samples.length" class="kh-muted px-2 py-0.5 text-[10.5px]">… and {{ fmt(plan.total - plan.samples.length) }} more (first {{ plan.samples.length }} by name shown)</div>
        </div>

        <div v-if="phase === 'preview' && plan.total > 0" class="flex flex-col gap-2">
          <div class="flex flex-wrap items-center gap-2">
            <SelectButton v-model="action" :options="actionOptions" option-label="label" option-value="value" :allow-empty="false" size="small" />
            <template v-if="action === 'expire'">
              <InputNumber v-model="ttlValue" size="small" :min="1" :max-fraction-digits="0" class="w-24" aria-label="TTL" />
              <Select v-model="ttlUnit" :options="units" option-label="label" option-value="value" size="small" class="w-28" aria-label="TTL unit" />
            </template>
          </div>
          <p v-if="readOnly" class="text-amber-600"><i class="pi pi-lock mr-1 text-[10px]" />This connection is read-only: bulk changes are not allowed.</p>
          <label v-else-if="isProd" class="flex items-center gap-2">
            <span>Type <b>{{ count }}</b> to confirm on production</span>
            <InputText v-model="typed" size="small" class="kh-mono w-28" :aria-label="`Type ${count} to confirm`" />
          </label>
          <div v-if="overUndoLimit && !readOnly" class="flex flex-col gap-1 rounded border px-2 py-1.5" style="border-color: var(--kh-env-stg); background: color-mix(in srgb, var(--kh-env-stg) 8%, transparent)">
            <span><i class="pi pi-exclamation-triangle mr-1 text-[10px] text-amber-600" /><b>Undo won't be available</b>: {{ fmt(count) }} keys is more than the undo limit of {{ fmt(undoLimit) }} keys (Settings › Snapshots).</span>
            <label class="flex items-center gap-2"><Checkbox v-model="withoutUndo" binary size="small" input-id="bulk-without-undo" /><b>Continue without undo</b></label>
          </div>
        </div>
      </template>

      <!-- Saving the undo copy / undo unavailable -->
      <UndoCopyStep
        v-if="phase === 'saving' || phase === 'undo_unavailable'"
        v-model:accepted="withoutUndo"
        :progress="undoProgress"
        :unavailable="phase === 'undo_unavailable' ? unavailable : null"
        stop-text="Stop cancels the whole operation; nothing is changed."
      />

      <!-- Running -->
      <div v-if="phase === 'running'" class="flex flex-col gap-1.5">
        <div class="h-2 overflow-hidden rounded-full" style="background: var(--kh-bar-track)">
          <div class="h-full rounded-full transition-[width]" :style="{ width: `${pct}%`, background: action === 'delete' ? 'var(--kh-danger)' : 'var(--kh-accent)' }" />
        </div>
        <div class="flex items-center gap-2 kh-muted">
          <span>{{ fmt(progress.count) }} of {{ fmt(progress.total) }} keys processed</span>
          <span class="flex-1" />
          <span class="text-[10.5px]">Stop finishes the current batch (up to 500 keys), then halts.</span>
        </div>
      </div>

      <!-- Report -->
      <div v-if="phase === 'report' && report" class="flex flex-col gap-2">
        <p class="font-semibold">
          <i class="pi mr-1" :class="report.aborted ? 'pi-exclamation-triangle text-amber-600' : report.stopped ? 'pi-stop-circle' : 'pi-check-circle text-emerald-500'" />
          {{ report.aborted ? 'Ended early' : report.stopped ? 'Stopped' : 'Finished' }} in {{ (report.duration_ms / 1000).toFixed(1) }} s
        </p>
        <div class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-0.5">
          <template v-for="r in reportRows" :key="r.label">
            <span class="text-right font-semibold tabular-nums" :style="{ color: r.color }">{{ fmt(r.n) }}</span><span>{{ r.label }}</span>
          </template>
        </div>
        <p v-if="undoId" class="kh-muted"><i class="pi pi-history mr-1 text-[10px]" />Undo copy saved · Snapshots › Automatic</p>
        <p v-else-if="undoSkipped" class="kh-muted"><i class="pi pi-history mr-1 text-[10px]" />No undo copy (you continued without undo).</p>
        <ErrorBox v-if="report.aborted" :error="report.aborted" />
        <p v-if="report.outcome_unknown" class="text-amber-600">A batch was lost after it was sent: those keys may or may not have changed. Preview again to see what is left.</p>
        <div v-if="report.failures.length" class="max-h-32 overflow-y-auto rounded-md border kh-border">
          <div v-for="f in report.failures" :key="f.key.b64" class="kh-row">
            <span class="kh-mono min-w-0 flex-1 truncate">{{ displayBytes(f.key) }}</span>
            <span class="min-w-0 truncate" style="color: var(--kh-danger)" :title="f.error.message">{{ errorKindLabel[f.error.kind] }}: {{ f.error.message }}</span>
          </div>
        </div>
      </div>
    </div>

    <template #footer>
      <div class="flex w-full items-center gap-2">
        <Button v-if="phase === 'preview' || phase === 'report'" label="Preview again" icon="pi pi-refresh" size="small" severity="secondary" text @click="again" />
        <span v-if="phase === 'preview' && previewNote" class="kh-muted min-w-0 truncate text-[10.5px]">{{ previewNote }}</span>
        <span
          v-else-if="phase === 'preview' && plan && plan.total > 0 && !readOnly"
          v-tooltip.top="undoOn ? `An undo copy of these ${fmt(count)} keys is saved before the change (Settings › Snapshots).${action === 'delete' ? '' : ' (TTLs only)'}` : 'Automatic undo copies are off (Settings › Snapshots).'"
          class="kh-muted flex items-center gap-1 text-[10.5px]"
        ><i class="pi pi-history text-[10px]" />{{ undoOn && !overUndoLimit ? 'Undo available' : 'No undo' }}</span>
        <span class="flex-1" />
        <template v-if="phase === 'preview'">
          <Button label="Cancel" size="small" severity="secondary" text @click="close" />
          <Button :label="runLabel" size="small" :severity="action === 'delete' ? 'danger' : undefined" :disabled="!canRun" @click="runIt" />
        </template>
        <Button v-else-if="phase === 'saving'" label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
        <template v-else-if="phase === 'undo_unavailable'">
          <Button label="Cancel" size="small" severity="secondary" text @click="close" />
          <Button :label="`${verb} without undo`" size="small" :severity="action === 'delete' ? 'danger' : undefined" :disabled="!withoutUndo" @click="runWithoutUndo" />
        </template>
        <Button v-else-if="phase === 'running'" label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
        <Button v-else-if="phase === 'report'" label="Close" size="small" @click="close" />
      </div>
    </template>
  </Dialog>
</template>
