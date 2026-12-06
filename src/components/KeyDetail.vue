<script setup lang="ts">
// Key detail: header (name/rename, type, TTL, delete) + editor per type.
// Existing elements are edited with compare-and-set scripts (lib/writes.ts);
// every write on a production connection asks for confirmation first.
import { computed, ref, watch } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import type { Arg } from '@/lib/bindings/Arg'
import type { Blob } from '@/lib/bindings/Blob'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { KeyDetails } from '@/lib/bindings/KeyDetails'
import type { KeyEntry } from '@/lib/bindings/KeyEntry'
import { errorKindLabel, ipc, isEngineError } from '@/lib/ipc'
import { b64ToBytes, bytesToB64, tryUtf8 } from '@/lib/bytes'
import { argBlob, argBytes, argText, displayBytes, formatBytes, formatTtl, KEY_TYPES, typeColor } from '@/lib/keys'
import { applyKey, checkOutcome, WriteConflict } from '@/lib/writes'
import type { Element } from '@/lib/bindings/Element'
import type { KeyCommand } from '@/lib/bindings/KeyCommand'
import { liveTtl, useNow } from '@/lib/ttl'
import { formatScore, SCORE_VIEWS, type ScoreView } from '@/lib/scoreTime'
import type { OpenTab } from '@/stores/connections'
import { useSnapshots } from '@/stores/snapshots'
import ByteEditor from './ByteEditor.vue'
import UndoCopyDialog from './UndoCopyDialog.vue'

const props = defineProps<{ tab: OpenTab; entry: KeyEntry | null; creating: boolean }>()
const emit = defineEmits<{ changed: [KeyEntry]; removed: [string]; created: [KeyEntry]; cancelCreate: [] }>()
const confirm = useConfirm()
const toast = useToast()
const snap = useSnapshots()
const caps = computed(() => props.tab.session.capabilities)

const PAGE = 200
const MAX_BYTES = 1024 * 1024
const details = ref<KeyDetails | null>(null)
const loading = ref(false)
const loadingMore = ref(false)
const error = ref<EngineError | null>(null)

// Accumulated collection pages.
type Row = { id: string; cells: string[]; a: Blob; b?: Blob; index?: number; score?: string; fields?: [Blob, Blob][] }
const rows = ref<Row[]>([])
const next = ref<string | null>(null)
const selectedRow = ref<string | null>(null)

// Editor buffers.
const bufA = ref<Uint8Array>(new Uint8Array())
const bufB = ref<Uint8Array>(new Uint8Array())
const bufScore = ref('0')
const editingNew = ref(false)
const stringValue = ref<Uint8Array>(new Uint8Array())
const nameInput = ref('')
const ttlInput = ref('')
// Live TTL: the loaded PTTL minus the time since loading. The TTL box follows
// it until the user types there; at 0 the key is re-read (it has expired).
const now = useNow()
const loadedAt = ref(Date.now())
const ttlEdited = ref(false)
const ttlFocused = ref(false)
const liveMs = computed(() => (details.value ? liveTtl(details.value.ttl_ms, loadedAt.value, now.value) : -2))
const ttlLabel = computed(() => (details.value && details.value.ttl_ms >= 0 && liveMs.value === 0 ? 'expired' : formatTtl(liveMs.value)))
watch(liveMs, (ms, before) => {
  if (!details.value || details.value.ttl_ms < 0) return
  if (!ttlEdited.value && !ttlFocused.value) ttlInput.value = String(Math.ceil(ms / 1000))
  if (ms === 0 && before !== 0 && !loading.value) load()
})
const streamFields = ref<{ f: string; v: string }[]>([{ f: '', v: '' }])

const target = computed(() => ({ connectionId: props.tab.session.connection_id, db: props.tab.db }))
const keyArg = computed<Arg | null>(() => (props.entry ? argBlob(props.entry.key) : null))
const keyName = computed(() => (props.entry ? displayBytes(props.entry.key) : ''))
const isProd = computed(() => props.tab.profile.environment === 'production')
const readOnly = computed(() => props.tab.session.read_only)
const type = computed(() => details.value?.key_type ?? props.entry?.key_type ?? null)
/** Binary (non-text) key names cannot be renamed through a text field safely. */
const nameEditable = computed(() => !!props.entry && !props.entry.key.truncated && tryUtf8(b64ToBytes(props.entry.key.b64)) === keyName.value)

function confirmProd(action: string): Promise<boolean> {
  if (!isProd.value) return Promise.resolve(true)
  return new Promise((resolve) =>
    confirm.require({
      header: 'Write to PRODUCTION',
      message: `${action}\n\nServer: ${props.tab.profile.name}  ·  db ${props.tab.db}\nKey: ${keyName.value || '(new key)'}`,
      acceptProps: { label: 'Apply to production', severity: 'danger', size: 'small' },
      rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
      accept: () => resolve(true),
      reject: () => resolve(false),
      onHide: () => resolve(false),
    }),
  )
}

function report(e: unknown) {
  if (e instanceof WriteConflict) toast.add({ severity: 'warn', summary: 'Not saved', detail: e.message, life: 7000 })
  else if (isEngineError(e)) toast.add({ severity: 'error', summary: errorKindLabel[e.kind], detail: e.message, life: 8000 })
  else toast.add({ severity: 'error', summary: 'Error', detail: String(e), life: 8000 })
}

function toRows(d: KeyDetails): Row[] {
  const v = d.value
  const txt = (b: Blob) => displayBytes(b) + (b.truncated ? ' …' : '')
  switch (v.kind) {
    case 'hash':
      return v.entries.map(([f, val]) => ({ id: f.b64, cells: [txt(f), txt(val)], a: f, b: val }))
    case 'list':
      return v.items.map((it, i) => ({ id: `${v.offset + i}`, cells: [`${v.offset + i}`, txt(it)], a: it, index: v.offset + i }))
    case 'set':
      return v.members.map((m) => ({ id: m.b64, cells: [txt(m)], a: m }))
    case 'zset':
      return v.members.map(([m, s]) => ({ id: m.b64, cells: [s, txt(m)], a: m, score: s }))
    case 'stream':
      return v.entries.map((e) => ({
        id: e.id,
        cells: [e.id, e.fields.map(([f, x]) => `${displayBytes(f)}=${displayBytes(x)}`).join('  ')],
        a: { b64: '', len: 0, truncated: false },
        fields: e.fields,
      }))
    default:
      return []
  }
}

async function load(append = false) {
  if (!props.entry) return
  append ? (loadingMore.value = true) : (loading.value = true)
  error.value = null
  try {
    const d = await ipc.keyLoad({
      request_id: crypto.randomUUID(),
      connection_id: props.tab.session.connection_id,
      db: props.tab.db,
      key: argBlob(props.entry.key),
      cursor: append ? next.value : null,
      limit: PAGE,
      max_bytes: MAX_BYTES,
    })
    details.value = d
    const newRows = toRows(d)
    if (append) {
      const have = new Set(rows.value.map((r) => r.id))
      rows.value.push(...newRows.filter((r) => !have.has(r.id))) // HSCAN/SSCAN may repeat
    } else {
      rows.value = newRows
      selectedRow.value = null
      editingNew.value = false
    }
    const v = d.value
    next.value = 'next' in v ? v.next : null
    if (v.kind === 'string') stringValue.value = b64ToBytes(v.value.b64)
    nameInput.value = displayBytes(d.key)
    ttlInput.value = d.ttl_ms >= 0 ? String(Math.ceil(d.ttl_ms / 1000)) : ''
    loadedAt.value = Date.now()
    ttlEdited.value = false
  } catch (e) {
    error.value = e as EngineError
  } finally {
    loading.value = false
    loadingMore.value = false
  }
}

watch(
  () => [props.entry?.key.b64, props.tab.db],
  () => {
    details.value = null
    rows.value = []
    if (props.entry) load()
  },
  { immediate: true },
)

function entryFromDetails(): KeyEntry | null {
  const d = details.value
  return d && props.entry ? { key: props.entry.key, key_type: d.key_type === 'none' ? null : d.key_type, ttl_ms: d.ttl_ms, node: props.entry.node } : null
}

/** `casWhat`: the command only applies to what was loaded; anything else is a conflict about it. */
async function write(action: string, command: KeyCommand, casWhat?: string) {
  if (!(await confirmProd(action))) return false
  try {
    const r = await applyKey(target.value, command)
    if (casWhat) checkOutcome(r, casWhat)
    await load()
    const e = entryFromDetails()
    if (e) emit('changed', e)
    return true
  } catch (e) {
    report(e)
    return false
  }
}

// ---- header actions
async function saveTtl() {
  if (!keyArg.value) return
  const s = ttlInput.value.trim()
  if (s === '' || s === '-1') {
    await write('Remove expiry (PERSIST)', { op: 'persist', key: keyArg.value })
  } else if (/^\d+$/.test(s) && Number(s) > 0) {
    await write(`Set TTL to ${s}s (EXPIRE)`, { op: 'expire', key: keyArg.value, ttl_s: Number(s) })
  } else {
    toast.add({ severity: 'warn', summary: 'TTL must be a positive number of seconds, or empty for no expiry', life: 5000 })
  }
}

async function rename() {
  if (!keyArg.value || !props.entry) return
  const newName = nameInput.value
  if (!newName || newName === keyName.value) return
  if (!nameEditable.value) return report('This key name is binary or too long to rename here; use the console.')
  if (!(await confirmProd(`Rename to "${newName}"`))) return
  try {
    const r = await applyKey(target.value, { op: 'rename', key: keyArg.value, to: argText(newName), overwrite: false })
    if (r.outcome === 'name_taken') {
      const overwrite = await new Promise<boolean>((resolve) =>
        confirm.require({
          header: 'Key already exists',
          message: `"${newName}" already exists. Overwrite it? Its current value will be lost.`,
          acceptProps: { label: 'Overwrite', severity: 'danger', size: 'small' },
          rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
          accept: () => resolve(true),
          reject: () => resolve(false),
          onHide: () => resolve(false),
        }),
      )
      if (!overwrite) return
      await applyKey(target.value, { op: 'rename', key: keyArg.value, to: argText(newName), overwrite: true })
    }
    const oldB64 = props.entry.key.b64
    const newBlob = { b64: bytesToB64(new TextEncoder().encode(newName)), len: newName.length, truncated: false }
    emit('removed', oldB64)
    emit('created', { key: newBlob, key_type: details.value?.key_type ?? null, ttl_ms: details.value?.ttl_ms ?? -1, node: null })
  } catch (e) {
    report(e)
  }
}

// Delete: confirm, then the undo copy (UndoCopyDialog), then UNLINK and the result toast.
const pendingDelete = ref<{ key: Arg; name: string; b64: string } | null>(null)
function removeKey() {
  if (!keyArg.value || !props.entry) return
  const b64 = props.entry.key.b64
  // Stores without snapshots can't keep an undo copy.
  const undo = caps.value.snapshots && snap.undoOn()
  confirm.require({
    header: 'Delete key',
    message: `Delete "${keyName.value}"?\n\nServer: ${props.tab.profile.name}  ·  db ${props.tab.db}${undo ? '\n\nAn undo copy is saved first.' : ''}`,
    acceptProps: { label: 'Delete', severity: 'danger', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: () => {
      pendingDelete.value = { key: keyArg.value!, name: keyName.value, b64 }
      if (!caps.value.snapshots) finishDelete(null)
    },
  })
}
async function finishDelete(snapshotId: string | null) {
  const p = pendingDelete.value
  pendingDelete.value = null
  if (!p) return
  try {
    await applyKey(target.value, { op: 'delete', key: p.key })
    emit('removed', p.b64)
    if (snapshotId) snap.bump()
    snap.resultToast({ summary: `Deleted ${p.name}`, detail: `${p.name} · ${props.tab.profile.name} · db ${props.tab.db}`, snapshotId })
  } catch (e) {
    report(e)
  }
}
function cancelDelete(message: string | null) {
  pendingDelete.value = null
  if (message) toast.add({ severity: 'info', summary: message, life: 4000 })
}
function snapshotKey() {
  if (!props.entry) return
  snap.openCapture({ tabId: props.tab.tabId, scope: { kind: 'key', key: argBlob(props.entry.key) }, keyText: keyName.value })
}
defineExpose({ removeKey })

// ---- string
async function saveString() {
  const d = details.value
  if (!keyArg.value || d?.value.kind !== 'string') return
  if (d.value.value.truncated) return
  const original = b64ToBytes(d.value.value.b64)
  await write('Save string value', { op: 'replace_string', key: keyArg.value, expected: argBytes(original), value: argBytes(stringValue.value) }, 'The value')
}

// ---- collections
const selected = computed(() => rows.value.find((r) => r.id === selectedRow.value) ?? null)

function pick(r: Row) {
  selectedRow.value = r.id
  editingNew.value = false
  bufA.value = b64ToBytes(r.a.b64)
  bufB.value = r.b ? b64ToBytes(r.b.b64) : new Uint8Array()
  bufScore.value = r.score ?? '0'
}

function startAdd() {
  selectedRow.value = null
  editingNew.value = true
  bufA.value = new Uint8Array()
  bufB.value = new Uint8Array()
  bufScore.value = '0'
  streamFields.value = [{ f: '', v: '' }]
}

const selTruncated = computed(() => !!selected.value && (selected.value.a.truncated || !!selected.value.b?.truncated))

/** The element the editor buffers describe, for a key of type `t`. */
function bufferedElement(t: string | null | undefined, where: 'left' | 'right' = 'right'): Element | null {
  switch (t) {
    case 'string': return { type: 'string', value: argBytes(bufA.value) }
    case 'hash': return { type: 'hash_field', field: argBytes(bufA.value), value: argBytes(bufB.value) }
    case 'list': return { type: 'list_item', value: argBytes(bufA.value), head: where === 'left' }
    case 'set': return { type: 'set_member', member: argBytes(bufA.value) }
    case 'zset': return { type: 'zset_member', member: argBytes(bufA.value), score: bufScore.value }
    case 'stream': return { type: 'stream_entry', fields: streamFields.value.filter((p) => p.f).map((p) => [argText(p.f), argText(p.v)] as [Arg, Arg]) }
    default: return null
  }
}

async function saveRow(where: 'left' | 'right' = 'right') {
  const k = keyArg.value
  if (!k) return
  const t = type.value
  const r = selected.value
  let ok = false
  if (editingNew.value) {
    const element = bufferedElement(t, where)
    if (!element || t === 'string') return
    if (t === 'hash' && rows.value.some((x) => x.a.b64 === bytesToB64(bufA.value))) return report(new WriteConflict('That field already exists; select it to edit.'))
    ok = await write(`Add to ${t}`, { op: 'add_element', key: k, element })
  } else if (r) {
    const element = bufferedElement(t)
    const old = (
      {
        hash: { type: 'hash_field', field: argBlob(r.a), expected: argBlob(r.b!) },
        list: { type: 'list_item', index: r.index!, expected: argBlob(r.a) },
        set: { type: 'set_member', member: argBlob(r.a) },
        zset: { type: 'zset_member', member: argBlob(r.a) },
      } as const
    )[t as 'hash' | 'list' | 'set' | 'zset']
    const what = { hash: 'The field', list: 'The element', set: 'The member', zset: 'The member' }[t as 'hash' | 'list' | 'set' | 'zset']
    const action = { hash: 'Update hash field', list: `Update list element #${r.index}`, set: 'Replace set member', zset: 'Update sorted set member' }[t as 'hash' | 'list' | 'set' | 'zset']
    if (element && old) ok = await write(action, { op: 'replace_element', key: k, old, new: element }, what)
  }
  if (ok) editingNew.value = false
}

async function deleteRow() {
  const k = keyArg.value
  const r = selected.value
  if (!k || !r) return
  const t = type.value
  if (t === 'list') {
    await write(`Remove list element #${r.index}`, { op: 'remove_element', key: k, element: { type: 'list_item', index: r.index!, expected: argBlob(r.a) } }, 'The element')
    return
  }
  const element = (
    {
      hash: { type: 'hash_field', field: argBlob(r.a), expected: argBlob(r.b!) },
      set: { type: 'set_member', member: argBlob(r.a) },
      zset: { type: 'zset_member', member: argBlob(r.a) },
      stream: { type: 'stream_entry', id: r.id },
    } as const
  )[t as 'hash' | 'set' | 'zset' | 'stream']
  if (element) await write(`Remove ${t} element`, { op: 'remove_element', key: k, element })
}

// Sorted sets: show scores as numbers or as dates (display only; remembered).
const scoreView = ref<ScoreView>('auto')
ipc.settingsGet('ui.zset.scoreView').then((v) => {
  if (SCORE_VIEWS.some((o) => o.value === v)) scoreView.value = v as ScoreView
}).catch(() => undefined)
watch(scoreView, (v) => ipc.settingsSet('ui.zset.scoreView', v).catch(() => undefined))
const anyDate = computed(() => type.value === 'zset' && rows.value.some((r) => r.score !== undefined && formatScore(r.score, scoreView.value, 0).isDate))
const scorePreview = computed(() => (type.value === 'zset' && bufScore.value.trim() ? formatScore(bufScore.value.trim(), scoreView.value, now.value) : null))

/** Width of the first column per type (index / score / field / id). */
const firstCol = computed(() => ({ list: 'w-14', zset: anyDate.value ? 'w-64' : 'w-24', stream: 'w-44', hash: 'w-56' })[type.value ?? ''] ?? 'w-56')

const columns = computed(() => {
  switch (type.value) {
    case 'hash': return ['Field', 'Value']
    case 'list': return ['#', 'Element']
    case 'set': return ['Member']
    case 'zset': return ['Score', 'Member']
    case 'stream': return ['ID', 'Fields']
    default: return []
  }
})

// ---- create key
const newType = ref<string>('string')
/** Value types this store holds. */
const newTypes = computed(() => KEY_TYPES.filter((t) => caps.value.data_types.includes(t)))
const newName = ref('')
const newTtl = ref('')
async function createKey() {
  const name = newName.value
  if (!name) return report(new WriteConflict('Enter a key name.'))
  const k = argText(name)
  const ttl = newTtl.value.trim()
  if (ttl && !(/^\d+$/.test(ttl) && Number(ttl) > 0)) return report(new WriteConflict('TTL must be a positive number of seconds.'))
  const first = bufferedElement(newType.value)
  if (!first) return
  if (!(await confirmProd(`Create ${newType.value} key "${name}"`))) return
  try {
    const r = await applyKey(target.value, { op: 'create', key: k, first, ttl_s: ttl ? Number(ttl) : null })
    if (r.outcome === 'key_exists') throw new WriteConflict(`"${name}" already exists.`)
    const blob = { b64: bytesToB64(new TextEncoder().encode(name)), len: name.length, truncated: false }
    emit('created', { key: blob, key_type: newType.value, ttl_ms: ttl ? Number(ttl) * 1000 : -1, node: null })
    newName.value = ''
    newTtl.value = ''
  } catch (e) {
    report(e)
  }
}
watch(
  () => props.creating,
  (c) => {
    if (c) {
      bufA.value = new Uint8Array()
      bufB.value = new Uint8Array()
      bufScore.value = '0'
      streamFields.value = [{ f: '', v: '' }]
    }
  },
)
</script>

<template>
  <!-- Create key -->
  <div v-if="creating" class="flex h-full min-h-0 flex-col gap-2 p-3">
    <div class="flex items-center gap-2">
      <span class="kh-label w-14">Key</span>
      <InputText v-model="newName" size="small" class="kh-mono flex-1" placeholder="new:key:name" autofocus />
      <span class="kh-label">Type</span>
      <Select v-model="newType" :options="newTypes" size="small" class="w-28" />
      <span class="kh-label">TTL (s)</span>
      <InputText v-model="newTtl" size="small" class="w-20" placeholder="none" />
    </div>
    <template v-if="newType === 'stream'">
      <div v-for="(p, i) in streamFields" :key="i" class="flex gap-1">
        <InputText v-model="p.f" size="small" class="kh-mono w-48" placeholder="field" />
        <InputText v-model="p.v" size="small" class="kh-mono flex-1" placeholder="value" />
      </div>
      <button type="button" class="self-start underline" @click="streamFields.push({ f: '', v: '' })">+ field</button>
    </template>
    <template v-else>
      <div v-if="newType === 'zset'" class="flex items-center gap-2"><span class="kh-label w-14">Score</span><InputText v-model="bufScore" size="small" class="w-32" /></div>
      <ByteEditor v-model="bufA" :label="newType === 'hash' ? 'Field' : newType === 'string' ? 'Value' : 'Element'" :single="newType === 'hash'" :rows="newType === 'string' ? 12 : 3" />
      <ByteEditor v-if="newType === 'hash'" v-model="bufB" label="Value" :rows="6" />
    </template>
    <div class="flex justify-end gap-2">
      <Button label="Cancel" size="small" severity="secondary" text @click="emit('cancelCreate')" />
      <Button label="Create key" size="small" :disabled="readOnly" @click="createKey" />
    </div>
  </div>

  <div v-else-if="!entry" class="kh-muted flex h-full items-center justify-center">Select a key to see its value.</div>

  <div v-else class="flex h-full min-h-0 flex-col">
    <!-- Header -->
    <div class="flex items-center gap-2 border-b kh-border px-2 py-1.5" style="background: var(--kh-toolbar)">
      <span class="kh-label">Key</span>
      <InputText v-model="nameInput" size="small" class="kh-mono min-w-0 flex-1" :disabled="readOnly || !nameEditable" :title="nameEditable ? 'Edit and press Enter to rename' : 'Binary key name — rename from the console'" aria-label="Key name" @keydown.enter="rename" />
      <span class="rounded px-1.5 text-[10px] font-bold uppercase text-white" :style="{ background: typeColor(type) }">{{ type ?? '—' }}</span>
      <span class="kh-label">TTL (s)</span>
      <InputText v-model="ttlInput" size="small" class="w-20 tabular-nums" placeholder="∞" :disabled="readOnly" aria-label="TTL seconds" @input="ttlEdited = true" @focus="ttlFocused = true" @blur="ttlFocused = false" @keydown.enter="saveTtl" />
      <Button icon="pi pi-check" size="small" text aria-label="Apply TTL" v-tooltip.bottom="'Apply TTL (empty = no expiry)'" :disabled="readOnly" @click="saveTtl" />
      <Button icon="pi pi-refresh" size="small" text aria-label="Reload" v-tooltip.bottom="'Reload'" :loading="loading" :disabled="!!pendingDelete" @click="load()" />
      <Button v-if="caps.snapshots" icon="pi pi-camera" size="small" text aria-label="Snapshot this key" v-tooltip.bottom="'Snapshot this key…'" :disabled="!!pendingDelete" @click="snapshotKey" />
      <Button icon="pi pi-trash" size="small" text severity="danger" aria-label="Delete key" v-tooltip.bottom="'Delete key'" :disabled="readOnly || !!pendingDelete" @click="removeKey" />
    </div>
    <div v-if="details" class="kh-muted flex gap-4 border-b kh-border px-2 py-0.5 text-[10.5px]">
      <span>{{ details.key_type === 'string' ? 'size' : 'length' }}: {{ details.len?.toLocaleString() ?? '—' }}</span>
      <span :class="{ 'text-amber-600': ttlLabel === 'expired' }">TTL: {{ ttlLabel }}</span>
      <span>encoding: {{ details.encoding ?? '—' }}</span>
      <span v-if="caps.memory_usage">memory: {{ formatBytes(details.memory_bytes) }}</span>
      <span class="ml-auto">{{ details.duration_ms.toFixed(1) }} ms</span>
    </div>

    <div v-if="error" class="m-2 rounded border border-red-400 p-2" style="color: var(--kh-danger)">{{ errorKindLabel[error.kind] }}: {{ error.message }}</div>

    <template v-if="details">
      <div v-if="details.value.kind === 'missing'" class="kh-muted p-4">This key no longer exists (deleted or expired).</div>

      <div v-else-if="details.value.kind === 'other'" class="kh-muted p-4">
        Type <b>{{ details.value.type_name }}</b> (module or unknown) has no dedicated editor yet. Use the Console tab — all its commands work there.
      </div>

      <!-- String -->
      <div v-else-if="details.value.kind === 'string'" class="flex min-h-0 flex-1 flex-col gap-1 p-2">
        <div v-if="details.value.value.truncated" class="rounded border border-amber-500 px-2 py-1 text-[11px]">
          Showing the first {{ formatBytes(MAX_BYTES) }} of {{ formatBytes(details.value.value.len) }}. Large values are read-only here.
        </div>
        <ByteEditor v-model="stringValue" class="min-h-0 flex-1" :readonly="readOnly || details.value.value.truncated" :rows="20" />
        <div class="flex justify-end">
          <Button label="Save" size="small" :disabled="readOnly || details.value.value.truncated" @click="saveString" />
        </div>
      </div>

      <!-- Collections -->
      <div v-else class="flex min-h-0 flex-1 flex-col">
        <div class="flex h-[22px] items-center gap-2 border-b kh-border px-2 text-[11px] font-semibold kh-muted" style="background: var(--kh-toolbar)">
          <span v-for="(c, i) in columns" :key="c" :class="i === columns.length - 1 ? 'flex-1' : [firstCol, 'shrink-0', type === 'zset' ? 'text-right pr-3' : '']">{{ c }}</span>
          <template v-if="type === 'zset'">
            <span class="font-normal">Score as</span>
            <select v-model="scoreView" class="h-[18px] rounded border kh-border px-1 text-[10.5px] font-normal" style="background: var(--kh-panel); color: var(--kh-text)" aria-label="Show scores as" :title="SCORE_VIEWS.find((o) => o.value === scoreView)?.hint">
              <option v-for="o in SCORE_VIEWS" :key="o.value" :value="o.value" :title="o.hint">{{ o.label }}</option>
            </select>
          </template>
        </div>
        <div class="min-h-0 flex-1 overflow-y-auto">
          <div
            v-for="r in rows"
            :key="r.id"
            class="kh-row"
            :class="{ 'kh-selected': r.id === selectedRow }"
            @click="pick(r)"
          >
            <template v-for="(c, i) in r.cells" :key="i">
              <span v-if="type === 'zset' && i === 0" class="kh-mono shrink-0 truncate pr-3 text-right" :class="firstCol" :title="formatScore(c, scoreView, now).title">
                <span v-if="formatScore(c, scoreView, now).isDate" class="inline-flex items-center justify-end gap-1">
                  <i class="pi pi-clock text-[9px] kh-muted" />{{ formatScore(c, scoreView, now).text }}
                  <span class="kh-muted inline-block w-14 text-left text-[10px]">{{ formatScore(c, scoreView, now).hint }}</span>
                </span>
                <span v-else class="kh-muted">{{ c }}</span>
              </span>
              <span v-else class="kh-mono truncate" :class="i === r.cells.length - 1 ? 'min-w-0 flex-1' : [firstCol, 'shrink-0', type === 'list' ? 'kh-muted text-right pr-3' : '']" :title="c">{{ c }}</span>
            </template>
          </div>
          <div v-if="!rows.length" class="kh-muted p-3">Empty.</div>
          <button v-if="next" type="button" class="m-2 underline" :disabled="loadingMore" @click="load(true)">
            {{ loadingMore ? 'Loading…' : `Load more (${rows.length.toLocaleString()} of ${details.len?.toLocaleString() ?? '?'})` }}
          </button>
        </div>

        <!-- Element editor -->
        <div class="flex flex-col gap-1 border-t kh-border p-2" style="background: var(--kh-toolbar)">
          <div class="flex items-center gap-1">
            <Button label="Add" icon="pi pi-plus" size="small" severity="secondary" :disabled="readOnly" @click="startAdd" />
            <Button v-if="selected" label="Remove" icon="pi pi-minus" size="small" severity="secondary" :disabled="readOnly" @click="deleteRow" />
            <span class="kh-muted ml-2 text-[11px]">
              {{ editingNew ? `New ${type} element` : selected ? (type === 'stream' ? `Entry ${selected.id}` : 'Edit selected element') : 'Select a row to edit it' }}
            </span>
          </div>
          <template v-if="(editingNew || selected) && type === 'stream'">
            <template v-if="editingNew">
              <div v-for="(p, i) in streamFields" :key="i" class="flex gap-1">
                <InputText v-model="p.f" size="small" class="kh-mono w-40" placeholder="field" />
                <InputText v-model="p.v" size="small" class="kh-mono flex-1" placeholder="value" />
              </div>
              <div class="flex gap-2">
                <button type="button" class="underline" @click="streamFields.push({ f: '', v: '' })">+ field</button>
                <span class="flex-1" />
                <Button label="XADD" size="small" :disabled="readOnly" @click="saveRow()" />
              </div>
            </template>
            <div v-else-if="selected" class="kh-mono max-h-40 overflow-auto">
              <div v-for="(fv, i) in selected.fields" :key="i"><b>{{ displayBytes(fv[0]) }}</b> = {{ displayBytes(fv[1]) }}</div>
              <div class="kh-muted mt-1 font-sans text-[11px]">Stream entries are immutable; remove and add a new one to change it.</div>
            </div>
          </template>
          <template v-else-if="editingNew || selected">
            <div v-if="selTruncated && !editingNew" class="text-[11px]" style="color: var(--kh-danger)">This element is larger than the display limit and cannot be edited here.</div>
            <div class="grid gap-2" :class="type === 'hash' ? 'grid-cols-2' : 'grid-cols-1'">
              <ByteEditor v-model="bufA" :label="type === 'hash' ? 'Field' : type === 'list' ? `Element${selected && !editingNew ? ' #' + selected.index : ''}` : 'Member'" :rows="type === 'hash' ? 2 : 3" :readonly="readOnly" />
              <ByteEditor v-if="type === 'hash'" v-model="bufB" label="Value" :rows="3" :readonly="readOnly" />
            </div>
            <div class="flex items-center gap-2">
              <template v-if="type === 'zset'">
                <span class="kh-label">Score</span><InputText v-model="bufScore" size="small" class="kh-mono w-36" placeholder="e.g. 1.5, -inf" />
                <span v-if="scorePreview?.isDate" class="kh-muted text-[11px]"><i class="pi pi-clock mr-1 text-[9px]" />{{ scorePreview.text }} · {{ scorePreview.hint }}</span>
              </template>
              <span class="flex-1" />
              <template v-if="type === 'list' && editingNew">
                <Button label="Push left" size="small" severity="secondary" :disabled="readOnly" @click="saveRow('left')" />
                <Button label="Push right" size="small" :disabled="readOnly" @click="saveRow('right')" />
              </template>
              <Button v-else label="Save" size="small" :disabled="readOnly || (selTruncated && !editingNew)" @click="saveRow()" />
            </div>
          </template>
        </div>
      </div>
    </template>
    <UndoCopyDialog v-if="pendingDelete" :tab="tab" :key-arg="pendingDelete.key" :key-name="pendingDelete.name" @done="finishDelete" @cancel="cancelDelete" />
  </div>
</template>
