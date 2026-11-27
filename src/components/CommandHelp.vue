<script setup lang="ts">
// Syntax help for the console line under the cursor, from the server catalog.
import { computed } from 'vue'
import type { CommandCatalog } from '@/lib/bindings/CommandCatalog'
import { leadingWords, lookupLine, riskMeta, statusMeta } from '@/lib/commandCatalog'

const props = defineProps<{ catalog: CommandCatalog | null; line: string; loading: boolean }>()
const emit = defineEmits<{ open: [string] }>()

const word = computed(() => leadingWords(props.line)[0] ?? '')
/** The command word is complete (followed by a space): only then is "unknown" worth saying. */
const typedPast = computed(() => /^\s*\S+\s/.test(props.line))
const row = computed(() => lookupLine(props.catalog, props.line))
const spec = computed(() => row.value?.spec ?? null)
/** Container typed without (or with an unknown) subcommand: list the choices. */
const subChoices = computed(() => (spec.value?.subcommands.length ? spec.value.subcommands.map((s) => s.name.split(' ')[1]).join(' · ') : ''))
const meta = computed(() => {
  const s = spec.value
  if (!s) return []
  const d = s.doc
  return [d?.group, d?.since && `since ${d.since}`, d?.complexity, !d && s.arity && `arity ${s.arity}`, !d && s.flags.join(' ')].filter(Boolean) as string[]
})
</script>

<template>
  <div class="flex min-h-[38px] shrink-0 flex-col justify-center gap-0.5 border-t kh-border px-2 py-1 text-[11px]" style="background: var(--kh-sidebar)" aria-live="polite">
    <template v-if="spec">
      <div class="flex min-w-0 items-center gap-2">
        <span class="h-2 w-2 shrink-0 rounded-full" :style="{ background: statusMeta[spec.status].color }" :title="statusMeta[spec.status].hint" />
        <span class="kh-mono kh-selectable min-w-0 flex-1 truncate font-semibold" :title="spec.syntax ?? spec.name">{{ spec.syntax ?? spec.name }}</span>
        <span v-if="spec.status !== 'supported'" class="shrink-0 rounded px-1 text-[9.5px] font-bold uppercase" :style="{ color: statusMeta[spec.status].color, border: `1px solid ${statusMeta[spec.status].color}` }" :title="statusMeta[spec.status].hint">{{ statusMeta[spec.status].label }}</span>
        <span class="shrink-0 rounded px-1 text-[9.5px] font-semibold kh-muted" style="background: var(--kh-badge-bg)" :title="riskMeta[spec.classification.risk].hint">{{ riskMeta[spec.classification.risk].label }}</span>
        <button type="button" class="shrink-0 text-[10.5px] hover:underline" style="color: var(--kh-accent-text)" @click="emit('open', spec.name)">Details</button>
      </div>
      <div class="flex min-w-0 items-center gap-1.5 kh-muted">
        <span v-if="spec.doc?.deprecated_since" class="shrink-0 font-semibold text-amber-600">Deprecated since {{ spec.doc.deprecated_since }}{{ spec.doc.replaced_by ? ` — use ${spec.doc.replaced_by.replace(/`/g, '')}` : '' }} ·</span>
        <span class="min-w-0 truncate" :title="spec.doc?.summary ?? ''">
          <template v-if="subChoices">Subcommands: <span class="kh-mono">{{ subChoices }}</span></template>
          <template v-else>{{ spec.doc?.summary ?? (catalog?.docs_available ? '' : 'No docs on this server (COMMAND DOCS needs Redis 7+)') }}</template>
        </span>
        <span class="flex-1" />
        <span class="shrink-0 truncate">{{ meta.join(' · ') }}</span>
      </div>
    </template>
    <span v-else-if="loading" class="kh-muted">Loading the server’s command catalog…</span>
    <span v-else-if="typedPast && catalog && catalog.origin !== 'local'" class="kh-muted"><span class="kh-mono">{{ word.toUpperCase() }}</span> is not a command on this server.</span>
    <span v-else class="kh-muted">Syntax help for the command under the cursor appears here.</span>
  </div>
</template>
