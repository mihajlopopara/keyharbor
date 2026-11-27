<script setup lang="ts">
// Commands of the connected server: availability for this user, KeyHarbor's
// classification and routing, and the server's own documentation. Also
// exports the per-command coverage matrix (spec §33).
import { computed, ref, watch } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import Select from 'primevue/select'
import VirtualScroller from 'primevue/virtualscroller'
import { useToast } from 'primevue/usetoast'
import type { ArgDoc } from '@/lib/bindings/ArgDoc'
import type { CommandSpec } from '@/lib/bindings/CommandSpec'
import type { CommandStatus } from '@/lib/bindings/CommandStatus'
import { clusterRouting, coverageMarkdown, flatten, riskMeta, searchRank, statusMeta, uiAccess, type CatalogRow } from '@/lib/commandCatalog'
import { useCatalogs } from '@/stores/catalog'
import type { OpenTab } from '@/stores/connections'
import ErrorBox from './ErrorBox.vue'
import SplitPane from './SplitPane.vue'

const props = defineProps<{ tab: OpenTab }>()
const toast = useToast()
const catalogs = useCatalogs()
const cid = props.tab.session.connection_id
const catalog = computed(() => catalogs.byConnection[cid] ?? null)
const error = computed(() => catalogs.errors[cid] ?? null)
const isCluster = computed(() => props.tab.profile.topology === 'cluster')
const refreshing = ref(false)

async function refresh() {
  refreshing.value = true
  await catalogs.load(cid, true)
  refreshing.value = false
}
if (!catalog.value) catalogs.load(cid)

const query = ref('')
const status = ref<CommandStatus | 'all'>('all')
const group = ref<string>('all')
const statusOptions = [
  { label: 'All statuses', value: 'all' },
  ...(Object.keys(statusMeta) as CommandStatus[]).map((s) => ({ label: statusMeta[s].label, value: s })),
]
const groupOptions = computed(() => {
  const gs = new Set<string>()
  for (const r of rows.value) if (r.spec.doc?.group) gs.add(r.spec.doc.group)
  return [{ label: 'All groups', value: 'all' }, ...[...gs].sort().map((g) => ({ label: g, value: g }))]
})

const rows = computed<CatalogRow[]>(() => (catalog.value ? flatten(catalog.value) : []))
const counts = computed(() => {
  const c: Record<string, number> = {}
  for (const r of rows.value) if (!r.spec.subcommands.length) c[r.spec.status] = (c[r.spec.status] ?? 0) + 1
  return c
})
const visible = computed(() => {
  const ranked: { row: CatalogRow; rank: number; i: number }[] = []
  rows.value.forEach((row, i) => {
    const { spec: s, parent } = row
    if (status.value !== 'all' && s.status !== status.value) return
    const g = s.doc?.group ?? parent?.doc?.group
    if (group.value !== 'all' && g !== group.value) return
    const rank = searchRank(s, query.value)
    if (rank !== null) ranked.push({ row, rank, i })
  })
  // Without a query the rank is 0 for all rows: catalog order (parents before subcommands).
  return ranked.sort((a, b) => a.rank - b.rank || a.i - b.i).map((r) => r.row)
})

const selected = ref<CommandSpec | null>(null)
function select(s: CommandSpec) {
  selected.value = s
}
function byName(name: string): CommandSpec | null {
  return rows.value.find((r) => r.spec.name === name)?.spec ?? null
}
const parentOf = computed(() => (selected.value ? (rows.value.find((r) => r.spec === selected.value)?.parent ?? null) : null))

// The console's "Details" link lands here.
watch(
  [() => props.tab.commandFocus, catalog],
  ([name]) => {
    if (!name || !catalog.value) return
    const s = byName(name) ?? byName(name.split(' ')[0]!)
    if (s) {
      selected.value = s
      query.value = ''
      status.value = 'all'
      group.value = 'all'
      const i = visible.value.findIndex((r) => r.spec === s)
      if (i >= 0) requestAnimationFrame(() => scroller.value?.scrollToIndex(Math.max(0, i - 4)))
    }
    props.tab.commandFocus = null
  },
  { immediate: true },
)
// Keep the selection pointing at the current catalog after a refresh.
watch(catalog, () => {
  if (selected.value) selected.value = byName(selected.value.name)
})
const scroller = ref<InstanceType<typeof VirtualScroller> | null>(null)

const origin = computed(() => {
  const c = catalog.value
  if (!c) return ''
  const when = c.fetched_at_ms ? new Date(c.fetched_at_ms).toLocaleString() : ''
  return c.origin === 'server' ? `fetched from the server ${when}` : c.origin === 'cache' ? `cached ${when} (same server version)` : 'built-in list (COMMAND unavailable)'
})

function argLabel(a: ArgDoc): string {
  return [a.token, a.kind === 'pure-token' ? '' : (a.display ?? a.name)].filter(Boolean).join(' ')
}
function argFlags(a: ArgDoc): string {
  return [a.optional && 'optional', a.multiple && 'multiple', a.kind !== 'pure-token' && a.kind].filter(Boolean).join(', ')
}
/** Arguments flattened with depth, for the table. */
function argRows(args: ArgDoc[], depth = 0): { a: ArgDoc; depth: number }[] {
  return args.flatMap((a) => [{ a, depth }, ...argRows(a.arguments, depth + 1)])
}

function copy(text: string, what: string) {
  navigator.clipboard.writeText(text)
  toast.add({ severity: 'info', summary: `Copied ${what}`, life: 2000 })
}
function copyMatrix() {
  if (!catalog.value) return
  copy(coverageMarkdown(catalog.value, { title: props.tab.profile.name, cluster: isCluster.value }), 'coverage matrix (Markdown)')
}
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <div class="kh-toolbar flex h-8 shrink-0 items-center gap-1.5 border-b px-2">
      <InputText v-model="query" size="small" class="kh-mono w-56" placeholder="Search name or summary" aria-label="Search commands" />
      <Select v-model="status" :options="statusOptions" option-label="label" option-value="value" size="small" class="w-36" aria-label="Status filter" />
      <Select v-model="group" :options="groupOptions" option-label="label" option-value="value" size="small" class="w-40" aria-label="Group filter" :disabled="!catalog?.docs_available" />
      <Button icon="pi pi-refresh" text size="small" aria-label="Refresh catalog" v-tooltip.bottom="'Fetch COMMAND and COMMAND DOCS again'" :loading="refreshing" @click="refresh" />
      <Button icon="pi pi-table" text size="small" aria-label="Copy coverage matrix" v-tooltip.bottom="'Copy the coverage matrix as Markdown'" :disabled="!catalog" @click="copyMatrix" />
      <span class="flex-1" />
      <span v-if="catalog" class="kh-muted truncate text-[11px]">
        {{ visible.length.toLocaleString() }} shown ·
        <template v-for="(n, s) in counts" :key="s"><span :style="{ color: statusMeta[s as CommandStatus].color }">{{ n }} {{ statusMeta[s as CommandStatus].label.toLowerCase() }}</span> · </template>
        {{ origin }}
      </span>
    </div>
    <div v-if="catalog && (catalog.permission_note || catalog.warnings.length || catalog.acl_user)" class="shrink-0 border-b kh-border px-2 py-1 text-[11px]" style="background: var(--kh-sidebar)">
      <div v-if="catalog.acl_user" class="kh-muted"><i class="pi pi-shield mr-1 text-[10px]" />Permissions evaluated from the ACL rules of <span class="kh-mono">{{ catalog.acl_user }}</span> (key and channel patterns not included).</div>
      <div v-if="catalog.permission_note" class="text-amber-600"><i class="pi pi-info-circle mr-1 text-[10px]" />{{ catalog.permission_note }}</div>
      <div v-for="w in catalog.warnings" :key="w" class="text-amber-600"><i class="pi pi-exclamation-triangle mr-1 text-[10px]" />{{ w }}</div>
    </div>
    <ErrorBox v-if="error && !catalog" :error="error" class="m-2" />
    <p v-else-if="!catalog" class="kh-muted p-6 text-center"><i class="pi pi-spin pi-spinner mr-2" />Loading the command catalog…</p>
    <div v-else class="min-h-0 flex-1">
      <SplitPane :initial="360" :min="240" storage-key="commands">
        <template #first>
          <div class="flex h-full flex-col border-r kh-border" style="background: var(--kh-sidebar)">
            <VirtualScroller v-if="visible.length" ref="scroller" :items="visible" :item-size="24" class="h-full" scroll-height="100%" style="overflow-x: hidden" :pt="{ content: { style: 'width: 100%' } }">
              <template #item="{ item, options }">
                <button
                  type="button"
                  class="kh-row w-full overflow-hidden text-left"
                  :class="{ 'kh-selected': selected === item.spec }"
                  :aria-pressed="selected === item.spec"
                  :style="{ height: '24px', background: selected === item.spec ? undefined : options.index % 2 ? 'var(--kh-row-alt)' : 'transparent' }"
                  :title="item.spec.doc?.summary ?? ''"
                  @click="select(item.spec)"
                >
                  <span class="h-2 w-2 shrink-0 rounded-full" :style="{ background: statusMeta[item.spec.status as CommandStatus].color }" />
                  <span class="kh-mono min-w-0 flex-1 truncate" :class="{ 'pl-3': item.parent, 'kh-muted': item.spec.status === 'unsupported', 'line-through': !!item.spec.doc?.deprecated_since }">{{ item.spec.name }}</span>
                  <span class="kh-muted shrink-0 text-[10px]">{{ item.spec.doc?.group ?? '' }}</span>
                  <span v-if="item.spec.classification.risk !== 'read'" class="w-[4.5rem] shrink-0 text-right text-[9.5px] font-semibold uppercase" :style="{ color: item.spec.classification.risk === 'unknown' ? 'var(--kh-muted)' : 'var(--kh-env-stg)' }">{{ riskMeta[item.spec.classification.risk as keyof typeof riskMeta].label }}</span>
                  <span v-else class="w-[4.5rem] shrink-0" />
                </button>
              </template>
            </VirtualScroller>
            <p v-else class="kh-muted p-6 text-center">No matching commands.</p>
          </div>
        </template>
        <template #second>
          <div class="kh-panel kh-selectable h-full overflow-y-auto p-4">
            <p v-if="!selected" class="kh-muted pt-8 text-center">Select a command to see its syntax, arguments and how KeyHarbor treats it.</p>
            <article v-else class="flex max-w-3xl flex-col gap-3">
              <header class="flex flex-wrap items-center gap-2">
                <button v-if="parentOf" type="button" class="kh-mono kh-muted hover:underline" @click="select(parentOf)">{{ parentOf.name }} ›</button>
                <h2 class="kh-mono text-[15px] font-bold">{{ selected.name }}</h2>
                <span class="rounded px-1.5 text-[10px] font-bold uppercase" :style="{ color: statusMeta[selected.status].color, border: `1px solid ${statusMeta[selected.status].color}` }">{{ statusMeta[selected.status].label }}</span>
                <span class="kh-muted text-[11px]">{{ statusMeta[selected.status].hint }}</span>
              </header>
              <p v-if="selected.doc?.summary">{{ selected.doc.summary }}</p>
              <p v-if="selected.doc?.deprecated_since" class="rounded border border-amber-500/40 bg-amber-500/10 px-2 py-1 text-[11.5px] text-amber-700 dark:text-amber-400">
                Deprecated since {{ selected.doc.deprecated_since }}.<template v-if="selected.doc.replaced_by"> Replaced by {{ selected.doc.replaced_by.replace(/`/g, '') }}.</template>
              </p>
              <div v-if="selected.syntax" class="flex items-start gap-2 rounded-md border kh-border p-2" style="background: var(--kh-sidebar)">
                <code class="kh-mono min-w-0 flex-1 whitespace-pre-wrap break-words">{{ selected.syntax }}</code>
                <Button icon="pi pi-copy" text size="small" class="h-6 w-6 shrink-0 p-0" aria-label="Copy syntax" @click="copy(selected.syntax!, 'syntax')" />
              </div>
              <p v-else-if="selected.source === 'local'" class="kh-muted">This server does not report this command; KeyHarbor knows it from its built-in table.</p>
              <p v-else-if="!catalog?.docs_available" class="kh-muted">No syntax: this server has no COMMAND DOCS (Redis 7.0+).</p>

              <dl class="grid grid-cols-[9rem_1fr] gap-x-3 gap-y-1 text-[11.5px]">
                <template v-if="selected.doc?.group"><dt class="kh-muted">Group</dt><dd>{{ selected.doc.group }}<template v-if="selected.doc.module"> (<span class="kh-mono">{{ selected.doc.module }}</span>)</template></dd></template>
                <template v-if="selected.doc?.since"><dt class="kh-muted">Since</dt><dd>{{ selected.doc.since }}</dd></template>
                <template v-if="selected.doc?.complexity"><dt class="kh-muted">Complexity</dt><dd>{{ selected.doc.complexity }}</dd></template>
                <template v-if="selected.source === 'server'">
                  <dt class="kh-muted">Arity</dt><dd>{{ selected.arity }} <span class="kh-muted">({{ selected.arity < 0 ? `at least ${-selected.arity}` : `exactly ${selected.arity}` }} words incl. the name)</span></dd>
                  <dt class="kh-muted">Flags</dt><dd class="kh-mono">{{ selected.flags.join(' ') || '—' }}</dd>
                  <dt class="kh-muted">ACL categories</dt><dd class="kh-mono">{{ selected.acl_categories.join(' ') || '—' }}</dd>
                  <dt class="kh-muted">Keys</dt>
                  <dd>
                    <template v-if="selected.key_specs.length">
                      <div v-for="(k, i) in selected.key_specs" :key="i"><span class="kh-mono">{{ k.flags.join(' ') }}</span> · {{ k.begin_search }} · {{ k.find_keys }}<span v-if="k.notes" class="kh-muted"> — {{ k.notes }}</span></div>
                    </template>
                    <template v-else-if="selected.first_key > 0">positions {{ selected.first_key }}–{{ selected.last_key < 0 ? `last${selected.last_key === -1 ? '' : selected.last_key + 1}` : selected.last_key }}, step {{ selected.key_step }}</template>
                    <template v-else>none</template>
                  </dd>
                  <template v-if="selected.tips.length"><dt class="kh-muted">Tips</dt><dd class="kh-mono">{{ selected.tips.join(' · ') }}</dd></template>
                </template>
                <dt class="kh-muted">KeyHarbor</dt>
                <dd>
                  <span :title="riskMeta[selected.classification.risk].hint">{{ riskMeta[selected.classification.risk].label }}</span> ·
                  session: {{ selected.classification.session }}
                  <span class="kh-muted"> — {{ riskMeta[selected.classification.risk].hint }}</span>
                </dd>
                <template v-if="isCluster"><dt class="kh-muted">Cluster routing</dt><dd>{{ clusterRouting(selected) }}</dd></template>
                <dt class="kh-muted">Reached from</dt><dd>{{ [...uiAccess(selected), 'Console'].join(', ') }}</dd>
              </dl>

              <section v-if="selected.subcommands.length">
                <h3 class="mb-1 text-[12px] font-semibold">Subcommands</h3>
                <div class="flex flex-wrap gap-1">
                  <button v-for="s in selected.subcommands" :key="s.id" type="button" class="kh-mono rounded border kh-border px-1.5 py-0.5 text-[11px] hover:bg-[var(--kh-row-hover)]" :title="s.doc?.summary ?? ''" @click="select(s)">
                    <span class="mr-1 inline-block h-1.5 w-1.5 rounded-full align-middle" :style="{ background: statusMeta[s.status].color }" />{{ s.name.split(' ')[1] }}
                  </button>
                </div>
              </section>

              <section v-if="selected.doc?.arguments.length">
                <h3 class="mb-1 text-[12px] font-semibold">Arguments</h3>
                <table class="w-full text-[11.5px]">
                  <tbody>
                    <tr v-for="({ a, depth }, i) in argRows(selected.doc.arguments)" :key="i" class="border-t kh-border align-top">
                      <td class="kh-mono py-0.5 pr-3" :style="{ paddingLeft: `${depth * 14}px` }">{{ argLabel(a) || a.name }}</td>
                      <td class="kh-muted py-0.5 pr-3">{{ argFlags(a) }}</td>
                      <td class="kh-muted py-0.5">{{ a.summary ?? '' }}<template v-if="a.since"> <span class="text-[10.5px]">(since {{ a.since }})</span></template><template v-if="a.deprecated_since"> <span class="text-[10.5px] text-amber-600">deprecated {{ a.deprecated_since }}</span></template></td>
                    </tr>
                  </tbody>
                </table>
              </section>

              <section v-if="selected.doc?.history.length">
                <h3 class="mb-1 text-[12px] font-semibold">History</h3>
                <ul class="text-[11.5px]">
                  <li v-for="h in selected.doc.history" :key="h.version + h.change"><span class="kh-mono kh-muted mr-2">{{ h.version }}</span>{{ h.change.replace(/`/g, '') }}</li>
                </ul>
              </section>
            </article>
          </div>
        </template>
      </SplitPane>
    </div>
  </div>
</template>
