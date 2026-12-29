'use client'

import { useEffect, useRef, useState } from 'react'

import { setupApi, type SettingsFieldSpec, type SettingsState } from '@/lib/api/setup-client'
import { getSessionAuthority } from '@/lib/auth/session-store'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Textarea } from '@/components/ui/textarea'
import { hasEnvOverrideWarning, invalidFieldInput, isInvalidFieldInput, parseFieldInput, valueAsInputString } from '@/lib/settings/schema'
import {
  SettingsMetaPill,
  SettingsRow,
  SettingsToggle,
  SettingsValue,
  SETTINGS_CONTROL_STYLE,
  SETTINGS_MULTILINE_CONTROL_STYLE,
} from './SettingsChrome'

/**
 * One field as a mock settings row: label + description on the left, control
 * parked on the right. Wide controls (free text, list editors, JSON dumps)
 * fall back to the stacked variant, which keeps the same hairline and padding
 * but drops the control onto its own line.
 */
export function SettingsScalarField({
  field,
  value,
  state,
  error,
  check,
  onChange,
}: {
  field: SettingsFieldSpec
  value: unknown
  state: SettingsState
  error?: string
  check?: { ok: boolean; says: string }
  onChange: (key: string, value: unknown) => void
}): React.ReactElement {
  // A parsed list has no place for a line just started, so the typed text is
  // kept beside the value it parsed to. Any other value (Reset, a reload) wins.
  const [typedList, setTypedList] = useState<{ text: string; value: unknown } | null>(null)
  // A number box keeps text it cannot read ("7e") on screen while reporting an
  // empty value, so an empty value given back later has to be written out.
  const numberRef = useRef<HTMLInputElement>(null)
  useEffect(() => {
    const input = numberRef.current
    if (input?.validity.badInput && !isInvalidFieldInput(value)) input.value = ''
  }, [value])
  const id = `settings-${field.key.replaceAll('.', '-')}`
  const errorId = `${id}-error`
  const descriptionId = `${id}-description`
  const secretConfigured = field.secret && typeof value === 'object' && value !== null && (value as { configured?: unknown }).configured === true
  const inputValue = field.secret ? (typeof value === 'string' ? value : '') : valueAsInputString(value)
  const [custom, setCustom] = useState(false)
  const showCustom = field.custom && (custom || (inputValue !== '' && !field.options.some((option) => option.value === inputValue)))
  const [choices, setChoices] = useState<Awaited<ReturnType<typeof setupApi.suggest>>>()
  const [loading, setLoading] = useState(false)
  const source = state.sources[field.key]
  const envOverride = source?.overridden_by_env
  const isEnvShadowedConfig = field.backend === 'config_toml' && Boolean(envOverride)
  // The server reports an env-backed field as overridden when the process
  // environment (service manager, container) supplies it: `.env` edits would
  // never take effect, and the server refuses them.
  const isProcessEnvOverride = field.backend === 'env' && Boolean(envOverride)
  const disabled = field.write_policy !== 'editable' || isEnvShadowedConfig || isProcessEnvOverride
  const sourceLabel = source?.source === 'env' ? 'service environment'
    : source?.source === 'config_toml' ? 'saved gateway configuration'
    : 'built-in default'
  const applyLabel = field.apply_mode === 'restart' ? 'Restart required'
    : field.apply_mode === 'partial' ? 'Some effects require restart'
    : field.apply_mode === 'immediate' ? 'Applies immediately'
    : 'View only'
  const describedBy = error ? `${descriptionId} ${errorId}` : descriptionId
  const logFilter = ['LABBY_LOG', 'log.filter'].includes(field.key)
  const logLevels = ['off', 'error', 'warn', 'info', 'debug', 'trace']
  const controlProps = {
    id,
    name: field.key,
    disabled,
    'aria-invalid': Boolean(error),
    'aria-describedby': describedBy,
  }

  const pathQuery = field.picks === 'folder' || field.picks === 'file' || field.picks === 'program'
    ? inputValue || undefined : undefined
  useEffect(() => {
    if (!field.suggests || disabled || field.secret) return
    const controller = new AbortController()
    const timer = setTimeout(() => {
      setLoading(true)
      setupApi.suggest(field.key, pathQuery, controller.signal).then(
        result => { if (!controller.signal.aborted) setChoices(result) },
        reason => { if (!controller.signal.aborted) setChoices({ choices: [], more: false, problem: reason.message }) },
      ).finally(() => { if (!controller.signal.aborted) setLoading(false) })
    }, 250)
    return () => { clearTimeout(timer); controller.abort() }
  }, [field.key, field.suggests, field.secret, pathQuery, disabled])

  const list = field.control === 'string_list'
  const items = Array.isArray(value) ? value : []
  const suggestions = field.key === 'auth.viewer_project_id'
    ? getSessionAuthority()?.projects.map(project => ({ value: project.id, label: project.name ?? project.id, detail: project.id })) ?? []
    : choices?.choices?.filter(choice => !(list && items.includes(choice.value))) ?? []
  function choose(next: string | number | null) {
    if (list) {
      setTypedList(null)
      onChange(field.key, parseFieldInput(field, [...items, next].join('\n')))
    } else {
      setCustom(false)
      onChange(field.key, next)
    }
  }

  const picker = !disabled && !field.secret && (
    <div className="flex flex-wrap items-center gap-2">
      {suggestions.length > 0 && (
        <Select value="" onValueChange={index => choose(suggestions[Number(index)].value)}>
          <SelectTrigger aria-label={`Choices for ${field.label}`} style={SETTINGS_CONTROL_STYLE}>
            <SelectValue placeholder={list ? 'Add from suggestions' : 'Choose a suggested value'} />
          </SelectTrigger>
          <SelectContent>
            {suggestions.map((item, index) => <SelectItem key={index} value={String(index)}>
              {item.label}{item.detail && item.detail !== item.label ? ' · ' + item.detail : ''}
            </SelectItem>)}
          </SelectContent>
        </Select>
      )}
      {loading && <span role="status">Looking for choices…</span>}
      {choices?.problem && <span role="status">{choices.problem}</span>}
      {choices?.more && <span>Type more to narrow the list.</span>}
      {list && Array.isArray(field.default) && field.default.filter(item => !items.includes(item)).map(item =>
        <Button key={item} type="button" variant="outline" size="sm" onClick={() => choose(item)}>Add {item}</Button>)}
      {!field.suggests && !suggestions.length && field.example && !field.example.startsWith('[') && ['url', 'text', 'string_list'].includes(field.control) &&
        <Button type="button" variant="outline" size="sm" onClick={() => choose(field.example)}>Use example · {field.example}</Button>}
    </div>
  )

  // Read-only primitives render as the mock's muted `code` value; structured
  // values still need the JSON dump.
  const isPrimitive =
    value === null ||
    value === undefined ||
    typeof value === 'string' ||
    typeof value === 'number' ||
    typeof value === 'boolean'
  const stacked = field.suggests || field.custom || Boolean(field.presets?.length) || field.control === 'url' || field.secret ||
    field.control === 'text' ||
    field.control === 'string_list' ||
    (field.control === 'read_only' && !isPrimitive)

  function renderControl(): React.ReactNode {
    switch (field.control) {
      case 'bool':
        return (
          <SettingsToggle
            id={id}
            label={field.label}
            checked={Boolean(value)}
            disabled={disabled}
            invalid={Boolean(error)}
            describedBy={describedBy}
            onChange={(checked) => onChange(field.key, checked)}
          />
        )
      case 'enum':
        return (
          <div className="flex flex-wrap items-center gap-2">
          <Select value={showCustom ? '__custom' : inputValue} disabled={disabled} onValueChange={(next) => {
            setCustom(next === '__custom')
            if (next !== '__custom') onChange(field.key, next)
          }}>
            <SelectTrigger {...controlProps} style={{ ...SETTINGS_CONTROL_STYLE, minWidth: stacked ? 0 : 150, width: stacked ? '100%' : undefined }}>
              <SelectValue placeholder={field.example ?? 'Select'} />
            </SelectTrigger>
            <SelectContent>
              {field.options.map((option) => (
                <SelectItem key={option.value} value={option.value}>
                  {option.label}
                </SelectItem>
              ))}
              {field.custom ? <SelectItem value="__custom">Something else</SelectItem> : null}
            </SelectContent>
          </Select>
          {showCustom ? <Input aria-label={field.label} disabled={disabled} value={inputValue}
            onChange={(event) => onChange(field.key, parseFieldInput(field, event.target.value))} /> : null}
          </div>
        )
      case 'string_list':
        return (
          <Textarea
            {...controlProps}
            placeholder="Add from the list or enter one value per line"
            value={typedList && typedList.value === value ? typedList.text : inputValue}
            className="w-full font-mono"
            style={SETTINGS_MULTILINE_CONTROL_STYLE}
            onChange={(event) => {
              const text = event.target.value
              const next = parseFieldInput(field, text)
              setTypedList({ text, value: next })
              onChange(field.key, next)
            }}
          />
        )
      case 'read_only':
        return isPrimitive ? (
          <SettingsValue>{inputValue === '' ? '—' : inputValue}</SettingsValue>
        ) : (
          <pre
            className="max-h-64 overflow-auto aurora-scrollbar"
            style={{ ...SETTINGS_MULTILINE_CONTROL_STYLE, fontSize: 11, margin: 0 }}
          >
            {JSON.stringify(value ?? null, null, 2)}
          </pre>
        )
      default:
        return (
          <div className="flex flex-wrap items-center gap-2">
          {field.presets?.map((preset) => (
            <Button key={preset.value} type="button" variant="outline" size="sm" disabled={disabled}
              aria-pressed={value === preset.value} onClick={() => onChange(field.key, preset.value)}>
              {preset.label}
            </Button>
          ))}
          <Input
            {...controlProps}
            ref={field.control === 'number' ? numberRef : undefined}
            type={field.secret ? 'password' : field.control === 'number' ? 'number' : field.control === 'url' ? 'url' : 'text'}
            min={field.control === 'number' ? field.min ?? undefined : undefined}
            max={field.control === 'number' ? field.max ?? undefined : undefined}
            step={field.control === 'number' ? field.step ?? 1 : undefined}
            list={logFilter ? `${id}-levels` : undefined}
            required={field.required}
            value={inputValue}
            autoComplete={field.secret ? 'new-password' : 'off'}
            placeholder={field.secret ? 'Paste the new value' : field.example ?? (field.control === 'number' ? 'Default' : field.label)}
            className={stacked ? 'w-full' : undefined}
            style={
              stacked && field.control !== 'number'
                ? { ...SETTINGS_CONTROL_STYLE, width: '100%' }
                : { ...SETTINGS_CONTROL_STYLE, width: 150 }
            }
            onChange={(event) => onChange(field.key, field.control === 'number' && event.target.validity.badInput
              ? invalidFieldInput('', 'Must be an integer.')
              : parseFieldInput(field, event.target.value))}
          />
          {logFilter ? <datalist id={`${id}-levels`}>{logLevels.map((level) => <option key={level} value={level} />)}</datalist> : null}
          {field.unit && !['port', 'count'].includes(field.unit) ? <SettingsValue>{field.unit}</SettingsValue> : null}
          </div>
        )
    }
  }

  const meta = (
    <div style={{ display: 'flex', flexWrap: 'wrap', gap: 4, alignItems: 'center' }}>
      <SettingsMetaPill>{applyLabel}</SettingsMetaPill>
      <SettingsMetaPill>Current value: {sourceLabel}</SettingsMetaPill>
      {field.write_policy === 'editable' ? <SettingsMetaPill>Saves to {field.backend === 'env' ? '.env' : 'config.toml'}</SettingsMetaPill> : null}
      {field.secret && secretConfigured ? <SettingsMetaPill>configured</SettingsMetaPill> : null}
      {field.write_policy !== 'editable' ? (
        <SettingsMetaPill tone="warn">{field.write_policy === 'dangerous_flow_required' ? 'Requires a dedicated security flow' : 'View only'}</SettingsMetaPill>
      ) : null}
      <details className="text-[10.5px] text-aurora-text-muted">
        <summary className="cursor-pointer">Technical key</summary>
        <code>{field.key}</code>
        {field.env_override ? <span> · Environment override: {field.env_override}</span> : null}
      </details>
    </div>
  )

  const description = (
    <span id={descriptionId}>
      {field.description}
      {field.secret && field.write_policy === 'editable' && <span className="block mt-1">
        {inputValue ? 'New value entered. Reset to discard it.' : 'Leave blank to keep the current value. Paste a replacement only to change it.'}
      </span>}
      {field.where && <span className="block mt-1">{field.where.says}</span>}
      {field.effect && field.effect !== field.description ? <span className="block mt-1">{field.effect}</span> : null}
      {field.operator_only ? <span className="block mt-1">Only the operator can change this.</span> : null}
      {logFilter ? <span style={{ display: 'block', marginTop: 4 }}>Levels: {logLevels.join(', ')}. Set one level for everything, or use component=level entries separated by commas.</span> : null}
      {field.control === 'number' && (field.min !== null || field.max !== null) ? (
        <span style={{ display: 'block', marginTop: 4 }}>
          Valid range: {field.min ?? 'any'} to {field.max ?? 'any'}.
        </span>
      ) : null}
      {field.control === 'enum' ? (
        <span style={{ display: 'block', marginTop: 4 }}>
          Choose from: {field.options.map((option) => option.label).join(', ')}.
        </span>
      ) : null}
      {hasEnvOverrideWarning(field, state) ? (
        <span style={{ display: 'block', marginTop: 4, color: 'var(--aurora-warn)' }}>
          {isProcessEnvOverride
            ? `${envOverride} is set in the server's process environment, which takes precedence over .env. Change it where the server is started; edits here would have no effect.`
            : `${envOverride} currently overrides this config.toml value. Edit the env var or remove the override first.`}
        </span>
      ) : null}
      {check && <span className="block mt-1" role={check.ok ? 'status' : 'alert'}>{check.says}</span>}
      {error ? (
        <span
          id={errorId}
          role="alert"
          style={{ display: 'block', marginTop: 4, color: 'var(--aurora-error)' }}
        >
          {error}
        </span>
      ) : null}
    </span>
  )

  return (
    <SettingsRow
      layout={stacked ? 'stacked' : 'inline'}
      htmlFor={field.control === 'bool' || field.control === 'read_only' ? undefined : id}
      label={field.label}
      description={description}
      meta={meta}
      control={field.control === 'read_only' || field.control === 'bool' ? renderControl() :
        <div className="grid min-w-0 gap-2">{picker}{renderControl()}</div>}
    />
  )
}
