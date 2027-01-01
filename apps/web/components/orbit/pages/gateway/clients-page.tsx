'use client'

import * as React from 'react'
import { Bot, Copy } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCard, OrbitPageHead } from '@/components/orbit/orbit-page'
import { setupApi } from '@/lib/api/setup-client'
import { formatUiRelativeTime } from '@/lib/format-ui-time'
import { useConnectedClients } from '@/lib/hooks/use-connected-clients'
import { SUPPORTED_EXTERNAL_CLIENTS, externalClientCommand, type ExternalClient } from '@/lib/settings/external-clients'
import type { ConnectedClient } from '@/lib/types/gateway'
import { getErrorMessage } from '@/lib/utils'

/** Which supported setup target a connected client's self-reported name belongs to, if any. */
export function setupTargetFor(client: ConnectedClient): ExternalClient | undefined {
  const name = (client.client_name ?? '').toLowerCase()
  if (name.includes('codex')) return 'codex'
  if (name.includes('claude-code') || name.includes('claude code')) return 'claude-code'
  return undefined
}

function sessionLabel(count: number) {
  return count === 0 ? 'Not connected' : `${count} session${count === 1 ? '' : 's'}`
}

function lastSeen(clients: ConnectedClient[]): string | undefined {
  const latest = clients.map((client) => Date.parse(client.last_seen_at ?? client.connected_at)).filter(Number.isFinite).sort((a, b) => b - a)[0]
  return latest === undefined ? undefined : `seen ${formatUiRelativeTime(latest)}`
}

async function copy(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text)
    toast.success(`Copied ${label} setup command. Run it on the computer where ${label} is installed.`)
  } catch {
    toast.error('Could not copy. Select and copy the displayed command.')
  }
}

/**
 * The prototype's Clients page: one tile per client you can connect, with the
 * real `labby setup clients connect` command, plus a tile for every other MCP
 * client currently connected (from `gateway.clients.list`).
 */
export function ClientsPage() {
  const clients = useConnectedClients()
  const [mcpEndpoint, setMcpEndpoint] = React.useState<unknown>()

  React.useEffect(() => {
    const controller = new AbortController()
    // The public MCP address only adds the OAuth variant of each command; the
    // saved-connection command is shown either way.
    setupApi.settingsState('surfaces', controller.signal)
      .then((state) => { if (!controller.signal.aborted) setMcpEndpoint(state.values['public_urls.mcp_gateway']) })
      .catch(() => undefined)
    return () => controller.abort()
  }, [])

  const connected = clients.data ?? []
  const unread = Boolean(clients.error)
  const stale = unread && clients.data !== undefined
  const statusLabel = (count: number) => stale ? `${count} session${count === 1 ? '' : 's'} at last read` : unread ? 'Connection unknown' : sessionLabel(count)
  const bySetupTarget = new Map<ExternalClient, ConnectedClient[]>()
  const others = new Map<string, ConnectedClient[]>()
  for (const client of connected) {
    const target = setupTargetFor(client)
    if (target) bySetupTarget.set(target, [...(bySetupTarget.get(target) ?? []), client])
    else {
      const name = client.client_name?.trim() || client.authorized_client_id || 'App without a name'
      others.set(name, [...(others.get(name) ?? []), client])
    }
  }

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Apps' }]} />
      <div className="orbit-page" data-orbit-gateway data-clients-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Apps"
          sub="Connect any MCP app to this Labby. Each gets the same tools, or only those in its Loadout."
          badge={stale ? { tone: 'warn', label: `${connected.length} last read` } : unread ? { tone: 'warn', label: 'Number of apps not known' } : connected.length ? { tone: 'accent', label: `${connected.length} live`, pulse: true } : undefined}
        />
        {clients.error ? <OrbitBanner title="The connected apps could not be loaded." action={<OrbitButton disabled={clients.isValidating} onClick={() => void clients.mutate().catch(() => {})}>{clients.isValidating ? "Retrying…" : "Retry"}</OrbitButton>}>{getErrorMessage(clients.error, 'gateway.clients.list failed')} {stale ? 'These are the apps Labby last saw. The numbers may have changed. ' : null}Setup commands below still work.</OrbitBanner> : null}

        <div className="gw-tiles">
          {SUPPORTED_EXTERNAL_CLIENTS.map((client) => {
            const sessions = bySetupTarget.get(client.value) ?? []
            const local = externalClientCommand([client.value], 'saved-cli') ?? ''
            const oauth = externalClientCommand([client.value], 'oauth', mcpEndpoint)
            const snippet = oauth ? `${local}\n\n# or through public OAuth\n${oauth}` : local
            return (
              <article key={client.value} className="gw-tile" aria-label={client.label}>
                <span className="gw-tile-top">
                  <span className="orbit-icon-box gw-icon-lg orbit-tone-pink" aria-hidden="true"><Bot /></span>
                  <OrbitBadge tone={unread ? 'warn' : sessions.length ? 'accent' : 'neutral'}>{stale ? 'Last read' : unread ? 'Unknown' : sessions.length ? 'Live' : 'Ready'}</OrbitBadge>
                </span>
                <h2 className="gw-tile-title">{client.label}</h2>
                <pre className="gw-snippet">{snippet}</pre>
                <span className="gw-tile-foot">
                  <span>{statusLabel(sessions.length)}</span>
                  <OrbitButton tone="ghost" className="gw-copy" icon={<Copy />} aria-label={`Copy ${client.label} setup command`} onClick={() => void copy(snippet, client.label)}>Copy</OrbitButton>
                </span>
              </article>
            )
          })}
          {[...others.entries()].map(([name, sessions]) => {
            const first = sessions[0]
            const details = [
              first.client_version ? `version   ${first.client_version}` : null,
              `connected by ${first.transport}`,
              first.network_origin ? `origin    ${first.network_origin}` : null,
              first.user_agent ? `agent     ${first.user_agent}` : null,
            ].filter(Boolean).join('\n')
            return (
              <article key={name} className="gw-tile" aria-label={name}>
                <span className="gw-tile-top">
                  <span className="orbit-icon-box gw-icon-lg orbit-tone-pink" aria-hidden="true"><Bot /></span>
                  <OrbitBadge tone={stale ? 'warn' : 'accent'}>{stale ? 'Last read' : 'Live'}</OrbitBadge>
                </span>
                <h2 className="gw-tile-title">{name}</h2>
                <pre className="gw-snippet">{details}</pre>
                <span className="gw-tile-foot">
                  <span>{statusLabel(sessions.length)}</span>
                  <span>{lastSeen(sessions) ?? ''}</span>
                </span>
              </article>
            )
          })}
        </div>
        {clients.isLoading ? <OrbitCard><p className="orbit-empty">Loading connected apps…</p></OrbitCard> : null}
        <p className="gw-meta">Run a setup command in a terminal on the computer where the app is installed. Labby adds itself to the app and keeps a backup of its settings. The browser can&apos;t do that for you.</p>
      </div>
    </>
  )
}
