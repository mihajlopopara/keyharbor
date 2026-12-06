<script setup lang="ts">
// Inline connection form (no dialog). Mode switch TCP/IP · Socket · SSH,
// color swatches, environment, kind of store, TLS and advanced settings.
// Each kind of store shows only the settings it uses.
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useConnections } from '@/stores/connections'
import InputText from 'primevue/inputtext'
import InputNumber from 'primevue/inputnumber'
import Select from 'primevue/select'
import SelectButton from 'primevue/selectbutton'
import ToggleSwitch from 'primevue/toggleswitch'
import Checkbox from 'primevue/checkbox'
import Button from 'primevue/button'
import Message from 'primevue/message'
import Textarea from 'primevue/textarea'
import { useToast } from 'primevue/usetoast'
import { useConfirm } from 'primevue/useconfirm'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'
import type { DiagResult } from '@/lib/bindings/DiagResult'
import type { EngineError } from '@/lib/bindings/EngineError'
import { cloneProfile, ipc, newProfile, unknownHostFingerprint } from '@/lib/ipc'
import { ENVIRONMENTS } from '@/lib/env'
import { useProfiles } from '@/stores/profiles'
import type { StoreKind } from '@/lib/bindings/StoreKind'
import { storeKindInfo } from '@/lib/storeKinds'
import ErrorBox from './ErrorBox.vue'
import StoreLogo from './StoreLogo.vue'
import StorePicker from './StorePicker.vue'

const props = defineProps<{ initial: ConnectionProfile | null; connecting: boolean }>()
const emit = defineEmits<{ saved: [ConnectionProfile]; deleted: []; connect: [ConnectionProfile, string | null] }>()
const toast = useToast()
const confirm = useConfirm()
const profiles = useProfiles()
const connections = useConnections()

// ⌘S / Ctrl+S saves the form while the Connections screen is visible.
const isMac = navigator.userAgent.includes('Mac')
const saveHint: string = isMac ? '⌘S' : 'Ctrl+S'
function onKey(e: KeyboardEvent) {
  if (connections.activeTabId !== null) return
  if ((isMac ? e.metaKey : e.ctrlKey) && !e.altKey && e.key.toLowerCase() === 's') {
    e.preventDefault()
    save()
  }
}
onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))

/** Sequel Ace style swatches. `null` = no color. */
const SWATCHES = ['#c0392b', '#d35400', '#c9a227', '#2e8b57', '#2f6fb3', '#8e44ad', '#7f8c8d']

const p = ref<ConnectionProfile>(newProfile())
const password = ref('')
const clearPassword = ref(false)
const remember = ref(true)
const sshSecret = ref('')
const sentinelPassword = ref('')
const uri = ref('')
const tagsText = ref('')
const diag = ref<DiagResult[] | null>(null)
const testing = ref(false)
const error = ref<EngineError | null>(null)
const showTls = ref(false)
const showAdvanced = ref(false)
const isNew = computed(() => !props.initial || !profiles.byId.has(props.initial.id))
/** A new connection starts by picking the kind of store; "Change" comes back here. */
const picking = ref(false)
function pickStore(kind: StoreKind) {
  p.value.kind = kind
  picking.value = false
}

type Mode = 'TCP/IP' | 'Socket' | 'SSH'
const mode = computed<Mode>({
  get: () => (p.value.ssh.enabled ? 'SSH' : p.value.endpoint.kind === 'unix' ? 'Socket' : 'TCP/IP'),
  set: (m) => {
    p.value.ssh.enabled = m === 'SSH'
    if (m === 'Socket' && p.value.endpoint.kind !== 'unix') p.value.endpoint = { kind: 'unix', path: '/tmp/redis.sock' }
    if (m !== 'Socket' && p.value.endpoint.kind !== 'tcp') p.value.endpoint = { kind: 'tcp', host: '127.0.0.1', port: 6379 }
  },
})

watch(
  () => props.initial,
  (init) => {
    p.value = init ? cloneProfile(init) : newProfile()
    password.value = ''
        sshSecret.value = ''
    sentinelPassword.value = ''
    clearPassword.value = false
    uri.value = ''
    tagsText.value = p.value.tags.join(', ')
    diag.value = null
    error.value = null
    showTls.value = p.value.tls.enabled
    picking.value = !init
  },
  { immediate: true },
)

/** Multi-line text <-> list helpers for seeds, sentinels and address maps. */
const lines = (t: string) => t.split('\n').map((l) => l.trim()).filter(Boolean)
const seedsText = computed({ get: () => p.value.cluster.seeds.join('\n'), set: (t: string) => (p.value.cluster.seeds = lines(t)) })
const sentinelsText = computed({ get: () => p.value.sentinel.nodes.join('\n'), set: (t: string) => (p.value.sentinel.nodes = lines(t)) })
const addressMapText = computed({
  get: () => p.value.cluster.address_map.map((m) => `${m.from} -> ${m.to}`).join('\n'),
  set: (t: string) =>
    (p.value.cluster.address_map = lines(t)
      .map((l) => l.split(/\s*->\s*/))
      .filter((x) => x.length === 2 && x[0] && x[1])
      .map(([from, to]) => ({ from: from!, to: to! }))),
})
/** Upstash's REST API: a host (https by default) and a token; no topology, SSH or databases. */
const isUpstash = computed(() => p.value.kind === 'upstash_rest')
/** Memcached: one server, no auth, TLS, databases or topology. */
const isMemcached = computed(() => p.value.kind === 'memcached')
/** Kinds that only use host and port (plus a token for Upstash). */
const isSimple = computed(() => isUpstash.value || isMemcached.value)
const store = computed(() => storeKindInfo(p.value.kind))
// Only a change made in this form adjusts the fields; loading another profile doesn't.
watch(
  () => [p.value, p.value.kind] as const,
  ([obj, k], [oldObj, old]) => {
    if (obj !== oldObj || k === old) return
    const port = (n: number) => {
      if (p.value.endpoint.kind !== 'tcp') p.value.endpoint = { kind: 'tcp', host: '127.0.0.1', port: n }
      else if ([6379, 443, 11211].includes(p.value.endpoint.port)) p.value.endpoint.port = n
    }
    if (k !== 'resp') {
      p.value.topology = 'standalone'
      p.value.ssh.enabled = false
      p.value.db = 0
      p.value.username = null
    }
    if (k === 'memcached') {
      port(11211)
      p.value.tls.enabled = false
      return
    }
    if (k === 'upstash_rest') {
      p.value.topology = 'standalone'
      p.value.ssh.enabled = false
      p.value.db = 0
      p.value.username = null
      if (p.value.endpoint.kind !== 'tcp') p.value.endpoint = { kind: 'tcp', host: '', port: 443 }
      else if (p.value.endpoint.port === 6379) p.value.endpoint.port = 443
      p.value.tls.enabled = true
      showTls.value = true
    } else {
      port(6379)
      if (old === 'upstash_rest') p.value.tls.enabled = false
    }
  },
)
watch(
  () => p.value.topology,
  (t) => {
    if (t !== 'standalone') p.value.ssh.enabled = false
    if (t === 'cluster') p.value.db = 0
  },
)

const folders = computed(() => [...new Set(profiles.items.map((s) => s.profile.folder).filter((f): f is string => !!f))].sort())

function nullIfEmpty(s: string | null): string | null {
  return s && s.trim() !== '' ? s.trim() : null
}

function normalized(): ConnectionProfile {
  const x = cloneProfile(p.value)
  x.username = nullIfEmpty(x.username)
  x.folder = nullIfEmpty(x.folder)
  x.tls.server_name = nullIfEmpty(x.tls.server_name)
  x.tls.ca_cert_path = nullIfEmpty(x.tls.ca_cert_path)
  x.tls.client_cert_path = nullIfEmpty(x.tls.client_cert_path)
  x.tls.client_key_path = nullIfEmpty(x.tls.client_key_path)
  x.ssh.key_path = nullIfEmpty(x.ssh.key_path)
  x.tags = tagsText.value.split(',').map((t) => t.trim()).filter(Boolean)
  if (password.value) x.has_password = true
    if (sshSecret.value) x.ssh.has_secret = true
  if (sentinelPassword.value) x.sentinel.has_password = true
  x.sentinel.username = nullIfEmpty(x.sentinel.username)
  return x
}

async function importUri() {
  error.value = null
  try {
    const parsed = await ipc.profileFromUri(p.value.name, uri.value.trim())
    const keep = p.value
    p.value = { ...parsed.profile, id: keep.id, name: keep.name, color: keep.color, folder: keep.folder, environment: keep.environment, ssh: keep.ssh }
    if (parsed.password) password.value = parsed.password
    uri.value = ''
  } catch (e) {
    error.value = e as EngineError
  }
}

async function test(trustHostKey: string | null = null) {
  testing.value = true
  diag.value = null
  error.value = null
  try {
    diag.value = await ipc.connectionTest(normalized(), password.value || null, sshSecret.value || null, trustHostKey, sentinelPassword.value || null)
    const sshErr = diag.value.find((d) => d.step === 'ssh' && d.error)?.error
    const fp = sshErr ? unknownHostFingerprint(sshErr) : null
    if (fp && !trustHostKey) {
      confirm.require({
        header: 'Unknown SSH host',
        message: `${p.value.ssh.host}:${p.value.ssh.port} is not in your known hosts.\n\nFingerprint: ${fp}\n\nOnly continue if this matches the fingerprint from your server administrator.`,
        acceptProps: { label: 'Trust and test again', size: 'small' },
        rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
        accept: () => test(fp),
      })
    }
  } catch (e) {
    error.value = e as EngineError
  } finally {
    testing.value = false
  }
}

async function save(): Promise<ConnectionProfile | null> {
  error.value = null
  const prof = normalized()
  const pw = clearPassword.value ? '' : password.value ? password.value : null
  try {
    const status = await ipc.profileSave(prof, pw, remember.value, sshSecret.value || null, sentinelPassword.value || null)
    if (status?.backend === 'session' && remember.value) {
      toast.add({ severity: 'warn', summary: 'Password kept for this session only', detail: `OS credential store unavailable: ${status.os_store_error ?? 'unknown error'}`, life: 8000 })
    }
    password.value = ''
        sshSecret.value = ''
    sentinelPassword.value = ''
    emit('saved', prof)
    return prof
  } catch (e) {
    error.value = e as EngineError
    return null
  }
}

async function connect() {
  const prof = await save()
  if (prof) emit('connect', prof, null)
}

function remove() {
  const prof = p.value
  confirm.require({
    header: 'Delete connection',
    message: `Delete "${prof.name}" and its stored secrets?`,
    acceptProps: { label: 'Delete', severity: 'danger', size: 'small' },
    rejectProps: { label: 'Cancel', severity: 'secondary', text: true, size: 'small' },
    accept: async () => {
      await ipc.profileDelete(prof.id)
      emit('deleted')
    },
  })
}

async function duplicate() {
  if (!props.initial) return
  const copy = await ipc.profileDuplicate(props.initial.id)
  emit('saved', copy)
}
</script>

<template>
  <StorePicker v-if="picking" :current="isNew ? null : p.kind" @pick="pickStore" />
  <div v-else class="mx-auto flex w-full max-w-[560px] flex-col gap-3 py-6">
    <div class="flex items-center gap-3">
      <StoreLogo :kind="p.kind" :size="36" />
      <div class="min-w-0 flex-1">
        <div class="truncate text-[13px] font-semibold">{{ isNew ? `New ${store.title} connection` : p.name }}</div>
        <div class="kh-muted truncate text-[11px]">{{ isNew ? store.tagline : `${store.title} · ${store.tagline}` }}</div>
      </div>
      <Button label="Change" icon="pi pi-arrow-left" text size="small" severity="secondary" aria-label="Change the kind of store" @click="picking = true" />
    </div>
    <div v-if="!isSimple" class="flex justify-center">
      <SelectButton v-model="mode" :options="['TCP/IP', 'Socket', 'SSH']" :option-disabled="(o: string) => o !== 'TCP/IP' && p.topology !== 'standalone'" :allow-empty="false" size="small" />
    </div>

    <div class="kh-panel grid grid-cols-[120px_1fr] items-center gap-x-3 gap-y-1.5 rounded-lg border kh-border p-4">
      <template v-if="!isSimple">
        <span class="kh-label">URI</span>
        <div class="flex gap-1">
          <InputText v-model="uri" size="small" class="kh-mono flex-1" placeholder="redis://user:pass@host:6379/0" aria-label="Connection URI" @keydown.enter="importUri" />
          <Button label="Use" size="small" severity="secondary" :disabled="!uri.trim()" @click="importUri" />
        </div>
      </template>

      <span class="kh-label">Name</span>
      <InputText v-model="p.name" size="small" />

      <span class="kh-label">Color</span>
      <div class="flex items-center gap-2" role="radiogroup" aria-label="Connection color">
        <button type="button" class="kh-muted h-5 w-5 text-[12px]" :class="!p.color ? 'rounded-full ring-2 ring-[var(--kh-accent)]' : ''" aria-label="No color" @click="p.color = null">✕</button>
        <button
          v-for="c in SWATCHES"
          :key="c"
          type="button"
          class="h-5 w-5 rounded-full"
          :class="p.color === c ? 'ring-2 ring-offset-2 ring-[var(--kh-accent)] ring-offset-[var(--kh-panel)]' : ''"
          :style="{ background: c }"
          :aria-label="`Color ${c}`"
          :aria-checked="p.color === c"
          role="radio"
          @click="p.color = c"
        />
      </div>

      <span class="kh-label">Environment</span>
      <div class="flex items-center gap-2">
        <Select v-model="p.environment" :options="ENVIRONMENTS" option-label="label" option-value="value" size="small" class="w-48" />
        <span v-if="p.environment === 'production'" class="text-[11px]" style="color: var(--kh-env-prod)">every write asks for confirmation</span>
      </div>

      <span class="kh-label">Group</span>
      <div>
        <InputText :model-value="p.folder ?? ''" size="small" class="w-full" list="kh-folders" placeholder="e.g. Local, k8s - FP" @update:model-value="p.folder = $event ?? null" />
        <datalist id="kh-folders"><option v-for="f in folders" :key="f" :value="f" /></datalist>
      </div>

      <template v-if="!isSimple">
        <span class="kh-label">Topology</span>
        <div class="flex items-center gap-2">
          <SelectButton v-model="p.topology" :options="[{ l: 'Standalone', v: 'standalone' }, { l: 'Cluster', v: 'cluster' }, { l: 'Sentinel', v: 'sentinel' }]" option-label="l" option-value="v" :allow-empty="false" size="small" />
          <span v-if="p.topology !== 'standalone'" class="kh-muted text-[11px]">SSH tunnels not available for {{ p.topology }}</span>
        </div>
      </template>

      <template v-if="p.topology === 'sentinel'">
        <span class="kh-label self-start pt-1">Sentinels</span>
        <Textarea v-model="sentinelsText" rows="3" class="kh-mono text-[11.5px]" placeholder="sentinel-1:26379&#10;sentinel-2:26379&#10;sentinel-3:26379" />
        <span class="kh-label">Master name</span>
        <InputText v-model="p.sentinel.master_name" size="small" class="kh-mono" placeholder="mymaster" />
        <span class="kh-label">Sentinel user</span>
        <InputText :model-value="p.sentinel.username ?? ''" size="small" placeholder="none (or ACL user on the sentinels)" autocomplete="off" @update:model-value="p.sentinel.username = $event ?? null" />
        <span class="kh-label">Sentinel password</span>
        <InputText v-model="sentinelPassword" type="password" size="small" autocomplete="new-password" :placeholder="p.sentinel.has_password ? 'stored — leave empty to keep' : 'none'" />
        <span />
        <span class="kh-muted text-[11px]">KeyHarbor asks the sentinels for the current master and follows failovers. The user/password below are for the Redis nodes.</span>
      </template>

      <template v-if="p.endpoint.kind === 'tcp' && p.topology !== 'sentinel'">
        <span class="kh-label">{{ isUpstash ? 'REST host' : isMemcached ? 'Host' : p.topology === 'cluster' ? 'Seed host' : 'Redis host' }}</span>
        <InputText v-model="p.endpoint.host" size="small" class="kh-mono" />
        <span class="kh-label">Port</span>
        <InputNumber v-model="p.endpoint.port" size="small" :min="1" :max="65535" :use-grouping="false" class="w-28" />
      </template>
            <template v-else-if="p.endpoint.kind === 'unix'">
        <span class="kh-label">Socket path</span>
        <InputText v-model="p.endpoint.path" size="small" class="kh-mono" />
      </template>

      <template v-if="!isSimple">
        <span class="kh-label">Username</span>
        <InputText :model-value="p.username ?? ''" size="small" placeholder="default (empty = legacy AUTH)" autocomplete="off" @update:model-value="p.username = $event ?? null" />
      </template>
      <template v-if="!isMemcached">
        <span class="kh-label">{{ isUpstash ? 'REST token' : 'Password' }}</span>
        <InputText v-model="password" type="password" size="small" autocomplete="new-password" :placeholder="p.has_password ? 'stored — leave empty to keep' : 'none'" :disabled="clearPassword" />
        <span />
        <div class="flex gap-4">
          <label class="flex items-center gap-1.5"><Checkbox v-model="remember" binary size="small" /> Remember in keychain</label>
          <label v-if="initial?.has_password" class="flex items-center gap-1.5"><Checkbox v-model="clearPassword" binary size="small" /> Remove stored password</label>
        </div>
      </template>
            <template v-if="p.topology === 'cluster'">
        <span class="kh-label self-start pt-1">More seeds</span>
        <Textarea v-model="seedsText" rows="2" class="kh-mono text-[11.5px]" placeholder="redis-2:6379 (optional, one per line)" />
        <span class="kh-label">Read replicas</span>
        <div class="flex items-center gap-2">
          <ToggleSwitch v-model="p.cluster.read_from_replicas" />
          <span class="kh-muted text-[11px]">{{ p.cluster.read_from_replicas ? 'reads may be served by replicas and can lag behind' : 'all commands go to primaries' }}</span>
        </div>
        <span class="kh-label self-start pt-1">Address map</span>
        <Textarea v-model="addressMapText" rows="2" class="kh-mono text-[11.5px]" placeholder="172.18.0.5:6379 -> 127.0.0.1:7001   (announced -> reachable)" />
        <span class="kh-label">Database</span>
        <span class="kh-muted">0 — Redis Cluster has a single database</span>
      </template>
      <template v-else-if="!isSimple">
        <span class="kh-label">Database</span>
        <InputNumber v-model="p.db" size="small" :min="0" :use-grouping="false" class="w-28" />
      </template>

      <template v-if="p.ssh.enabled">
        <div class="col-span-2 my-1 border-t kh-border" />
        <span class="kh-label">SSH host</span>
        <InputText v-model="p.ssh.host" size="small" class="kh-mono" placeholder="bastion.example.com" />
        <span class="kh-label">SSH port</span>
        <InputNumber v-model="p.ssh.port" size="small" :min="1" :max="65535" :use-grouping="false" class="w-28" />
        <span class="kh-label">SSH user</span>
        <InputText v-model="p.ssh.username" size="small" autocomplete="off" />
        <span class="kh-label">Auth</span>
        <SelectButton v-model="p.ssh.auth" :options="['password', 'key', 'agent']" :allow-empty="false" size="small" />
        <template v-if="p.ssh.auth === 'key'">
          <span class="kh-label">Private key</span>
          <InputText :model-value="p.ssh.key_path ?? ''" size="small" class="kh-mono" placeholder="~/.ssh/id_ed25519" @update:model-value="p.ssh.key_path = $event ?? null" />
        </template>
        <template v-if="p.ssh.auth !== 'agent'">
          <span class="kh-label">{{ p.ssh.auth === 'key' ? 'Passphrase' : 'SSH password' }}</span>
          <InputText v-model="sshSecret" type="password" size="small" autocomplete="new-password" :placeholder="p.ssh.has_secret ? 'stored — leave empty to keep' : p.ssh.auth === 'key' ? 'none' : ''" />
        </template>
        <span />
        <span class="kh-muted text-[11px]">Redis host/port above are resolved from the SSH server, e.g. 127.0.0.1:6379 on the bastion.</span>
      </template>

      <div class="col-span-2 mt-1 flex gap-4 border-t kh-border pt-2">
        <button v-if="!isMemcached" type="button" class="kh-muted flex items-center gap-1" @click="showTls = !showTls"><i class="pi text-[9px]" :class="showTls ? 'pi-chevron-down' : 'pi-chevron-right'" /> TLS</button>
        <button type="button" class="kh-muted flex items-center gap-1" @click="showAdvanced = !showAdvanced"><i class="pi text-[9px]" :class="showAdvanced ? 'pi-chevron-down' : 'pi-chevron-right'" /> Advanced</button>
      </div>
      <template v-if="showTls && !isMemcached">
        <span class="kh-label">Use TLS</span>
        <ToggleSwitch v-model="p.tls.enabled" />
        <template v-if="p.tls.enabled">
          <span class="kh-label">Verify cert</span>
          <div class="flex items-center gap-2"><ToggleSwitch v-model="p.tls.verify" /><span v-if="!p.tls.verify" class="text-[11px]" style="color: var(--kh-danger)">verification off — connection can be intercepted</span></div>
          <span class="kh-label">SNI name</span>
          <InputText :model-value="p.tls.server_name ?? ''" size="small" class="kh-mono" placeholder="if different from host" @update:model-value="p.tls.server_name = $event ?? null" />
          <span class="kh-label">CA cert (PEM)</span>
          <InputText :model-value="p.tls.ca_cert_path ?? ''" size="small" class="kh-mono" @update:model-value="p.tls.ca_cert_path = $event ?? null" />
          <span class="kh-label">Client cert</span>
          <InputText :model-value="p.tls.client_cert_path ?? ''" size="small" class="kh-mono" @update:model-value="p.tls.client_cert_path = $event ?? null" />
          <span class="kh-label">Client key</span>
          <InputText :model-value="p.tls.client_key_path ?? ''" size="small" class="kh-mono" @update:model-value="p.tls.client_key_path = $event ?? null" />
        </template>
      </template>
      <template v-if="showAdvanced">
        <template v-if="!isSimple">
          <span class="kh-label">Protocol</span>
          <SelectButton v-model="p.resp" :options="['resp3', 'resp2']" :allow-empty="false" size="small" />
        </template>
        <span class="kh-label">Connect timeout</span>
        <div class="flex items-center gap-1"><InputNumber v-model="p.timeouts.connect_ms" size="small" :min="100" :use-grouping="false" class="w-28" /> <span class="kh-muted">ms</span></div>
        <span class="kh-label">Command timeout</span>
        <div class="flex items-center gap-1"><InputNumber v-model="p.timeouts.command_ms" size="small" :min="100" :use-grouping="false" class="w-28" /> <span class="kh-muted">ms</span></div>
        <span class="kh-label">Keepalive</span>
        <div class="flex items-center gap-1"><InputNumber v-model="p.timeouts.keepalive_s" size="small" :min="0" :use-grouping="false" class="w-28" /> <span class="kh-muted">s (0 = off)</span></div>
        <span class="kh-label">Tags</span>
        <InputText v-model="tagsText" size="small" placeholder="comma separated" />
      </template>

      <div class="col-span-2 mt-1 flex items-center gap-4 border-t kh-border pt-2">
        <label class="flex items-center gap-1.5"><ToggleSwitch v-model="p.read_only" /> Read-only</label>
        <label class="flex items-center gap-1.5"><ToggleSwitch v-model="p.favorite" /> Favorite</label>
      </div>

      <div v-if="diag" class="col-span-2 rounded border kh-border p-2" aria-live="polite">
        <div v-for="d in diag" :key="d.step" class="flex items-start gap-2">
          <i :class="d.ok ? 'pi pi-check-circle text-emerald-500' : 'pi pi-times-circle text-red-500'" class="text-[11px]" />
          <span class="w-20 font-semibold uppercase">{{ d.step }}</span>
          <span class="kh-mono kh-muted w-14 text-right">{{ d.ms.toFixed(0) }} ms</span>
          <span class="kh-mono break-all">{{ d.detail }}</span>
        </div>
      </div>
      <ErrorBox v-if="error" :error="error" class="col-span-2" />

      <div class="col-span-2 mt-2 flex items-center gap-2">
        <Button v-if="!isNew" icon="pi pi-trash" severity="danger" text size="small" aria-label="Delete connection" v-tooltip.bottom="'Delete'" @click="remove" />
        <Button v-if="!isNew" icon="pi pi-clone" severity="secondary" text size="small" aria-label="Duplicate" v-tooltip.bottom="'Duplicate'" @click="duplicate" />
        <span class="flex-1" />
        <Button label="Test" icon="pi pi-bolt" severity="secondary" size="small" :loading="testing" @click="test()" />
        <Button label="Save" severity="secondary" size="small" v-tooltip.top="saveHint" @click="save" />
        <Button label="Connect" icon="pi pi-sign-in" size="small" :loading="connecting" @click="connect" />
      </div>
    </div>
  </div>
</template>
