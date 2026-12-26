import type { SettingsFieldSpec, SettingsState } from '@/lib/api/setup-client'
import { editableFields, valueAsInputString } from './schema'

/** Edits of one settings form that were not saved, each with the value it was typed over. */
export type UnsavedEdits = Record<string, { value: unknown; previous: unknown }>

/** An emptied box and a setting without a value are the same: nothing. */
const comparable = (value: unknown): string =>
  JSON.stringify(value === undefined || value === '' || (Array.isArray(value) && value.length === 0) ? null : value)
const same = (left: unknown, right: unknown): boolean => comparable(left) === comparable(right)

/** The edits to keep for the next visit, or `null` when nothing was edited. A typed secret is left out. */
export function collectUnsavedEdits(
  fields: SettingsFieldSpec[],
  changedKeys: Set<string>,
  values: Record<string, unknown>,
  typedOver: Record<string, unknown>,
): UnsavedEdits | null {
  if (changedKeys.size === 0) return null
  return Object.fromEntries(fields
    .filter((field) => changedKeys.has(field.key) && !field.secret)
    .map((field) => [field.key, { value: values[field.key], previous: typedOver[field.key] }]))
}

/** What stays kept once `saved` was saved: only edits to another value. */
export function withoutSavedEdits(kept: UnsavedEdits, saved: UnsavedEdits | null): UnsavedEdits | null {
  const later = Object.entries(kept).filter(([key, edit]) => !saved?.[key] || !same(edit.value, saved[key].value))
  return later.length > 0 ? Object.fromEntries(later) : null
}

/**
 * The kept edits that still apply to what the server holds now. One that the
 * server already has, or that can no longer be edited, is let go. One typed
 * over a value that has changed since carries a warning naming the new value.
 */
export function restoreUnsavedEdits(
  edits: UnsavedEdits | undefined,
  fields: SettingsFieldSpec[],
  state: SettingsState,
): { values: Record<string, unknown>; typedOver: Record<string, unknown>; warnings: Record<string, string> } {
  const values: Record<string, unknown> = {}
  const typedOver: Record<string, unknown> = {}
  const warnings: Record<string, string> = {}
  for (const field of edits ? editableFields(fields) : []) {
    const edit = edits?.[field.key]
    const current = state.values[field.key]
    if (!edit || state.sources[field.key]?.overridden_by_env || same(edit.value, current)) continue
    values[field.key] = edit.value
    typedOver[field.key] = edit.previous
    if (!same(edit.previous, current)) {
      const shown = Array.isArray(current) ? current.join(', ') : valueAsInputString(current)
      warnings[field.key] = `Changed to ${shown || 'no value'} since you edited it. Saving replaces that value.`
    }
  }
  return { values, typedOver, warnings }
}
