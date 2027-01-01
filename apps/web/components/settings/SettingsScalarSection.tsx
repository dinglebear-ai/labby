'use client'

import { Fragment, useEffect, useMemo, useRef, useState } from 'react'
import { Loader2 } from 'lucide-react'

import type { SettingsFieldSpec, SettingsSchemaResponse, SettingsState, SettingsUpdateEntry } from '@/lib/api/setup-client'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { setupApi, SetupApiError } from '@/lib/api/setup-client'
import { readKeptDraft, updateKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { buildDirtyEntriesByBackend, collectFieldInputErrors, groupFields, relatedSetting, valueAsInputString } from '@/lib/settings/schema'
import { collectUnsavedEdits, restoreUnsavedEdits, withoutSavedEdits, type UnsavedEdits } from '@/lib/settings/unsaved-edits'
import { SettingsCard, SettingsGroupHead, SettingsRowStrip } from './SettingsChrome'
import { SettingsScalarField } from './SettingsScalarField'

/** The text a control shows for a value; a switch that was never set shows as off. */
const shown = (value: unknown) => (value === false ? '' : valueAsInputString(value))

/** Whether any entry would change what its control showed when the page loaded. */
const hasChange = (entries: SettingsUpdateEntry[]) => entries.some((entry) => shown(entry.value) !== shown(entry.previous))

export function SettingsScalarSection({
  title,
  description,
  section,
  state,
  fields,
  schema,
  onSaved,
}: {
  title: string
  description: string
  section: string
  state: SettingsState
  fields: SettingsFieldSpec[]
  /** Names the groups and the settings that `fields` point to. */
  schema?: SettingsSchemaResponse
  onSaved: (state: SettingsState) => void
}): React.ReactElement {
  const fieldKeys = fields.map((field) => field.key).join('\u0000')
  const initialValues = useMemo(
    () => Object.fromEntries((fieldKeys ? fieldKeys.split('\u0000') : []).map((key) => [key, state.values[key] ?? null])),
    [fieldKeys, state.values],
  )
  const draftKey = `settings:${section}`
  const [restored] = useState(() => restoreUnsavedEdits(readKeptDraft<UnsavedEdits>(draftKey), fields, state))
  const [values, setValues] = useState<Record<string, unknown>>({ ...initialValues, ...restored.values })
  const [changedKeys, setChangedKeys] = useState<Set<string>>(new Set(Object.keys(restored.values)))
  // The values restored edits were typed over, so that a setting changed meanwhile is named again on the next return.
  const [typedOver, setTypedOver] = useState(restored.typedOver)
  const [confirmed, setConfirmed] = useState(false)
  const [saving, setSaving] = useState(false)
  const [errors, setErrors] = useState<Record<string, string>>(restored.warnings)
  const savingRef = useRef(false)
  // Fields edited since the running save was sent: its answer must not replace that text.
  const editedWhileSavingRef = useRef(new Set<string>())
  const loaded = useRef({ initialValues, sources: state.sources })
  const unsavedEdits = useMemo(
    () => collectUnsavedEdits(fields, changedKeys, values, { ...initialValues, ...typedOver }),
    [fields, changedKeys, values, initialValues, typedOver],
  )
  useKeptDraft(draftKey, unsavedEdits)

  useEffect(() => {
    // Only an answer that came after the page opened replaces what it shows: restored edits stay.
    if (loaded.current.initialValues === initialValues && loaded.current.sources === state.sources) return
    loaded.current = { initialValues, sources: state.sources }
    // The save itself can lock a field: a variable in .env overrides its config.toml setting.
    const kept = [...editedWhileSavingRef.current].filter((key) => !state.sources[key]?.overridden_by_env)
    editedWhileSavingRef.current = new Set()
    setValues((prev) => ({ ...initialValues, ...Object.fromEntries(kept.map((key) => [key, prev[key]])) }))
    setTypedOver({})
    setChangedKeys(new Set(kept))
    setConfirmed(false)
    setErrors({})
  }, [initialValues, state.sources])

  // The rows come after the page does, so the browser cannot follow a link to one by itself.
  useEffect(() => {
    const row = window.location.hash.slice(1)
    if (row.startsWith('settings-')) document.getElementById(row)?.scrollIntoView({ block: 'center' })
  }, [])

  async function save(): Promise<void> {
    if (savingRef.current) return
    savingRef.current = true
    setSaving(true)
    setErrors({})
    try {
      const inputErrors = collectFieldInputErrors(fields, changedKeys, values)
      if (Object.keys(inputErrors).length > 0) {
        setErrors(inputErrors)
        return
      }
      let { envEntries, configEntries } = buildDirtyEntriesByBackend(fields, changedKeys, values, initialValues, state.sources)
      if (envEntries.length > 0 && configEntries.length > 0) {
        if (hasChange(envEntries) && hasChange(configEntries)) {
          const names = (entries: SettingsUpdateEntry[]) => entries
            .filter((entry) => hasChange([entry]))
            .map((entry) => fields.find((field) => field.key === entry.key)?.label ?? entry.key)
            .join(', ')
          setErrors({ _form: `Nothing was saved. .env and config.toml are saved one at a time: put the edits for one file back, then save. .env: ${names(envEntries)}. config.toml: ${names(configEntries)}.` })
          return
        }
        // Edits put back to what the page loaded do not hold up the other file.
        if (hasChange(envEntries)) configEntries = []
        else envEntries = []
      }
      if (!confirmed) {
        setErrors({ _form: 'Confirm the settings write before saving.' })
        return
      }
      let next = state
      if (envEntries.length > 0) next = await setupApi.settingsEnvUpdate(section, envEntries, confirmed)
      if (configEntries.length > 0) next = (await setupApi.settingsConfigUpdate(section, configEntries, confirmed)).state
      // The page may have been left since: what was saved is no longer kept, what was typed later is.
      updateKeptDraft<UnsavedEdits>(draftKey, (kept) => withoutSavedEdits(kept, unsavedEdits))
      onSaved(next)
    } catch (err) {
      editedWhileSavingRef.current = new Set()
      const message = err instanceof Error ? err.message : 'save failed'
      const param = err instanceof SetupApiError ? err.param : undefined
      if (param && fields.some((field) => field.key === param)) {
        setErrors({ [param]: message })
      } else {
        setErrors({ _form: message })
      }
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  return (
    <SettingsCard
      title={title}
      description={description}
      action={<span aria-live="polite" className="text-[11px] text-aurora-text-muted">{changedKeys.size > 0 ? 'Unsaved changes' : null}</span>}
    >
      {groupFields(fields, schema?.groups).map((group) => (
        <Fragment key={group.name ?? ''}>
          {group.name ? <SettingsGroupHead name={group.name} description={group.description} /> : null}
          {group.fields.map((field) => (
            <SettingsScalarField
              key={field.key}
              field={field}
              value={values[field.key]}
              state={state}
              error={errors[field.key]}
              related={relatedSetting(field, schema?.fields, section)}
              onChange={(key, value) => {
                if (savingRef.current) editedWhileSavingRef.current.add(key)
                setValues((prev) => ({ ...prev, [key]: value }))
                setChangedKeys((prev) => new Set(prev).add(key))
                setConfirmed(false)
              }}
            />
          ))}
        </Fragment>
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
        <Button type="button" size="sm" variant="outline" disabled={saving || changedKeys.size === 0} onClick={() => { setValues(initialValues); setTypedOver({}); setChangedKeys(new Set()); setConfirmed(false); setErrors({}) }}>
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
