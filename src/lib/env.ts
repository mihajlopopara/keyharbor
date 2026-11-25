import type { Environment } from './bindings/Environment'

export const ENVIRONMENTS: { value: Environment; label: string; short: string; color: string }[] = [
  { value: 'development', label: 'Development / local', short: 'DEV', color: 'var(--kh-env-dev)' },
  { value: 'staging', label: 'Staging', short: 'STG', color: 'var(--kh-env-stg)' },
  { value: 'production', label: 'Production', short: 'PROD', color: 'var(--kh-env-prod)' },
]

export function envMeta(e: Environment) {
  return ENVIRONMENTS.find((x) => x.value === e) ?? ENVIRONMENTS[0]!
}
