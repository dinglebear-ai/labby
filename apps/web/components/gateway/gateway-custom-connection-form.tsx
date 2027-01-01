'use client'

import { useEffect, useState, type ReactNode } from 'react'

import { Braces, CheckCircle2, ChevronRight, Globe2, Loader2, Settings2, TerminalSquare } from 'lucide-react'

import { Input } from '@/components/ui/input'
import { RadioGroup, RadioGroupItem } from '@/components/ui/radio-group'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import type { GatewayRegistrationAdapter, TransportType } from '@/lib/types/gateway'
import { cn } from '@/lib/utils'
import { gatewayAction } from '@/lib/api/gateway-client'
import { selectedSshStdioHost, sshStdioCommand } from '@/lib/ssh-stdio-command'

const inputClassName =
  'border-aurora-border-strong bg-aurora-page-bg/80 shadow-[var(--aurora-highlight-medium)] placeholder:text-aurora-text-muted hover:border-aurora-accent-primary/35 focus-visible:bg-aurora-control-surface'

type ConnectionKind = 'http' | 'stdio' | GatewayRegistrationAdapter['kind']

const connectionOptions: Record<ConnectionKind, { label: string; description: string; icon: typeof Globe2 }> = {
  http: { label: 'HTTP', description: 'The web address of an MCP server.', icon: Globe2 },
  stdio: { label: 'stdio', description: 'A program on this machine.', icon: TerminalSquare },
  cli: { label: 'CLI', description: 'Use chosen commands as tools.', icon: TerminalSquare },
  openapi: { label: 'OpenAPI', description: 'Use chosen operations of a web API as tools.', icon: Braces },
}

interface GatewayCustomConnectionFormProps {
  adapterKind: GatewayRegistrationAdapter['kind'] | null
  onConnectionChange: (kind: ConnectionKind) => void
  adapterFields?: ReactNode
  allowAdapters: boolean
  saving: boolean
  transport: TransportType
  name: string
  lockedByRoute?: string
  onNameChange: (name: string) => void
  displayName: string
  onDisplayNameChange: (displayName: string) => void
  url: string
  onUrlChange: (url: string) => void
  command: string
  onCommandChange: (command: string) => void
  envText: string
  onEnvTextChange: (text: string) => void
  envCount: number
  errors: Record<string, string>
  isProbing: boolean
  oauthDiscovered: boolean
}

export function GatewayCustomConnectionForm(props: GatewayCustomConnectionFormProps) {
  const {
    transport, adapterKind, onConnectionChange, adapterFields, allowAdapters, saving, name, onNameChange, displayName, onDisplayNameChange, url, onUrlChange,
    command, onCommandChange, envText, onEnvTextChange, envCount, errors,
    isProbing, oauthDiscovered,
  } = props
  const connection = adapterKind ?? (transport === 'stdio' ? 'stdio' : 'http')
  const CurrentIcon = connectionOptions[connection].icon
  const options: ConnectionKind[] = allowAdapters ? ['http', 'stdio', 'cli', 'openapi'] : ['http', 'stdio']
  const [sshHosts, setSshHosts] = useState<string[]>([])
  const [sshHost, setSshHost] = useState('local')
  const [manualCommand, setManualCommand] = useState('')
  const [remoteCommand, setRemoteCommand] = useState('')
  const [sshHostsError, setSshHostsError] = useState<string | null>(null)

  useEffect(() => {
    if (connection !== 'stdio') return
    const controller = new AbortController()
    gatewayAction<string[]>('gateway.ssh_hosts.list', {}, controller.signal)
      .then((hosts) => {
        setSshHosts(hosts)
        setSshHostsError(null)
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return
        setSshHostsError(error instanceof Error ? error.message : 'Machines could not be loaded')
      })
    return () => controller.abort()
  }, [connection])

  useEffect(() => {
    if (sshHost !== 'local') return
    const selected = selectedSshStdioHost(command)
    if (!selected || !sshHosts.includes(selected.host)) return
    setSshHost(selected.host)
    setRemoteCommand(selected.remoteCommand)
  }, [command, sshHost, sshHosts])

  function selectSshHost(host: string) {
    if (sshHost === 'local' && host !== 'local') setManualCommand(command)
    setSshHost(host)
    if (host === 'local') {
      onCommandChange(manualCommand)
    } else {
      onCommandChange(sshStdioCommand(host, remoteCommand))
    }
  }

  function updateRemoteCommand(value: string) {
    setRemoteCommand(value)
    onCommandChange(sshStdioCommand(sshHost, value))
  }

  return (
    <div className="order-1 rounded-aurora-2 border border-aurora-border-strong bg-aurora-control-surface/70 p-4 shadow-[var(--aurora-highlight-medium)]">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="space-y-1">
          <p className="flex items-center gap-2 text-[13px] font-semibold text-aurora-text-primary">
            <CurrentIcon className="size-4 text-aurora-accent-primary" />
            Connection
          </p>
          <p className="text-[12px] leading-5 text-aurora-text-muted">
            {connectionOptions[connection].description}
          </p>
        </div>
        <RadioGroup
          aria-label="Connection type"
          value={connection}
          onValueChange={(value) => onConnectionChange(value as ConnectionKind)}
          disabled={saving}
          className={cn('grid grid-cols-2 overflow-hidden rounded-aurora-1 border border-aurora-border-default bg-aurora-panel-medium p-1', allowAdapters && 'sm:grid-cols-4')}
        >
          {options.map((value) => {
            const Icon = connectionOptions[value].icon
            return (
            <label
              key={value}
              className={cn(
                'flex h-8 cursor-pointer items-center justify-center gap-1.5 rounded-aurora-1 px-2 text-[12px] font-semibold transition-[background-color,color,box-shadow] focus-within:ring-2 focus-within:ring-aurora-accent-primary/34',
                connection === value
                  ? 'bg-aurora-accent-primary/12 text-aurora-text-primary shadow-aurora-active-glow'
                  : 'text-aurora-text-muted hover:text-aurora-text-primary',
              )}
              htmlFor={`transport-${value}`}
            >
              <RadioGroupItem value={value} id={`transport-${value}`} className="sr-only" />
              <Icon className="size-3.5" aria-hidden="true" />
              {connectionOptions[value].label}
            </label>
            )
          })}
        </RadioGroup>
      </div>

      <div className="mt-4 grid gap-4">
        <Field>
          <FieldLabel htmlFor="display_name">Display name</FieldLabel>
          <Input id="display_name" value={displayName} onChange={(event) => onDisplayNameChange(event.target.value)} placeholder="My Gateway" maxLength={80} className={cn(inputClassName, errors.display_name && 'border-destructive')} />
          {errors.display_name ? <p className="text-sm text-destructive">{errors.display_name}</p> : <FieldDescription>Any name you like. Only Labby shows it.</FieldDescription>}
        </Field>

        <Field>
          <FieldLabel htmlFor="name">ID</FieldLabel>
          <Input id="name" readOnly={Boolean(props.lockedByRoute)} value={name} onChange={(event) => onNameChange(event.target.value)} placeholder="my-gateway" className={cn(inputClassName, errors.name && 'border-destructive')} />
          {errors.name ? <p className="text-sm text-destructive">{errors.name}</p> : <FieldDescription>
            {props.lockedByRoute
              ? `Protected address ${props.lockedByRoute} uses this ID. Change Display name to rename the server in Labby. To change the ID, change the address and restart Labby first.`
              : 'A short name that stays the same, used in tool names and routes. Small letters, numbers and hyphens.'}
          </FieldDescription>}
        </Field>

        {adapterKind ? adapterFields : <>
        {transport === 'http' ? (
          <Field>
            <FieldLabel htmlFor="url">URL</FieldLabel>
            <div className="relative">
              <Input id="url" value={url} onChange={(event) => onUrlChange(event.target.value)} placeholder="https://example.com/mcp" className={cn(inputClassName, 'pr-8', errors.url && 'border-destructive')} />
              {isProbing && <Loader2 className="pointer-events-none absolute right-2.5 top-1/2 size-4 -translate-y-1/2 animate-spin text-aurora-text-muted" />}
              {!isProbing && oauthDiscovered && <CheckCircle2 className="pointer-events-none absolute right-2.5 top-1/2 size-4 -translate-y-1/2 text-aurora-success" />}
            </div>
            {errors.url ? <p className="text-sm text-destructive">{errors.url}</p> : <FieldDescription>Labby checks this address and finds out by itself whether you need to sign in.</FieldDescription>}
          </Field>
        ) : (
          <div className="space-y-4">
            <Field>
              <FieldLabel htmlFor="stdio-host">Run on</FieldLabel>
              <select
                id="stdio-host"
                value={sshHost}
                onChange={(event) => selectSshHost(event.target.value)}
                className={cn('h-9 w-full rounded-aurora-1 border px-3 text-sm text-aurora-text-primary', inputClassName)}
              >
                <option value="local">Your own command, on the machine that runs Labby</option>
                {sshHosts.map((host) => <option key={host} value={host}>{host} (SSH)</option>)}
              </select>
              {sshHostsError ? <p className="text-sm text-destructive">{sshHostsError}</p> : <FieldDescription>These come from the SSH settings of the account that runs Labby.</FieldDescription>}
            </Field>
            {sshHost !== 'local' && (
              <Field>
                <FieldLabel htmlFor="remote-command">Command on {sshHost}</FieldLabel>
                <Input
                  id="remote-command"
                  value={remoteCommand}
                  onChange={(event) => updateRemoteCommand(event.target.value)}
                  placeholder="/usr/local/bin/remote-mcp mcp"
                  className={inputClassName}
                />
                <FieldDescription>The command has to start an MCP server on that device.</FieldDescription>
              </Field>
            )}
            <Field>
              <FieldLabel htmlFor="command">Command line</FieldLabel>
              <Input id="command" value={command} readOnly={sshHost !== 'local'} onChange={(event) => onCommandChange(event.target.value)} placeholder="npx -y @modelcontextprotocol/server-filesystem /path" className={cn(inputClassName, errors.command && 'border-destructive')} />
              {errors.command ? <p className="text-sm text-destructive">{errors.command}</p> : <FieldDescription>{sshHost === 'local' ? 'Enter the whole command. Put quotes around parts that have a space in them.' : 'Labby made this SSH command. Choose Custom command to change it.'}</FieldDescription>}
            </Field>
          </div>
        )}

        <details className="group rounded-aurora-1 border border-aurora-border-default bg-aurora-panel-medium/50 p-3">
          <summary className="flex cursor-pointer select-none list-none items-center justify-between gap-3 text-sm font-semibold text-aurora-text-primary [&::-webkit-details-marker]:hidden">
            <span className="flex min-w-0 items-center gap-2"><ChevronRight className="size-4 shrink-0 transition-transform group-open:rotate-90" /><Settings2 className="size-4 shrink-0 text-aurora-accent-primary" />Environment</span>
            <span className="text-[12px] font-medium text-aurora-text-muted">{envCount ? `${envCount} variables` : 'Optional'}</span>
          </summary>
          <div className="mt-3 space-y-2">
            <textarea aria-label="Environment variables" className={cn('min-h-[112px] w-full resize-none rounded-aurora-1 px-3 py-2 font-mono text-xs text-aurora-text-primary outline-none focus:border-aurora-accent-primary focus:ring-2 focus:ring-aurora-accent-primary/34', inputClassName)} placeholder={'GOOGLE_APPLICATION_CREDENTIALS=/path/to/creds.json\nMCP_LOG_LEVEL=info'} value={envText} onChange={(event) => onEnvTextChange(event.target.value)} />
            <p className="text-[12px] leading-5 text-aurora-text-muted">
              {sshHost === 'local'
                ? <>One <code>KEY=VALUE</code> per line. Saved with this server.</>
                : "These are for the SSH connection. Set the server's own variables on the device itself."}
            </p>
          </div>
        </details>
        </>}
      </div>
    </div>
  )
}
