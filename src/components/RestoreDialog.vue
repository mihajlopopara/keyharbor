<script setup lang="ts">
// Restore / Undo: Target → Preview → Confirm → Run → Report.
// The engine holds the plan and its selection; the UI only sends selection
// operations (and replays them after a policy change). Production and
// mirror deletions need a typed count (asked here, checked again by the engine).
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import Button from 'primevue/button'
import Checkbox from 'primevue/checkbox'
import Dialog from 'primevue/dialog'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import SelectButton from 'primevue/selectbutton'
import VirtualScroller from 'primevue/virtualscroller'
import { useToast } from 'primevue/usetoast'
import type { CompareRestriction } from '@/lib/bindings/CompareRestriction'
import type { ConflictPolicy } from '@/lib/bindings/ConflictPolicy'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { FieldTtlFallback } from '@/lib/bindings/FieldTtlFallback'
import type { PlanCategory } from '@/lib/bindings/PlanCategory'
import type { PlanRow } from '@/lib/bindings/PlanRow'
import type { RestoreCounts } from '@/lib/bindings/RestoreCounts'
import type { RestorePlan } from '@/lib/bindings/RestorePlan'
import type { RestoreReport } from '@/lib/bindings/RestoreReport'
import type { RestoreSelectFilter } from '@/lib/bindings/RestoreSelectFilter'
import type { SelectOp } from '@/lib/bindings/SelectOp'
import type { SnapshotHeader } from '@/lib/bindings/SnapshotHeader'
import type { TtlPolicy } from '@/lib/bindings/TtlPolicy'
import type { UndoUnavailable } from '@/lib/bindings/UndoUnavailable'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { envMeta } from '@/lib/env'
import { argBlob, displayBytes, KEY_TYPES, typeColor } from '@/lib/keys'
import { focusPrimary } from '@/lib/dialogKeys'
import {
  actionable,
  categoryCheck,
  confirmNeeds,
  confirmsSatisfied,
  CONFLICT_POLICIES,
  continueLabel,
  checkedPct,
  fmt,
  needsUndo,
  PLAN_META,
  PLAN_ORDER,
  planNoteMeta,
  policyText,
  reportRows,
  reportText,
  reportTitle,
  reportTotal,
  restoreButtonLabel,
  restoreToastSummary,
  scannableScope,
  selectedSplit,
  selectionText,
  shortDateTime,
  ttlAfterText,
  TTL_POLICIES,
  typedCount,
  warningLine,
  type ConfirmNeed,
} from '@/lib/snapshots'
import { useConnections, type OpenTab } from '@/stores/connections'
import { useSnapshots } from '@/stores/snapshots'
import ErrorBox from './ErrorBox.vue'
import SnapshotStateBadge from './SnapshotStateBadge.vue'
import TargetPicker, { type TargetValue } from './TargetPicker.vue'
import UndoCopyStep from './UndoCopyStep.vue'

const props = defineProps<{ tab: OpenTab; snapshotId: string; mode: 'restore' | 'undo'; only?: CompareRestriction | null; onlyCount?: number }>()
const emit = defineEmits<{ close: [report: RestoreReport | null] }>()
const conns = useConnections()
const snap = useSnapshots()
const toast = useToast()
const undoMode = computed(() => props.mode === 'undo')

type Phase = 'loading' | 'target' | 'planning' | 'plan_stopped' | 'plan_error' | 'plan' | 'confirm' | 'saving' | 'undo_unavailable' | 'running' | 'report'
const phase = ref<Phase>('loading')
const header = ref<SnapshotHeader | null>(null)
const loadError = ref<EngineError | null>(null)
const s = computed(() => header.value?.summary ?? null)

// ---- target
const target = ref<TargetValue | null>(null)
const targetTab = computed<OpenTab | null>(() => conns.tabs.find((t) => t.tabId === target.value?.tabId) ?? null)
const sourceTab = computed(() => (s.value ? conns.tabs.find((t) => t.profile.id === s.value!.source_profile_id) ?? null : null))
const targetReadOnly = computed(() => !!targetTab.value?.session.read_only)
const targetProd = computed(() => targetTab.value?.profile.environment === 'production')
const targetCluster = computed(() => targetTab.value?.profile.topology === 'cluster')
const sameSource = computed(() => !!s.value && !!targetTab.value && targetTab.value.profile.id === s.value.source_profile_id)
onMounted(async () => {
  try {
    header.value = await ipc.snapshotOpen(props.snapshotId)
  } catch (e) {
    loadError.value = e as EngineError
    phase.value = 'plan_error'
    return
  }
  const sum = header.value.summary
  const src = sourceTab.value
  if (src) target.value = { tabId: src.tabId, connectionId: src.session.connection_id, db: src.profile.topology === 'cluster' ? 0 : sum.db }
  else target.value = { tabId: props.tab.tabId, connectionId: props.tab.session.connection_id, db: props.tab.profile.topology === 'cluster' ? 0 : props.tab.db }
  if (undoMode.value) {
    conflict.value = 'overwrite_different'
    plan_()
  } else phase.value = 'target'
})

// ---- policies
const conflict = ref<ConflictPolicy>('missing_only')
const ttl = ref<TtlPolicy>('original')
const mirror = ref(false)
const fieldTtl = ref<FieldTtlFallback>('skip')
const tryDump = ref(false)
const restriction = ref<CompareRestriction | null>(props.only ?? null)
const mirrorBlock = computed<string | null>(() => {
  const x = s.value
  if (!x) return null
  if (x.state === 'stopped') return 'Not for stopped snapshots.'
  if (x.state === 'truncated') return 'Not for truncated snapshots.'
  if (x.state === 'incomplete') return `Not for incomplete snapshots (${fmt(Math.max(0, x.planned_keys - x.key_count))} keys skipped).`
  if (!scannableScope(x.scope)) return 'Only for whole-database or pattern snapshots.'
  if (!sameSource.value || (target.value?.db ?? -1) !== (targetCluster.value ? 0 : x.db)) return `Only when restoring to the snapshot's own connection and database (${x.source_name} · db ${x.db}).`
  if (plan.value && !plan.value.mirror_allowed && plan.value.mirror_reason) return plan.value.mirror_reason
  return null
})

// ---- plan
const plan = ref<RestorePlan | null>(null)
const counts = ref<RestoreCounts | null>(null)
const planError = ref<EngineError | null>(null)
const progress = ref({ phase: '', count: 0, total: 0, bytes: 0, bytesTotal: 0 })
const ops: { op: SelectOp; filter: RestoreSelectFilter }[] = []
const replayNote = ref(false)
let requestId = ''
let timer: ReturnType<typeof setInterval> | undefined
onBeforeUnmount(() => clearInterval(timer))
function startPoll(onPhase?: (p: string) => void) {
  clearInterval(timer)
  progress.value = { phase: '', count: 0, total: 0, bytes: 0, bytesTotal: 0 }
  timer = setInterval(async () => {
    const p = await ipc.snapshotProgress(requestId).catch(() => null)
    if (!p) return
    progress.value = { phase: p.phase, count: p.count, total: p.total, bytes: p.bytes, bytesTotal: p.bytes_total }
    onPhase?.(p.phase)
  }, 200)
}
function discardPlan() {
  if (plan.value && !report.value) ipc.restoreDiscard(plan.value.plan_id).catch(() => undefined)
}
async function plan_() {
  if (!target.value || !s.value) return
  discardPlan()
  plan.value = null
  counts.value = null
  planError.value = null
  phase.value = 'planning'
  requestId = crypto.randomUUID()
  startPoll()
  try {
    const p = await ipc.restorePlan({
      request_id: requestId,
      snapshot_id: props.snapshotId,
      connection_id: target.value.connectionId,
      db: targetCluster.value ? null : target.value.db,
      conflict: conflict.value,
      ttl: ttl.value,
      mirror: !undoMode.value && mirror.value && !mirrorBlock.value,
      field_ttl_fallback: fieldTtl.value,
      try_dump: tryDump.value,
      undo_of: undoMode.value ? props.snapshotId : null,
      only: restriction.value,
    })
    plan.value = p
    counts.value = p.counts
    // Replay the selection made since the last plan.
    replayNote.value = false
    for (const o of ops) {
      try {
        counts.value = await ipc.restoreSelect({ plan_id: p.plan_id, op: o.op, filter: o.filter })
        replayNote.value = true
      } catch {
        /* a key that left the write categories: skipped */
      }
    }
    phase.value = 'plan'
    resetList()
  } catch (e) {
    const err = e as EngineError
    phase.value = err.kind === 'cancelled' ? 'plan_stopped' : 'plan_error'
    if (err.kind !== 'cancelled') planError.value = err
  } finally {
    clearInterval(timer)
  }
}
function replan() {
  if (phase.value === 'plan' || phase.value === 'plan_stopped' || phase.value === 'plan_error') plan_()
}
watch([conflict, ttl, mirror, fieldTtl, tryDump], replan)
function dropRestriction() {
  restriction.value = null
  replan()
}

// ---- category list + key list
const activeCat = ref<PlanCategory | null>(null)
const search = ref('')
const query = ref('')
const typeFilter = ref('all')
const typeOptions = [{ label: 'All types', value: 'all' }, ...KEY_TYPES.map((t) => ({ label: t, value: t })), { label: 'module', value: 'module' }]
const rows = shallowRef<(PlanRow | null)[]>([])
const matching = ref(0)
const loadedPages = new Set<number>()
let listGen = 0
const PAGE = 500
const shownCats = computed(() => PLAN_ORDER.filter((c) => c !== 'delete' || undoMode.value || plan.value?.mirror))
function listFilter() {
  return { categories: activeCat.value ? [activeCat.value] : null, search: query.value || null, type_filter: typeFilter.value === 'all' ? null : typeFilter.value }
}
async function fetchPage(p: number, g: number) {
  if (!plan.value || loadedPages.has(p)) return
  loadedPages.add(p)
  try {
    const r = await ipc.restorePlanKeys({ plan_id: plan.value.plan_id, ...listFilter(), offset: p * PAGE, limit: PAGE })
    if (g !== listGen) return
    let next = rows.value
    if (r.matching !== matching.value || next.length !== r.matching) {
      matching.value = r.matching
      next = new Array<PlanRow | null>(r.matching).fill(null).map((_, i) => rows.value[i] ?? null)
    } else next = next.slice()
    r.rows.forEach((row, i) => (next[p * PAGE + i] = row))
    rows.value = next
  } catch {
    loadedPages.delete(p)
  }
}
function resetList() {
  listGen++
  loadedPages.clear()
  rows.value = []
  matching.value = 0
  fetchPage(0, listGen)
}
/** Re-reads the pages already shown (checkbox states after a selection change). */
function refreshPages() {
  const pages = [...loadedPages]
  listGen++
  loadedPages.clear()
  for (const p of pages) fetchPage(p, listGen)
}
let searchTimer: ReturnType<typeof setTimeout> | undefined
watch(search, (v) => {
  clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    query.value = v.trim()
    resetList()
  }, 300)
})
watch([typeFilter, activeCat], resetList)
function onRange(e: { first: number; last: number }) {
  for (let p = Math.floor(e.first / PAGE); p <= Math.floor(Math.max(e.first, e.last - 1) / PAGE); p++) fetchPage(p, listGen)
}
async function select(op: SelectOp, filter: RestoreSelectFilter, refresh = true) {
  if (!plan.value) return
  try {
    counts.value = await ipc.restoreSelect({ plan_id: plan.value.plan_id, op, filter })
    ops.push({ op, filter })
    replayNote.value = false
    if (refresh) refreshPages()
  } catch (e) {
    toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 6000 })
  }
}
function toggleCategory(c: PlanCategory) {
  const cc = counts.value?.[c]
  if (!cc || !cc.total) return
  select(categoryCheck(cc) === 'all' ? 'deselect' : 'select', { categories: [c], search: null, type_filter: null, keys: null })
}
const focusIndex = ref(-1)
async function toggleRow(i: number) {
  const r = rows.value[i]
  if (!r || !PLAN_META[r.category].write) return
  focusIndex.value = i
  const want = !r.selected
  await select(want ? 'select' : 'deselect', { categories: null, search: null, type_filter: null, keys: [argBlob(r.key)] }, false)
  const next = rows.value.slice()
  next[i] = { ...r, selected: want }
  rows.value = next
}
function selectShown(op: SelectOp) {
  select(op, listFilter() as RestoreSelectFilter & { keys: null })
}
function onListKey(e: KeyboardEvent) {
  if (e.key === ' ' && focusIndex.value >= 0) {
    e.preventDefault()
    toggleRow(focusIndex.value)
  } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    e.preventDefault()
    focusIndex.value = Math.max(0, Math.min(rows.value.length - 1, focusIndex.value + (e.key === 'ArrowDown' ? 1 : -1)))
  }
}
const nothingToDo = computed(() => !!counts.value && actionable(counts.value) === 0)

// ---- warnings
const warnings = computed(() => (plan.value?.warnings ?? []).map((w) => ({ w, ...warningLine(w, targetTab.value?.session.server.server_name ?? 'redis') })))
/** Undo also deletes keys whose original expiry has passed (not only created ones). */
const undoExpired = computed(() => (plan.value?.warnings ?? []).some((w) => w.kind === 'undo_expired'))
const showAllWarnings = ref(false)
const fieldTtlOptions = [
  { value: 'skip', label: 'Skip these keys' },
  { value: 'drop_field_ttls', label: 'Restore without field TTLs' },
]

// ---- confirm
const typed = ref<Partial<Record<ConfirmNeed['kind'], string>>>({})
const split = computed(() => (counts.value ? selectedSplit(counts.value) : { writes: 0, deletes: 0, create: 0, overwrite: 0, ttl: 0 }))
const needs = computed(() => confirmNeeds({ production: targetProd.value, mirror: !!plan.value?.mirror, undo: undoMode.value, writes: split.value.writes, deletes: split.value.deletes }))
const confirmed = computed(() => confirmsSatisfied(needs.value, typed.value))
const runButton = computed(() => (counts.value ? restoreButtonLabel(counts.value, props.mode) : { label: 'Restore', danger: false }))
const ttlOnlyUndo = computed(() => undoMode.value && !!counts.value && counts.value.create.total + counts.value.overwrite.total + counts.value.delete.total === 0 && counts.value.ttl_only.total > 0)
const undoOn = computed(() => snap.undoOn())
const undoLine = computed(() => {
  const c = counts.value
  if (!c) return ''
  if (!needsUndo(c)) return conflict.value === 'missing_only' ? 'Missing only never changes existing keys; no undo copy is needed.' : 'Only missing keys are created; no existing key changes, so no undo copy is needed.'
  if (!undoOn.value) return "Undo is off (Settings › Snapshots): this restore can't be undone."
  return `An undo copy of the ${fmt(c.overwrite.selected + c.ttl_only.selected)} overwritten and ${fmt(c.delete.selected)} deleted keys is saved first (plus markers for the ${fmt(c.create.selected)} created).`
})
const confirmNote = ref('')
function toConfirm() {
  if (!counts.value || counts.value.selected === 0) return
  typed.value = {}
  confirmNote.value = ''
  phase.value = 'confirm'
  nextTick(() => {
    const first = document.querySelector<HTMLInputElement>('[data-kh-confirm-input]')
    if (first) first.focus()
    else focusPrimary('confirm')
  })
}
function onConfirmEnter() {
  if (confirmed.value) run()
}

// ---- run
const undoId = ref<string | null>(null)
const unavailable = ref<UndoUnavailable | null>(null)
const withoutUndo = ref(false)
const undoProgress = ref({ count: 0, total: 0, bytes: 0, bytesTotal: 0 })
const runPhase = ref<'saving_undo' | 'writing'>('writing')
const report = ref<RestoreReport | null>(null)
const runError = ref<EngineError | null>(null)
const operationLabel = computed(() => `restore of "${s.value?.name ?? ''}" (${CONFLICT_POLICIES.find((p) => p.value === conflict.value)?.label.toLowerCase()})`)
async function run() {
  if (!plan.value || !target.value || !confirmed.value || phase.value !== 'confirm') return
  undoId.value = null
  unavailable.value = null
  withoutUndo.value = false
  if (needsUndo(counts.value!) && undoOn.value) {
    phase.value = 'saving'
    requestId = crypto.randomUUID()
    clearInterval(timer)
    undoProgress.value = { count: 0, total: 0, bytes: 0, bytesTotal: 0 }
    timer = setInterval(async () => {
      const p = await ipc.snapshotProgress(requestId).catch(() => null)
      if (p) undoProgress.value = { count: p.count, total: p.total, bytes: p.bytes, bytesTotal: p.bytes_total }
    }, 200)
    try {
      const r = await ipc.undoCapture({ request_id: requestId, connection_id: target.value.connectionId, db: null, source: { kind: 'restore_plan', plan_id: plan.value.plan_id }, operation_label: operationLabel.value })
      clearInterval(timer)
      if (r.snapshot) {
        undoId.value = r.snapshot.id
        snap.bump()
        return runRestore(r.snapshot.id, false)
      }
      if (r.unavailable && r.unavailable.reason !== 'disabled') {
        unavailable.value = r.unavailable
        phase.value = 'undo_unavailable'
        return
      }
      return runRestore(null, true)
    } catch (e) {
      clearInterval(timer)
      const err = e as EngineError
      phase.value = 'confirm'
      confirmNote.value = err.kind === 'cancelled' ? 'Stopped while saving the undo copy. Nothing was changed.' : `${errorKindLabel[err.kind]}: ${err.message}`
      return
    }
  }
  return runRestore(null, true)
}
async function runRestore(undoSnapshotId: string | null, accept: boolean) {
  if (!plan.value || !target.value) return
  phase.value = 'running'
  runPhase.value = 'writing'
  requestId = crypto.randomUUID()
  startPoll((p) => (runPhase.value = p === 'saving_undo' ? 'saving_undo' : 'writing'))
  try {
    report.value = await ipc.restoreRun({ request_id: requestId, connection_id: target.value.connectionId, plan_id: plan.value.plan_id, undo_snapshot_id: undoSnapshotId, accept_unavailable: accept, confirmed_keys: typedCount(typed.value.production), confirmed_deletes: typedCount(typed.value.mirror), batch_size: null })
    if (report.value.undo_snapshot_id) undoId.value = report.value.undo_snapshot_id
  } catch (e) {
    runError.value = e as EngineError
  } finally {
    clearInterval(timer)
    phase.value = 'report'
    snap.bump()
  }
}
function stop() {
  ipc.cancel(requestId)
}
const pct = computed(() => (progress.value.total ? Math.min(100, (progress.value.count / progress.value.total) * 100) : 0))

// ---- report
const total = computed(() => (report.value ? reportTotal(report.value) : 0))
const targetName = computed(() => (targetTab.value ? `${targetTab.value.profile.name} · ${targetCluster.value ? 'db 0' : `db ${target.value?.db}`}` : ''))
const copyText = computed(() =>
  report.value && s.value
    ? reportText(report.value, {
        snapshot: s.value.name,
        source: s.value.source_name,
        sourceVersion: s.value.server_version,
        target: targetName.value,
        targetVersion: targetTab.value?.session.server.version ?? null,
        policy: policyText({ conflict: conflict.value, ttl: ttl.value, mirror: !!plan.value?.mirror, undo: undoMode.value }),
        errorLabel: (k) => errorKindLabel[k as EngineError['kind']] ?? k,
      })
    : '',
)
async function copyReport() {
  try {
    await navigator.clipboard.writeText(copyText.value)
    toast.add({ severity: 'success', summary: 'Report copied', life: 1500 })
  } catch {
    toast.add({ severity: 'warn', summary: 'Clipboard not available', life: 3000 })
  }
}
function compareNow() {
  if (!target.value) return
  const t = target.value
  finish()
  snap.openCompare({ tabId: props.tab.tabId, snapshotId: props.snapshotId, target: { tabId: t.tabId, db: t.db } })
}
function undoNow() {
  const id = undoId.value
  finish(false)
  if (id) setTimeout(() => snap.requestUndo(id), 0)
}
function finish(toastIt = true) {
  const r = report.value
  if (toastIt && r && r.created + r.overwritten + r.ttl_updated + r.deleted > 0) {
    snap.resultToast({ summary: restoreToastSummary(r), detail: `${s.value?.name ?? ''} · ${targetName.value}`, snapshotId: undoId.value })
  }
  emit('close', r)
}
function close() {
  if (phase.value === 'planning' || phase.value === 'running' || phase.value === 'saving') return
  discardPlan()
  finish()
}

// ---- step strip
const steps = ['Target', 'Preview', 'Confirm', 'Run', 'Report'] as const
const stepIndex = computed(() => {
  switch (phase.value) {
    case 'loading':
    case 'target':
      return 0
    case 'planning':
    case 'plan_stopped':
    case 'plan_error':
    case 'plan':
      return 1
    case 'confirm':
      return 2
    case 'saving':
    case 'undo_unavailable':
    case 'running':
      return 3
    case 'report':
      return 4
  }
})
function backToTarget() {
  if (undoMode.value || stepIndex.value !== 1 || phase.value === 'planning') return
  discardPlan()
  plan.value = null
  phase.value = 'target'
}
const title = computed(() => (undoMode.value ? `Undo · ${s.value?.operation?.label ?? s.value?.name ?? ''}` : `Restore · ${s.value?.name ?? ''}`))
const nextReason = computed(() => (!target.value ? 'Choose a connection' : targetReadOnly.value ? 'The target connection is read-only' : ''))
function onWindowKey(e: KeyboardEvent) {
  if (e.key !== 'Enter' || e.isComposing) return
  const t = e.target as HTMLElement | null
  if (t && (t.tagName === 'BUTTON' || t.closest('.p-select, .p-select-overlay'))) return
  if (phase.value === 'target' && !nextReason.value) {
    e.preventDefault()
    plan_()
  }
}
onMounted(() => window.addEventListener('keydown', onWindowKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onWindowKey))
watch(phase, (p) => {
  if (p === 'target' || p === 'report' || p === 'undo_unavailable' || p === 'plan_stopped') focusPrimary(p)
  if (p === 'plan') setTimeout(() => document.querySelector<HTMLInputElement>('[data-kh-restore-filter]')?.focus(), 120)
})
const pmeta = (c: PlanCategory) => PLAN_META[c]
const rowType = (t: string) => (t === 'none' ? '—' : (KEY_TYPES as readonly string[]).includes(t) ? t : 'module')
const envOf = (t: OpenTab | null) => (t ? envMeta(t.profile.environment) : null)
</script>

<template>
  <Dialog
    :visible="true"
    modal
    :header="title"
    :closable="phase !== 'planning' && phase !== 'running' && phase !== 'saving'"
    :close-on-escape="phase !== 'planning' && phase !== 'running' && phase !== 'saving'"
    :style="{ width: '880px', height: '640px' }"
    :pt="{ root: { 'data-kh-dialog-phase': phase }, content: { class: 'flex-1 min-h-0 flex flex-col overflow-hidden' }, footer: { class: 'h-[52px] shrink-0' }, title: { class: 'truncate' } }"
    @update:visible="close"
  >
    <div class="flex min-h-0 flex-1 flex-col gap-2 text-[12px]">
      <!-- Step strip -->
      <div class="flex shrink-0 items-center gap-1.5 text-[11.5px]">
        <template v-for="(st, i) in steps" :key="st">
          <span v-if="i > 0" class="kh-muted">›</span>
          <button
            type="button"
            class="flex items-center gap-1 border-b-2 pb-px"
            :class="[
              i === stepIndex ? 'font-semibold' : i < stepIndex ? '' : 'kh-muted',
              i === stepIndex ? 'border-[var(--kh-accent)]' : 'border-transparent',
              i === 0 && stepIndex === 1 && !undoMode && phase !== 'planning' ? 'cursor-pointer hover:underline' : 'cursor-default',
            ]"
            :style="i === stepIndex ? { color: 'var(--kh-accent-text)' } : undefined"
            :disabled="!(i === 0 && stepIndex === 1 && !undoMode)"
            @click="i === 0 && backToTarget()"
          >
            <i v-if="i < stepIndex || (i === 0 && undoMode)" class="pi pi-check text-[9px]" />{{ i + 1 }} {{ st }}
          </button>
        </template>
      </div>

      <div v-if="phase === 'loading'" class="kh-muted flex items-center gap-2 p-6"><i class="pi pi-spin pi-spinner" />Opening snapshot…</div>
      <ErrorBox v-else-if="loadError" :error="loadError" />

      <!-- From → to -->
      <div
        v-if="s && targetTab && stepIndex > 0"
        class="flex shrink-0 flex-wrap items-center gap-x-1.5 px-2 py-1"
        :class="targetProd ? 'border-l-[3px]' : ''"
        :style="targetProd ? { borderColor: 'var(--kh-env-prod)', background: 'color-mix(in srgb, var(--kh-env-prod) 8%, transparent)' } : { background: 'var(--kh-sidebar)' }"
      >
        <template v-if="undoMode">Undo on <b :style="targetProd ? { color: 'var(--kh-env-prod)' } : undefined">{{ targetName }}</b></template>
        <template v-else>
          <span>{{ sameSource ? 'From' : 'Restoring from' }}</span><b>{{ s.source_name }} · db {{ s.db }}</b><span class="kh-muted">(snapshot, {{ shortDateTime(s.created_ms) }})</span>
          <span>{{ sameSource ? '→ To' : 'to' }}</span><b :style="targetProd ? { color: 'var(--kh-env-prod)' } : undefined">{{ targetName }}</b>
        </template>
        <span v-if="envOf(targetTab)" class="rounded px-1 text-[9.5px] font-bold text-white" :style="{ background: envOf(targetTab)!.color }">{{ envOf(targetTab)!.short }}</span>
      </div>

      <!-- 1. Target -->
      <template v-if="phase === 'target' && s">
        <div class="flex items-start gap-2 pt-2">
          <span class="kh-label w-20 shrink-0 pt-1 text-left">Connection</span>
          <TargetPicker v-model="target" conn-width="w-72" db-width="w-28" show-info />
        </div>
        <div class="flex items-center gap-2">
          <span class="kh-label w-20 shrink-0 text-left">Snapshot</span>
          <span class="min-w-0 truncate">{{ s.name }} · {{ fmt(s.key_count) }} keys</span><SnapshotStateBadge :summary="s" /><span class="kh-muted shrink-0">from {{ s.source_name }} · redis {{ s.server_version ?? '?' }}</span>
        </div>
        <p v-if="targetCluster" class="kh-muted"><i class="pi pi-info-circle mr-1 text-[10px]" />Cluster targets use db 0. Keys are written to the node that owns their slot.</p>
        <p v-if="targetReadOnly" class="rounded border border-amber-500 px-2 py-1 text-amber-700 dark:text-amber-300"><i class="pi pi-exclamation-triangle mr-1 text-[10px]" />{{ targetTab?.profile.name }} is read-only. KeyHarbor never writes to a read-only connection. Pick another target.</p>
        <p v-if="!sourceTab" class="kh-muted">The snapshot's source connection {{ s.source_name }} isn't open. Open it from Connections to restore there.</p>
        <p v-if="restriction" class="kh-muted">From compare: {{ fmt(onlyCount ?? 0) }} keys.</p>
      </template>

      <!-- 2. Preview -->
      <template v-else-if="phase === 'planning'">
        <div v-if="progress.phase === 'validating'" class="flex items-center gap-2 pt-4"><i class="pi pi-spin pi-spinner" /><span><b>Checking the snapshot file…</b> {{ checkedPct(progress) }}</span></div>
        <div v-else class="flex items-center gap-2 pt-4"><i class="pi pi-spin pi-spinner" /><span><b>Reading the target to build the plan…</b> {{ fmt(progress.count) }} of {{ fmt(progress.total) }} keys checked</span></div>
        <span class="kh-muted text-[11px]">Only what the policy needs is read: existence for "Missing only", type, TTL and value for "Overwrite different" and mirror.</span>
      </template>
      <p v-else-if="phase === 'plan_stopped'" class="pt-4">Preview stopped. Nothing was written.</p>
      <ErrorBox v-else-if="phase === 'plan_error' && planError" :error="planError" />
      <template v-else-if="phase === 'plan' && plan && counts">
        <div class="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1">
          <span class="kh-label">If the key exists</span>
          <SelectButton v-model="conflict" :options="[...CONFLICT_POLICIES]" option-label="label" option-value="value" :allow-empty="false" size="small">
            <template #option="{ option }"><span :title="option.hint">{{ option.label }}</span></template>
          </SelectButton>
          <span class="kh-label">TTL</span>
          <Select v-model="ttl" :options="[...TTL_POLICIES]" option-label="label" option-value="value" size="small" class="w-56" aria-label="TTL policy">
            <template #option="{ option }"><span class="flex flex-col"><span>{{ option.label }}</span><span class="kh-muted text-[10.5px]">{{ option.hint }}. Applies to hash-field TTLs too.</span></span></template>
          </Select>
          <span v-if="restriction" class="flex items-center gap-1 rounded px-1.5 text-[10.5px]" style="background: var(--kh-badge-bg)">From compare: {{ fmt(plan.restricted_to ?? onlyCount ?? 0) }} keys<button type="button" aria-label="Plan without the compare restriction" title="Plan without the compare restriction" @click="dropRestriction"><i class="pi pi-times text-[9px]" /></button></span>
        </div>
        <label v-if="!undoMode" class="flex shrink-0 items-center gap-2" :class="{ 'opacity-70': mirrorBlock }">
          <Checkbox v-model="mirror" binary size="small" :disabled="!!mirrorBlock" input-id="restore-mirror" />
          <b>Also delete keys in this scope that aren't in the snapshot</b>
          <i class="pi pi-info-circle kh-muted text-[10px]" v-tooltip.bottom="`Makes the scope on the target match the snapshot: keys in the scope that the snapshot doesn't have are deleted (UNLINK). You type the number of keys to delete before the run.`" />
          <span v-if="mirrorBlock" class="kh-muted min-w-0 truncate text-[11px]" :title="mirrorBlock">{{ mirrorBlock }}</span>
        </label>
        <div v-if="warnings.length" class="shrink-0 rounded border px-2 py-1 text-[11px]" style="border-color: var(--kh-env-stg)">
          <div v-for="(x, i) in showAllWarnings ? warnings : warnings.slice(0, 3)" :key="i" class="flex min-h-[22px] items-center gap-1.5">
            <i class="pi text-[10px]" :class="x.icon" :style="{ color: x.tone === 'warn' ? 'var(--kh-env-stg)' : 'var(--kh-muted)' }" />
            <span class="min-w-0 flex-1 truncate" :title="x.text">{{ x.text }}</span>
            <SelectButton v-if="x.control === 'field_ttls'" v-model="fieldTtl" :options="fieldTtlOptions" option-label="label" option-value="value" :allow-empty="false" size="small" class="shrink-0" />
            <label v-else-if="x.control === 'try_dump'" class="flex shrink-0 items-center gap-1"><Checkbox v-model="tryDump" binary size="small" />Try anyway</label>
            <Button v-else-if="x.control === 'use_remaining' && ttl === 'original'" label="Use remaining TTL instead" size="small" text class="shrink-0" @click="ttl = 'remaining'" />
          </div>
          <button v-if="warnings.length > 3 && !showAllWarnings" type="button" class="kh-muted underline" @click="showAllWarnings = true">Show all ({{ warnings.length }})</button>
        </div>

        <div class="flex min-h-0 flex-1 overflow-hidden rounded-md border kh-border">
          <!-- Categories -->
          <div class="w-[15rem] shrink-0 overflow-y-auto border-r kh-border" style="background: var(--kh-sidebar)">
            <div class="kh-row cursor-pointer" :class="{ 'kh-selected': activeCat === null }" @click="activeCat = null">
              <span class="min-w-0 flex-1 font-semibold">All planned keys</span><span class="tabular-nums">{{ fmt(counts.total) }}</span>
            </div>
            <div
              v-for="c in shownCats"
              :key="c"
              class="kh-row cursor-pointer"
              :class="[{ 'kh-selected': activeCat === c }, counts[c].total === 0 ? 'opacity-60' : '']"
              :data-kh-restore-cat="c"
              @click="activeCat = c"
            >
              <span class="flex w-4 shrink-0 justify-center" @click.stop>
                <Checkbox
                  v-if="PLAN_META[c].write"
                  :model-value="categoryCheck(counts[c]) === 'all'"
                  :indeterminate="categoryCheck(counts[c]) === 'some'"
                  binary
                  size="small"
                  :disabled="counts[c].total === 0"
                  :aria-label="`Select all ${PLAN_META[c].label}`"
                  @update:model-value="toggleCategory(c)"
                />
              </span>
              <i class="pi text-[10px]" :class="PLAN_META[c].icon" :style="{ color: PLAN_META[c].color }" />
              <span class="min-w-0 flex-1 truncate" :class="{ 'kh-muted': counts[c].total === 0 }" :title="c === 'delete' && undoMode ? 'Keys the change created (they did not exist before), and keys whose original expiry has passed since; Undo deletes them' : PLAN_META[c].label">{{ c === 'delete' && undoMode ? (undoExpired ? 'Delete created, expired' : 'Delete created keys') : PLAN_META[c].label }}</span>
              <span class="shrink-0 tabular-nums" :class="{ 'kh-muted': !PLAN_META[c].write }">{{ PLAN_META[c].write ? `${fmt(counts[c].selected)} / ${fmt(counts[c].total)}` : fmt(counts[c].total) }}</span>
            </div>
          </div>
          <!-- Keys -->
          <div class="flex min-w-0 flex-1 flex-col">
            <div class="flex shrink-0 items-center gap-1 border-b kh-border p-1">
              <span class="relative min-w-0 flex-1">
                <i class="pi pi-search kh-muted absolute top-1/2 left-2 -translate-y-1/2 text-[10px]" />
                <InputText v-model="search" size="small" class="kh-mono w-full pl-6" placeholder="Filter keys (text or glob)" aria-label="Filter keys" data-kh-restore-filter spellcheck="false" />
              </span>
              <Select v-model="typeFilter" :options="typeOptions" option-label="label" option-value="value" size="small" class="w-28 shrink-0" aria-label="Type filter" />
              <Button label="Select shown" size="small" text class="shrink-0" data-kh-restore-select-shown @click="selectShown('select')" />
              <Button label="Clear shown" size="small" text class="shrink-0" @click="selectShown('deselect')" />
            </div>
            <div class="min-h-0 flex-1">
              <div v-if="nothingToDo" class="kh-muted p-6 text-center"><b style="color: var(--kh-text)">Nothing to do</b>: every key is identical, skipped, expired or not restorable here.</div>
              <VirtualScroller
                v-else-if="rows.length"
                :items="rows"
                :item-size="22"
                class="h-full outline-none"
                scroll-height="100%"
                tabindex="0"
                :pt="{ content: { style: 'width: 100%' } }"
                @scroll-index-change="onRange"
                @keydown="onListKey"
              >
                <template #item="{ item, options }">
                  <div v-if="!item" class="kh-row w-full"><span class="h-1.5 w-1/2 animate-pulse rounded-full" style="background: var(--kh-bar-track)" /></div>
                  <div
                    v-else
                    class="kh-row w-full overflow-hidden"
                    :class="{ 'kh-selected': options.index === focusIndex }"
                    :style="{ background: options.index === focusIndex ? undefined : options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
                    data-kh-restore-row
                    @click="focusIndex = options.index"
                  >
                    <span class="flex w-4 shrink-0 justify-center" @click.stop>
                      <Checkbox v-if="pmeta(item.category).write" :model-value="item.selected" binary size="small" :aria-label="`Select ${displayBytes(item.key)}`" @update:model-value="toggleRow(options.index)" />
                      <span v-else class="kh-muted">–</span>
                    </span>
                    <span class="w-[4.5rem] shrink-0 truncate text-[9.5px] font-bold uppercase" :style="{ color: pmeta(item.category).color }">{{ pmeta(item.category).row }}</span>
                    <span class="w-12 shrink-0 truncate text-[10px] font-semibold uppercase" :style="{ color: typeColor(item.key_type) }" :title="item.key_type">{{ rowType(item.key_type) }}</span>
                    <span class="kh-mono min-w-0 flex-1 truncate" :title="displayBytes(item.key)">{{ displayBytes(item.key) }}</span>
                    <span class="kh-muted w-16 shrink-0 truncate text-right text-[10.5px] tabular-nums">{{ ttlAfterText(item.category, item.ttl_after_ms) }}</span>
                    <span class="flex w-4 shrink-0 justify-center">
                      <i v-if="planNoteMeta(item.note)" class="pi text-[10px]" :class="planNoteMeta(item.note)!.icon" :style="{ color: planNoteMeta(item.note)!.color }" :title="planNoteMeta(item.note)!.title" />
                    </span>
                  </div>
                </template>
              </VirtualScroller>
              <div v-else class="kh-muted p-6 text-center">No keys in this view.</div>
            </div>
            <div class="flex h-[22px] shrink-0 items-center border-t kh-border px-2 text-[11px]" style="background: var(--kh-toolbar)"><span class="kh-muted">{{ fmt(matching) }} keys shown</span></div>
          </div>
        </div>
      </template>

      <!-- 3. Confirm -->
      <template v-else-if="phase === 'confirm' && counts && plan">
        <div class="flex flex-col gap-2 px-2 pt-2">
          <div class="flex items-baseline gap-2">
            <span class="text-[18px] font-bold tabular-nums">{{ fmt(split.writes) }}</span>
            <span>{{ split.writes === 1 ? 'key' : 'keys' }} will be written<template v-if="split.deletes"> and <b class="tabular-nums">{{ fmt(split.deletes) }}</b> deleted</template></span>
          </div>
          <p v-if="ttlOnlyUndo">{{ fmt(split.ttl) }} keys get their TTL back; no values are written.</p>
          <p>Create {{ fmt(split.create) }} · Overwrite {{ fmt(split.overwrite) }} · TTL only {{ fmt(split.ttl) }}<template v-if="plan.mirror || undoMode"> · Delete {{ fmt(split.deletes) }}</template></p>
          <p class="kh-muted">Policy: {{ policyText({ conflict, ttl, mirror: plan.mirror, undo: undoMode }) }}</p>
          <p class="kh-muted"><i class="pi pi-history mr-1 text-[10px]" />{{ undoLine }}</p>
          <label v-for="n in needs" :key="n.kind" class="flex items-center gap-2">
            <span v-if="n.kind === 'production'">Type <b class="tabular-nums">{{ fmt(n.n) }}</b> to confirm on production</span>
            <span v-else style="color: var(--kh-danger)">Type <b class="tabular-nums">{{ fmt(n.n) }}</b> to confirm deleting {{ fmt(n.n) }} {{ n.n === 1 ? "key that isn't" : "keys that aren't" }} in the snapshot</span>
            <InputText
              :model-value="typed[n.kind] ?? ''"
              size="small"
              class="kh-mono w-28"
              :aria-label="`Type ${n.n} to confirm`"
              :data-kh-confirm-input="n.kind"
              @update:model-value="typed = { ...typed, [n.kind]: $event ?? '' }"
              @keydown.enter.prevent="onConfirmEnter"
            />
          </label>
          <p class="kh-muted text-[11px]">Keys are written one at a time under a temporary name and renamed into place, so a reader never sees a half-written key. Keys not in this plan are never touched.</p>
        </div>
      </template>

      <!-- 4. Run -->
      <template v-else-if="(phase === 'saving' || phase === 'undo_unavailable') && counts">
        <div class="px-2 pt-4">
          <UndoCopyStep v-model:accepted="withoutUndo" :progress="undoProgress" :unavailable="phase === 'undo_unavailable' ? unavailable : null" stop-text="Stop now cancels the restore; nothing is changed." />
        </div>
      </template>
      <template v-else-if="phase === 'running'">
        <div class="flex flex-col gap-1.5 px-2 pt-4">
          <div class="h-2 overflow-hidden rounded-full" style="background: var(--kh-bar-track)"><div class="h-full rounded-full transition-[width]" :style="{ width: `${pct}%`, background: 'var(--kh-accent)' }" /></div>
          <span v-if="runPhase === 'saving_undo'"><b>Saving undo copy…</b> {{ fmt(progress.count) }} of {{ fmt(progress.total) }} keys</span>
          <span v-else><b>Restoring…</b> {{ fmt(progress.count) }} of {{ fmt(progress.total) }} keys</span>
          <span class="kh-muted text-[11px]">Stop finishes the current batch, then halts. Keys already written stay written.</span>
        </div>
      </template>

      <!-- 5. Report -->
      <template v-else-if="phase === 'report'">
        <div class="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto px-2 pt-2">
          <ErrorBox v-if="runError" :error="runError" />
          <template v-if="report">
            <p class="flex items-center gap-2 font-semibold"><i class="pi" :class="reportTitle(report).icon" :style="{ color: reportTitle(report).color }" />{{ reportTitle(report).text }}</p>
            <ErrorBox v-if="report.aborted" :error="report.aborted" />
            <div class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-0.5">
              <template v-for="r in reportRows(report)" :key="r.key">
                <span class="text-right font-semibold tabular-nums" :style="{ color: r.color }">{{ fmt(r.n) }}</span><span>{{ r.label }}</span>
              </template>
              <span class="border-t kh-border" /><span />
              <span class="text-right font-bold tabular-nums" data-kh-report-total>{{ fmt(total) }}</span>
              <span class="flex items-center gap-1">Total = {{ fmt(report.planned) }} planned <i v-if="total === report.planned" class="pi pi-check text-[10px]" style="color: var(--kh-env-dev)" /><template v-else><i class="pi pi-exclamation-triangle text-[10px] text-amber-600" /> does not match the plan</template></span>
            </div>
            <p v-if="report.outcome_unknown" class="text-amber-600">A batch was lost after it was sent: those keys may or may not have changed. Compare again to see the current state.</p>
            <p v-if="report.dropped.field_ttls || report.dropped.stream_meta || report.dropped.pending_groups" class="kh-muted">
              Field TTLs dropped on {{ fmt(report.dropped.field_ttls) }} keys · stream metadata dropped on {{ fmt(report.dropped.stream_meta) }} keys · {{ fmt(report.dropped.pending_groups) }} stream groups had pending entries that were not restored.
            </p>
            <div v-if="report.failures.length" class="max-h-32 shrink-0 overflow-y-auto rounded-md border kh-border">
              <div v-for="f in report.failures" :key="f.key.b64" class="kh-row">
                <span class="kh-mono min-w-0 flex-1 truncate">{{ displayBytes(f.key) }}</span>
                <span class="min-w-0 truncate" style="color: var(--kh-danger)" :title="f.error.message">{{ errorKindLabel[f.error.kind] }}: {{ f.error.message }}</span>
              </div>
            </div>
            <p v-if="undoId" class="kh-muted"><i class="pi pi-history mr-1 text-[10px]" />Undo copy saved: "Before {{ operationLabel }}" (Snapshots › Automatic)</p>
            <p v-else-if="withoutUndo" class="kh-muted"><i class="pi pi-history mr-1 text-[10px]" />No undo copy (you continued without undo).</p>
          </template>
        </div>
      </template>
    </div>

    <template #footer>
      <div class="flex w-full items-center gap-2">
        <template v-if="phase === 'target'">
          <span class="flex-1" />
          <Button label="Cancel" size="small" severity="secondary" text @click="close" />
          <span v-tooltip.top="nextReason"><Button label="Next ›" size="small" :disabled="!!nextReason" autofocus data-kh-restore-next @click="plan_" /></span>
        </template>
        <template v-else-if="phase === 'planning'">
          <span class="flex-1" />
          <Button label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
        </template>
        <template v-else-if="phase === 'plan_stopped' || phase === 'plan_error'">
          <span class="flex-1" />
          <Button label="Cancel" size="small" severity="secondary" text @click="close" />
          <Button v-if="!loadError" label="Preview again" icon="pi pi-refresh" size="small" @click="plan_" />
        </template>
        <template v-else-if="phase === 'plan' && counts">
          <Button label="Preview again" icon="pi pi-refresh" size="small" severity="secondary" text @click="plan_" />
          <span class="kh-muted min-w-0 truncate text-[11px]">{{ replayNote ? 'Selection reapplied to the new plan. ' : '' }}{{ selectionText(counts) }}</span>
          <span class="flex-1" />
          <Button label="Cancel" size="small" severity="secondary" text @click="close" />
          <span v-tooltip.top="counts.selected === 0 ? 'Nothing selected' : ''"><Button :label="continueLabel(counts)" size="small" :disabled="counts.selected === 0" @click="toConfirm" /></span>
        </template>
        <template v-else-if="phase === 'confirm' && counts">
          <Button label="‹ Back" size="small" severity="secondary" text @click="phase = 'plan'" />
          <span v-if="confirmNote" class="kh-muted min-w-0 truncate text-[11px]">{{ confirmNote }}</span>
          <span class="flex-1" />
          <Button label="Cancel" size="small" severity="secondary" text @click="close" />
          <Button :label="runButton.label" size="small" :severity="runButton.danger ? 'danger' : undefined" :disabled="!confirmed" data-kh-restore-run @click="run" />
        </template>
        <template v-else-if="phase === 'saving' || phase === 'running'">
          <span class="flex-1" />
          <Button label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
        </template>
        <template v-else-if="phase === 'undo_unavailable'">
          <span class="flex-1" />
          <Button label="Cancel" size="small" severity="secondary" text @click="close" />
          <Button label="Restore without undo" size="small" severity="danger" :disabled="!withoutUndo" @click="runRestore(null, true)" />
        </template>
        <template v-else-if="phase === 'report'">
          <Button label="Copy report" icon="pi pi-copy" size="small" severity="secondary" text :disabled="!report" @click="copyReport" />
          <Button label="Compare now" icon="pi pi-arrow-right-arrow-left" size="small" severity="secondary" text @click="compareNow" />
          <span class="flex-1" />
          <Button v-if="undoId" label="Undo…" icon="pi pi-undo" size="small" severity="secondary" @click="undoNow" />
          <Button label="Close" size="small" @click="finish()" />
        </template>
        <template v-else>
          <span class="flex-1" />
          <Button label="Close" size="small" @click="close" />
        </template>
      </div>
    </template>
  </Dialog>
</template>
