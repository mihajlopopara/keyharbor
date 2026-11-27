import { describe, expect, it } from 'vitest'
import type { ConnectionProfile } from './bindings/ConnectionProfile'
import { newProfile } from './ipc'
import { arrange, moveFolder, moveInOrder, renameFolder, type Layout } from './connectionLayout'

const p = (id: string, name: string, folder: string | null = null): ConnectionProfile => ({ ...newProfile(), id, name, folder })
const names = (xs: ConnectionProfile[]) => xs.map((x) => x.name)

const profiles = [p('1', 'Local'), p('2', 'Cache EU', 'Shop'), p('3', 'Queue EU', 'Shop'), p('4', 'Analytics', 'Data'), p('5', 'Bastion')]

describe('connection layout', () => {
  it('folders in layout order (empty kept), unknown folders after by name, root at top level', () => {
    const a = arrange(profiles, { folders: ['Shop', 'Empty'], order: [] })
    expect(a.folders.map((g) => g.name)).toEqual(['Shop', 'Empty', 'Data'])
    expect(a.folders[1]!.items).toEqual([])
    expect(names(a.root)).toEqual(['Bastion', 'Local'])
  })

  it('orders connections by the stored order, new ones last by name', () => {
    const a = arrange(profiles, { folders: [], order: ['3', '2', '1'] })
    expect(names(a.folders.find((g) => g.name === 'Shop')!.items)).toEqual(['Queue EU', 'Cache EU'])
    expect(names(a.root)).toEqual(['Local', 'Bastion'])
  })

  it('filtering hides folders without matches', () => {
    const a = arrange(profiles, { folders: ['Empty'], order: [] }, (x) => x.name.includes('EU'))
    expect(a.folders.map((g) => g.name)).toEqual(['Shop'])
    expect(a.root).toEqual([])
  })

  it('moves a connection before another, to the end of a folder, or to the top level', () => {
    const layout: Layout = { folders: ['Shop', 'Data'], order: [] }
    // Reorder inside a folder.
    let order = moveInOrder(profiles, layout, '3', 'Shop', '2')
    expect(names(arrange(profiles, { ...layout, order }).folders[0]!.items)).toEqual(['Queue EU', 'Cache EU'])
    // Into another folder (the profile's folder changes too, as the UI does).
    const moved = profiles.map((x) => (x.id === '5' ? { ...x, folder: 'Data' } : x))
    order = moveInOrder(moved, { ...layout, order }, '5', 'Data', null)
    expect(names(arrange(moved, { ...layout, order }).folders[1]!.items)).toEqual(['Analytics', 'Bastion'])
    // Out of a folder, before a top-level connection.
    const out = moved.map((x) => (x.id === '2' ? { ...x, folder: null } : x))
    order = moveInOrder(out, { ...layout, order }, '2', null, '1')
    expect(names(arrange(out, { ...layout, order }).root)).toEqual(['Cache EU', 'Local'])
  })

  it('reorders and renames folders', () => {
    expect(moveFolder(['A', 'B', 'C'], 'C', 'A')).toEqual(['C', 'A', 'B'])
    expect(moveFolder(['A', 'B', 'C'], 'A', null)).toEqual(['B', 'C', 'A'])
    expect(renameFolder({ folders: ['A', 'B'], order: [] }, 'A', 'Z').folders).toEqual(['Z', 'B'])
    expect(renameFolder({ folders: ['B'], order: [] }, 'A', 'B').folders).toEqual(['B'])
  })
})
