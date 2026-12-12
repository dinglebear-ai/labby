'use client'

import * as React from 'react'
import { useRouter } from 'next/navigation'
import { Boxes, MoreHorizontal } from 'lucide-react'
import { toast } from 'sonner'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitCard, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { useGatewayMutations, useGateways } from '@/lib/hooks/use-gateways'
import type { Gateway } from '@/lib/types/gateway'
import { getErrorMessage } from '@/lib/utils'

type VirtualChip = 'all' | 'active' | 'disabled'

/** Enabled surfaces, in the prototype's "MCP · CLI · API" form. */
export function surfaceLabel(gateway: Gateway): string {
  const surfaces = gateway.surfaces
  if (!surfaces) return '—'
  const enabled = (['mcp', 'cli', 'api', 'webui'] as const).filter((surface) => surfaces[surface].enabled)
  return enabled.length ? enabled.map((surface) => (surface === 'webui' ? 'Web UI' : surface.toUpperCase())).join(' · ') : 'None'
}

/** The MCP action policy as exposed of discovered actions. */
export function policyLabel(gateway: Gateway): string {
  const exposed = gateway.status.exposed_tool_count ?? 0
  const discovered = gateway.status.discovered_tool_count ?? 0
  if (discovered === 0) return '—'
  if (exposed === discovered) return 'All actions'
  if (exposed === 0) return 'Hidden'
  return `Allowlist · ${exposed} of ${discovered}`
}

function name(gateway: Gateway) {
  return gateway.display_name || gateway.name
}

/** The prototype's Virtual servers page: Labby's own in-process servers and their MCP surface policy. */
export function VirtualServersPage() {
  const router = useRouter()
  const { data: gateways = [], isLoading, error } = useGateways()
  const { enableVirtualServer, disableVirtualServer, removeVirtualServer } = useGatewayMutations()
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<VirtualChip>('all')
  const [removing, setRemoving] = React.useState<Gateway | null>(null)

  const virtual = gateways.filter((gateway) => gateway.source === 'in_process')
  const active = virtual.filter((gateway) => gateway.enabled ?? true)
  const needle = filter.trim().toLowerCase()
  const visible = virtual.filter((gateway) => (chip === 'all' || (chip === 'active') === (gateway.enabled ?? true))
    && (!needle || [gateway.name, gateway.display_name ?? ''].some((value) => value.toLowerCase().includes(needle))))
  const open = (gateway: Gateway) => router.push(`/gateway?id=${encodeURIComponent(gateway.id)}`)

  const toggle = async (gateway: Gateway) => {
    try {
      if (gateway.enabled ?? true) {
        await disableVirtualServer(gateway.id)
        toast.success(`${name(gateway)} disabled. Catalog change sent to clients.`)
      } else {
        await enableVirtualServer(gateway.id)
        toast.success(`${name(gateway)} enabled. Catalog change sent to clients.`)
      }
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'Failed to update server state'))
    }
  }

  const columns: OrbitColumn<Gateway>[] = [
    { id: 'name', label: 'Virtual server', width: '1.4fr', render: (gateway) => <OrbitCellName icon={<Boxes />} tone="protocol" mono>{name(gateway)}</OrbitCellName> },
    { id: 'surface', label: 'Surface', width: '1fr', render: (gateway) => <span className="orbit-muted">{surfaceLabel(gateway)}</span> },
    { id: 'policy', label: 'Policy', width: '1fr', render: (gateway) => <span className="orbit-muted">{policyLabel(gateway)}</span> },
    { id: 'state', label: 'State', width: '1fr', render: (gateway) => (gateway.enabled ?? true) ? <OrbitBadge tone="success">Active</OrbitBadge> : <OrbitBadge tone="neutral">Disabled</OrbitBadge> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Virtual servers' }]} />
      <div className="orbit-page" data-orbit-gateway data-virtual-servers-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Virtual servers"
          sub="Labby’s own in-process servers and their MCP surface policy. Disabled ones are held back from every caller."
        />
        {error ? <OrbitBanner title="Servers could not be loaded.">{getErrorMessage(error, 'Gateway request failed')}</OrbitBanner> : null}
        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter virtual servers"
          chips={[
            { id: 'all', label: 'All', count: virtual.length },
            { id: 'active', label: 'Active', count: active.length },
            { id: 'disabled', label: 'Disabled', count: virtual.length - active.length },
          ]}
          active={chip}
          onChip={(id) => setChip(id as VirtualChip)}
        />
        {isLoading ? <OrbitCard><p className="orbit-empty">Loading virtual servers…</p></OrbitCard> : (
          <OrbitTable
            columns={columns}
            rows={visible}
            rowKey={(gateway) => gateway.id}
            rowLabel={(gateway) => `${name(gateway)}, ${(gateway.enabled ?? true) ? 'active' : 'disabled'}`}
            onOpen={open}
            trailing={(gateway) => (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${name(gateway)}`}><MoreHorizontal size={16} aria-hidden="true" /></button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  <DropdownMenuItem onClick={() => open(gateway)}>Open</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => void toggle(gateway)}>{(gateway.enabled ?? true) ? 'Disable' : 'Enable'}</DropdownMenuItem>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem variant="destructive" onClick={() => setRemoving(gateway)}>Remove</DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            )}
            empty={virtual.length === 0 ? 'No in-process virtual servers are configured.' : undefined}
          />
        )}
        <ActionConfirmationDialog
          open={removing !== null}
          title="Remove virtual server?"
          description={removing ? `Remove ${name(removing)}? Its actions disappear from every surface until it is added again.` : ''}
          confirmLabel="Remove virtual server"
          onOpenChange={(value) => { if (!value) setRemoving(null) }}
          onConfirm={async () => {
            if (!removing) return
            const target = removing
            setRemoving(null)
            try {
              await removeVirtualServer(target.id)
              toast.success(`${name(target)} removed`)
            } catch (cause) {
              toast.error(getErrorMessage(cause, 'Failed to remove virtual server'))
            }
          }}
        />
      </div>
    </>
  )
}
