// What an agent lets a chat choose (account, model, effort, mode and any other
// option of its own), read from the config schema the agent host sends. Nothing
// here names a model or an effort: the choices are the agent's.
import type { SessionConfigPropertySchema, SessionConfigSchema } from '@microsoft/agent-host-protocol'

export type PhoenixSettingValue = string | boolean

export interface PhoenixSetting {
  id: string
  title: string
  description?: string
  choices: Array<{ value: PhoenixSettingValue; label: string }>
  /** What the session has now, or what a new one starts with when that is known. */
  value?: PhoenixSettingValue
}

export interface PhoenixSettings {
  settings: PhoenixSetting[]
  /** Why the last change, or a value picked for a new chat, did not take. */
  error?: string
}

const ACCOUNT = 'account'

function choicesOf(property: SessionConfigPropertySchema): PhoenixSetting['choices'] {
  if (property.type === 'boolean') return [{ value: true, label: 'On' }, { value: false, label: 'Off' }]
  if (property.type !== 'string') return []
  return (property.enum ?? []).flatMap((value, index) => typeof value === 'string'
    ? [{ value, label: property.enumLabels?.[index] || value }]
    : [])
}

// The host sends properties in no fixed order.
function rank(id: string): number {
  if (id === ACCOUNT) return 0
  if (id === 'model') return 1
  if (/effort|reasoning|thinking|thought/i.test(id)) return 2
  return id === 'mode' ? 3 : 4
}

/** The settings of `schema` a person can pick from, the usual ones first. */
export function agentSettings(schema: SessionConfigSchema | undefined, values: Record<string, unknown> = {}): PhoenixSetting[] {
  return Object.entries(schema?.properties ?? {})
    .map(([id, property]): PhoenixSetting => {
      const value = values[id]
      return {
        id,
        title: property.title || id,
        ...(property.description ? { description: property.description } : {}),
        choices: choicesOf(property),
        ...(typeof value === 'string' || typeof value === 'boolean' ? { value } : {}),
      }
    })
    .filter((setting) => setting.choices.length > 0)
    .sort((left, right) => rank(left.id) - rank(right.id) || left.title.localeCompare(right.title))
}

/** The settings of a running session that can still change. */
export function changeableSettings(schema: SessionConfigSchema, values: Record<string, unknown>): PhoenixSetting[] {
  const properties = Object.fromEntries(Object.entries(schema.properties).filter(([, property]) => property.sessionMutable === true && property.readOnly !== true))
  return agentSettings({ ...schema, properties }, values)
}

/** `settings` with the picks that are still offered in place of their values. */
export function withPicks(settings: PhoenixSetting[], picks: Record<string, PhoenixSettingValue>): PhoenixSetting[] {
  return settings.map((setting) => {
    const pick = picks[setting.id]
    return pick !== undefined && setting.choices.some((choice) => choice.value === pick) ? { ...setting, value: pick } : setting
  })
}

/** The picks a new session is asked for: those its agent still offers. */
export function offeredPicks(settings: PhoenixSetting[] | undefined, picks: Record<string, PhoenixSettingValue>): Record<string, PhoenixSettingValue> {
  if (!settings) return picks
  return Object.fromEntries(Object.entries(picks).filter(([id, pick]) => settings.some((setting) => setting.id === id && setting.choices.some((choice) => choice.value === pick))))
}

export function reasonText(reason: unknown): string {
  if (typeof reason === 'string') return reason
  const message = (reason as { message?: unknown } | null | undefined)?.message
  return typeof message === 'string' ? message : 'the agent gave no reason'
}
