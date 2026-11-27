// Grouping of loaded keys for the key browser: flat list, namespace folders
// (split by a separator, e.g. `user:1:profile` → user › 1 › profile) or
// Redis Cluster hash-tag groups (`{user:1}:a` and `{user:1}:b` share a slot).
// Works on the keys loaded so far; SCAN order is not a global order, so
// folders and keys are sorted here, and counts are "loaded", not totals.
import type { KeyEntry } from './bindings/KeyEntry'
import { b64ToBytes, bytesToB64, tryUtf8 } from './bytes'
import { displayBytes, globEscape } from './keys'

export type GroupMode = 'flat' | 'namespace' | 'hashtag'

export interface FolderRow {
  kind: 'folder'
  id: string
  label: string
  depth: number
  /** Loaded keys under this folder (recursive). */
  count: number
  open: boolean
  /** Hash-tag mode: slot shared by all keys of the group. */
  slot?: number
  /**
   * Namespace mode: SCAN MATCH pattern for every key under this folder on the
   * server (`user:2:*`, glob characters escaped). `null` when a key name under
   * it is binary, so its text form is not the real bytes.
   */
  pattern?: string | null
  /** Namespace mode: full folder path as shown (`user:2`). */
  path?: string
}

export interface KeyRow {
  kind: 'key'
  id: string
  entry: KeyEntry
  /** Full display name. */
  name: string
  /** What the row shows: the part after the folder path (namespace mode). */
  label: string
  depth: number
}

export type TreeRow = FolderRow | KeyRow

// ---------------------------------------------------------------- slots

/** CRC16-CCITT (XMODEM), as Redis Cluster uses it (mirrors crates/engine/src/slot.rs). */
export function crc16(data: Uint8Array): number {
  let crc = 0
  for (const b of data) {
    crc ^= b << 8
    for (let i = 0; i < 8; i++) crc = crc & 0x8000 ? ((crc << 1) ^ 0x1021) & 0xffff : (crc << 1) & 0xffff
  }
  return crc
}

/** Content of the first non-empty `{…}`, or null when the whole key is hashed. */
export function hashTag(key: Uint8Array): Uint8Array | null {
  const open = key.indexOf(0x7b)
  if (open < 0) return null
  const close = key.indexOf(0x7d, open + 1)
  if (close < 0 || close === open + 1) return null
  return key.subarray(open + 1, close)
}

export function keySlot(key: Uint8Array): number {
  return crc16(hashTag(key) ?? key) % 16384
}

// ---------------------------------------------------------------- tree

const collator = new Intl.Collator('en', { numeric: true, sensitivity: 'variant' })
const FOLDER = '\u0000f:'
const NO_TAG = '\u0000none'

interface NamedKey {
  entry: KeyEntry
  name: string
  label: string
}

interface Node {
  name: string
  id: string
  /** Namespace mode: folder path (segments joined by the separator). */
  path?: string
  /** A key below has a binary (escaped) name. */
  binary?: boolean
  folders: Map<string, Node>
  keys: NamedKey[]
  count: number
  /** Children sorted on first display (sorting closed folders is wasted work). */
  sorted: Node[] | null
  /** Hash-tag mode: shared slot. */
  slot?: number
}

const newNode = (name: string, id: string): Node => ({ name, id, folders: new Map(), keys: [], count: 0, sorted: null })

export interface TreeOptions {
  mode: GroupMode
  separator: string
  /** Folders whose open state differs from the default (`defaultOpen`). */
  toggled: ReadonlySet<string>
  /** Folders start open (e.g. while searching) or closed. */
  defaultOpen: boolean
}

/** Grouped keys; rebuilt when the keys, mode or separator change, not on folder clicks. */
export interface TreeIndex {
  mode: GroupMode
  separator: string
  flat: NamedKey[] | null
  root: Node
}
const separatorOf = (i: TreeIndex) => i.separator

// Decoded names per key (base64), shared by rebuilds while a scan loads more pages.
const nameCache = new Map<string, { name: string; text: boolean }>()
function decoded(e: KeyEntry): { name: string; text: boolean } {
  let n = nameCache.get(e.key.b64)
  if (n === undefined) {
    if (nameCache.size > 500_000) nameCache.clear()
    const name = displayBytes(e.key)
    // The shown name is the real bytes only for printable UTF-8.
    n = { name, text: tryUtf8(b64ToBytes(e.key.b64)) === name }
    nameCache.set(e.key.b64, n)
  }
  return n
}
const nameOf = (e: KeyEntry) => decoded(e).name

/** Folder ids of a key's ancestors (to reveal a selected key). */
export function ancestorIds(name: string, opts: Pick<TreeOptions, 'mode' | 'separator'>, keyB64?: string): string[] {
  if (opts.mode === 'flat') return []
  if (opts.mode === 'hashtag') {
    const tag = keyB64 ? hashTag(b64ToBytes(keyB64)) : null
    return [FOLDER + (tag ? new TextDecoder().decode(tag) : NO_TAG)]
  }
  if (!opts.separator) return []
  const parts = name.split(opts.separator)
  const ids: string[] = []
  for (let i = 1; i < parts.length; i++) ids.push(FOLDER + parts.slice(0, i).join(opts.separator))
  return ids
}

export function buildIndex(entries: KeyEntry[], mode: GroupMode, separator: string): TreeIndex {
  const root = newNode('', '')
  if (mode === 'flat' || (mode === 'namespace' && !separator)) {
    return { mode: 'flat', separator, flat: entries.map((entry) => ({ entry, name: nameOf(entry), label: '' })), root }
  }
  if (mode === 'hashtag') {
    for (const entry of entries) {
      const name = nameOf(entry)
      // Cheap pre-check on the display name before decoding bytes.
      const tagBytes = name.includes('{') ? hashTag(b64ToBytes(entry.key.b64)) : null
      const tag = tagBytes ? new TextDecoder().decode(tagBytes) : NO_TAG
      let g = root.folders.get(tag)
      if (!g) {
        g = newNode(tagBytes ? `{${displayBytes({ b64: bytesToB64(tagBytes), len: tagBytes.length, truncated: false })}}` : 'No hash tag', FOLDER + tag)
        if (tagBytes) g.slot = crc16(tagBytes) % 16384
        root.folders.set(tag, g)
      }
      g.count++
      g.keys.push({ entry, name, label: name })
    }
    return { mode, separator, flat: null, root }
  }
  for (const entry of entries) {
    const { name, text } = decoded(entry)
    const parts = name.split(separator)
    let node = root
    for (let i = 0; i < parts.length - 1; i++) {
      const seg = parts[i]!
      let child = node.folders.get(seg)
      if (!child) {
        const path = parts.slice(0, i + 1).join(separator)
        child = newNode(seg, FOLDER + path)
        child.path = path
        node.folders.set(seg, child)
      }
      child.count++
      if (!text) child.binary = true
      node = child
    }
    node.keys.push({ entry, name, label: parts[parts.length - 1]! })
  }
  return { mode, separator, flat: null, root }
}

function sortedFolders(node: Node, mode: GroupMode): Node[] {
  if (!node.sorted) {
    const entries = [...node.folders.entries()]
    entries.sort(([a, x], [b, y]) => (mode === 'hashtag' ? (a === NO_TAG ? 1 : b === NO_TAG ? -1 : collator.compare(a, b)) : collator.compare(x.name, y.name)))
    node.sorted = entries.map(([, n]) => n)
    node.keys.sort((a, b) => collator.compare(a.label, b.label))
  }
  return node.sorted
}

/** Rows to show: walks open folders only. */
export function visibleRows(index: TreeIndex, toggled: ReadonlySet<string>, defaultOpen: boolean): TreeRow[] {
  if (index.flat) return index.flat.map(({ entry, name }) => ({ kind: 'key', id: entry.key.b64, entry, name, label: name, depth: 0 }))
  const rows: TreeRow[] = []
  const walk = (node: Node, depth: number) => {
    for (const f of sortedFolders(node, index.mode)) {
      const open = defaultOpen !== toggled.has(f.id)
      const label = index.mode === 'namespace' && f.name === '' ? '(empty)' : f.name
      const pattern = f.path === undefined ? undefined : f.binary ? null : `${globEscape(f.path + separatorOf(index))}*`
      rows.push({ kind: 'folder', id: f.id, label, depth, count: f.count, open, ...(f.slot !== undefined ? { slot: f.slot } : {}), ...(pattern !== undefined ? { pattern } : {}), ...(f.path !== undefined ? { path: f.path } : {}) })
      if (open) walk(f, depth + 1)
    }
    for (const k of node.keys) rows.push({ kind: 'key', id: k.entry.key.b64, entry: k.entry, name: k.name, label: k.label === '' ? '(empty)' : k.label, depth })
  }
  walk(index.root, 0)
  return rows
}

/** Both steps at once (tests, small lists). */
export function buildRows(entries: KeyEntry[], opts: TreeOptions): TreeRow[] {
  return visibleRows(buildIndex(entries, opts.mode, opts.separator), opts.toggled, opts.defaultOpen)
}
