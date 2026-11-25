import { describe, expect, it } from 'vitest'
import { uppercaseCommands } from './redisCommands'

describe('uppercaseCommands', () => {
  it('uppercases the command, never keys or values', () => {
    expect(uppercaseCommands('get user:Alice')).toBe('GET user:Alice')
    expect(uppercaseCommands('set myKey "Hello World"')).toBe('SET myKey "Hello World"')
    expect(uppercaseCommands('keys user:*')).toBe('KEYS user:*')
  })
  it('uppercases subcommands of container commands only', () => {
    expect(uppercaseCommands('config get maxmemory')).toBe('CONFIG GET maxmemory')
    expect(uppercaseCommands('client list')).toBe('CLIENT LIST')
    expect(uppercaseCommands('hget get field')).toBe('HGET get field')
  })
  it('handles multiple lines, indentation and partial input', () => {
    expect(uppercaseCommands('  scan 0 match a*\nhgetall h')).toBe('  SCAN 0 match a*\nHGETALL h')
    expect(uppercaseCommands('ge')).toBe('GE')
    expect(uppercaseCommands('"quoted" x')).toBe('"quoted" x')
    expect(uppercaseCommands('')).toBe('')
  })
  it('keeps module command names with dots', () => {
    expect(uppercaseCommands('json.get doc $')).toBe('JSON.GET doc $')
  })
})
