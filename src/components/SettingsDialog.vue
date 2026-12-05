<script setup lang="ts">
// Settings: one section, Snapshots. Limits are validated again
// in Rust against the hard limits; the folder is shown, never sent back.
import { computed, onMounted, ref } from 'vue'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import InputNumber from 'primevue/inputnumber'
import ToggleSwitch from 'primevue/toggleswitch'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { SnapshotSettings } from '@/lib/bindings/SnapshotSettings'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { formatBytes } from '@/lib/keys'
import { fmt, GiB, MiB, retentionExcess } from '@/lib/snapshots'
import { useSnapshots } from '@/stores/snapshots'
import ErrorBox from './ErrorBox.vue'

const emit = defineEmits<{ close: [] }>()
const snap = useSnapshots()
const confirm = useConfirm()
const toast = useToast()

const loaded = ref<SnapshotSettings | null>(null)
const error = ref<EngineError | null>(null)
const enabled = ref(true)
const maxKeys = ref<number | null>(100_000)
const maxMiB = ref<number | null>(512)
const keepCount = ref<number | null>(50)
const keepGiB = ref<number | null>(2)
const saving = ref(false)
const rebuilding = ref(false)

function fill(s: SnapshotSettings) {
  loaded.value = s
  enabled.value = s.auto.enabled
  maxKeys.value = s.auto.max_keys
  maxMiB.value = Math.round(s.auto.max_bytes / MiB)
  keepCount.value = s.auto.keep_count
  keepGiB.value = +(s.auto.keep_bytes / GiB).toFixed(2)
}
onMounted(async () => {
  try {
    fill(await ipc.snapshotSettingsGet())
  } catch (e) {
    error.value = e as EngineError
  }
})
const inRange = (v: number | null, lo: number, hi: number) => v !== null && v >= lo && v <= hi
const valid = computed(() => inRange(maxKeys.value, 1, 1_000_000) && inRange(maxMiB.value, 1, 4096) && inRange(keepCount.value, 1, 1000) && inRange(keepGiB.value, 1, 100))
const next = computed(() => ({ enabled: enabled.value, max_keys: maxKeys.value ?? 0, max_bytes: (maxMiB.value ?? 0) * MiB, keep_count: keepCount.value ?? 0, keep_bytes: Math.round((keepGiB.value ?? 0) * GiB) }))
const changed = computed(() => {
  const a = loaded.value?.auto
  if (!a) return false
  const n = next.value
  return a.enabled !== n.enabled || a.max_keys !== n.max_keys || Math.round(a.max_bytes / MiB) !== maxMiB.value || a.keep_count !== n.keep_count || Math.abs(a.keep_bytes - n.keep_bytes) > 1024
})
const usage = computed(() => {
  const u = loaded.value?.usage
  if (!u) return ''
  return `${fmt(u.count)} snapshots · ${formatBytes(u.bytes)} (undo copies: ${fmt(u.auto_count)} · ${formatBytes(u.auto_bytes)})`
})

async function save() {
  if (!valid.value || !changed.value || !loaded.value) return
  // Lowered retention deletes old undo copies at once: ask first.
  const autos = await ipc.snapshotList({ profile_id: null, kind: 'automatic' }).catch(() => [])
  const excess = retentionExcess(autos.sort((a, b) => b.created_ms - a.created_ms), next.value.keep_count, next.value.keep_bytes)
  if (excess.length) {
    confirm.require({
      header: 'Delete old undo copies',
      message: `The new limits delete the ${fmt(excess.length)} oldest undo ${excess.length === 1 ? 'copy' : 'copies'} (${formatBytes(excess.reduce((n, s) => n + s.size_bytes, 0))}) now.`,
      acceptProps: { label: 'Delete and save', severity: 'danger', size: 'small' },
      rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
      accept: () => commit(),
    })
  } else await commit()
}
async function commit() {
  saving.value = true
  try {
    const s = await ipc.snapshotSettingsSet({ ...loaded.value!, auto: next.value })
    snap.settings = s
    snap.bump()
    emit('close')
  } catch (e) {
    error.value = e as EngineError
  } finally {
    saving.value = false
  }
}
async function reveal() {
  try {
    await ipc.snapshotRevealFolder()
  } catch (e) {
    toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 6000 })
  }
}
async function rebuild() {
  rebuilding.value = true
  try {
    const r = await ipc.snapshotRebuildIndex()
    toast.add({ severity: 'success', summary: `Index rebuilt: ${fmt(r.snapshots)} snapshots, ${fmt(r.skipped_files)} files skipped (damaged)`, life: 5000 })
    snap.bump()
    fill(await ipc.snapshotSettingsGet())
  } catch (e) {
    error.value = e as EngineError
  } finally {
    rebuilding.value = false
  }
}
</script>

<template>
  <Dialog
    :visible="true"
    modal
    header="Settings"
    :style="{ width: '640px', height: '540px' }"
    :pt="{ root: { 'data-kh-dialog-phase': 'settings' }, content: { class: 'flex-1 min-h-0 overflow-hidden p-0' }, footer: { class: 'h-[52px] shrink-0 border-t kh-border pt-3' } }"
    @update:visible="emit('close')"
  >
    <div class="flex h-full min-h-0 text-[12px]">
      <nav class="w-36 shrink-0 border-r kh-border p-1.5">
        <button type="button" class="w-full rounded px-2 py-1 text-left font-semibold shadow-[inset_2px_0_0_var(--kh-accent)]" style="background: var(--kh-sel-bg); color: var(--kh-accent-text)" aria-current="page">Snapshots</button>
      </nav>
      <div class="min-w-0 flex-1 overflow-y-auto px-4 py-2">
        <ErrorBox v-if="error" :error="error" class="mb-2" />
        <div class="kh-section mb-1.5">Automatic undo copies</div>
        <label class="flex items-start gap-2">
          <ToggleSwitch v-model="enabled" class="mt-0.5 shrink-0" data-kh-settings-auto aria-label="Save automatic undo copies" />
          <span>Save an undo copy before bulk Delete, Set TTL and Remove TTL, key Delete, and restores that overwrite or delete keys</span>
        </label>
        <div class="mt-2 flex flex-col gap-1.5" :class="{ 'opacity-50': !enabled }">
          <div class="flex items-center gap-2">
            <span class="kh-label w-28 shrink-0 text-left">Largest undo copy</span>
            <InputNumber v-model="maxKeys" size="small" :min="1" :max="1000000" :disabled="!enabled" :invalid="!inRange(maxKeys, 1, 1000000)" input-class="w-24" aria-label="Largest undo copy in keys" /><span class="kh-muted whitespace-nowrap">keys</span>
            <InputNumber v-model="maxMiB" size="small" :min="1" :max="4096" :disabled="!enabled" :invalid="!inRange(maxMiB, 1, 4096)" input-class="w-16" aria-label="Largest undo copy in MiB" /><span class="kh-muted whitespace-nowrap">MiB</span>
          </div>
          <div class="flex items-center gap-2">
            <span class="kh-label w-28 shrink-0 text-left">Keep the newest</span>
            <InputNumber v-model="keepCount" size="small" :min="1" :max="1000" :disabled="!enabled" :invalid="!inRange(keepCount, 1, 1000)" input-class="w-16" aria-label="Undo copies to keep" /><span class="kh-muted whitespace-nowrap">copies, at most</span>
            <InputNumber v-model="keepGiB" size="small" :min="1" :max="100" :max-fraction-digits="2" :disabled="!enabled" :invalid="!inRange(keepGiB, 1, 100)" input-class="w-16" aria-label="Undo copies total in GiB" /><span class="kh-muted whitespace-nowrap">GiB in total</span>
          </div>
          <span class="kh-muted text-[11px]">Oldest undo copies are deleted first. Manual snapshots are never deleted automatically.</span>
        </div>

        <div class="kh-section mt-4 mb-1.5">Storage</div>
        <div class="flex gap-2">
          <span class="kh-label w-12 shrink-0 text-left">Folder</span>
          <div class="flex min-w-0 flex-col items-start gap-1">
            <span class="kh-mono kh-selectable break-all">{{ loaded?.folder_display ?? '…' }}</span>
            <Button label="Show in file manager" icon="pi pi-folder-open" size="small" severity="secondary" @click="reveal" />
          </div>
        </div>
        <p class="kh-muted mt-1.5">{{ usage }}</p>
        <div class="mt-2 flex items-start gap-2">
          <Button :label="rebuilding ? 'Rebuilding…' : 'Rebuild index'" icon="pi pi-refresh" size="small" severity="secondary" :loading="rebuilding" class="shrink-0" @click="rebuild" />
          <span class="kh-muted text-[11px]">Reads every snapshot file again and rebuilds the list. Use it after copying files into the folder.</span>
        </div>
      </div>
    </div>
    <template #footer>
      <div class="flex w-full items-center gap-2">
        <span class="flex-1" />
        <Button label="Cancel" size="small" severity="secondary" text @click="emit('close')" />
        <span v-tooltip.top="!valid ? 'A value is out of range' : !changed ? 'Nothing changed' : ''"><Button label="Save" size="small" :disabled="!valid || !changed" :loading="saving" @click="save" /></span>
      </div>
    </template>
  </Dialog>
</template>
