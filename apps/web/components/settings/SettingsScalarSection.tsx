'use client'

import { useEffect, useMemo, useRef, useState } from 'react'
import { Loader2 } from 'lucide-react'

import type { SettingsFieldSpec, SettingsState, SettingsUpdateEntry } from '@/lib/api/setup-client'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { setupApi, SetupApiError } from '@/lib/api/setup-client'
import { buildDirtyEntriesByBackend, collectFieldInputErrors } from '@/lib/settings/schema'
import { SettingsCard, SettingsRowStrip } from './SettingsChrome'
import { SettingsScalarField } from './SettingsScalarField'

/** The state after `savedKeys` were written: every other setting stays as it was loaded. */
function withSavedKeys(loaded: SettingsState, saved: SettingsState, savedKeys: string[]): SettingsState {
  const values = { ...loaded.values }
  const sources = { ...loaded.sources }
  for (const key of savedKeys) {
    values[key] = saved.values[key]
    sources[key] = saved.sources[key]
  }
  return { ...loaded, values, sources }
}

/** Which half of a save that covers both files was written. `config` and `env` name the edited settings. */
function describeSplitFailure(error: unknown, config: string, env: string, configSaved: boolean): string {
  // Only a refusal proves that nothing was written. A lost answer or a server
  // failure can follow the write.
  const refused = error instanceof SetupApiError && error.status >= 400 && error.status < 500
  const failed = (file: string, names: string) => refused
    ? `Not saved to ${file}: ${names}.`
    : `Not confirmed for ${file}: ${names}. Reload the page to see whether it was saved.`
  return configSaved
    ? `Saved to config.toml: ${config}. ${failed('.env', env)}`
    : `${failed('config.toml', config)} Not saved to .env: ${env}.`
}

export function SettingsScalarSection({
  title,
  description,
  section,
  state,
  fields,
  onSaved,
}: {
  title: string
  description: string
  section: string
  state: SettingsState
  fields: SettingsFieldSpec[]
  onSaved: (state: SettingsState) => void
}): React.ReactElement {
  const fieldKeys = fields.map((field) => field.key).join('\u0000')
  const initialValues = useMemo(
    () => Object.fromEntries((fieldKeys ? fieldKeys.split('\u0000') : []).map((key) => [key, state.values[key] ?? null])),
    [fieldKeys, state.values],
  )
  const [values, setValues] = useState<Record<string, unknown>>(initialValues)
  const [changedKeys, setChangedKeys] = useState<Set<string>>(new Set())
  const [confirmed, setConfirmed] = useState(false)
  const [saving, setSaving] = useState(false)
  const [errors, setErrors] = useState<Record<string, string>>({})
  const savingRef = useRef(false)
  // What `onSaved` was given when only some of the edits were saved; the others stay in the form.
  const partlySavedRef = useRef<{ state: SettingsState; keys: string[] } | null>(null)

  useEffect(() => {
    const partlySaved = partlySavedRef.current
    if (partlySaved?.state.values === state.values) {
      const { keys } = partlySaved
      setValues((prev) => ({ ...prev, ...Object.fromEntries(keys.map((key) => [key, initialValues[key]])) }))
      setChangedKeys((prev) => new Set([...prev].filter((key) => !keys.includes(key))))
      return
    }
    setValues(initialValues)
    setChangedKeys(new Set())
    setConfirmed(false)
    setErrors({})
  }, [initialValues, state.values])

  async function save(): Promise<void> {
    if (savingRef.current) return
    savingRef.current = true
    setSaving(true)
    setErrors({})
    let split: { config: string; env: string } | undefined
    let partlySaved: { state: SettingsState; keys: string[] } | undefined
    try {
      const inputErrors = collectFieldInputErrors(fields, changedKeys, values)
      if (Object.keys(inputErrors).length > 0) {
        setErrors(inputErrors)
        return
      }
      const { envEntries, configEntries } = buildDirtyEntriesByBackend(fields, changedKeys, values, initialValues, state.sources)
      if (!confirmed) {
        setErrors({ _form: 'Confirm the settings write before saving.' })
        return
      }
      if (envEntries.length > 0 && configEntries.length > 0) {
        const labels = (entries: SettingsUpdateEntry[]) => entries.map((entry) => fields.find((field) => field.key === entry.key)?.label ?? entry.key).join(', ')
        split = { config: labels(configEntries), env: labels(envEntries) }
      }
      let next = state
      // config.toml goes first: a variable written to .env locks the config.toml
      // setting it overrides, and the server would then refuse that one.
      if (configEntries.length > 0) {
        next = (await setupApi.settingsConfigUpdate(section, configEntries, confirmed)).state
        if (split) {
          const keys = configEntries.map((entry) => entry.key)
          partlySaved = { state: withSavedKeys(state, next, keys), keys }
        }
      }
      if (envEntries.length > 0) next = await setupApi.settingsEnvUpdate(section, envEntries, confirmed)
      onSaved(next)
    } catch (err) {
      const message = err instanceof Error ? err.message : 'save failed'
      const param = err instanceof SetupApiError ? err.param : undefined
      const summary = split && describeSplitFailure(err, split.config, split.env, Boolean(partlySaved))
      if (param && fields.some((field) => field.key === param)) {
        setErrors({ [param]: message, ...(summary ? { _form: summary } : {}) })
      } else {
        setErrors({ _form: summary ? `${summary} ${message}` : message })
      }
      if (partlySaved) {
        partlySavedRef.current = partlySaved
        onSaved(partlySaved.state)
      }
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  return (
    <SettingsCard title={title} description={description}>
      {fields.map((field) => (
        <SettingsScalarField
          key={field.key}
          field={field}
          value={values[field.key]}
          state={state}
          error={errors[field.key]}
          onChange={(key, value) => {
            setValues((prev) => ({ ...prev, [key]: value }))
            setChangedKeys((prev) => new Set(prev).add(key))
            setConfirmed(false)
          }}
        />
      ))}
      <SettingsRowStrip style={{ flexWrap: 'wrap', justifyContent: 'flex-end', gap: 10 }}>
        {errors._form ? (
          <p
            role="alert"
            style={{
              flex: '1 1 240px',
              minWidth: 0,
              margin: 0,
              fontSize: 13,
              color: 'var(--aurora-error)',
            }}
          >
            {errors._form}
          </p>
        ) : null}
        {changedKeys.size > 0 ? (
          <label
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 8,
              fontSize: 13,
              color: 'var(--aurora-text-muted)',
            }}
          >
            <Checkbox checked={confirmed} onCheckedChange={(checked) => setConfirmed(checked === true)} />
            Confirm settings write
          </label>
        ) : null}
        <Button type="button" size="sm" variant="outline" disabled={saving || changedKeys.size === 0} onClick={() => { setValues(initialValues); setChangedKeys(new Set()); setConfirmed(false); setErrors({}) }}>
          Reset
        </Button>
        <Button data-visible-label type="button" size="sm" disabled={saving || changedKeys.size === 0 || !confirmed} onClick={() => void save()}>
          {saving ? <Loader2 className="mr-2 h-4 w-4 animate-spin" /> : null}
          Save changes
        </Button>
      </SettingsRowStrip>
    </SettingsCard>
  )
}
