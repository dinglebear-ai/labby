'use client'

import { useEffect, useRef, useState } from 'react'

import type { SettingsFieldSpec, SettingsState } from '@/lib/api/setup-client'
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
  onChange,
}: {
  field: SettingsFieldSpec
  value: unknown
  state: SettingsState
  error?: string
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

  // Read-only primitives render as the mock's muted `code` value; structured
  // values still need the JSON dump.
  const isPrimitive =
    value === null ||
    value === undefined ||
    typeof value === 'string' ||
    typeof value === 'number' ||
    typeof value === 'boolean'
  const stacked = field.custom || Boolean(field.presets?.length) || field.control === 'url' || field.secret ||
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
            placeholder={field.secret && secretConfigured ? 'Configured ••••••••' : field.example ?? undefined}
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
      {field.effect ? <span className="block mt-1">{field.effect}</span> : null}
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
      control={renderControl()}
    />
  )
}
