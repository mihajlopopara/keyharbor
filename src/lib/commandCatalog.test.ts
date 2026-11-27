import { describe, expect, it } from 'vitest'
import type { CommandCatalog } from './bindings/CommandCatalog'
import type { CommandSpec } from './bindings/CommandSpec'
import { clusterRouting, coverageMarkdown, flatten, lookupLine, searchRank, uiAccess } from './commandCatalog'

function spec(name: string, over: Partial<CommandSpec> = {}): CommandSpec {
  return {
    id: name.toLowerCase().replace(' ', '|'),
    name,
    arity: -2,
    flags: [],
    acl_categories: [],
    first_key: 0,
    last_key: 0,
    key_step: 0,
    key_specs: [],
    tips: [],
    doc: null,
    syntax: null,
    source: 'server',
    status: 'supported',
    classification: { risk: 'read', session: 'shared' },
    subcommands: [],
    ...over,
  }
}

const cat: CommandCatalog = {
  origin: 'server',
  fetched_at_ms: 0,
  server_version: '8.2.1',
  docs_available: true,
  acl_user: 'default',
  permission_note: null,
  warnings: [],
  commands: [
    spec('CONFIG', { subcommands: [spec('CONFIG GET'), spec('CONFIG SET', { status: 'forbidden', classification: { risk: 'admin', session: 'shared' } })] }),
    spec('GET', { first_key: 1, last_key: 1, key_step: 1, doc: { summary: 'Returns the value | of a key.', since: '1.0.0', group: 'string', complexity: 'O(1)', module: null, doc_flags: [], deprecated_since: null, replaced_by: null, history: [], arguments: [] } }),
    spec('HGETDEL', { source: 'local', status: 'unsupported', classification: { risk: 'write', session: 'shared' } }),
    spec('PING'),
    spec('FLUSHALL', { tips: ['request_policy:all_shards'], classification: { risk: 'write', session: 'shared' } }),
    spec('BLPOP', { first_key: 1, classification: { risk: 'write', session: 'blocking' } }),
  ],
}

describe('command catalog helpers', () => {
  it('flattens subcommands after their parent', () => {
    expect(flatten(cat).map((r) => r.spec.name).slice(0, 3)).toEqual(['CONFIG', 'CONFIG GET', 'CONFIG SET'])
    expect(flatten(cat).find((r) => r.spec.name === 'CONFIG SET')!.parent!.name).toBe('CONFIG')
  })

  it('finds the command of a console line, case-insensitively, with subcommands', () => {
    expect(lookupLine(cat, '  get user:1')!.spec.name).toBe('GET')
    expect(lookupLine(cat, 'config set maxmemory 1')!.spec.name).toBe('CONFIG SET')
    expect(lookupLine(cat, 'CONFIG nope')!.spec.name).toBe('CONFIG')
    expect(lookupLine(cat, 'CONFIG')!.spec.name).toBe('CONFIG')
    expect(lookupLine(cat, 'NOSUCH x')).toBeNull()
    expect(lookupLine(cat, '')).toBeNull()
    expect(lookupLine(null, 'GET k')).toBeNull()
  })

  it('ranks search results: exact, prefix, subcommand word, substring, summary; internal last', () => {
    const names = ['_FT.DEBUG SET_MAX_INDEXES', 'BITSET', 'CONFIG SET', 'SETEX', 'SET', 'GET']
    const ranked = names
      .map((n) => ({ n, r: searchRank(spec(n), 'set') }))
      .filter((x) => x.r !== null)
      .sort((a, b) => a.r! - b.r!)
      .map((x) => x.n)
    expect(ranked).toEqual(['SET', 'SETEX', 'CONFIG SET', 'BITSET', '_FT.DEBUG SET_MAX_INDEXES'])
    const get = cat.commands.find((c) => c.name === 'GET')!
    expect(searchRank(get, 'value')).toBe(4)
    expect(searchRank(get, 'zzz')).toBeNull()
  })

  it('describes cluster routing', () => {
    const by = (n: string) => clusterRouting(cat.commands.find((c) => c.name === n)!)
    expect(by('GET')).toBe('By key (slot owner)')
    expect(by('PING')).toBe('Any node')
    expect(by('FLUSHALL')).toBe('Choose: all primaries')
    expect(by('BLPOP')).toBe('Pinned node console')
  })

  it('maps commands to the KeyHarbor screens that use them', () => {
    expect(uiAccess(spec('HSET'))).toEqual(['Hash editor'])
    expect(uiAccess(spec('INFO'))).toEqual(['Topology tab', 'Database selector'])
    expect(uiAccess(spec('OBJECT FREQ'))).toEqual([])
  })

  it('exports a Markdown matrix of runnable commands with escaped cells', () => {
    const md = coverageMarkdown(cat, { title: 'Local', cluster: true })
    expect(md).toContain('| Command | Group | Status | Risk | Session | Cluster routing | KeyHarbor UI | Since |')
    expect(md).toContain('| `GET` | string | Supported | Read | shared | By key (slot owner) | String editor | 1.0.0 |')
    expect(md).toContain('| `CONFIG SET` |  | Forbidden | Admin |')
    expect(md).toContain('| `HGETDEL` | — | Unsupported |')
    // Containers are represented by their subcommands only.
    expect(md).not.toContain('| `CONFIG` |')
    expect(md).toContain("permissions: ACL rules of `default`")
    expect(md).toMatch(/Supported: 5 · Forbidden: 1 · Unsupported: 1/)
  })
})
