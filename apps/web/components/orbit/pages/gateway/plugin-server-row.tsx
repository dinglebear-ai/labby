'use client'

import * as React from 'react'
import { Loader2, Server } from 'lucide-react'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import type { PluginServer } from '@/lib/api/skill-sources-client'
import { askKey, serverHost, serverTarget } from '@/lib/plugin-catalog'

const pairs = (map: Record<string, string> = {}) => Object.entries(map).map(([name, value]) => `${name}=${value}`)

/** One MCP server of a plugin: what Labby runs or connects to, what an update would change, what it still needs, and its switch. */
export function PluginServerRow({ server, busy, disabled, onTurnOn, onUpdate, onTurnOff }: {
  server: PluginServer
  busy: boolean
  disabled: boolean
  /** Add it, with `values` for what it asks, or turn the one that is there back on as it was. */
  onTurnOn: (values: Record<string, string>) => void
  /** Have the one that is there run what the plugin holds now. */
  onUpdate: (values: Record<string, string>) => void
  onTurnOff: () => void
}) {
  const id = React.useId()
  const [asking, setAsking] = React.useState<'on' | 'update' | null>(null)
  const [values, setValues] = React.useState<Record<string, string>>({})
  const [allowed, setAllowed] = React.useState<ReadonlySet<string>>(new Set())
  const made = server.upstream
  const on = made?.enabled ?? false
  const outdated = made?.outdated ?? false
  // Turning one back on asks nothing: it runs what was turned on before.
  const asked = { on: made ? [] : server.asks, update: made?.asks ?? [] }
  const fields = asking ? asked[asking].filter((ask) => ask.goes_to !== 'labby_env') : []
  const sent = asking ? asked[asking].filter((ask) => ask.goes_to === 'labby_env') : []
  const host = serverHost(server)
  const offered = serverTarget(server)
  const settings = [...pairs(server.spec?.env), ...pairs(server.spec?.headers)].join(' ')
  const own = Object.values(server.spec?.headers_env ?? {})

  const close = () => {
    setAsking(null)
    setValues({})
    setAllowed(new Set())
  }
  const act = (what: 'on' | 'update', given: Record<string, string>) => {
    close()
    if (what === 'on') onTurnOn(given)
    else onUpdate(given)
  }
  const start = (what: 'on' | 'update') => {
    close()
    if (asked[what].length) setAsking(what)
    else act(what, {})
  }
  const told = 'break-all text-xs text-aurora-text-muted'
  const verb = server.spec?.command ? 'Runs' : 'Connects to'

  return <li className="grid gap-2">
    <div className="flex items-start gap-3">
      <Server className="mt-0.5 size-4 shrink-0 text-aurora-text-muted" aria-hidden="true" />
      <label htmlFor={id} className="grid min-w-0 flex-1 gap-0.5">
        <span className="font-mono text-xs">{server.name}</span>
        {made ? <span className={told}>{on ? 'On:' : 'Turned off:'} <code>{made.target}</code></span> : null}
        {outdated ? <span className={told}>The plugin has changed. {on ? 'The version you turned on keeps running' : 'The switch turns on the version from before'} until you update it.</span> : null}
        {offered && (!made || outdated) ? <span className={told}>{outdated ? `The update ${verb.toLowerCase()}` : verb} <code>{offered}</code></span> : null}
        {settings && (!made || outdated) ? <span className={told}>With <code>{settings}</code></span> : null}
        {own.map((name) => <span key={name} className={told}>Labby sends its own <code>{name}</code> to <code>{host}</code>.</span>)}
        {server.refusal ? <span className={told}>Labby cannot run {made ? 'what the plugin holds now' : 'it'}: {server.refusal}.</span> : null}
      </label>
      {outdated ? <OrbitButton disabled={disabled} onClick={() => start('update')}>Update</OrbitButton> : null}
      {busy ? <Loader2 className="size-4 animate-spin" aria-label="Saving" /> : null}
      <Switch
        id={id}
        aria-label={server.name}
        checked={on || asking === 'on'}
        disabled={disabled || (Boolean(server.refusal) && !made)}
        onCheckedChange={(next) => {
          if (next) start('on')
          else if (on) { close(); onTurnOff() }
          else close()
        }}
      />
    </div>
    {asking ? <form className="ml-7 grid gap-2" onSubmit={(event) => { event.preventDefault(); if (sent.every((ask) => allowed.has(ask.name))) act(asking, values) }}>
      {fields.map((ask) => <label key={askKey(ask)} className="grid gap-1 text-xs">
        <span className="font-mono">{ask.name}</span>
        <Input
          required
          type={ask.goes_to === 'text' ? 'text' : 'password'}
          autoComplete="off"
          value={values[askKey(ask)] ?? ''}
          onChange={(event) => { const { value } = event.currentTarget; setValues((known) => ({ ...known, [askKey(ask)]: value })) }}
        />
      </label>)}
      {sent.map(({ name }) => <label key={name} className="flex items-center gap-2 text-xs">
        <Checkbox
          aria-label={`Send ${name}`}
          checked={allowed.has(name)}
          onCheckedChange={(checked) => setAllowed((known) => new Set(checked === true ? [...known, name] : [...known].filter((one) => one !== name)))}
        />
        <span className="break-all">Send Labby&apos;s <code>{name}</code> to <code>{host}</code></span>
      </label>)}
      <OrbitButton type="submit" disabled={disabled || sent.some((ask) => !allowed.has(ask.name))}>{asking === 'on' ? 'Turn on' : 'Update'}</OrbitButton>
    </form> : null}
  </li>
}
