'use client'

import type { CSSProperties, ReactNode } from 'react'


/**
 * Settings building blocks in the Orbit prototype's settings vocabulary: a
 * glass card (`.orbit-card`) holding setting rows (`.hs-setting`, the
 * prototype's mk-setting) whose title and muted description sit left of the
 * control, switch, value or button. Row and switch styles live in
 * app/orbit/home-settings.css.
 */

export const SETTINGS_CONTROL_STYLE: CSSProperties = {
  height: 36,
  minHeight: 36,
  padding: '0 12px',
  borderRadius: 10,
  border: '1px solid var(--aurora-border-strong)',
  background: 'var(--aurora-control-surface)',
  fontFamily: 'inherit',
  fontSize: 13,
  color: 'var(--aurora-text-primary)',
}

export const SETTINGS_MULTILINE_CONTROL_STYLE: CSSProperties = {
  ...SETTINGS_CONTROL_STYLE,
  height: undefined,
  minHeight: 72,
  padding: '8px 12px',
}

export function SettingsCard({
  title,
  action,
  description,
  children,
  bodyStyle,
}: {
  title: ReactNode
  action?: ReactNode
  description?: ReactNode
  children: ReactNode
  bodyStyle?: CSSProperties
}) {
  return (
    <section className="orbit-card hs-settings-card">
      <div className="orbit-card-head">
        <h2 className="orbit-card-title">{title}</h2>
        {action ? <div className="hs-card-action">{action}</div> : null}
      </div>
      <div className="hs-card-body" style={bodyStyle}>
        {description ? <p className="hs-card-desc">{description}</p> : null}
        {children}
      </div>
    </section>
  )
}

export function SettingsRow({
  label,
  description,
  meta,
  control,
  layout = 'inline',
  htmlFor,
  id,
  children,
}: {
  label?: ReactNode
  description?: ReactNode
  meta?: ReactNode
  control?: ReactNode
  layout?: 'inline' | 'stacked'
  htmlFor?: string
  id?: string
  children?: ReactNode
}) {
  const labelBlock = (
    <div className="hs-setting-body">
      {label ? (
        htmlFor ? (
          <label htmlFor={htmlFor} className="hs-setting-title">{label}</label>
        ) : (
          <div className="hs-setting-title">{label}</div>
        )
      ) : null}
      {description ? <div className="hs-setting-desc">{description}</div> : null}
      {meta ? <div style={{ marginTop: 6 }}>{meta}</div> : null}
    </div>
  )

  if (layout === 'stacked') {
    return (
      <div id={id} className="hs-setting hs-setting-stacked">
        {labelBlock}
        {control ? <div className="hs-setting-control-stacked">{control}</div> : null}
        {children}
      </div>
    )
  }

  return (
    <div id={id} className="hs-setting">
      {labelBlock}
      {control ? <div className="hs-setting-control">{control}</div> : null}
      {children}
    </div>
  )
}

/** The name of the settings below it, and one line about them. */
export function SettingsGroupHead({ name, description }: { name: string; description?: string | null }) {
  return (
    <div className="hs-setting-group">
      <h3 className="hs-setting-group-title">{name}</h3>
      {description ? <p className="hs-setting-desc" style={{ margin: 0 }}>{description}</p> : null}
    </div>
  )
}

export function SettingsRowStrip({
  children,
  style,
}: {
  children: ReactNode
  style?: CSSProperties
}) {
  return <div className="hs-setting" style={style}>{children}</div>
}

export function SettingsValue({ children }: { children: ReactNode }) {
  return <code className="hs-value">{children}</code>
}

export function SettingsToggle({
  checked,
  onChange,
  disabled,
  readOnly = false,
  id,
  label,
  describedBy,
  invalid,
}: {
  checked: boolean
  onChange?: (checked: boolean) => void
  disabled?: boolean
  readOnly?: boolean
  id?: string
  label: string
  describedBy?: string
  invalid?: boolean
}) {
  return (
    <button
      id={id}
      type="button"
      className="hs-switch"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      aria-describedby={describedBy}
      aria-invalid={invalid || undefined}
      aria-readonly={readOnly || undefined}
      disabled={disabled}
      onClick={readOnly ? undefined : () => onChange?.(!checked)}
    />
  )
}

export function SettingsMetaPill({
  children,
  tone = 'default',
}: {
  children: ReactNode
  tone?: 'default' | 'warn'
}) {
  return <span className={tone === 'warn' ? 'hs-meta-pill hs-meta-pill-warn' : 'hs-meta-pill'}>{children}</span>
}
