<script setup lang="ts">
// Pub/Sub: subscribe to channels/patterns on a dedicated session, view live
// messages (bounded), publish, and watch keyspace notifications.
// Pub/Sub has no replay: messages sent while disconnected are lost.
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import ToggleButton from 'primevue/togglebutton'
import VirtualScroller from 'primevue/virtualscroller'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import type { Blob } from '@/lib/bindings/Blob'
import type { EngineError } from '@/lib/bindings/EngineError'
import type { PubSubMessage } from '@/lib/bindings/PubSubMessage'
import { errorKindLabel, ipc } from '@/lib/ipc'
import { argBytes, argText, displayBytes } from '@/lib/keys'
import type { OpenTab } from '@/stores/connections'
import ByteEditor from './ByteEditor.vue'

const props = defineProps<{ tab: OpenTab; active: boolean }>()
const confirm = useConfirm()
const toast = useToast()
const MAX_VIEW = 5000

const sessionId = ref<string | null>(null)
const error = ref<EngineError | null>(null)
const messages = ref<PubSubMessage[]>([])
const viewDropped = ref(0)
const serverDropped = ref(0)
const connected = ref(false)
const channels = ref<Blob[]>([])
const patterns = ref<Blob[]>([])
const paused = ref(false)
const pausedBacklog = ref<PubSubMessage[]>([])
const filter = ref('')
const subInput = ref('')
const pubChannel = ref('')
const pubPayload = ref<Uint8Array>(new Uint8Array())
const notifyConfig = ref<string | null>(null)
let lastSeq = 0
let timer: ReturnType<typeof setInterval> | undefined

const isGlob = (s: string) => /[*?[]/.test(s)

async function ensureSession() {
  if (sessionId.value) return sessionId.value
  try {
    sessionId.value = await ipc.pubsubOpen(props.tab.session.connection_id)
    return sessionId.value
  } catch (e) {
    error.value = e as EngineError
    return null
  }
}

async function poll() {
  if (!sessionId.value) return
  try {
    const p = await ipc.pubsubPoll(sessionId.value, lastSeq)
    connected.value = p.connected
    serverDropped.value = p.dropped
    channels.value = p.channels
    patterns.value = p.patterns
    if (p.messages.length) {
      lastSeq = p.messages[p.messages.length - 1]!.seq
      if (paused.value) pausedBacklog.value.push(...p.messages)
      else append(p.messages)
    }
  } catch (e) {
    error.value = e as EngineError
  }
}

function append(ms: PubSubMessage[]) {
  messages.value.push(...ms)
  const over = messages.value.length - MAX_VIEW
  if (over > 0) {
    messages.value.splice(0, over)
    viewDropped.value += over
  }
}

watch(paused, (p) => {
  if (!p && pausedBacklog.value.length) {
    append(pausedBacklog.value)
    pausedBacklog.value = []
  }
})

watch(
  () => props.active,
  (a) => {
    clearInterval(timer)
    if (a && sessionId.value) timer = setInterval(poll, 300)
  },
  { immediate: true },
)
onBeforeUnmount(() => {
  clearInterval(timer)
  if (sessionId.value) ipc.pubsubClose(sessionId.value).catch(() => undefined)
})

async function subscribe(target = subInput.value.trim()) {
  if (!target) return
  const id = await ensureSession()
  if (!id) return
  error.value = null
  try {
    const glob = isGlob(target)
    await ipc.pubsubSubscribe(id, glob ? [] : [argText(target)], glob ? [argText(target)] : [], true)
    subInput.value = ''
    clearInterval(timer)
    if (props.active) timer = setInterval(poll, 300)
    await poll()
  } catch (e) {
    error.value = e as EngineError
  }
}

async function unsubscribe(b: Blob, pattern: boolean) {
  if (!sessionId.value) return
  try {
    await ipc.pubsubSubscribe(sessionId.value, pattern ? [] : [{ b64: b.b64 }], pattern ? [{ b64: b.b64 }] : [], false)
    await poll()
  } catch (e) {
    error.value = e as EngineError
  }
}

async function publish() {
  const ch = pubChannel.value.trim()
  if (!ch) return
  if (props.tab.profile.environment === 'production') {
    const ok = await new Promise<boolean>((resolve) =>
      confirm.require({
        header: 'Publish on PRODUCTION',
        message: `Publish ${pubPayload.value.length} bytes to "${ch}" on ${props.tab.profile.name}? Subscribers act on it immediately.`,
        acceptProps: { label: 'Publish', severity: 'danger', size: 'small' },
        rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
        accept: () => resolve(true),
        reject: () => resolve(false),
        onHide: () => resolve(false),
      }),
    )
    if (!ok) return
  }
  try {
    const r = await ipc.exec({ request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: null, args: [argText('PUBLISH'), argText(ch), argBytes(pubPayload.value)], timeout_ms: null })
    const n = r.value.t === 'int' ? r.value.v : '?'
    toast.add({ severity: 'success', summary: `Published to ${ch}`, detail: `Delivered to ${n} subscriber(s) on this node.`, life: 3000 })
  } catch (e) {
    toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 6000 })
  }
}

async function checkNotifications() {
  try {
    const r = await ipc.exec({ request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: null, args: [argText('CONFIG'), argText('GET'), argText('notify-keyspace-events')], timeout_ms: 5000 })
    const v = r.value
    const val = v.t === 'array' ? v.items[1] : v.t === 'map' ? v.entries[0]?.[1] : undefined
    notifyConfig.value = val?.t === 'bulk' ? atob(val.v.b64) : val?.t === 'simple' ? val.v : ''
  } catch (e) {
    notifyConfig.value = null
    toast.add({ severity: 'warn', summary: 'Cannot read notify-keyspace-events', detail: (e as EngineError).message, life: 6000 })
  }
}

async function watchKeyspace() {
  await checkNotifications()
  await subscribe(`__keyspace@${props.tab.db}__:*`)
}

function enableNotifications() {
  confirm.require({
    header: 'Change server configuration',
    message: `Set notify-keyspace-events to "KEA" on ${props.tab.profile.name}? This is a server-wide CONFIG SET and adds some CPU overhead. It is not persisted unless you run CONFIG REWRITE.`,
    acceptProps: { label: 'Enable', severity: 'warn', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: async () => {
      try {
        await ipc.exec({ request_id: crypto.randomUUID(), connection_id: props.tab.session.connection_id, db: null, args: [argText('CONFIG'), argText('SET'), argText('notify-keyspace-events'), argText('KEA')], timeout_ms: 5000 })
        await checkNotifications()
      } catch (e) {
        toast.add({ severity: 'error', summary: errorKindLabel[(e as EngineError).kind], detail: (e as EngineError).message, life: 6000 })
      }
    },
  })
}

const rows = computed(() => {
  const f = filter.value.toLowerCase()
  return messages.value
    .map((m) => ({
      m,
      channel: m.channel ? displayBytes(m.channel) : '',
      payload: m.payload ? displayBytes(m.payload) + (m.payload.truncated ? ' …' : '') : m.note ?? '',
    }))
    .filter((r) => !f || r.channel.toLowerCase().includes(f) || r.payload.toLowerCase().includes(f))
})

function copyJson() {
  const data = messages.value.map((m) => ({ at: new Date(m.at_ms).toISOString(), kind: m.kind, channel: m.channel ? displayBytes(m.channel) : null, pattern: m.pattern ? displayBytes(m.pattern) : null, payload_b64: m.payload?.b64 ?? null, size: m.size }))
  navigator.clipboard.writeText(JSON.stringify(data, null, 2))
  toast.add({ severity: 'info', summary: `Copied ${data.length} messages as JSON`, life: 2500 })
}

const kindColor: Record<string, string> = { message: 'var(--kh-t-string)', pmessage: 'var(--kh-t-hash)', smessage: 'var(--kh-t-stream)', disconnected: 'var(--kh-danger)', reconnected: 'var(--kh-env-stg)' }
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="kh-toolbar flex shrink-0 flex-wrap items-center gap-1.5 border-b px-2 py-1">
      <InputText v-model="subInput" size="small" class="kh-mono w-64" placeholder="channel, or pattern like news.*" aria-label="Channel or pattern" @keydown.enter="subscribe()" />
      <Button :label="isGlob(subInput) ? 'PSubscribe' : 'Subscribe'" icon="pi pi-bell" size="small" :disabled="!subInput.trim()" @click="subscribe()" />
      <Button label="Keyspace events" icon="pi pi-eye" size="small" severity="secondary" v-tooltip.bottom="`Subscribe to __keyspace@${tab.db}__:*`" @click="watchKeyspace" />
      <span class="flex-1" />
      <span class="flex items-center gap-1 text-[11px]">
        <i class="pi pi-circle-fill text-[7px]" :style="{ color: sessionId ? (connected ? 'var(--kh-env-dev)' : 'var(--kh-danger)') : 'var(--kh-muted)' }" />
        {{ !sessionId ? 'not subscribed' : connected ? 'live' : 'reconnecting…' }}
      </span>
    </div>
    <div v-if="channels.length || patterns.length" class="flex flex-wrap gap-1 border-b kh-border px-2 py-1">
      <span v-for="c in channels" :key="'c' + c.b64" class="kh-mono flex items-center gap-1 rounded-full border kh-border px-2 text-[11px]">
        {{ displayBytes(c) }} <button type="button" aria-label="Unsubscribe" @click="unsubscribe(c, false)"><i class="pi pi-times text-[8px]" /></button>
      </span>
      <span v-for="p in patterns" :key="'p' + p.b64" class="kh-mono flex items-center gap-1 rounded-full border px-2 text-[11px]" style="border-color: var(--kh-t-hash)">
        {{ displayBytes(p) }} <button type="button" aria-label="Unsubscribe pattern" @click="unsubscribe(p, true)"><i class="pi pi-times text-[8px]" /></button>
      </span>
    </div>
    <div v-if="notifyConfig !== null && !notifyConfig.includes('K') && !notifyConfig.includes('A')" class="flex items-center gap-2 border-b border-amber-500 bg-amber-500/10 px-2 py-1 text-[11px]">
      Keyspace notifications are disabled on this server (notify-keyspace-events = "{{ notifyConfig }}"), so no events will arrive.
      <Button label="Enable…" size="small" severity="warn" text @click="enableNotifications" />
    </div>
    <div v-if="error" class="m-2 rounded border border-red-400 p-1.5 text-[11px]" style="color: var(--kh-danger)">{{ errorKindLabel[error.kind] }}: {{ error.message }}</div>

    <div class="flex h-[26px] shrink-0 items-center gap-2 border-b kh-border px-2 text-[11px]">
      <InputText v-model="filter" size="small" class="h-[20px] w-48 text-[11px]" placeholder="Filter shown messages" aria-label="Filter messages" />
      <ToggleButton v-model="paused" on-label="Paused" off-label="Pause view" on-icon="pi pi-play" off-icon="pi pi-pause" size="small" class="h-[20px] text-[11px]" />
      <span v-if="paused && pausedBacklog.length" class="kh-muted">{{ pausedBacklog.length }} new while paused</span>
      <Button icon="pi pi-eraser" text size="small" aria-label="Clear" v-tooltip.bottom="'Clear view'" @click="messages = []; viewDropped = 0" />
      <Button icon="pi pi-copy" text size="small" aria-label="Copy JSON" v-tooltip.bottom="'Copy shown messages as JSON'" :disabled="!messages.length" @click="copyJson" />
      <span class="flex-1" />
      <span class="kh-muted">{{ messages.length.toLocaleString() }} shown</span>
      <span v-if="viewDropped || serverDropped" class="text-amber-600">· {{ (viewDropped + serverDropped).toLocaleString() }} dropped (buffer limit)</span>
      <span class="kh-muted">· no replay of missed messages</span>
    </div>
    <div class="min-h-0 flex-1">
      <VirtualScroller v-if="rows.length" :items="rows" :item-size="22" class="h-full" scroll-height="100%">
        <template #item="{ item, options }">
          <div class="kh-row" :style="{ background: options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }">
            <span class="kh-muted kh-mono w-20 shrink-0 text-[10.5px]">{{ new Date(item.m.at_ms).toLocaleTimeString() }}</span>
            <span class="w-20 shrink-0 text-[10px] font-semibold uppercase" :style="{ color: kindColor[item.m.kind] ?? 'var(--kh-muted)' }">{{ item.m.kind }}</span>
            <span class="kh-mono w-48 shrink-0 truncate" :title="item.channel">{{ item.channel }}</span>
            <span class="kh-mono min-w-0 flex-1 truncate" :class="{ 'font-semibold': item.m.note }" :title="item.payload">{{ item.payload }}</span>
            <span class="kh-muted w-14 shrink-0 text-right text-[10.5px]">{{ item.m.size ? `${item.m.size} B` : '' }}</span>
          </div>
        </template>
      </VirtualScroller>
      <p v-else class="kh-muted p-6 text-center">Subscribe to a channel or pattern to see messages here.</p>
    </div>

    <div class="kh-toolbar flex shrink-0 items-end gap-2 border-t p-2">
      <div class="flex w-56 flex-col gap-1">
        <span class="kh-muted text-[11px]">Publish to channel</span>
        <InputText v-model="pubChannel" size="small" class="kh-mono" placeholder="channel" aria-label="Publish channel" />
      </div>
      <ByteEditor v-model="pubPayload" single label="Message" class="min-w-0 flex-1" />
      <Button label="Publish" icon="pi pi-send" size="small" :disabled="!pubChannel.trim() || tab.session.read_only" @click="publish" />
    </div>
  </div>
</template>
