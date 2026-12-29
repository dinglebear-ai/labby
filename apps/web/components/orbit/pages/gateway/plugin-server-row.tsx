'use client'

import * as React from 'react'
import { Loader2, Server } from 'lucide-react'

import { OrbitBadge, OrbitButton } from '@/components/orbit/orbit-page'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import type { PluginServer } from '@/lib/api/skill-sources-client'
import { serverTarget } from '@/lib/plugin-catalog'

/** One MCP server of a plugin: what Labby would run or connect to, what it still needs, and its switch. */
export function PluginServerRow({ server, isNew, busy, disabled, onTurnOn, onTurnOff }: {
  server: PluginServer
  isNew: boolean
  busy: boolean
  disabled: boolean
  /** Add it, or bring the one that is there up to date, with `values` for what it asks. */
  onTurnOn: (values: Record<string, string>) => void
  onTurnOff: () => void
}) {
  const id = React.useId()
  const [asking, setAsking] = React.useState(false)
  const [values, setValues] = React.useState<Record<string, string>>({})
  const made = server.upstream
  const on = made?.enabled ?? false
  const fields = server.asks.filter((ask) => made ? on && made.outdated && ask.goes_to === 'text' : ask.goes_to !== 'labby_env')
  const outside = server.asks.filter((ask) => ask.goes_to === 'labby_env').map((ask) => ask.name)
  const target = serverTarget(server)
  const env = Object.entries(server.spec?.env ?? {}).map(([name, value]) => `${name}=${value}`).join(' ')

  const start = () => {
    setAsking(false)
    onTurnOn(values)
    setValues({})
  }

  return <li className="grid gap-2">
    <div className="flex items-start gap-3">
      <Server className="mt-0.5 size-4 shrink-0 text-aurora-text-muted" aria-hidden="true" />
      <label htmlFor={id} className="grid min-w-0 flex-1 gap-0.5">
        <span className="font-mono text-xs">{server.name} {isNew && <OrbitBadge tone="accent">New</OrbitBadge>}</span>
        {target ? <span className="break-all text-xs text-aurora-text-muted">{server.spec?.command ? 'Runs' : 'Connects to'} <code>{target}</code></span> : null}
        {env ? <span className="break-all text-xs text-aurora-text-muted">With <code>{env}</code></span> : null}
        {outside.length ? <span className="text-xs text-aurora-text-muted">Labby itself needs {outside.join(', ')} in its environment.</span> : null}
        {server.refusal ? <span className="text-xs text-aurora-text-muted">Labby cannot run it: {server.refusal}.</span> : null}
        {on && made?.outdated ? <span className="text-xs text-aurora-text-muted">The plugin has changed. The version you turned on keeps running.</span> : null}
      </label>
      {on && made?.outdated && !asking ? <OrbitButton disabled={disabled} onClick={() => fields.length ? setAsking(true) : start()}>Update</OrbitButton> : null}
      {busy ? <Loader2 className="size-4 animate-spin" aria-label="Saving" /> : null}
      <Switch
        id={id}
        aria-label={server.name}
        checked={on || asking}
        disabled={disabled || Boolean(server.refusal)}
        onCheckedChange={(next) => {
          if (!next) {
            setAsking(false)
            if (on) onTurnOff()
          } else if (fields.length) setAsking(true)
          else start()
        }}
      />
    </div>
    {asking ? <form className="ml-7 grid gap-2" onSubmit={(event) => { event.preventDefault(); start() }}>
      {fields.map(({ name, goes_to }) => <label key={name} className="grid gap-1 text-xs">
        <span className="font-mono">{name}</span>
        <Input
          required
          type={goes_to === 'text' ? 'text' : 'password'}
          autoComplete="off"
          value={values[name] ?? ''}
          onChange={(event) => { const { value } = event.currentTarget; setValues((known) => ({ ...known, [name]: value })) }}
        />
      </label>)}
      <OrbitButton type="submit" disabled={disabled}>{on ? 'Update' : 'Turn on'}</OrbitButton>
    </form> : null}
  </li>
}
