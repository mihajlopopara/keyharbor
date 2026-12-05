<script setup lang="ts">
// Single-key Delete: saves the undo copy first. The dialog
// shows only when the copy takes longer than 300 ms or is unavailable.
import { onBeforeUnmount, onMounted, ref } from 'vue'
import Button from 'primevue/button'
import Dialog from 'primevue/dialog'
import type { Arg } from '@/lib/bindings/Arg'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { UndoUnavailable } from '@/lib/bindings/UndoUnavailable'
import { ipc } from '@/lib/ipc'
import type { OpenTab } from '@/stores/connections'
import ErrorBox from './ErrorBox.vue'
import UndoCopyStep from './UndoCopyStep.vue'

const props = defineProps<{ tab: OpenTab; keyArg: Arg; keyName: string }>()
/** `done(id)`: copy saved; `done(null)`: go on without undo (off, or "Continue without undo"). */
const emit = defineEmits<{ done: [snapshotId: string | null]; cancel: [message: string | null] }>()

const visible = ref(false)
const phase = ref<'saving' | 'undo_unavailable' | 'error'>('saving')
const progress = ref({ count: 0, total: 1, bytes: 0, bytesTotal: 0 })
const unavailable = ref<UndoUnavailable | null>(null)
const error = ref<EngineError | null>(null)
const accepted = ref(false)
const requestId = crypto.randomUUID()
let poll: ReturnType<typeof setInterval> | undefined
let showTimer: ReturnType<typeof setTimeout> | undefined
onBeforeUnmount(() => {
  clearInterval(poll)
  clearTimeout(showTimer)
})

onMounted(async () => {
  showTimer = setTimeout(() => (visible.value = true), 300)
  poll = setInterval(async () => {
    const p = await ipc.snapshotProgress(requestId).catch(() => null)
    if (p) progress.value = { count: p.count, total: p.total || 1, bytes: p.bytes, bytesTotal: p.bytes_total }
  }, 200)
  try {
    const r = await ipc.undoCapture({
      request_id: requestId,
      connection_id: props.tab.session.connection_id,
      db: props.tab.db,
      source: { kind: 'keys', keys: [props.keyArg] },
      operation_label: `delete of key ${props.keyName}`,
    })
    clearInterval(poll)
    clearTimeout(showTimer)
    if (r.snapshot) return emit('done', r.snapshot.id)
    if (r.unavailable?.reason === 'disabled') return emit('done', null)
    unavailable.value = r.unavailable
    phase.value = 'undo_unavailable'
    visible.value = true
  } catch (e) {
    clearInterval(poll)
    clearTimeout(showTimer)
    const err = e as EngineError
    if (err.kind === 'cancelled') return emit('cancel', 'Delete cancelled; nothing was changed.')
    error.value = err
    phase.value = 'error'
    visible.value = true
  }
})
function stop() {
  ipc.cancel(requestId)
}
</script>

<template>
  <Dialog
    :visible="visible"
    modal
    header="Delete key"
    :closable="false"
    :close-on-escape="false"
    :style="{ width: '480px' }"
    :pt="{ root: { 'data-kh-dialog-phase': phase } }"
  >
    <div class="flex flex-col gap-2 text-[12px]">
      <span class="kh-mono truncate" :title="keyName">{{ keyName }}</span>
      <UndoCopyStep v-if="phase !== 'error'" v-model:accepted="accepted" :progress="progress" :unavailable="unavailable" by-bytes stop-text="Stop cancels the delete; nothing is changed." />
      <template v-else-if="error">
        <b>The undo copy could not be saved. Nothing was deleted.</b>
        <ErrorBox :error="error" />
      </template>
    </div>
    <template #footer>
      <div class="flex w-full items-center gap-2">
        <span class="flex-1" />
        <Button v-if="phase === 'saving'" label="Stop" icon="pi pi-stop" size="small" severity="danger" outlined @click="stop" />
        <template v-else-if="phase === 'undo_unavailable'">
          <Button label="Cancel" size="small" severity="secondary" text @click="emit('cancel', null)" />
          <Button label="Delete without undo" size="small" severity="danger" :disabled="!accepted" @click="emit('done', null)" />
        </template>
        <Button v-else label="Close" size="small" @click="emit('cancel', null)" />
      </div>
    </template>
  </Dialog>
</template>
