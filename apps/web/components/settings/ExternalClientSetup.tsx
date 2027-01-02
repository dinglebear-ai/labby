'use client'

import { useState } from 'react'
import { Copy } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { SUPPORTED_EXTERNAL_CLIENTS, externalClientCommand, type ExternalClient } from '@/lib/settings/external-clients'
import { SettingsCard, SettingsRow } from './SettingsChrome'

export function ExternalClientSetup({ mcpEndpoint }: { mcpEndpoint?: unknown }): React.ReactElement {
  const [clients, setClients] = useState<ExternalClient[]>([])
  const [copied, setCopied] = useState<string>()
  const localCommand = externalClientCommand(clients, 'saved-cli')
  const oauthCommand = externalClientCommand(clients, 'oauth', mcpEndpoint)

  async function copy(command: string): Promise<void> {
    try { await navigator.clipboard.writeText(command); setCopied('Command copied. Run it on the computer where these apps are installed.') }
    catch { setCopied('Could not copy. Select and copy the displayed command.') }
  }

  return <SettingsCard title="Use Labby in your apps" description="Choose the apps on your computer. This page can’t change their settings for you, so you run one command.">
    <div className="grid gap-3 p-5 sm:grid-cols-2 sm:p-6">
      {SUPPORTED_EXTERNAL_CLIENTS.map(client => <label key={client.value} htmlFor={`client-${client.value}`} className="flex cursor-pointer items-start gap-3 rounded-aurora-2 border border-aurora-border-subtle bg-aurora-panel-low p-4 transition-colors hover:border-aurora-border-default">
        <Checkbox id={`client-${client.value}`} className="mt-0.5" checked={clients.includes(client.value)} onCheckedChange={checked => { setCopied(undefined); setClients(current => checked === true ? [...current, client.value] : current.filter(value => value !== client.value)) }} />
        <span className="space-y-1"><span className="block text-sm font-medium text-aurora-text-primary">{client.label}</span><span className="block text-sm leading-relaxed text-aurora-text-muted">Your other MCP servers stay. Labby tells you when an entry of its own is in the way.</span></span>
      </label>)}
    </div>
    <SettingsRow label="Use your saved Labby connection" description="Run this command in a terminal on your computer as your normal user. Labby checks your saved connection, keeps a copy of each app’s settings and then adds itself. Your key stays safe in Labby." layout="stacked">
      {localCommand ? <><code className="block min-w-0 whitespace-pre-wrap break-all rounded-aurora-1 border border-aurora-border-subtle bg-aurora-panel-low p-3 text-sm leading-relaxed text-aurora-text-primary">{localCommand}</code><Button data-visible-label size="sm" variant="outline" className="h-9 w-fit gap-2" onClick={() => void copy(localCommand)}><Copy aria-hidden="true" className="size-4" />Copy local command</Button></> : <p className="text-sm leading-relaxed text-aurora-text-muted">Choose at least one app to see its command.</p>}
      <p className="text-sm leading-relaxed text-aurora-text-muted">First connect this computer to Labby with the installer or the command line. If Labby keeps its files in a folder you chose, add --state-root and the full path of that folder. This works on macOS and Linux.</p>
    </SettingsRow>
    <SettingsRow label="Connect with a browser sign-in" description="If your Labby has a web address, first run labby auth login on this computer. Then each app signs in by itself, as the same person. Labby’s page and its address for apps have to be on the same site." layout="stacked">
      {oauthCommand ? <><code className="block min-w-0 whitespace-pre-wrap break-all rounded-aurora-1 border border-aurora-border-subtle bg-aurora-panel-low p-3 text-sm leading-relaxed text-aurora-text-primary">{oauthCommand}</code><Button data-visible-label size="sm" variant="outline" className="h-9 w-fit gap-2" onClick={() => void copy(oauthCommand)}><Copy aria-hidden="true" className="size-4" />Copy sign-in command</Button></> : <p className="text-sm leading-relaxed text-aurora-text-muted">Choose an app, and give Labby an https:// address that ends in /mcp, to see the sign-in command. The helper checks that sign-in works before it changes any settings.</p>}
      <p className="text-sm leading-relaxed text-aurora-text-muted">Then sign in: run codex mcp login lab, or type /mcp in Claude Code. The check is good for one hour. Run connect again to renew it. When the hour is over, Labby stops checking, and you stay signed in.</p>
    </SettingsRow>
    <SettingsRow label="Try it in each app" description="Restart each app and use a Labby tool in it. If it says that a sign-in is needed, sign in first. Labby notices when each app has used a tool. This page can’t tell whether an app is connected before that, so check again then." />
    {copied ? <p role="status" className="px-4 pb-3 text-sm text-aurora-text-muted">{copied}</p> : null}
  </SettingsCard>
}
