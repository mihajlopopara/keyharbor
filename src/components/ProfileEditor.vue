<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import Dialog from 'primevue/dialog'
import InputText from 'primevue/inputtext'
import InputNumber from 'primevue/inputnumber'
import Select from 'primevue/select'
import SelectButton from 'primevue/selectbutton'
import ToggleSwitch from 'primevue/toggleswitch'
import Checkbox from 'primevue/checkbox'
import Button from 'primevue/button'
import Message from 'primevue/message'
import { useToast } from 'primevue/usetoast'
import type { ConnectionProfile } from '@/lib/bindings/ConnectionProfile'
import type { DiagResult } from '@/lib/bindings/DiagResult'
import type { EngineError } from '@/lib/bindings/EngineError'
import { cloneProfile, ipc, newProfile } from '@/lib/ipc'
import ErrorBox from './ErrorBox.vue'

const props = defineProps<{ initial: ConnectionProfile | null }>()
const visible = defineModel<boolean>('visible', { required: true })
const emit = defineEmits<{ saved: [ConnectionProfile] }>()
const toast = useToast()

const p = ref<ConnectionProfile>(newProfile())
const password = ref('')
const clearPassword = ref(false)
const remember = ref(true)
const uri = ref('')
const tagsText = ref('')
const diag = ref<DiagResult[] | null>(null)
const testing = ref(false)
const error = ref<EngineError | null>(null)
const isNew = computed(() => !props.initial)

watch(visible, (v) => {
  if (!v) return
  p.value = props.initial ? cloneProfile(props.initial) : newProfile()
  password.value = ''
  clearPassword.value = false
  uri.value = ''
  tagsText.value = p.value.tags.join(', ')
  diag.value = null
  error.value = null
})

const endpointKind = computed({
  get: () => p.value.endpoint.kind,
  set: (k: 'tcp' | 'unix') => {
    p.value.endpoint = k === 'tcp' ? { kind: 'tcp', host: '127.0.0.1', port: 6379 } : { kind: 'unix', path: '/tmp/redis.sock' }
  },
})

const envOptions = [
  { label: 'Development', value: 'development' },
  { label: 'Staging', value: 'staging' },
  { label: 'Production', value: 'production' },
]

function nullIfEmpty(s: string | null): string | null {
  return s && s.trim() !== '' ? s.trim() : null
}

function normalized(): ConnectionProfile {
  const x = cloneProfile(p.value)
  x.username = nullIfEmpty(x.username)
  x.folder = nullIfEmpty(x.folder)
  x.color = nullIfEmpty(x.color)
  x.tls.server_name = nullIfEmpty(x.tls.server_name)
  x.tls.ca_cert_path = nullIfEmpty(x.tls.ca_cert_path)
  x.tls.client_cert_path = nullIfEmpty(x.tls.client_cert_path)
  x.tls.client_key_path = nullIfEmpty(x.tls.client_key_path)
  x.tags = tagsText.value.split(',').map((t) => t.trim()).filter(Boolean)
  if (password.value) x.has_password = true
  return x
}

async function importUri() {
  error.value = null
  try {
    const parsed = await ipc.profileFromUri(p.value.name, uri.value.trim())
    p.value = { ...parsed.profile, id: p.value.id, name: p.value.name }
    if (parsed.password) password.value = parsed.password
    uri.value = ''
  } catch (e) {
    error.value = e as EngineError
  }
}

async function test() {
  testing.value = true
  diag.value = null
  error.value = null
  try {
    diag.value = await ipc.connectionTest(normalized(), password.value || null)
  } catch (e) {
    error.value = e as EngineError
  } finally {
    testing.value = false
  }
}

async function save() {
  error.value = null
  const prof = normalized()
  const pw = clearPassword.value ? '' : password.value ? password.value : null
  try {
    const status = await ipc.profileSave(prof, pw, remember.value)
    if (status?.backend === 'session' && remember.value) {
      toast.add({
        severity: 'warn',
        summary: 'Password kept for this session only',
        detail: `OS credential store unavailable: ${status.os_store_error ?? 'unknown error'}`,
        life: 8000,
      })
    }
    emit('saved', prof)
    visible.value = false
  } catch (e) {
    error.value = e as EngineError
  }
}
</script>

<template>
  <Dialog v-model:visible="visible" modal :header="isNew ? 'New connection' : `Edit ${initial?.name}`" class="w-[760px] max-w-[95vw]" :content-style="{ overflowX: 'hidden' }">
    <div class="flex flex-col gap-4">
      <div class="flex gap-2">
        <InputText v-model="uri" class="flex-1 kh-mono" placeholder="redis://user:pass@host:6379/0 — paste to fill the form" aria-label="Connection URI" />
        <Button label="Use URI" severity="secondary" :disabled="!uri.trim()" @click="importUri" />
      </div>

      <div class="grid grid-cols-2 gap-3">
        <label class="flex flex-col gap-1">Name <InputText v-model="p.name" /></label>
        <label class="flex flex-col gap-1">Environment
          <Select v-model="p.environment" :options="envOptions" option-label="label" option-value="value" />
        </label>
      </div>
      <Message v-if="p.environment === 'production'" severity="error" :closable="false">
        Production: this connection is marked prominently everywhere. Consider enabling read-only mode.
      </Message>

      <fieldset class="flex flex-col gap-3">
        <legend class="mb-1 font-semibold">Endpoint</legend>
        <SelectButton v-model="endpointKind" :options="['tcp', 'unix']" :allow-empty="false" />
        <div v-if="p.endpoint.kind === 'tcp'" class="grid grid-cols-[1fr_120px] gap-3">
          <label class="flex flex-col gap-1">Host (DNS, IPv4 or IPv6) <InputText v-model="p.endpoint.host" class="kh-mono" /></label>
          <label class="flex flex-col gap-1">Port <InputNumber fluid v-model="p.endpoint.port" :min="1" :max="65535" :use-grouping="false" /></label>
        </div>
        <label v-else class="flex flex-col gap-1">Socket path <InputText v-model="p.endpoint.path" class="kh-mono" /></label>
      </fieldset>

      <fieldset class="grid grid-cols-2 gap-3">
        <legend class="mb-1 font-semibold">Authentication</legend>
        <label class="flex flex-col gap-1">ACL username (empty = legacy AUTH)
          <InputText :model-value="p.username ?? ''" autocomplete="off" @update:model-value="p.username = $event ?? null" />
        </label>
        <label class="flex flex-col gap-1">Password
          <InputText v-model="password" type="password" autocomplete="new-password"
            :placeholder="p.has_password ? 'stored — leave empty to keep' : ''" :disabled="clearPassword" />
        </label>
        <label class="flex items-center gap-2"><Checkbox v-model="remember" binary /> Remember in OS credential store</label>
        <label v-if="initial?.has_password" class="flex items-center gap-2"><Checkbox v-model="clearPassword" binary /> Remove stored password</label>
      </fieldset>

      <fieldset class="grid grid-cols-4 gap-3">
        <legend class="mb-1 font-semibold">Protocol &amp; timeouts</legend>
        <label class="flex flex-col gap-1">Database <InputNumber fluid v-model="p.db" :min="0" :use-grouping="false" /></label>
        <label class="flex flex-col gap-1">RESP
          <Select v-model="p.resp" :options="['resp2', 'resp3']" />
        </label>
        <label class="flex flex-col gap-1">Connect (ms) <InputNumber fluid v-model="p.timeouts.connect_ms" :min="100" :use-grouping="false" /></label>
        <label class="flex flex-col gap-1">Command (ms) <InputNumber fluid v-model="p.timeouts.command_ms" :min="100" :use-grouping="false" /></label>
        <label class="flex flex-col gap-1">Keepalive (s, 0=off) <InputNumber fluid v-model="p.timeouts.keepalive_s" :min="0" :use-grouping="false" /></label>
        <label class="col-span-3 flex items-center gap-2 self-end pb-2"><ToggleSwitch v-model="p.read_only" /> Read-only mode (enforced in the backend)</label>
      </fieldset>

      <fieldset class="flex flex-col gap-3">
        <legend class="mb-1 font-semibold">TLS</legend>
        <label class="flex items-center gap-2"><ToggleSwitch v-model="p.tls.enabled" /> Use TLS</label>
        <template v-if="p.tls.enabled">
          <label class="flex items-center gap-2"><ToggleSwitch v-model="p.tls.verify" /> Verify certificate and hostname</label>
          <Message v-if="!p.tls.verify" severity="warn" :closable="false">Verification is off: the connection can be intercepted.</Message>
          <div class="grid grid-cols-2 gap-3">
            <label class="flex flex-col gap-1">Server name (SNI), if different from host
              <InputText :model-value="p.tls.server_name ?? ''" class="kh-mono" @update:model-value="p.tls.server_name = $event ?? null" />
            </label>
            <label class="flex flex-col gap-1">CA certificate (PEM path)
              <InputText :model-value="p.tls.ca_cert_path ?? ''" class="kh-mono" @update:model-value="p.tls.ca_cert_path = $event ?? null" />
            </label>
            <label class="flex flex-col gap-1">Client certificate (PEM path)
              <InputText :model-value="p.tls.client_cert_path ?? ''" class="kh-mono" @update:model-value="p.tls.client_cert_path = $event ?? null" />
            </label>
            <label class="flex flex-col gap-1">Client key (PEM path)
              <InputText :model-value="p.tls.client_key_path ?? ''" class="kh-mono" @update:model-value="p.tls.client_key_path = $event ?? null" />
            </label>
          </div>
        </template>
      </fieldset>

      <fieldset class="grid grid-cols-3 gap-3">
        <legend class="mb-1 font-semibold">Organize</legend>
        <label class="flex flex-col gap-1">Folder <InputText :model-value="p.folder ?? ''" @update:model-value="p.folder = $event ?? null" /></label>
        <label class="flex flex-col gap-1">Tags (comma separated) <InputText v-model="tagsText" /></label>
        <label class="flex flex-col gap-1">Color <input v-model="p.color" type="color" class="h-9 w-full rounded border" style="border-color: var(--kh-border)" /></label>
        <label class="flex items-center gap-2"><ToggleSwitch v-model="p.favorite" /> Favorite</label>
      </fieldset>

      <div v-if="diag" class="kh-panel rounded border p-2" aria-live="polite">
        <div v-for="d in diag" :key="d.step" class="flex items-start gap-2 py-0.5">
          <i :class="d.ok ? 'pi pi-check-circle text-emerald-600' : 'pi pi-times-circle text-red-600'" />
          <span class="w-20 font-semibold uppercase">{{ d.step }}</span>
          <span class="kh-mono kh-muted w-16 text-right">{{ d.ms.toFixed(0) }} ms</span>
          <span class="kh-mono break-all">{{ d.detail }}</span>
        </div>
      </div>
      <ErrorBox v-if="error" :error="error" />
    </div>

    <template #footer>
      <Button label="Test connection" icon="pi pi-bolt" severity="secondary" :loading="testing" @click="test" />
      <Button label="Cancel" severity="secondary" text @click="visible = false" />
      <Button label="Save" icon="pi pi-save" @click="save" />
    </template>
  </Dialog>
</template>
