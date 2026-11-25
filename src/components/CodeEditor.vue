<script setup lang="ts">
// CodeMirror 6 wrapper: Redis console language (command words highlighted,
// uppercased live, autocompleted) or Lua. Mod+Enter runs.
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { EditorState, type Extension } from '@codemirror/state'
import { EditorView, keymap, lineNumbers, highlightActiveLine, placeholder as cmPlaceholder, drawSelection } from '@codemirror/view'
import { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands'
import { HighlightStyle, StreamLanguage, syntaxHighlighting, bracketMatching } from '@codemirror/language'
import { autocompletion, completionKeymap, type CompletionContext } from '@codemirror/autocomplete'
import { lua } from '@codemirror/legacy-modes/mode/lua'
import { tags as t } from '@lezer/highlight'
import { uppercaseCommands } from '@/lib/redisCommands'

const props = withDefaults(
  defineProps<{ modelValue: string; language: 'redis' | 'lua'; commands?: string[]; placeholder?: string; ariaLabel?: string }>(),
  { commands: () => [], placeholder: '', ariaLabel: 'Editor' },
)
const emit = defineEmits<{ 'update:modelValue': [string]; run: [] }>()
const host = ref<HTMLDivElement | null>(null)
let view: EditorView | null = null

/** Redis console: first word of a line is the command; quotes are strings. */
const redisLang = StreamLanguage.define<{ first: boolean }>({
  startState: () => ({ first: true }),
  token(stream, state) {
    if (stream.sol()) state.first = true
    if (stream.eatSpace()) return null
    if (state.first && stream.match('#')) {
      stream.skipToEnd()
      return 'comment'
    }
    const q = stream.peek()
    if (q === '"' || q === "'") {
      stream.next()
      let esc = false
      let c: string | void
      while ((c = stream.next()) != null) {
        if (c === q && !esc) break
        esc = !esc && c === '\\'
      }
      state.first = false
      return 'string'
    }
    if (stream.match(/^[^\s"']+/)) {
      const w = stream.current()
      if (state.first) {
        state.first = false
        return 'keyword'
      }
      if (/^-?\d+(\.\d+)?$/.test(w)) return 'number'
      if (/[*?[\]]/.test(w)) return 'atom'
      return null
    }
    stream.next()
    return null
  },
})

const style = HighlightStyle.define([
  { tag: t.keyword, color: 'var(--kh-accent)', fontWeight: '600' },
  { tag: t.string, color: 'var(--kh-t-list)' },
  { tag: t.number, color: 'var(--kh-t-string)' },
  { tag: t.atom, color: 'var(--kh-t-zset)' },
  { tag: t.comment, color: 'var(--kh-muted)', fontStyle: 'italic' },
  { tag: [t.variableName, t.propertyName], color: 'var(--kh-text)' },
  { tag: [t.definitionKeyword, t.controlKeyword, t.operatorKeyword, t.modifier], color: 'var(--kh-accent)', fontWeight: '600' },
  { tag: t.bool, color: 'var(--kh-t-hash)' },
])

const theme = EditorView.theme({
  '&': { height: '100%', fontSize: '12px', background: 'var(--kh-panel)', color: 'var(--kh-text)' },
  '.cm-content': { fontFamily: 'var(--kh-mono)', caretColor: 'var(--kh-accent)', padding: '6px 0' },
  '.cm-gutters': { background: 'var(--kh-sidebar)', color: 'var(--kh-muted)', border: 'none', borderRight: '1px solid var(--kh-border)' },
  '.cm-activeLine': { background: 'color-mix(in srgb, var(--kh-accent) 7%, transparent)' },
  '.cm-activeLineGutter': { background: 'transparent', color: 'var(--kh-text)' },
  '&.cm-focused': { outline: 'none' },
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground': { background: 'color-mix(in srgb, var(--kh-accent) 28%, transparent) !important' },
  '.cm-tooltip': { background: 'var(--kh-panel)', border: '1px solid var(--kh-border)', borderRadius: '6px' },
  '.cm-tooltip-autocomplete ul li[aria-selected]': { background: 'var(--kh-accent)', color: '#fff' },
  '.cm-placeholder': { color: 'var(--kh-muted)' },
})

function commandCompletions(ctx: CompletionContext) {
  const line = ctx.state.doc.lineAt(ctx.pos)
  const before = line.text.slice(0, ctx.pos - line.from)
  const m = /^\s*([A-Za-z][\w.|-]*)$/.exec(before)
  if (!m) return null
  const word = m[1]!
  return {
    from: ctx.pos - word.length,
    options: props.commands.map((c) => ({ label: c, type: 'keyword' })),
    validFor: /^[\w.|-]*$/,
  }
}

/** Uppercase the command word as the user types. Same-length edits keep the cursor. */
const autoUpper = EditorView.updateListener.of((u) => {
  if (!u.docChanged || u.transactions.some((tr) => tr.isUserEvent('undo') || tr.isUserEvent('redo'))) return
  const changes: { from: number; to: number; insert: string }[] = []
  const seen = new Set<number>()
  u.changes.iterChangedRanges((_a, _b, fromB, toB) => {
    const doc = u.state.doc
    for (let pos = fromB; pos <= toB; ) {
      const line = doc.lineAt(pos)
      if (!seen.has(line.number)) {
        seen.add(line.number)
        const up = uppercaseCommands(line.text)
        if (up !== line.text && up.length === line.text.length) {
          for (let i = 0; i < up.length; i++) {
            if (up[i] !== line.text[i]) {
              let j = i
              while (j < up.length && up[j] !== line.text[j]) j++
              changes.push({ from: line.from + i, to: line.from + j, insert: up.slice(i, j) })
              i = j
            }
          }
        }
      }
      pos = line.to + 1
    }
  })
  if (changes.length) queueMicrotask(() => view?.dispatch({ changes, userEvent: 'input.uppercase' }))
})

function extensions(): Extension[] {
  const base: Extension[] = [
    lineNumbers(),
    history(),
    drawSelection(),
    highlightActiveLine(),
    bracketMatching(),
    syntaxHighlighting(style),
    theme,
    EditorView.lineWrapping,
    cmPlaceholder(props.placeholder),
    EditorView.contentAttributes.of({ 'aria-label': props.ariaLabel, spellcheck: 'false', autocorrect: 'off', autocapitalize: 'off' }),
    keymap.of([
      { key: 'Mod-Enter', run: () => (emit('run'), true) },
      ...completionKeymap,
      ...defaultKeymap,
      ...historyKeymap,
      indentWithTab,
    ]),
    EditorView.updateListener.of((u) => {
      if (u.docChanged) emit('update:modelValue', u.state.doc.toString())
    }),
  ]
  if (props.language === 'redis') {
    base.push(redisLang, autocompletion({ override: [commandCompletions], activateOnTyping: true }), autoUpper)
  } else {
    base.push(StreamLanguage.define(lua))
  }
  return base
}

onMounted(() => {
  view = new EditorView({ parent: host.value!, state: EditorState.create({ doc: props.modelValue, extensions: extensions() }) })
})
onBeforeUnmount(() => view?.destroy())

watch(
  () => props.modelValue,
  (v) => {
    if (view && v !== view.state.doc.toString()) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: v } })
    }
  },
)
defineExpose({ focus: () => view?.focus() })
</script>

<template>
  <div ref="host" class="h-full min-h-0 overflow-hidden" />
</template>
