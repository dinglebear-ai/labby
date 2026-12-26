'use client'

import { summarizeCapabilities } from '@/lib/gateway-capabilities'
import dynamic from 'next/dynamic'
import { useDeferredValue, useEffect, useMemo, useRef, useState } from 'react'
import {
  ArrowLeft,
  Download,
  MoreHorizontal,
  Plus,
  RefreshCw,
  ScanSearch,
  Search,
  SlidersHorizontal,
} from 'lucide-react'
import { toast } from 'sonner'
import { AppHeader } from '@/components/app-header'
import { CollectionViewToggle, type CollectionViewMode } from '@/components/console/collection-view-toggle'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { useGateways, useGatewayMutations } from '@/lib/hooks/use-gateways'
import { useGatewayProbe } from '@/lib/hooks/use-gateway-probe'
import type { Gateway, CreateGatewayInput, UpdateGatewayInput, DiscoveredMcpServer, GatewayImportResult } from '@/lib/types/gateway'
import { fetchGateway } from '@/lib/hooks/use-gateways'
import { cn, getErrorMessage } from '@/lib/utils'
import { AURORA_STRONG_PANEL } from '@/components/aurora/tokens'
import {
  aggregateToolsFromGateways,
  filterGateways,
  filterTools,
  sortToolRows,
  type GatewayFilterState,
  type GatewayPrimaryLens,
  type GatewayStatusFacet,
  type GatewayTransportFacet,
  type ToolFilterState,
  type ToolsExposureFilter,
} from './gateway-list-state'
import { EmptyState } from './empty-state'
import { GatewayFilters, gatewayFacetLabel } from './gateway-filters'
import { ServersOrbitTable, type ServerStatusChip } from './servers-orbit-table'
import { OrbitBanner, OrbitButton, OrbitPageHead, OrbitToolbar } from '@/components/orbit/orbit-page'
import type { GatewaySaveRollback } from './gateway-form-dialog'
import { GatewayTable } from './gateway-table'
import { GatewayTableSkeleton } from './table-skeleton'
import { GatewayToolsTable } from './gateway-tools-table'
import { TestResultPanel } from './test-result-panel'
import { CleanupResultPanel } from './cleanup-result-panel'
import { gatewayActionTone } from './gateway-theme'
import { CodeModeHeaderToggle } from './code-mode-toggle'
import { isEditableTarget, isInsideOverlay } from '@/components/console/orbit-shortcuts'
import { gatewayBatchActions } from './gateway-batch-actions'
import { gatewayDisplayName } from '@/lib/gateway-display-name'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'

// The lens behind the "All" chip, so the first view shows every server that chip counts.
const DEFAULT_GATEWAY_LENS: GatewayPrimaryLens = 'configured'
const DEFAULT_DENSITY: 'comfortable' | 'condensed' = 'comfortable'
const BULK_RELOAD_CONCURRENCY = 4
const CAPABILITY_KINDS = ['tools', 'resources', 'prompts', 'skills'] as const
const IMPORT_SKIP_LABELS = {
  already_configured: 'already configured',
  conflict: 'configuration conflicts with an existing server',
  tombstoned: 'previously removed; restore it to import again',
} as const
type GatewayLayout = CollectionViewMode
const GatewayFormDialog = dynamic(
  () => import('./gateway-form-dialog').then((module) => module.GatewayFormDialog),
  { ssr: false },
)

const DEFAULT_TOOL_FILTERS: ToolFilterState = {
  search: '',
  gatewayIds: [],
  exposure: 'all',
  transport: [],
}

function buildDefaultGatewayFilters(primaryLens: GatewayPrimaryLens): GatewayFilterState {
  return {
    primaryLens,
    search: '',
    status: [],
    transport: [],
  }
}

function toggleArrayValue<T extends string>(values: T[], value: T): T[] {
  return values.includes(value) ? values.filter((item) => item !== value) : [...values, value]
}

type CleanupHistoryEntry = {
  label: string
  occurredAt: string
}

interface GatewaySummary {
  incompleteCapabilities?: number
  enabled: number
  healthy: number
  disconnected: number
  tools: number
  /** Exposure totals + per-server health slices for the Gateway hero. */
  exposedTools: number
  discoveredPrompts: number
  exposedPrompts: number
  discoveredResources: number
  exposedResources: number
  discoveredSkills: number
  exposedSkills: number
  totalServers: number
  serverStates: Array<{ id: string; name: string; color: string; state: string }>
}

export interface GatewayListViewProps {
  summary: GatewaySummary
  showToolsView: boolean
  gatewayFilters: GatewayFilterState
  toolFilters: ToolFilterState
  gatewayOptions: Array<{ value: string; label: string }>
  activeSearch: string
  mobileSheetOpen: boolean
  density: 'comfortable' | 'condensed'
  isLoading: boolean
  errorMessage?: string
  itemsCount: number
  filteredGateways: Gateway[]
  filteredToolRows: Parameters<typeof GatewayToolsTable>[0]['rows']
  discoveredConfigs?: DiscoveredMcpServer[] | null
  isDiscoveringConfigs?: boolean
  isImportingConfigs?: boolean
  onPrimaryLensChange: (lens: GatewayPrimaryLens | 'tools') => void
  onBackToGateways: () => void
  onMobileSheetOpenChange: (open: boolean) => void
  onSearchChange: (value: string) => void
  onGatewayFilterToggle: (group: 'status' | 'transport', value: string) => void
  onToolFilterToggle: (group: 'gatewayIds' | 'transport', value: string) => void
  onExposureChange: (value: ToolsExposureFilter) => void
  onClearFilters: () => void
  onCreate: () => void
  onDiscoverConfigs?: () => void
  onImportConfigs?: (names?: string[]) => void
  onRestoreConfig?: (server: DiscoveredMcpServer) => void
  onEdit: (gateway: Gateway) => void
  onTest: (gateway: Gateway) => void
  onReload: (gateway: Gateway) => void
  onReloadVisible: (gateways: Gateway[]) => void
  isReloadingVisible: boolean
  cleanupSummaryByGatewayId?: Record<
    string,
    { preview?: { label: string; occurredAt: string }; cleanup?: { label: string; occurredAt: string } }
  >
  onCleanup: (gateway: Gateway, aggressive: boolean, dryRun: boolean) => void
  onClearCleanupHistory: (gateway: Gateway) => void
  onToggleEnabled: (gateway: Gateway) => void
  onBatchSetEnabled?: (gateway: Gateway, enabled: boolean) => Promise<{ ok: true } | { ok: false; error: string }>
  onBatchReload?: (gateway: Gateway) => Promise<{ ok: true } | { ok: false; error: string }>
  onDelete: (gateway: Gateway) => void
}

export function GatewayRuntimeRefreshNotice({
  error,
  updatedAt,
  onRetry,
}: { error?: unknown; updatedAt?: number; onRetry: () => void }) {
  if (!error) return null
  return (
    <div role="alert" className="flex flex-wrap items-center gap-3 px-4 py-2 text-sm text-aurora-warn">
      <div>
        <p>Connection status may be out of date. {getErrorMessage(error, 'The latest runtime refresh failed.')}</p>
        <p className="text-xs text-aurora-text-muted">
          {updatedAt !== undefined ? <>Last successful refresh: <time dateTime={new Date(updatedAt).toISOString()}>{new Date(updatedAt).toLocaleTimeString()}</time>.</> : 'No successful runtime refresh yet.'}
        </p>
      </div>
      <Button variant="outline" size="sm" onClick={onRetry}>Retry connection status</Button>
    </div>
  )
}

export function GatewayListContent() {
  const [primaryView, setPrimaryView] = useState<GatewayPrimaryLens | 'tools'>(DEFAULT_GATEWAY_LENS)
  const { data: gateways, isLoading, error, runtimeError, runtimeUpdatedAt, retryRuntime, catalogWarmError, retryCatalogWarm, toolInventoryError, retryToolInventory } = useGateways(
    true,
    primaryView === 'tools',
  )
  const { testGateway, reloadGateway, cleanupGateway, removeGateway, createGateway, discoverExternalConfigs, importExternalConfigs, restoreImportTombstone, updateGateway, invalidateGatewayDetail, enableGateway, disableGateway } =
    useGatewayMutations()

  const batchActions = gatewayBatchActions({ enable: enableGateway, disable: disableGateway, reload: reloadGateway })
  const [lastGatewayFilters, setLastGatewayFilters] = useState<GatewayFilterState>(() =>
    buildDefaultGatewayFilters(DEFAULT_GATEWAY_LENS),
  )
  const [toolFilters, setToolFilters] = useState<ToolFilterState>(DEFAULT_TOOL_FILTERS)
  const density: 'comfortable' | 'condensed' = DEFAULT_DENSITY
  const [mobileSheetOpen, setMobileSheetOpen] = useState(false)
  const deferredGatewayFilters = useDeferredValue(lastGatewayFilters)
  const deferredToolFilters = useDeferredValue(toolFilters)

  const [formOpen, setFormOpen] = useState(false)
  const [editingGateway, setEditingGateway] = useState<Gateway | null>(null)
  const editRequest = useRef<AbortController | null>(null)
  const [loadingEditId, setLoadingEditId] = useState<string | null>(null)
  const [editError, setEditError] = useState<string | null>(null)
  const [importResult, setImportResult] = useState<GatewayImportResult | null>(null)
  useEffect(() => () => editRequest.current?.abort(), [])
  const [discoveredConfigs, setDiscoveredConfigs] = useState<DiscoveredMcpServer[] | null>(null)
  const [isDiscoveringConfigs, setIsDiscoveringConfigs] = useState(false)
  const [isImportingConfigs, setIsImportingConfigs] = useState(false)
  const [isReloadingVisible, setIsReloadingVisible] = useState(false)
  const { run: runProbe, close: closeProbe, result: testResult } = useGatewayProbe(testGateway)

  useEffect(() => {
    if (!catalogWarmError) return
    toast.error('Tool catalog refresh failed', {
      description: getErrorMessage(catalogWarmError, 'The current capability counts may be incomplete.'),
      action: {
        label: 'Retry',
        onClick: () => void retryCatalogWarm(),
      },
    })
  }, [catalogWarmError, retryCatalogWarm])
  const [cleanupResult, setCleanupResult] = useState<{
    gateway: Gateway
    result: Awaited<ReturnType<typeof cleanupGateway>>
  } | null>(null)
  const [cleanupSummaryByGatewayId, setCleanupSummaryByGatewayId] = useState<
    Record<string, { preview?: CleanupHistoryEntry; cleanup?: CleanupHistoryEntry }>
  >({})

  const items = useMemo(() => gateways ?? [], [gateways])

  const summary = useMemo(() => {
    const enabled = items.filter((gateway) => gateway.enabled ?? true).length
    const operationalStates = items.map((gateway) => describeGatewayOperationalState(gateway))
    const healthy = operationalStates.filter((state) => state.kind === 'healthy').length
    const disconnected = operationalStates.filter((state) => state.kind === 'disconnected').length
    const capabilities = Object.fromEntries(CAPABILITY_KINDS.map(kind => [kind, summarizeCapabilities(items.map(gateway => gateway.status), kind)]))
    const enabledStatuses = items.filter((gateway) => gateway.enabled ?? true).map((gateway) => gateway.status)
    const tools = capabilities.tools.discovered

    const serverStates = items.map((gateway) => {
      const base = { id: gateway.id, name: gatewayDisplayName(gateway.name) }
      const operational = describeGatewayOperationalState(gateway)
      if (operational.kind === 'idle') return { ...base, color: 'var(--aurora-text-muted)', state: operational.label.toLowerCase() }
      if (operational.kind === 'disabled') return { ...base, color: 'var(--aurora-text-muted)', state: 'disabled' }
      if (operational.kind === 'disconnected') return { ...base, color: 'var(--aurora-error)', state: 'disconnected' }
      if (operational.kind === 'degraded') return { ...base, color: 'var(--aurora-warn)', state: 'needs attention' }
      if (operational.kind === 'discovering') return { ...base, color: 'var(--aurora-accent-primary)', state: 'discovering' }
      return { ...base, color: 'var(--aurora-success)', state: 'healthy' }
    })

    return {
      enabled,
      healthy,
      disconnected,
      tools,
      totalServers: items.length,
      exposedTools: capabilities.tools.exposed,
      discoveredPrompts: capabilities.prompts.discovered,
      exposedPrompts: capabilities.prompts.exposed,
      discoveredResources: capabilities.resources.discovered,
      exposedResources: capabilities.resources.exposed,
      discoveredSkills: capabilities.skills.discovered,
      exposedSkills: capabilities.skills.exposed,
      // A disabled server has no catalog to discover, so it leaves nothing incomplete.
      incompleteCapabilities: CAPABILITY_KINDS.reduce((sum, kind) => sum + summarizeCapabilities(enabledStatuses, kind).incomplete, 0),
      serverStates,
    }
  }, [items])

  const toolRows = useMemo(() => aggregateToolsFromGateways(items), [items])

  const filteredGateways = useMemo(() => filterGateways(items, deferredGatewayFilters), [items, deferredGatewayFilters])

  const filteredToolRows = useMemo(
    () => sortToolRows(filterTools(toolRows, deferredToolFilters)),
    [deferredToolFilters, toolRows],
  )

  const gatewayOptions = useMemo(
    () => items.map((gateway) => ({ value: gateway.id, label: gatewayDisplayName(gateway.name) })),
    [items],
  )

  const showToolsView = primaryView === 'tools'

  const handlePrimaryLens = (lens: GatewayPrimaryLens | 'tools') => {
    setMobileSheetOpen(false)

    if (lens === 'tools') {
      setPrimaryView('tools')
      setToolFilters(DEFAULT_TOOL_FILTERS)
      return
    }

    // Hero/mobile stat chips render with `aria-pressed`, which promises
    // ordinary toggle-button behavior — but re-clicking an already-active
    // lens chip used to be a no-op, so a screen-reader user (or anyone else)
    // who "pressed" the chip to turn it off found nothing happened, and
    // there was otherwise no way to clear the lens back to "show everything"
    // from the header itself (bead lab-gxbhf). 'configured' is the one lens with
    // no enabled/healthy/connected gate, so it's the natural "off" state.
    const nextLens = !showToolsView && lastGatewayFilters.primaryLens === lens ? 'configured' : lens
    const nextGatewayFilters = buildDefaultGatewayFilters(nextLens)
    setLastGatewayFilters(nextGatewayFilters)
    setPrimaryView(nextLens)
  }

  const handleBackToGateways = () => {
    setPrimaryView(lastGatewayFilters.primaryLens)
    setMobileSheetOpen(false)
  }

  const handleSearchChange = (value: string) => {
    if (showToolsView) {
      setToolFilters((current) => ({ ...current, search: value }))
      return
    }

    setLastGatewayFilters((current) => ({ ...current, search: value }))
  }

  const handleGatewayFilterToggle = (
    group: 'status' | 'transport',
    value: string,
  ) => {
    setLastGatewayFilters((current) => {
      if (group === 'status') {
        return {
          ...current,
          status: toggleArrayValue(current.status, value as GatewayStatusFacet),
        }
      }

      return {
        ...current,
        transport: toggleArrayValue(current.transport, value as GatewayTransportFacet),
      }
    })
  }

  const handleToolFilterToggle = (
    group: 'gatewayIds' | 'transport',
    value: string,
  ) => {
    setToolFilters((current) => {
      if (group === 'gatewayIds') {
        return {
          ...current,
          gatewayIds: toggleArrayValue(current.gatewayIds, value),
        }
      }

      return {
        ...current,
        transport: toggleArrayValue(current.transport, value as GatewayTransportFacet),
      }
    })
  }

  const handleExposureChange = (value: ToolsExposureFilter) => {
    setToolFilters((current) => ({ ...current, exposure: value }))
  }

  const handleClearFilters = () => {
    if (showToolsView) {
      setToolFilters(DEFAULT_TOOL_FILTERS)
      return
    }

    setLastGatewayFilters((current) => ({
      ...current,
      search: '',
      status: [],
      transport: [],
    }))
  }

  const handleCreate = () => {
    editRequest.current?.abort()
    setLoadingEditId(null)
    setEditError(null)
    setEditingGateway(null)
    setFormOpen(true)
  }

  const handleDiscoverConfigs = async () => {
    setIsDiscoveringConfigs(true)
    try {
      const discovered = await discoverExternalConfigs()
      setDiscoveredConfigs(discovered)
      const importable = discovered.filter((server) => !server.already_configured && !server.tombstoned).length
      toast.success(`${discovered.length} configs found, ${importable} available to import`)
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to scan MCP configs'))
    } finally {
      setIsDiscoveringConfigs(false)
    }
  }

  const handleImportConfigs = async (names?: string[]) => {
    setIsImportingConfigs(true)
    try {
      const result = await importExternalConfigs(names)
      setImportResult(result)
      const message = `${result.imported.length} imported, ${result.skipped.length} skipped, ${result.errors.length} failed`
      if (result.errors.length) {
        if (result.imported.length) toast.warning(message)
        else toast.error(message)
      } else if (result.skipped.length || !result.imported.length) toast.info(message)
      else toast.success(`${result.imported.length} servers imported disabled`)
      try {
        setDiscoveredConfigs(await discoverExternalConfigs())
      } catch (requestError) {
        toast.error(getErrorMessage(requestError, 'Import finished, but scanning configs again failed'))
      }
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to import MCP configs'))
    } finally {
      setIsImportingConfigs(false)
    }
  }

  const handleRestoreConfig = async (server: DiscoveredMcpServer) => {
    setIsImportingConfigs(true)
    try {
      const gateway = await restoreImportTombstone(server)
      toast.success(`${gateway.name} restored disabled`)
      const refreshed = await discoverExternalConfigs()
      setDiscoveredConfigs(refreshed)
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to restore MCP config import'))
    } finally {
      setIsImportingConfigs(false)
    }
  }

  const handleEdit = async (gateway: Gateway) => {
    editRequest.current?.abort()
    const controller = new AbortController()
    editRequest.current = controller
    setLoadingEditId(gateway.id)
    setEditError(null)
    setFormOpen(false)
    try {
      const fullGateway = await fetchGateway(gateway.id, controller.signal)
      if (controller.signal.aborted || editRequest.current !== controller) return
      setEditingGateway(fullGateway)
      setFormOpen(true)
    } catch (error) {
      if (controller.signal.aborted || editRequest.current !== controller) return
      const message = getErrorMessage(error, 'Failed to load server configuration for editing')
      setEditError(message)
      toast.error(message)
    } finally {
      if (editRequest.current === controller) setLoadingEditId(null)
    }
  }

  const handleTest = async (gateway: Gateway) => {
    try {
      const result = await runProbe(gateway)
      if (!result) return
      if (result.severity === 'warning') {
        toast.warning(result.detail || result.message)
      } else if (result.success) {
        toast.success('Connection test passed')
      } else {
        toast.error(result.error || result.message)
      }
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to test server'))
    }
  }

  const handleReload = async (gateway: Gateway) => {
    try {
      const result = await reloadGateway(gateway.id)
      if (result.success) {
        toast.success(`Server reloaded: ${result.new_tool_count} tools discovered`)
      } else if (result.pending) {
        toast.info(result.message)
      } else {
        toast.error(result.message)
      }
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to reload server'))
    }
  }

  const handleReloadVisible = async (gatewaysToReload: Gateway[]) => {
    if (isReloadingVisible || gatewaysToReload.length === 0) return
    setIsReloadingVisible(true)
    let reloaded = 0
    let failed = 0
    let pending = 0
    try {
      for (let index = 0; index < gatewaysToReload.length; index += BULK_RELOAD_CONCURRENCY) {
        const chunk = gatewaysToReload.slice(index, index + BULK_RELOAD_CONCURRENCY)
        const results = await Promise.allSettled(chunk.map(async (gateway) => {
          const result = await reloadGateway(gateway.id)
          if (!result.success && !result.pending) throw new Error(result.message)
          return result
        }))
        reloaded += results.filter((result) => result.status === 'fulfilled' && result.value.success).length
        pending += results.filter((result) => result.status === 'fulfilled' && result.value.pending).length
        failed += results.filter((result) => result.status === 'rejected').length
      }
      if (pending > 0) {
        toast.info(`Restarted ${reloaded} servers; ${pending} still restarting; ${failed} failed.`)
      } else if (failed === 0) {
        toast.success(`Reloaded ${reloaded} visible server${reloaded === 1 ? '' : 's'}.`)
      } else {
        toast.warning(`Reloaded ${reloaded} visible servers; ${failed} failed.`)
      }
    } finally {
      setIsReloadingVisible(false)
    }
  }

  const handleDelete = async (gateway: Gateway) => {
    try {
      await removeGateway(gateway.id)
      toast.success('Server removed successfully')
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to remove server'))
    }
  }

  const handleCleanup = async (gateway: Gateway, aggressive: boolean, dryRun: boolean) => {
    try {
      const result = await cleanupGateway(gateway.id, aggressive, dryRun)
      setCleanupResult({ gateway, result })
      const occurredAt = new Date().toISOString()
      const totalMatched =
        (result.gateway_matched ?? result.gateway_killed) +
        (result.local_matched ?? result.local_killed) +
        (result.aggressive_matched ?? result.aggressive_killed)
      const totalKilled =
        result.gateway_killed + result.local_killed + result.aggressive_killed
      setCleanupSummaryByGatewayId((current) => ({
        ...current,
        [gateway.id]: {
          ...current[gateway.id],
          ...(dryRun
            ? {
                preview: {
                  label: aggressive
                    ? `last preview: ${totalMatched} matched (aggressive)`
                    : `last preview: ${totalMatched} matched`,
                  occurredAt,
                },
              }
            : {
                cleanup: {
                  label: aggressive
                    ? `last cleanup: ${totalKilled} killed (aggressive)`
                    : `last cleanup: ${totalKilled} killed`,
                  occurredAt,
                },
              }),
        },
      }))
      if (dryRun) {
        toast.success(
          aggressive
            ? `Aggressive cleanup preview completed. ${totalMatched} processes matched.`
            : `Runtime cleanup preview completed. ${totalMatched} processes matched.`,
        )
      } else {
        toast.success(
          aggressive
            ? `Aggressive cleanup completed. ${totalKilled} processes terminated.`
            : `Runtime cleanup completed. ${totalKilled} processes terminated.`,
        )
      }
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to cleanup server runtime'))
    }
  }

  const handleClearCleanupHistory = (gateway: Gateway) => {
    setCleanupSummaryByGatewayId((current) => {
      const next = { ...current }
      delete next[gateway.id]
      return next
    })
    toast.success('Cleared row cleanup history')
  }

  const handleToggleEnabled = async (gateway: Gateway) => {
    if (gateway.enabled ?? true) {
      try {
        await disableGateway(gateway.id)
        toast.success('Server disabled. Catalog change sent and runtime cleanup requested.')
      } catch (requestError) {
        toast.error(getErrorMessage(requestError, 'Failed to disable server'))
      }
      return
    }

    try {
      await enableGateway(gateway.id)
      toast.success('Server enabled. Catalog change sent to clients.')
    } catch (requestError) {
      toast.error(getErrorMessage(requestError, 'Failed to update server state'))
    }
  }

  const handleSave = async (
    input: CreateGatewayInput | UpdateGatewayInput,
  ): Promise<GatewaySaveRollback> => {
    if (editingGateway) {
      const previous = editingGateway
      const saved = await updateGateway(editingGateway.id, input as UpdateGatewayInput)
      return {
        commit: () => {
          if (saved.id !== previous.id) void invalidateGatewayDetail(previous.id)
        },
      }
    } else {
      await createGateway(input as CreateGatewayInput)
      return {}
    }
  }

  const activeSearch = showToolsView ? toolFilters.search : lastGatewayFilters.search

  return (
    <>
      <GatewayRuntimeRefreshNotice error={runtimeError} updatedAt={runtimeUpdatedAt} onRetry={() => { void retryRuntime().catch(() => undefined) }} />
      {loadingEditId ? <p role="status" className="px-4 py-2 text-sm text-aurora-text-muted">Loading configuration for {loadingEditId}…</p> : null}
      {editError ? <p role="alert" className="px-4 py-2 text-sm text-destructive">{editError}</p> : null}
      {primaryView === 'tools' && (toolInventoryError || items.some(item => item.warnings.some(warning => warning.code === 'tool_inventory_unavailable'))) ? (
        <div role="status" className="flex items-center gap-3 px-4 py-2 text-sm text-aurora-text-muted">
          Tool inventory is incomplete. <Button variant="outline" size="sm" onClick={() => void retryToolInventory()}>Retry tool inventory</Button>
        </div>
      ) : null}
      {importResult ? (
        <section aria-label="MCP config import results" className={cn(AURORA_STRONG_PANEL, 'm-4 p-4 space-y-2')}>
          <div className="flex items-center justify-between gap-3">
            <p role="status" className="text-sm font-medium">{importResult.imported.length} imported, {importResult.skipped.length} skipped, {importResult.errors.length} failed</p>
            <Button variant="ghost" size="sm" onClick={() => setImportResult(null)}>Dismiss import results</Button>
          </div>
          {importResult.imported.length ? <p className="text-sm text-aurora-text-muted">Imported disabled: {importResult.imported.map(item => item.config.name).join(', ')}</p> : null}
          {importResult.errors.map((item, index) => <p key={`error-${index}`} className="text-sm text-destructive">{item.name}: {item.message}</p>)}
          {importResult.skipped.map((item, index) => <p key={`skip-${index}`} className="text-sm text-aurora-text-muted">{item.name}: skipped — {IMPORT_SKIP_LABELS[item.reason] ?? item.reason}</p>)}
        </section>
      ) : null}
      <GatewayListView
        summary={summary}
        showToolsView={showToolsView}
        gatewayFilters={lastGatewayFilters}
        toolFilters={toolFilters}
        gatewayOptions={gatewayOptions}
        activeSearch={activeSearch}
        mobileSheetOpen={mobileSheetOpen}
        density={density}
        isLoading={isLoading}
        errorMessage={error?.message}
        itemsCount={items.length}
        filteredGateways={filteredGateways}
        filteredToolRows={filteredToolRows}
        discoveredConfigs={discoveredConfigs}
        isDiscoveringConfigs={isDiscoveringConfigs}
        isImportingConfigs={isImportingConfigs}
        cleanupSummaryByGatewayId={cleanupSummaryByGatewayId}
        onPrimaryLensChange={handlePrimaryLens}
        onBackToGateways={handleBackToGateways}
        onMobileSheetOpenChange={setMobileSheetOpen}
        onSearchChange={handleSearchChange}
        onGatewayFilterToggle={handleGatewayFilterToggle}
        onToolFilterToggle={handleToolFilterToggle}
        onExposureChange={handleExposureChange}
        onClearFilters={handleClearFilters}
        onCreate={handleCreate}
        onDiscoverConfigs={handleDiscoverConfigs}
        onImportConfigs={handleImportConfigs}
        onRestoreConfig={handleRestoreConfig}
        onEdit={handleEdit}
        onTest={handleTest}
        onReload={handleReload}
        onReloadVisible={(visible) => void handleReloadVisible(visible)}
        isReloadingVisible={isReloadingVisible}
        onCleanup={handleCleanup}
        onClearCleanupHistory={handleClearCleanupHistory}
        onToggleEnabled={handleToggleEnabled}
        onBatchSetEnabled={batchActions.setEnabled}
        onBatchReload={batchActions.reload}
        onDelete={handleDelete}
      />

      {formOpen && (
        <GatewayFormDialog
          open
          onOpenChange={setFormOpen}
          gateway={editingGateway}
          onSave={handleSave}
        />
      )}

      <TestResultPanel result={testResult} onClose={closeProbe} />
      <CleanupResultPanel result={cleanupResult} onClose={() => setCleanupResult(null)} />
    </>
  )
}

export function GatewayListView({
  summary,
  showToolsView,
  gatewayFilters,
  toolFilters,
  gatewayOptions,
  activeSearch,
  mobileSheetOpen,
  density,
  isLoading,
  errorMessage,
  itemsCount,
  filteredGateways,
  filteredToolRows,
  discoveredConfigs = null,
  isDiscoveringConfigs = false,
  isImportingConfigs = false,
  onPrimaryLensChange,
  onBackToGateways,
  onMobileSheetOpenChange,
  onSearchChange,
  onGatewayFilterToggle,
  onToolFilterToggle,
  onExposureChange,
  onClearFilters,
  cleanupSummaryByGatewayId,
  onCreate,
  onDiscoverConfigs = () => undefined,
  onImportConfigs = () => undefined,
  onRestoreConfig = () => undefined,
  onEdit,
  onTest,
  onReload,
  onReloadVisible,
  isReloadingVisible,
  onCleanup,
  onClearCleanupHistory,
  onToggleEnabled,
  onBatchSetEnabled,
  onBatchReload,
  onDelete,
}: GatewayListViewProps) {
  const [layout, setLayout] = useState<GatewayLayout>('table')
  const [showToolbar, setShowToolbar] = useState(false)
  useEffect(() => {
    const keydown = (event: KeyboardEvent) => {
      if (event.key !== '/' || event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return
      if (isEditableTarget(event.target) || isInsideOverlay(event.target)) return
      event.preventDefault()
      setShowToolbar(true)
      // The tools view holds a narrow and a wide search field; only the one on screen takes focus.
      const field = showToolsView ? 'input[name^="gateway-tools-search"]' : '.orbit-search input'
      requestAnimationFrame(() => document.querySelectorAll<HTMLInputElement>(`[data-gateway-page] ${field}`).forEach((input) => input.focus()))
    }
    window.addEventListener('keydown', keydown)
    return () => { window.removeEventListener('keydown', keydown) }
  }, [showToolsView])

  useEffect(() => {
    try {
      const saved = window.localStorage.getItem('labby.gateway.layout')
      if (saved === 'table' || saved === 'cards' || saved === 'list') setLayout(saved)
      else if (window.matchMedia('(max-width: 640px)').matches) setLayout('cards')
    } catch {
      toast.warning('Gateway layout could not be loaded; using the default for this session.')
    }
  }, [])

  const selectLayout = (next: GatewayLayout) => {
    setLayout(next)
    try {
      window.localStorage.setItem('labby.gateway.layout', next)
    } catch {
      toast.warning('Gateway layout changed for this session but could not be saved.')
    }
  }
  // Each chip opens the servers its count names; "Degraded" is apart from "Offline", as in the status column.
  const chipLens: Record<ServerStatusChip, GatewayPrimaryLens> = { all: 'configured', connected: 'healthy', degraded: 'degraded', offline: 'disconnected' }
  const activeChip = (Object.keys(chipLens) as ServerStatusChip[]).find((chip) => chipLens[chip] === gatewayFilters.primaryLens) ?? 'all'
  const degradedCount = summary.serverStates.filter((state) => state.state === 'needs attention').length
  // "Reload all" acts on the visible servers that run; a disabled one has nothing to reload.
  const reloadableGateways = filteredGateways.filter((gateway) => gateway.enabled ?? true)
  const downloadSnapshot = () => {
    const blob = new Blob([JSON.stringify(filteredGateways, null, 2)], { type: 'application/json' })
    const href = URL.createObjectURL(blob)
    const anchor = document.createElement('a')
    anchor.href = href
    anchor.download = 'labby-gateway-snapshot.json'
    anchor.click()
    URL.revokeObjectURL(href)
  }
  return (
    <>
      <AppHeader breadcrumbs={[{ label: showToolsView ? 'Tools' : 'Servers' }]} />

      <div className="orbit-page" data-gateway-page>
        {showToolsView ? (
          <OrbitPageHead
            eyebrow="Gateway"
            title="Tools"
            sub="Every tool your servers expose, and whether callers can reach it."
            actions={<OrbitButton icon={<ArrowLeft />} onClick={onBackToGateways}>Back to servers</OrbitButton>}
          />
        ) : (
          <OrbitPageHead
            eyebrow="Gateway"
            title="Servers"
            sub="Upstream MCP servers over HTTP, stdio, Unix socket or OpenAPI. Labby routes every call through them."
            actions={
              <>
                <OrbitButton icon={<ScanSearch />} disabled={isDiscoveringConfigs || isImportingConfigs} onClick={onDiscoverConfigs}>Scan configs</OrbitButton>
                <OrbitButton icon={<RefreshCw />} aria-label="Reload visible servers" disabled={isReloadingVisible || reloadableGateways.length === 0} onClick={() => onReloadVisible(reloadableGateways)}>Reload all</OrbitButton>
                <OrbitButton tone="primary" icon={<Plus />} onClick={onCreate}>Add server</OrbitButton>
              </>
            }
          />
        )}

        {(summary.incompleteCapabilities ?? 0) > 0 ? (
          <OrbitBanner title="Capability totals are incomplete.">Some catalogs have not been discovered or need a refresh.</OrbitBanner>
        ) : null}

        {showToolsView ? null : (
          <OrbitToolbar
            search={activeSearch}
            onSearch={onSearchChange}
            placeholder="Filter servers"
            chips={[
              { id: 'all', label: 'All', count: summary.totalServers },
              { id: 'connected', label: 'Connected', count: summary.healthy },
              { id: 'degraded', label: 'Degraded', count: degradedCount },
              { id: 'offline', label: 'Offline', count: summary.disconnected },
            ]}
            active={activeChip}
            onChip={(id) => onPrimaryLensChange(chipLens[id as ServerStatusChip])}
          >
            <CollectionViewToggle value={layout} onChange={selectLayout} ariaLabel="Server view" />
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button type="button" className="orbit-icon-btn" title="Gateway actions" aria-label="Gateway actions, search and filters"><MoreHorizontal size={16} aria-hidden="true" /></button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onClick={() => onPrimaryLensChange('tools')}><SlidersHorizontal className="size-3.5" />Tools inventory</DropdownMenuItem>
                <DropdownMenuItem onClick={() => setShowToolbar((value) => !value)}><Search className="size-3.5" />{showToolbar ? 'Hide more filters' : 'More filters'}</DropdownMenuItem>
                <DropdownMenuItem onClick={downloadSnapshot}><Download className="size-3.5" />Download diagnostics snapshot</DropdownMenuItem>
                <DropdownMenuSeparator />
                <div className="px-2 py-1.5"><CodeModeHeaderToggle /></div>
              </DropdownMenuContent>
            </DropdownMenu>
          </OrbitToolbar>
        )}

        {!showToolsView && !showToolbar && !mobileSheetOpen && (gatewayFilters.status.length > 0 || gatewayFilters.transport.length > 0) ? (
          <p role="status" aria-label="Active server filters" className="orbit-muted m-0 text-xs">
            Active filters: {[
              ...gatewayFilters.status.map(value => gatewayFacetLabel('status', value)),
              ...gatewayFilters.transport.map(value => gatewayFacetLabel('transport', value)),
            ].join(', ')}
          </p>
        ) : null}

        <div className="grid gap-4">
            {showToolsView || showToolbar || mobileSheetOpen ? (
              <div data-gateway-filters="all-viewports" className="min-w-0">
                <GatewayFilters
                  mode={showToolsView ? 'tools' : 'gateways'}
                  search={activeSearch}
                  gatewayFilters={{
                    status: gatewayFilters.status,
                    transport: gatewayFilters.transport,
                  }}
                  toolFilters={toolFilters}
                  gatewayOptions={gatewayOptions}
                  mobileSheetOpen={mobileSheetOpen}
                  onMobileSheetOpenChange={onMobileSheetOpenChange}
                  onSearchChange={onSearchChange}
                  onGatewayFilterToggle={onGatewayFilterToggle}
                  onToolFilterToggle={onToolFilterToggle}
                  onExposureChange={onExposureChange}
                  onClearFilters={onClearFilters}
                />
              </div>
            ) : null}

            {/* Keep intrinsic table contents from widening the page grid. */}
            <div className="min-w-0">
              {!showToolsView && discoveredConfigs ? (
                <McpConfigImportReviewPanel
                  discoveredConfigs={discoveredConfigs}
                  isImporting={isImportingConfigs}
                  onImport={onImportConfigs}
                  onRestore={onRestoreConfig}
                />
              ) : null}
              {isLoading ? (
                <GatewayTableSkeleton presentation={layout} />
              ) : errorMessage ? (
                <div className={cn(AURORA_STRONG_PANEL, 'p-8 text-center')}>
                  <p className="text-aurora-error">Failed to load servers</p>
                  <p className="mt-1 text-sm text-aurora-text-muted">{errorMessage}</p>
                </div>
              ) : showToolsView ? (
                filteredToolRows.length === 0 ? (
                  itemsCount === 0 || summary.tools === 0 ? (
                    <EmptyState
                      title="No discovered tools"
                      description="Reload or add a server to build the aggregated tools inventory."
                      action={itemsCount === 0 ? { label: 'Add Server', onClick: onCreate } : undefined}
                    />
                  ) : (
                    <EmptyState
                      title="No matching tools"
                      description="Try adjusting your filters to find the tools you want."
                    />
                  )
                ) : (
                  <GatewayToolsTable rows={filteredToolRows} />
                )
              ) : filteredGateways.length === 0 ? (
                itemsCount === 0 ? (
                  <EmptyState
                    title="No servers configured"
                    description="Get started by adding your first MCP server connection to manage upstream server tools."
                    action={{ label: 'Add Server', onClick: onCreate }}
                  />
                ) : (
                  <EmptyState
                    title="No matching servers"
                    description="Try adjusting your filters to find what you're looking for."
                  />
                )
              ) : layout === 'table' ? (
                <ServersOrbitTable
                  gateways={filteredGateways}
                  cleanupSummaryByGatewayId={cleanupSummaryByGatewayId}
                  onEdit={onEdit}
                  onTest={onTest}
                  onReload={onReload}
                  onCleanup={onCleanup}
                  onClearCleanupHistory={onClearCleanupHistory}
                  onToggleEnabled={onToggleEnabled}
                  onDelete={onDelete}
                />
              ) : (
                  <GatewayTable
                    gateways={filteredGateways}
                    density={layout === 'list' ? 'condensed' : density}
                    presentation={layout}
                  cleanupSummaryByGatewayId={cleanupSummaryByGatewayId}
                  onEdit={onEdit}
                  onTest={onTest}
                  onReload={onReload}
                  onCleanup={onCleanup}
                  onClearCleanupHistory={onClearCleanupHistory}
                  onToggleEnabled={onToggleEnabled}
                  onBatchSetEnabled={onBatchSetEnabled}
                  onBatchReload={onBatchReload}
                  onDelete={onDelete}
                />
              )}
            </div>
        </div>
      </div>
    </>
  )
}

function McpConfigImportReviewPanel({
  discoveredConfigs,
  isImporting,
  onImport,
  onRestore,
}: {
  discoveredConfigs: DiscoveredMcpServer[]
  isImporting: boolean
  onImport: (names?: string[]) => void
  onRestore: (server: DiscoveredMcpServer) => void
}) {
  const importable = discoveredConfigs.filter((server) => !server.already_configured && !server.tombstoned)
  const configured = discoveredConfigs.filter((server) => server.already_configured).length
  const tombstoned = discoveredConfigs.filter((server) => server.tombstoned).length

  return (
    <section className={cn(AURORA_STRONG_PANEL, 'mb-4 p-3')}>
      <div className="flex flex-wrap items-center gap-2">
        <Badge variant="outline">{discoveredConfigs.length} found</Badge>
        <Badge variant="outline" status={importable.length > 0 ? 'warn' : 'success'}>
          {importable.length} new
        </Badge>
        {configured > 0 ? <Badge variant="outline">{configured} configured</Badge> : null}
        {tombstoned > 0 ? <Badge variant="outline" status="warn">{tombstoned} removed</Badge> : null}
        <div className="ml-auto flex items-center gap-2">
          <Button
            variant="outline"
            size="icon"
            onClick={() => onImport()}
            disabled={isImporting || importable.length === 0}
            className={cn(gatewayActionTone('accent'), 'size-8 hover:bg-aurora-hover-bg hover:text-aurora-text-primary')}
            aria-label="Import all MCP configs"
            title="Import all MCP configs"
          >
            <Download className={cn('size-3.5', isImporting && 'animate-pulse')} />
          </Button>
        </div>
      </div>

      {discoveredConfigs.length > 0 ? (
        <details className="group mt-3 rounded-aurora-1 border border-aurora-border-strong bg-aurora-panel/60">
          <summary className="cursor-pointer px-3 py-2 text-xs font-semibold text-aurora-text-muted transition-colors hover:text-aurora-text-primary">
            Review scanned configs
          </summary>
          <div className="grid gap-2 border-t border-aurora-border-subtle p-2">
            {discoveredConfigs.map((server) => (
              <div
                key={`${server.source_client}:${server.name}:${server.source_path}`}
                className="min-w-0 rounded-aurora-1 border border-aurora-border-strong bg-aurora-panel/70 p-2.5"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <p className="truncate text-sm font-medium text-aurora-text-primary" title={server.name}>
                      {server.name}
                    </p>
                    <p className="mt-1 truncate text-xs text-aurora-text-muted" title={server.source_path}>
                      {server.source_client} / {server.transport === 'http' ? server.url_preview : server.command_preview}
                    </p>
                  </div>
                  <Badge variant="outline" status={server.already_configured ? 'success' : 'warn'}>
                    {server.already_configured ? 'configured' : server.tombstoned ? 'removed' : 'new'}
                  </Badge>
                </div>
                {server.tombstoned ? (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => onRestore(server)}
                    disabled={isImporting}
                    className={cn(gatewayActionTone(), 'mt-3 h-8 w-full hover:bg-aurora-hover-bg hover:text-aurora-text-primary')}
                  >
                    <Download className="mr-2 size-3.5" />
                    Restore
                  </Button>
                ) : !server.already_configured ? (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => onImport([server.name])}
                    disabled={isImporting}
                    className={cn(gatewayActionTone(), 'mt-3 h-8 w-full hover:bg-aurora-hover-bg hover:text-aurora-text-primary')}
                  >
                    <Download className="mr-2 size-3.5" />
                    Import
                  </Button>
                ) : null}
              </div>
            ))}
          </div>
        </details>
      ) : (
        <p className="mt-3 text-xs text-aurora-text-muted">No external MCP configs found.</p>
      )}
    </section>
  )
}
