// Sidebar arrangement of connections in folder mode: user-ordered folders
// (empty ones are kept), user-ordered connections inside each folder, and
// connections without a folder at the top level. The folder a connection is
// in lives on the profile; the order lives in this layout (a UI setting).
import type { ConnectionProfile } from './bindings/ConnectionProfile'

export interface Layout {
  /** Folder order, including folders that have no connections yet. */
  folders: string[]
  /** Connection order (profile ids); position is relative within a folder. */
  order: string[]
}

export const emptyLayout = (): Layout => ({ folders: [], order: [] })

export interface FolderGroup {
  name: string
  items: ConnectionProfile[]
}

export interface Arranged {
  folders: FolderGroup[]
  /** Connections without a folder, shown at the top level. */
  root: ConnectionProfile[]
}

const folderOf = (p: ConnectionProfile) => p.folder?.trim() || null

/** Orders profiles by the layout; ones not in it yet go last, by name. */
function ordered(items: ConnectionProfile[], order: string[]): ConnectionProfile[] {
  const pos = new Map(order.map((id, i) => [id, i]))
  return [...items].sort((a, b) => {
    const pa = pos.get(a.id) ?? Infinity
    const pb = pos.get(b.id) ?? Infinity
    return pa !== pb ? pa - pb : a.name.localeCompare(b.name)
  })
}

export function arrange(profiles: ConnectionProfile[], layout: Layout, matches: (p: ConnectionProfile) => boolean = () => true): Arranged {
  const filtering = profiles.some((p) => !matches(p))
  const used = [...new Set(profiles.map(folderOf).filter((f): f is string => !!f))]
  const names = [...layout.folders.filter((f) => f.trim()), ...used.filter((f) => !layout.folders.includes(f)).sort((a, b) => a.localeCompare(b))]
  const folders = names
    .map((name) => ({ name, items: ordered(profiles.filter((p) => folderOf(p) === name && matches(p)), layout.order) }))
    // While filtering, folders without a match are hidden (empty folders stay visible otherwise).
    .filter((g) => !filtering || g.items.length)
  return { folders, root: ordered(profiles.filter((p) => !folderOf(p) && matches(p)), layout.order) }
}

/**
 * New order after moving `id` into `folder`, before `beforeId` (or at the end
 * of that folder). The order covers every profile, so later arrangements are stable.
 */
export function moveInOrder(profiles: ConnectionProfile[], layout: Layout, id: string, folder: string | null, beforeId: string | null): string[] {
  const all = arrange(profiles, layout)
  const flat = [...all.folders.flatMap((g) => g.items), ...all.root].map((p) => p.id).filter((x) => x !== id)
  let at: number
  if (beforeId && beforeId !== id && flat.includes(beforeId)) {
    at = flat.indexOf(beforeId)
  } else {
    // After the last connection of the target folder, or at the end.
    const members = (folder === null ? all.root : (all.folders.find((g) => g.name === folder)?.items ?? [])).map((p) => p.id).filter((x) => x !== id)
    const last = members.length ? flat.indexOf(members[members.length - 1]!) : -1
    at = last >= 0 ? last + 1 : flat.length
  }
  flat.splice(at, 0, id)
  return flat
}

/** Folder order after moving `name` before `beforeName` (or to the end). */
export function moveFolder(names: string[], name: string, beforeName: string | null): string[] {
  const rest = names.filter((n) => n !== name)
  const at = beforeName && rest.includes(beforeName) ? rest.indexOf(beforeName) : rest.length
  rest.splice(at, 0, name)
  return rest
}

/** Layout after renaming a folder (its connections are renamed separately, on the profiles). */
export function renameFolder(layout: Layout, from: string, to: string): Layout {
  const folders = layout.folders.includes(from) ? layout.folders.map((f) => (f === from ? to : f)) : [...layout.folders, to]
  return { ...layout, folders: [...new Set(folders)] }
}
