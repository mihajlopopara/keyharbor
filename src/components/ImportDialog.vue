<script setup lang="ts">
// Import: the file chosen in the native dialog (Rust) is checked
// completely before it is added. Nothing is written to Redis.
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { ImportResult } from '@/lib/bindings/ImportResult'
import type { ImportStart } from '@/lib/bindings/ImportStart'
import { ipc } from '@/lib/ipc'
import { focusPrimary } from '@/lib/dialogKeys'
import { fmt, longDateTime } from '@/lib/snapshots'
import { useProfiles } from '@/stores/profiles'
import ErrorBox from './ErrorBox.vue'
import SnapshotStateBadge from './SnapshotStateBadge.vue'

const props = defineProps<{ pending: ImportStart }>()
const emit = defineEmits<{ close: []; open: [id: string, allConnections: boolean]; again: [] }>()
const profiles = useProfiles()

const phase = ref<'validating' | 'stopped' | 'result' | 'error'>('validating')
const result = ref<ImportResult | null>(null)
const error = ref<EngineError | null>(null)
const progress = ref({ bytes: 0, total: 0 })
let timer: ReturnType<typeof setInterval> | undefined
onBeforeUnmount(() => clearInterval(timer))
onMounted(async () => {
  timer = setInterval(async () => {
    const p = await ipc.snapshotProgress(props.pending.request_id).catch(() => null)
    if (p) progress.value = { bytes: p.bytes, total: p.bytes_total }
  }, 200)
  try {
    result.value = await ipc.snapshotImportWait(props.pending.request_id)
    phase.value = 'result'
  } catch (e) {
    const err = e as EngineError
    if (err.kind === 'cancelled') phase.value = 'stopped'
    else {
      error.value = err
      phase.value = 'error'
    }
  } finally {
    clearInterval(timer)
  }
})
watch(phase, (p) => focusPrimary(p))
const pct = computed(() => (progress.value.total ? Math.min(100, Math.round((progress.value.bytes / progress.value.total) * 100)) : 0))
const added = computed(() => (result.value && 'added' in result.value ? result.value.added : null))
const dup = computed(() => (result.value && 'duplicate_of' in result.value ? result.value.duplicate_of : null))
const refused = computed(() => (result.value && 'refused' in result.value ? result.value.refused : null))
function openAdded() {
  const s = added.value?.summary ?? dup.value
  if (!s) return
  emit('open', s.id, !profiles.byId.has(s.source_profile_id))
}
</script>

<template>
  <Dialog
    :visible="true"
    modal
    header="Import snapshot"
    :closable="phase !== 'validating'"
    :style="{ width: '520px', height: '360px' }"
    :pt="{ root: { 'data-kh-dialog-phase': phase }, content: { class: 'flex-1 min-h-0 overflow-y-auto' }, footer: { class: 'h-[52px] shrink-0' } }"
    @update:visible="phase !== 'validating' && emit('close')"
  >
    <div class="flex flex-col gap-2 text-[12px]">
      <template v-if="phase === 'validating'">
        <div class="mt-4 h-2 overflow-hidden rounded-full" style="background: var(--kh-bar-track)"><div class="h-full rounded-full transition-[width]" :style="{ width: `${pct}%`, background: 'var(--kh-accent)' }" /></div>
        <span>Checking <span class="kh-mono">{{ pending.file_name }}</span>… {{ pct }}%</span>
        <span class="kh-muted text-[11px]">The file is checked completely before it is added. Nothing is written to Redis.</span>
      </template>
      <p v-else-if="phase === 'stopped'" class="pt-4">Import stopped. Nothing was added.</p>
      <template v-else-if="phase === 'error' && error">
        <p class="flex items-center gap-2 pt-2 font-semibold"><i class="pi pi-times-circle" style="color: var(--kh-danger)" />Not imported</p>
        <ErrorBox :error="error" />
      </template>
      <template v-else-if="added">
        <p class="flex items-center gap-2 pt-2 text-[13px] font-semibold"><i class="pi pi-check-circle" style="color: var(--kh-env-dev)" />Added to the library</p>
        <div class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5">
          <span class="kh-label text-left">Name</span><span class="truncate">{{ added.summary.name }}</span>
          <span class="kh-label text-left">Source</span><span class="truncate">{{ added.summary.source_name }} · {{ added.summary.server_version ?? 'version unknown' }} · db {{ added.summary.db }}</span>
          <span class="kh-label text-left">Created</span><span>{{ longDateTime(added.summary.created_ms) }}</span>
          <span class="kh-label text-left">Keys</span><span class="flex items-center gap-2">{{ fmt(added.summary.key_count) }} <SnapshotStateBadge :summary="added.summary" /></span>
        </div>
        <p v-if="added.unknown_record_kinds > 0" class="text-amber-600">Made by a newer KeyHarbor (format {{ added.format_version }}): {{ fmt(added.unknown_record_kinds) }} records of unknown kinds were skipped.</p>
      </template>
      <template v-else-if="dup">
        <p class="flex items-center gap-2 pt-2 text-[13px] font-semibold"><i class="pi pi-info-circle" />Already in the library</p>
        <p>This snapshot is already in the library as "{{ dup.name }}".</p>
      </template>
      <template v-else-if="refused">
        <p class="flex items-center gap-2 pt-2 text-[13px] font-semibold"><i class="pi pi-times-circle" style="color: var(--kh-danger)" />Not imported</p>
        <p v-if="refused.code === 'integrity'"><b>Integrity check failed</b>: the file was changed or damaged after it was written. Nothing was added.</p>
        <p v-else-if="refused.code === 'incomplete'"><b>The file is incomplete</b> (it ends before its trailer). Nothing was added.</p>
        <p v-else-if="refused.code === 'newer_major'"><b>{{ refused.message.match(/format \d+\.\d+/) ? `Made by a newer KeyHarbor (${refused.message.match(/format \d+\.\d+/)![0]})` : 'Made by a newer KeyHarbor' }}</b>. {{ refused.message }}</p>
        <p v-else-if="refused.code === 'not_snapshot'">This is not a KeyHarbor snapshot file.</p>
        <p v-else>The file is damaged: {{ refused.message }}. Nothing was added.</p>
      </template>
    </div>
    <template #footer>
      <div class="flex w-full items-center gap-2">
        <span class="flex-1" />
        <Button v-if="phase === 'validating'" label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="ipc.cancel(pending.request_id)" />
        <template v-else-if="added || dup">
          <Button label="Close" size="small" severity="secondary" text @click="emit('close')" />
          <Button :label="dup ? 'Open it' : 'Open snapshot'" size="small" @click="openAdded" />
        </template>
        <template v-else-if="refused || phase === 'error'">
          <Button label="Close" size="small" severity="secondary" text @click="emit('close')" />
          <Button label="Choose another file…" size="small" @click="emit('again')" />
        </template>
        <Button v-else label="Close" size="small" @click="emit('close')" />
      </div>
    </template>
  </Dialog>
</template>
