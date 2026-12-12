'use client'

import * as React from 'react'
import { Check, Download, Loader2, RotateCcw, ScanSearch, Server } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCard, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { useGatewayMutations } from '@/lib/hooks/use-gateways'
import type { DiscoveredMcpServer, GatewayImportResult } from '@/lib/types/gateway'
import { getErrorMessage } from '@/lib/utils'

type ImportChip = 'all' | 'pending' | 'removed'

const IMPORT_SKIP_LABELS: Record<string, string> = {
  already_configured: 'already configured',
  conflict: 'configuration conflicts with an existing server',
  tombstoned: 'previously removed; restore it to import again',
}

/** Queue state for one scanned config: not yet imported, removed earlier, or already a server. */
export function importStatus(server: DiscoveredMcpServer): { chip: Exclude<ImportChip, 'all'> | 'imported'; label: string; tone: OrbitTone } {
  if (server.already_configured) return { chip: 'imported', label: 'Imported', tone: 'success' }
  if (server.tombstoned) return { chip: 'removed', label: 'Removed', tone: 'neutral' }
  return { chip: 'pending', label: 'Pending', tone: 'warn' }
}

function rowKey(server: DiscoveredMcpServer) {
  return `${server.source_client}:${server.name}:${server.source_path}`
}

/**
 * The prototype's Import queue: servers found in local MCP client configs.
 * Imports arrive disabled; enable them from Servers after review.
 */
export function ImportsPage() {
  const { discoverExternalConfigs, importExternalConfigs, restoreImportTombstone } = useGatewayMutations()
  const [discovered, setDiscovered] = React.useState<DiscoveredMcpServer[] | null>(null)
  const [scanError, setScanError] = React.useState<string | null>(null)
  const [scanning, setScanning] = React.useState(false)
  const [importing, setImporting] = React.useState(false)
  const [result, setResult] = React.useState<GatewayImportResult | null>(null)
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<ImportChip>('all')

  const scan = React.useCallback(async (announce: boolean) => {
    setScanning(true)
    try {
      const found = await discoverExternalConfigs()
      setDiscovered(found)
      setScanError(null)
      if (announce) {
        const pending = found.filter((server) => importStatus(server).chip === 'pending').length
        toast.success(`${found.length} configs found, ${pending} available to import`)
      }
    } catch (error) {
      const message = getErrorMessage(error, 'Failed to scan MCP configs')
      setScanError(message)
      if (announce) toast.error(message)
    } finally {
      setScanning(false)
    }
  }, [discoverExternalConfigs])

  React.useEffect(() => { void scan(false) }, [scan])

  const runImport = async (names?: string[]) => {
    setImporting(true)
    try {
      const outcome = await importExternalConfigs(names)
      setResult(outcome)
      const message = `${outcome.imported.length} imported, ${outcome.skipped.length} skipped, ${outcome.errors.length} failed`
      if (outcome.errors.length) {
        if (outcome.imported.length) toast.warning(message)
        else toast.error(message)
      } else if (outcome.skipped.length || !outcome.imported.length) toast.info(message)
      else toast.success(`${outcome.imported.length} servers imported disabled`)
      await scan(false)
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to import MCP configs'))
    } finally {
      setImporting(false)
    }
  }

  const restore = async (server: DiscoveredMcpServer) => {
    setImporting(true)
    try {
      const gateway = await restoreImportTombstone(server)
      toast.success(`${gateway.name} restored disabled`)
      await scan(false)
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to restore MCP config import'))
    } finally {
      setImporting(false)
    }
  }

  const rows = discovered ?? []
  const pending = rows.filter((server) => importStatus(server).chip === 'pending')
  const removed = rows.filter((server) => importStatus(server).chip === 'removed')
  const needle = filter.trim().toLowerCase()
  const visible = rows.filter((server) => (chip === 'all' || importStatus(server).chip === chip)
    && (!needle || [server.name, server.source_client, server.source_path, server.url_preview ?? '', server.command_preview ?? ''].some((value) => value.toLowerCase().includes(needle))))

  const columns: OrbitColumn<DiscoveredMcpServer>[] = [
    { id: 'server', label: 'Server', width: '1.4fr', render: (server) => <OrbitCellName icon={<Server />} tone="warn" mono>{server.name}</OrbitCellName> },
    { id: 'found', label: 'Found in', width: '1.6fr', render: (server) => <span className="orbit-mono orbit-muted" title={`${server.source_client} · ${server.source_path}`}>{server.source_path}</span> },
    { id: 'transport', label: 'Transport', width: '.8fr', render: (server) => <span className="orbit-muted" title={server.transport === 'http' ? server.url_preview : server.command_preview}>{server.transport}</span> },
    { id: 'status', label: 'Status', width: '1fr', render: (server) => { const status = importStatus(server); return <OrbitBadge tone={status.tone}>{status.label}</OrbitBadge> } },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Import queue' }]} />
      <div className="orbit-page" data-orbit-gateway data-imports-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Import queue"
          sub="Servers found in local MCP client configs. Imports arrive disabled until you enable them from Servers."
          actions={<>
            <OrbitButton icon={scanning ? <Loader2 className="animate-spin" /> : <ScanSearch />} disabled={scanning || importing} onClick={() => void scan(true)}>Scan again</OrbitButton>
            <OrbitButton tone="primary" icon={<Check />} aria-label="Import all MCP configs" disabled={importing || scanning || pending.length === 0} onClick={() => void runImport()}>Import all</OrbitButton>
          </>}
        />

        {scanError ? <OrbitBanner title="Scanning MCP configs failed." action={<OrbitButton onClick={() => void scan(true)}>Try again</OrbitButton>}>{scanError}</OrbitBanner> : null}
        {result ? (
          <OrbitBanner title={`${result.imported.length} imported, ${result.skipped.length} skipped, ${result.errors.length} failed.`} action={<OrbitButton tone="ghost" onClick={() => setResult(null)}>Dismiss import results</OrbitButton>}>
            {[
              result.imported.length ? `Imported disabled: ${result.imported.map((item) => item.config.name).join(', ')}.` : '',
              ...result.errors.map((item) => `${item.name}: ${item.message}.`),
              ...result.skipped.map((item) => `${item.name}: skipped — ${IMPORT_SKIP_LABELS[item.reason] ?? item.reason}.`),
            ].filter(Boolean).join(' ')}
          </OrbitBanner>
        ) : null}

        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter imports"
          chips={[
            { id: 'all', label: 'All', count: rows.length },
            { id: 'pending', label: 'Pending', count: pending.length },
            { id: 'removed', label: 'Removed', count: removed.length },
          ]}
          active={chip}
          onChip={(id) => setChip(id as ImportChip)}
        />

        {discovered === null ? (
          <OrbitCard><p className="orbit-empty">{scanning ? 'Scanning local MCP client configs…' : 'MCP configs have not been scanned yet.'}</p></OrbitCard>
        ) : (
          <OrbitTable
            columns={columns}
            rows={visible}
            rowKey={rowKey}
            rowLabel={(server) => `${server.name}, ${importStatus(server).label}`}
            trailing={(server) => {
              const status = importStatus(server)
              if (status.chip === 'pending') return <button type="button" className="orbit-icon-btn" aria-label={`Import ${server.name}`} title="Import disabled" disabled={importing} onClick={() => void runImport([server.name])}><Download size={16} aria-hidden="true" /></button>
              if (status.chip === 'removed') return <button type="button" className="orbit-icon-btn" aria-label={`Restore ${server.name}`} title="Restore disabled" disabled={importing} onClick={() => void restore(server)}><RotateCcw size={16} aria-hidden="true" /></button>
              return null
            }}
            empty={rows.length === 0 ? 'No MCP servers were found in local client configs.' : undefined}
          />
        )}
      </div>
    </>
  )
}
