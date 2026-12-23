'use client'

import { capabilityDescription, capabilityLabel, capabilityScopeLabel, capabilityValue } from '@/lib/gateway-capabilities'
import dynamic from 'next/dynamic'
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react'
import { useRouter, useSearchParams } from 'next/navigation'
import {
  RefreshCw,
  Pencil,
  Trash2,
  AlertTriangle,
  Clock,
  FileText,
  MessageSquare,
  BookOpen,
  Loader2,
  Search,
  Wrench,
  Settings,
  Power,
  SlidersHorizontal,
  Activity,
  Braces,
  Cpu,
  Globe,
  HardDrive,
  KeyRound,
  MemoryStick,
  Network,
  Terminal,
  AlignLeft,
  Sparkles,
  Copy,
  MoreHorizontal,
  Zap,
} from 'lucide-react'
import { toast } from 'sonner'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import {
  REMOVE_GATEWAY_CONFIRM_LABEL,
  REMOVE_GATEWAY_TITLE,
  removeGatewayDescription,
} from '@/components/gateway/gateway-confirmations'
import { AppHeader } from '@/components/app-header'
import { Button } from '@/components/ui/button'
import { Alert, AlertTitle, AlertDescription } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Switch } from '@/components/ui/switch'
import * as TabsPrimitive from '@radix-ui/react-tabs'
import { Tabs, TabsContent } from '@/components/ui/tabs'
import { OrbitBanner, OrbitButton, OrbitCard, OrbitPageHead } from '@/components/orbit/orbit-page'
import { serverStatus } from '@/components/gateway/servers-orbit-table'
import { Skeleton } from '@/components/ui/skeleton'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { ToolExposureTable } from '@/components/gateway/tool-exposure-table'
import { PrimitiveExposureTable } from '@/components/gateway/primitive-exposure-table'
import type { GatewaySaveRollback } from '@/components/gateway/gateway-form-dialog'
import { FirstToolCheck } from '@/components/gateway/first-tool-check'
import { firstToolCheckEndpoint } from '@/lib/api/first-tool-check'
import { TestResultPanel } from '@/components/gateway/test-result-panel'
import { CleanupResultPanel } from '@/components/gateway/cleanup-result-panel'
import { useGateway, useGatewayMutations, useProtectedMcpRoutes } from '@/lib/hooks/use-gateways'
import { useGatewayProbe } from '@/lib/hooks/use-gateway-probe'
import type { Gateway, CreateGatewayInput, UpdateGatewayInput } from '@/lib/types/gateway'
import { gatewayLabel } from '@/lib/gateway-label'
import {
  applyBulkExposureToDraft,
  buildExposurePolicyFromDraft,
  getDraftExposureSummary,
} from '@/lib/api/tool-exposure-draft'
import { cn, getErrorMessage } from '@/lib/utils'
import { buildGatewayClientConfig } from '@/lib/api/gateway-client-config'
import { upstreamOauthApi } from '@/lib/api/upstream-oauth-client'
import { openIsolatedOauthPopup } from '@/lib/oauth-popup'
import { useStableToolExposure } from '@/components/gateway/use-stable-tool-exposure'
import { GatewayEnabledSetting } from '@/components/gateway/gateway-enabled-setting'
import { ProtectedMcpRoutesPanel } from '@/components/gateway/protected-mcp-routes-panel'
import useSWR from 'swr'
import { fetchToolCalls, fetchGatewayUsageMetrics } from '@/lib/api/metrics-client'
import { LogsPageContent } from '@/components/logs/logs-page-content'
import { GatewayCompactCatalog } from '@/components/gateway/gateway-compact-catalog'
import { GatewayActivityPanels } from '@/components/gateway/gateway-activity-panels'
import { gatewayDisplayName } from '@/lib/gateway-display-name'
import { describeGatewayOperationalState, gatewayRecoverySummary } from '@/lib/gateway-operational-state'
import {
  DETAIL_NO_DATA,
  DETAIL_PANEL_GRID_STYLE,
  DETAIL_STAT_GRID_STYLE,
  DetailCard,
  DetailInset,
  DetailMiniList,
  DetailStatCard,
} from '@/components/gateway/gateway-detail-chrome'

const GatewayFormDialog = dynamic(
  () => import('@/components/gateway/gateway-form-dialog').then((module) => module.GatewayFormDialog),
  { ssr: false },
)

const EnvTextSurface = dynamic(
  () => import('@/components/ui/text-surface').then((module) => module.TextSurface),
  { ssr: false },
)

function SettingRow({
  title,
  description,
  checked,
  onCheckedChange,
  ariaLabel,
}: {
  title: string
  description: string
  checked: boolean
  onCheckedChange: (v: boolean) => void
  ariaLabel?: string
}) {
  return (
    <div className="flex items-start justify-between gap-4 rounded-lg border bg-aurora-control-surface/10 p-4">
      <div className="min-w-0">
        <p className="text-sm font-semibold text-aurora-text-primary">{title}</p>
        <p className="mt-1 text-sm text-aurora-text-muted">{description}</p>
      </div>
      <Switch aria-label={ariaLabel ?? title} checked={checked} onCheckedChange={onCheckedChange} />
    </div>
  )
}

interface GatewayDetailContentProps {
  gatewayId: string | null
}




function formatGatewayTimestamp(value: string | null | undefined): string {
  if (!value) {
    return 'Unknown'
  }

  const parsed = new Date(value)
  if (Number.isNaN(parsed.getTime())) {
    return value
  }

  return new Intl.DateTimeFormat('en-US', {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
    hour12: true,
    timeZone: 'UTC',
  }).format(parsed)
}

/** Missing or failed server: the page head plus one card that leads back to Servers. */
function DetailState({ crumb, title, message, onBack }: { crumb: string; title: string; message: string; onBack: () => void }) {
  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway', href: '/gateways' }, { label: crumb }]} />
      <div className="orbit-page" data-orbit-gateway data-gateway-detail-page>
        <OrbitPageHead eyebrow="Gateway · Server" title={title} sub={message} actions={<OrbitButton onClick={onBack}>Back to Servers</OrbitButton>} />
      </div>
    </>
  )
}

/**
 * The prototype's server detail page (`kind: 'detail'`): page head with the
 * server's endpoint and status, four stat tiles and Connection/Traffic cards on
 * Overview, then Catalog, Activity, Routes, Variables, Runtime and Logs tabs.
 */
export function ServerDetailPage({ gatewayId }: GatewayDetailContentProps) {
  const router = useRouter()
  const searchParams = useSearchParams()
  const { data: gateway, isLoading, isValidating, error, mutate: refreshGateway } = useGateway(gatewayId)
  const { data: protectedRoutes = [] } = useProtectedMcpRoutes()
  const usage = useSWR(gatewayId ? ['gateway-detail-calls', gatewayId] : null, () => fetchToolCalls({ window: '24h', upstream: gatewayId!, limit: 5 }), { revalidateOnFocus: false })
  const usageMetrics = useSWR(gatewayId ? ['gateway-detail-metrics', gatewayId] : null, () => fetchGatewayUsageMetrics('24h', gatewayId!), { revalidateOnFocus: false })
  const {
    testGateway,
    reloadGateway,
    updateGateway,
    removeGateway,
    setExposurePolicy,
    disableVirtualServer,
    disableGateway,
    enableVirtualServer,
    enableGateway,
    cleanupGateway,
    setVirtualServerSurface,
  } = useGatewayMutations()

  const { run: runProbe, close: closeProbe, result: testResult, isTesting } = useGatewayProbe(testGateway, gatewayId)
  const [isReloading, setIsReloading] = useState(false)
  const [isCleaningRuntime, setIsCleaningRuntime] = useState(false)
  const [isAggressiveCleanup, setIsAggressiveCleanup] = useState(false)
  const [editOpen, setEditOpen] = useState(false)
  const [removeConfirmationOpen, setRemoveConfirmationOpen] = useState(false)
  const [manageToolsMode, setManageToolsMode] = useState(false)
  const [exposureChangedRemotely, setExposureChangedRemotely] = useState(false)
  const exposureSnapshot = useRef<{ id?: string; signature: string }>({ signature: '' })
  const [draftSelectedToolNames, setDraftSelectedToolNames] = useState<string[]>([])
  const [selectedRowToolNames, setSelectedRowToolNames] = useState<string[]>([])
  const [isSavingExposure, setIsSavingExposure] = useState(false)
  const [exposureSaveError, setExposureSaveError] = useState<string | null>(null)
  const [inventorySearch, setInventorySearch] = useState('')
  const [inventoryFilter, setInventoryFilter] = useState<'tools' | 'resources' | 'prompts' | 'ui-resources'>('tools')
  const [envDraft, setEnvDraft] = useState('')
  const [headerMenuOpen, setHeaderMenuOpen] = useState(false)
  const [isStartingOauth, setIsStartingOauth] = useState(false)
  const [toolCheckOpen, setToolCheckOpen] = useState(false)
  const [catalogEditorOpen, setCatalogEditorOpen] = useState(false)
  const [activeTab, setActiveTab] = useState<'overview' | 'catalog' | 'activity' | 'routes' | 'runtime' | 'config' | 'settings' | 'warnings' | 'logs'>(searchParams.get('tab') === 'logs' ? 'logs' : 'overview')
  const [cleanupResult, setCleanupResult] = useState<{ gateway: Gateway; result: Awaited<ReturnType<typeof cleanupGateway>> } | null>(null)
  const [hasMounted, setHasMounted] = useState(false)
  const {
    signature: toolExposureSignature,
    allToolNames,
    currentExposedToolNames,
  } = useStableToolExposure(gateway?.discovery.tools ?? [])
  const toolCheckEndpoint = gateway ? firstToolCheckEndpoint(gateway) : undefined
  const isLabGateway = gateway?.source === 'in_process'
  const surfaceEntries = gateway?.surfaces
    ? ([
        ['cli', gateway.surfaces.cli],
        ['api', gateway.surfaces.api],
        ['mcp', gateway.surfaces.mcp],
      ] as const)
    : []
  const exposeAllTools =
    allToolNames.length > 0 && draftSelectedToolNames.length === allToolNames.length
  const displayedTools = useMemo(
    () => {
      const draftSet = new Set(draftSelectedToolNames)
      return (gateway?.discovery.tools ?? []).map((tool) => ({
        ...tool,
        exposed: draftSet.has(tool.name),
        matched_by: draftSet.has(tool.name) ? (exposeAllTools ? '*' : tool.name) : null,
      }))
    },
    [gateway?.discovery.tools, draftSelectedToolNames, exposeAllTools],
  )
  const clientConfigJson = useMemo(
    () => (gateway ? JSON.stringify(buildGatewayClientConfig(gateway), null, 2) : ''),
    [gateway],
  )

  useEffect(() => {
    setHasMounted(true)
  }, [])

  useEffect(() => {
    const previous = exposureSnapshot.current
    exposureSnapshot.current = { id: gateway?.id, signature: toolExposureSignature }
    if (previous.id === gateway?.id && manageToolsMode) {
      if (previous.signature !== toolExposureSignature) setExposureChangedRemotely(true)
      return
    }
    setDraftSelectedToolNames(currentExposedToolNames)
    setSelectedRowToolNames([])
    setManageToolsMode(false)
    setExposureChangedRemotely(false)
  }, [currentExposedToolNames, gateway?.id, toolExposureSignature, manageToolsMode])

  useEffect(() => {
    setEnvDraft(Object.entries(gateway?.config.env ?? {}).map(([key, value]) => `${key}=${value}`).join('\n'))
  }, [gateway?.config.env, gateway?.id])

  if (!gatewayId) {
    return (
      <DetailState
        crumb="Missing Server"
        title="No server selected"
        message="Open this page from the server list or provide a server id in the URL query string."
        onBack={() => router.push('/gateways')}
      />
    )
  }

  const handleTest = async () => {
    if (!gateway || !(gateway.enabled ?? true)) return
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
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to test server'))
    }
  }

  const handleReload = async () => {
    if (!gateway || gateway.source === 'in_process' || !(gateway.enabled ?? true)) return
    setIsReloading(true)
    try {
      const result = await reloadGateway(gateway.id)
      if (result.success) {
        toast.success(`Server reloaded: ${result.new_tool_count} tools discovered`)
      } else if (result.pending) {
        toast.info(result.message)
      } else {
        toast.error(result.message)
      }
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to reload server'))
    } finally {
      setIsReloading(false)
    }
  }

  const handleCopyConfig = async () => {
    try {
      await navigator.clipboard.writeText(clientConfigJson)
      toast.success('Configuration copied to clipboard')
    } catch {
      toast.error('Failed to copy configuration to clipboard')
    }
  }

  const handleSave = async (
    input: CreateGatewayInput | UpdateGatewayInput,
  ): Promise<GatewaySaveRollback | void> => {
    if (!gateway) return
    const previous = gateway
    const saved = await updateGateway(gateway.id, input as UpdateGatewayInput)
    return {
      commit: () => {
        if (saved.id === previous.id) return
        const params = new URLSearchParams(searchParams.toString())
        params.set('id', saved.id)
        router.replace(`/gateway/?${params.toString()}`, { scroll: false })
      },
    }
  }

  const handleDelete = async () => {
    if (!gateway) return
    try {
      await removeGateway(gateway.id)
      toast.success('Server removed successfully')
      router.push('/gateways')
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to remove server'))
    }
  }

  const confirmDelete = () => {
    setRemoveConfirmationOpen(false)
    void handleDelete()
  }

  const handleEnableGateway = async () => {
    if (!gateway) return
    try {
      if (gateway.source === 'in_process') {
        await enableVirtualServer(gateway.id)
      } else {
        await enableGateway(gateway.id)
      }
      toast.success('Server enabled. Catalog change sent to clients.')
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to update server state'))
    }
  }

  const handleDisableGateway = async () => {
    if (!gateway || !(gateway.enabled ?? true)) return

    try {
      if (gateway.source === 'in_process') {
        await disableVirtualServer(gateway.id)
      } else {
        await disableGateway(gateway.id)
      }
      toast.success('Server disabled. Catalog change sent and runtime cleanup requested.')
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to update server state'))
    }
  }

  const handleSurfaceToggle = async (surface: 'cli' | 'api' | 'mcp' | 'webui', enabled: boolean) => {
    if (!gateway || gateway.source !== 'in_process') return
    try {
      await setVirtualServerSurface(gateway.id, surface, enabled)
      toast.success(`Updated ${surface.toUpperCase()} surface`)
    } catch (error) {
      toast.error(getErrorMessage(error, `Failed to update ${surface} surface`))
    }
  }

  if (!hasMounted || isLoading) {
    return (
      <>
        <AppHeader breadcrumbs={[{ label: 'Gateway', href: '/gateways' }, { label: 'Loading...' }]} />
        <div className="orbit-page" data-orbit-gateway data-gateway-detail-page>
          <OrbitPageHead eyebrow="Gateway · Server" title={<Skeleton className="h-9 w-56" />} />
          <div className="gw-stats">{[0, 1, 2, 3].map((key) => <Skeleton key={key} className="h-[76px] rounded-[18px]" />)}</div>
          <Skeleton className="h-[320px] w-full rounded-[24px]" />
        </div>
      </>
    )
  }

  if (!gateway) {
    return (
      <DetailState
        crumb="Error"
        title="Failed to load server"
        message={error?.message || 'Server not found'}
        onBack={() => router.push('/gateways')}
      />
    )
  }

  const hasDraftChanges =
    draftSelectedToolNames.length !== currentExposedToolNames.length ||
    draftSelectedToolNames.some((toolName) => !currentExposedToolNames.includes(toolName))
  const exposureSummary = getDraftExposureSummary(allToolNames, draftSelectedToolNames)
  const resourceExposureEnabled = gateway.config.proxy_resources ?? true
  const promptExposureEnabled = gateway.config.proxy_prompts ?? true
  const skillExposureEnabled = gateway.config.proxy_skills ?? false
  const skillSupportLabel =
    gateway.status.supports_skills === true
      ? 'Supported'
      : gateway.status.supports_skills === false
        ? 'Not advertised'
        : 'Unknown'
  const toolsTabLabel = isLabGateway ? 'Actions' : 'Tools'
  const runtimeAgeLabel = gateway.status.age_seconds
    ? gateway.status.age_seconds < 60
      ? `${gateway.status.age_seconds}s old`
      : gateway.status.age_seconds < 3600
        ? `${Math.floor(gateway.status.age_seconds / 60)}m old`
        : gateway.status.age_seconds < 86400
          ? `${Math.floor(gateway.status.age_seconds / 3600)}h old`
          : `${Math.floor(gateway.status.age_seconds / 86400)}d old`
    : null

  const handleCleanupRuntime = async (aggressive: boolean, dryRun: boolean) => {
    if (!gateway || gateway.source === 'in_process') return
    const previousAggressive = isAggressiveCleanup
    setIsCleaningRuntime(true)
    setIsAggressiveCleanup(aggressive)
    try {
      const result = await cleanupGateway(gateway.id, aggressive, dryRun)
      setCleanupResult({ gateway, result })
      const totalMatched =
        (result.gateway_matched ?? result.gateway_killed) +
        (result.local_matched ?? result.local_killed) +
        (result.aggressive_matched ?? result.aggressive_killed)
      const totalKilled =
        result.gateway_killed + result.local_killed + result.aggressive_killed
      if (dryRun) {
        toast.success(
          aggressive
            ? `Aggressive runtime cleanup preview completed. ${totalMatched} processes matched.`
            : `Runtime cleanup preview completed. ${totalMatched} processes matched.`,
        )
      } else {
        toast.success(
          aggressive
            ? `Aggressive runtime cleanup completed. ${totalKilled} processes terminated.`
            : `Runtime cleanup completed. ${totalKilled} processes terminated.`,
        )
      }
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to clean up runtime'))
    } finally {
      setIsCleaningRuntime(false)
      setIsAggressiveCleanup(previousAggressive)
    }
  }

  const handleExposeAllChange = (checked: boolean) => {
    if (!manageToolsMode) {
      return
    }
    setDraftSelectedToolNames(checked ? [...allToolNames].sort((left, right) => left.localeCompare(right)) : [])
    setSelectedRowToolNames([])
    setExposureSaveError(null)
  }

  const handleBulkEnableSelected = (toolNames: string[]) => {
    setDraftSelectedToolNames((current) => applyBulkExposureToDraft(current, toolNames, true))
    setSelectedRowToolNames([])
    setExposureSaveError(null)
  }

  const handleBulkDisableSelected = (toolNames: string[]) => {
    setDraftSelectedToolNames((current) => applyBulkExposureToDraft(current, toolNames, false))
    setSelectedRowToolNames([])
    setExposureSaveError(null)
  }

  const handleCancelExposureDraft = () => {
    setDraftSelectedToolNames(currentExposedToolNames)
    setSelectedRowToolNames([])
    setManageToolsMode(false)
    setExposureSaveError(null)
  }

  const handleSaveExposureDraft = async () => {
    setIsSavingExposure(true)
    setExposureSaveError(null)
    try {
      const policy = buildExposurePolicyFromDraft(allToolNames, draftSelectedToolNames)
      await setExposurePolicy(gateway.id, policy)
      toast.success('Tool exposure updated successfully')
      setManageToolsMode(false)
      setSelectedRowToolNames([])
    } catch (error) {
      const message = getErrorMessage(error, 'Failed to update tool exposure')
      setExposureSaveError(`Could not save these exposure changes. Your draft is still local. ${message}`)
      toast.error(message)
    } finally {
      setIsSavingExposure(false)
    }
  }

  const handleProxyResourcesToggle = async (enabled: boolean) => {
    try {
      await updateGateway(gateway.id, {
        config: {
          proxy_resources: enabled,
        },
      })
      toast.success(enabled ? 'Resource exposure enabled' : 'Resource exposure disabled')
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to update resource exposure'))
    }
  }

  const handleProxyPromptsToggle = async (enabled: boolean) => {
    try {
      await updateGateway(gateway.id, {
        config: {
          proxy_prompts: enabled,
        },
      })
      toast.success(enabled ? 'Prompt exposure enabled' : 'Prompt exposure disabled')
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to update prompt exposure'))
    }
  }

  const handleProxySkillsToggle = async (enabled: boolean) => {
    try {
      await updateGateway(gateway.id, {
        config: {
          proxy_skills: enabled,
        },
      })
      toast.success(enabled ? 'Agent Skills trusted and enabled' : 'Agent Skills disabled')
    } catch (error) {
      toast.error(getErrorMessage(error, 'Failed to update Agent Skills trust'))
    }
  }

  const handleOauthReconnect = async () => {
    if (!gateway.config.url) return
    const authTab = openIsolatedOauthPopup()
    setIsStartingOauth(true)
    try {
      const probe = await upstreamOauthApi.probe(gateway.config.url, undefined, gateway.name)
      if (!probe.oauth_discovered || !probe.upstream) {
        authTab?.close()
        toast.error('This server does not advertise an OAuth authorization flow.')
        return
      }
      const { authorization_url } = await upstreamOauthApi.start(probe.upstream)
      if (!authTab || authTab.closed) {
        toast.error('The OAuth tab was blocked. Allow popups and try again.')
        return
      }
      authTab.location.href = authorization_url
      toast.success('OAuth authorization opened in a new tab.')
    } catch (error) {
      authTab?.close()
      toast.error(getErrorMessage(error, 'Failed to start OAuth authorization'))
    } finally {
      setIsStartingOauth(false)
    }
  }

  const isEnabledForActions = gateway.enabled ?? true
  const headerActions = (
    <>
      {gateway.transport === 'http' && gateway.config.oauth_enabled ? (
        <OrbitButton icon={isStartingOauth ? <Loader2 className="animate-spin" /> : <KeyRound />} onClick={handleOauthReconnect} disabled={isStartingOauth} aria-label="Refresh OAuth authorization" title="Refresh OAuth authorization">OAuth</OrbitButton>
      ) : null}
      {!isLabGateway ? (
        <OrbitButton icon={isTesting ? <Loader2 className="animate-spin" /> : <Zap />} onClick={handleTest} disabled={isTesting || !isEnabledForActions} aria-label="Test server" title="Test connection">Test</OrbitButton>
      ) : null}
      {!isLabGateway ? (
        <OrbitButton icon={<RefreshCw className={isReloading ? 'animate-spin' : undefined} />} onClick={handleReload} disabled={isReloading || !isEnabledForActions} aria-label="Reload server" title="Reload server">Reload</OrbitButton>
      ) : null}
      <OrbitButton icon={<Pencil />} onClick={() => setEditOpen(true)} aria-label="Edit server" title="Edit server">Edit</OrbitButton>
      <OrbitButton icon={<Trash2 />} onClick={() => setRemoveConfirmationOpen(true)} aria-label="Remove server" title="Remove server">Remove</OrbitButton>
      <span className="relative">
        <button type="button" className="orbit-icon-btn" onClick={() => setHeaderMenuOpen((open) => !open)} aria-label="More server actions" aria-expanded={headerMenuOpen} title="More actions"><MoreHorizontal size={16} aria-hidden="true" /></button>
        {headerMenuOpen ? (
          <div className="absolute right-0 top-10 z-50 min-w-48 rounded-lg border border-aurora-border-strong bg-aurora-panel-strong p-1.5 shadow-[var(--aurora-shadow-strong)]">
            <button type="button" onClick={() => { setActiveTab('logs'); setHeaderMenuOpen(false) }} aria-label="View server logs" className="flex w-full items-center gap-2 rounded-md px-2.5 py-2 text-left text-xs text-aurora-text-muted hover:bg-aurora-hover-bg hover:text-aurora-text-primary"><AlignLeft size={13}/>View in Logs</button>
            <button type="button" onClick={() => { setHeaderMenuOpen(false); router.push(`/create?gateway=${encodeURIComponent(gateway.id)}&intent=generate-skill`) }} aria-label="Generate skill" title="Generate SKILL.md from this server's schema" className="flex w-full items-center gap-2 rounded-md px-2.5 py-2 text-left text-xs text-aurora-accent-pink hover:bg-aurora-hover-bg"><Sparkles size={13}/>Generate skill</button>
            <button type="button" onClick={() => { setActiveTab('settings'); setHeaderMenuOpen(false) }} className="flex w-full items-center gap-2 rounded-md px-2.5 py-2 text-left text-xs text-aurora-text-muted hover:bg-aurora-hover-bg hover:text-aurora-text-primary"><Settings size={13}/>Server settings</button>
            <button type="button" onClick={() => { void handleCopyConfig(); setHeaderMenuOpen(false) }} className="flex w-full items-center gap-2 rounded-md px-2.5 py-2 text-left text-xs text-aurora-text-muted hover:bg-aurora-hover-bg hover:text-aurora-text-primary"><Copy size={13}/>Copy client config</button>
          </div>
        ) : null}
      </span>
    </>
  )

  const updatedAtLabel = formatGatewayTimestamp(gateway.updated_at)
  const isEnabled = gateway.enabled ?? true
  const operationalStatus = describeGatewayOperationalState(gateway)
  const displayName = gateway.display_name?.trim() ? gatewayLabel(gateway) : gatewayDisplayName(gateway.name)
  const transportLabel =
    gateway.transport === 'http' ? 'HTTP' : gateway.transport === 'stdio' ? 'STDIO' : 'IN-PROCESS'
  /*
    Mock: dProcRows / dMetaRows on the detail Overview tab. Same label
    vocabulary, our data. Fields the gateway API does not return — the
    upstream's serverInfo version and the negotiated protocolVersion — dash.
  */
  const httpOrigin = (() => {
    if (!gateway.config.url) return DETAIL_NO_DATA
    try {
      return new URL(gateway.config.url).origin
    } catch {
      return DETAIL_NO_DATA
    }
  })()
  const runtimeFactRows =
    gateway.transport === 'stdio'
      ? [
          { label: 'Command', value: gateway.config.command || DETAIL_NO_DATA },
          { label: 'Args', value: gateway.config.args?.join(' ') || DETAIL_NO_DATA },
          {
            label: 'PID / PGID',
            value: `${gateway.status.pid ?? DETAIL_NO_DATA} / ${gateway.status.pgid ?? DETAIL_NO_DATA}`,
          },
          { label: 'Uptime', value: runtimeAgeLabel?.replace(' old', '') ?? DETAIL_NO_DATA },
          {
            label: 'Runtime snapshot',
            value: gateway.status.runtime_state_path ?? DETAIL_NO_DATA,
          },
        ]
      : [
          { label: 'Endpoint', value: gateway.config.url || DETAIL_NO_DATA },
          { label: 'Origin', value: httpOrigin },
          {
            label: 'Auth',
            value: gateway.config.oauth_enabled
              ? 'OAuth'
              : gateway.config.bearer_token_env
                ? `Bearer · ${gateway.config.bearer_token_env}`
                : 'None',
          },
          {
            label: 'Runtime snapshot',
            value: gateway.status.runtime_state_path ?? DETAIL_NO_DATA,
          },
        ]
  const serverMetadataRows = [
    {
      label: 'serverInfo.name / version',
      value: `${gateway.status.server_name ?? gateway.name} · ${gateway.status.server_version ?? DETAIL_NO_DATA}`,
    },
    { label: 'protocolVersion', value: gateway.status.protocol_version ?? DETAIL_NO_DATA },
    {
      label: 'Health',
      value: <div className="space-y-2"><span>{operationalStatus.label} · {gatewayRecoverySummary(operationalStatus)}</span>{operationalStatus.needsAttention ? <><Button variant="outline" size="sm" onClick={() => setEditOpen(true)}>Review connection settings</Button><details className="text-left"><summary className="cursor-pointer rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">Technical diagnostics</summary><p className="mt-2 whitespace-pre-wrap break-words text-xs text-aurora-text-muted">{operationalStatus.reason}</p></details></> : null}</div>,
    },
    { label: 'origin', value: gateway.status.origin ?? 'server-managed' },
    {
      label: 'imported_from',
      value: gateway.config.imported_from
        ? `${gateway.config.imported_from.client} · ${gateway.config.imported_from.path}`
        : `${DETAIL_NO_DATA}  (manual entry)`,
    },
    {
      label: 'oauth_enabled / bearer_token_env',
      value: `${gateway.config.oauth_enabled ? 'true' : 'false'} · ${gateway.config.bearer_token_env ?? DETAIL_NO_DATA}`,
    },
    {
      label: 'proxy_resources / proxy_prompts / proxy_skills',
      value: `${resourceExposureEnabled ? 'true' : 'false'} · ${promptExposureEnabled ? 'true' : 'false'} · ${skillExposureEnabled ? 'true' : 'false'}`,
    },
    {
      label: 'skills extension / trust',
      value: `${skillSupportLabel} · ${skillExposureEnabled ? 'trusted' : 'not trusted'}`,
    },
    {
      label: 'reconciled_at',
      value: gateway.status.reconciled_at
        ? formatGatewayTimestamp(gateway.status.reconciled_at)
        : DETAIL_NO_DATA,
    },
    { label: 'updated_at', value: gateway.updated_at ? updatedAtLabel : DETAIL_NO_DATA },
  ]
  const endpointDisplay =
    gateway.transport === 'http'
      ? (gateway.config.url ?? '')
      : isLabGateway
        ? gateway.config.url ?? 'Lab-managed server configuration'
        : [gateway.config.command, ...(gateway.config.args ?? [])].join(' ')

  const authLabel = gateway.config.oauth_enabled
    ? 'OAuth'
    : gateway.config.bearer_token_env
      ? `Bearer · ${gateway.config.bearer_token_env}`
      : isLabGateway ? 'Labby-managed' : 'No auth'
  const statusBadge = serverStatus(gateway)
  const toolsValue = capabilityValue(gateway.status, 'tools')
  const routeCount = protectedRoutes.filter((route) => route.upstream === gateway.id || route.upstream === gateway.name).length
  const catalogCount = gateway.status.capability_observation && ['tools', 'resources', 'prompts'].some(kind => capabilityValue(gateway.status, kind as 'tools' | 'resources' | 'prompts').state !== 'known')
    ? '…' : ['tools', 'resources', 'prompts'].reduce((sum, kind) => sum + (capabilityValue(gateway.status, kind as 'tools' | 'resources' | 'prompts').discovered ?? 0), 0)
  const connectionFields: Array<{ label: string; value: ReactNode; mono?: boolean }> = [
    ...runtimeFactRows.map((row) => ({ ...row, mono: ['Endpoint', 'Command', 'Args', 'Origin', 'Runtime snapshot'].includes(row.label) })),
    { label: 'Transport', value: <>{transportLabel}{capabilityScopeLabel(gateway.status) ? ` · ${capabilityScopeLabel(gateway.status)}` : ''}</> },
    { label: 'Server version', value: gateway.status.server_name ? `${gateway.status.server_name} ${gateway.status.server_version ?? DETAIL_NO_DATA}` : gateway.status.server_version ?? DETAIL_NO_DATA },
    { label: 'Protocol', value: gateway.status.protocol_version ?? DETAIL_NO_DATA, mono: true },
    { label: 'Health', value: serverMetadataRows.find((row) => row.label === 'Health')?.value },
  ]
  const tabs: Array<{ value: typeof activeTab; label: string; count?: ReactNode }> = [
    { value: 'overview', label: 'Overview' },
    { value: 'catalog', label: 'Catalog', count: catalogCount },
    { value: 'activity', label: 'Activity', count: usage.data?.filtered },
    { value: 'routes', label: 'Routes', count: routeCount },
    { value: 'config', label: 'Variables' },
    { value: 'runtime', label: 'Runtime' },
    { value: 'logs', label: 'Logs' },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway', href: '/gateways' }, { label: displayName }]} />

      <div className="orbit-page min-w-0" data-orbit-gateway data-gateway-detail-page>
        <OrbitPageHead
          eyebrow="Gateway · Server"
          title={<span className="gw-title-mono" title={gateway.name}>{displayName}</span>}
          sub={
            <span className="inline-flex min-w-0 flex-wrap items-center gap-1.5">
              <button
                type="button"
                className="orbit-mono inline-flex min-w-0 items-center gap-1.5 text-left hover:text-aurora-accent-strong"
                onClick={async () => {
                  try {
                    await navigator.clipboard.writeText(endpointDisplay)
                    toast.success('Copied to clipboard')
                  } catch {
                    toast.error('Failed to copy to clipboard')
                  }
                }}
                aria-label={gateway.transport === 'http' ? 'Copy HTTP target' : 'Copy command'}
                title={endpointDisplay}
              >
                {gateway.transport === 'http' ? <Globe size={13} aria-hidden="true" /> : <Terminal size={13} aria-hidden="true" />}
                <span className="break-all">{endpointDisplay || transportLabel}</span>
              </button>
              <span aria-hidden="true">·</span>
              <span>{authLabel}</span>
            </span>
          }
          badge={{ tone: statusBadge.tone, label: statusBadge.label, pulse: statusBadge.label === 'Discovering' }}
          actions={headerActions}
        />

        {error ? (
          <OrbitBanner
            title="Connection status may be out of date."
            action={<OrbitButton disabled={isValidating} onClick={() => { void refreshGateway().catch(() => undefined) }}>{isValidating ? 'Refreshing connection status…' : 'Retry connection status'}</OrbitButton>}
          >
            Showing the last successful server snapshot. {getErrorMessage(error, 'The latest status refresh failed.')}
          </OrbitBanner>
        ) : null}
        {!isEnabled ? (
          <OrbitBanner title="Server disabled.">This server is excluded from the active catalog. Clients should no longer see its tools, resources, or prompts until you re-enable it.</OrbitBanner>
        ) : null}
        {operationalStatus.kind === 'degraded' ? (
          <OrbitBanner title={`${operationalStatus.label}.`} action={<OrbitButton onClick={() => setEditOpen(true)}>Review connection settings</OrbitButton>}>{gatewayRecoverySummary(operationalStatus)}</OrbitBanner>
        ) : null}
        {gateway.warnings.length > 0 ? (
          <OrbitBanner title={`${gateway.warnings.length} warning${gateway.warnings.length === 1 ? '' : 's'}.`} action={<OrbitButton onClick={() => setActiveTab('warnings')}>Open warnings</OrbitButton>}>{gateway.warnings[0].message}</OrbitBanner>
        ) : null}

        <Tabs value={activeTab} onValueChange={(value) => setActiveTab(value as typeof activeTab)} className="gap-4">
          <TabsPrimitive.List className="gw-tabs" aria-label="Server detail sections">
            {tabs.map((tab) => (
              <TabsPrimitive.Trigger key={tab.value} value={tab.value} className="gw-tab">
                {tab.label}
                {tab.count === undefined || tab.count === null ? null : <span className="gw-tab-count">{tab.count}</span>}
              </TabsPrimitive.Trigger>
            ))}
            {activeTab === 'settings' ? <TabsPrimitive.Trigger value="settings" className="gw-tab">Settings</TabsPrimitive.Trigger> : null}
            {gateway.warnings.length > 0 ? <TabsPrimitive.Trigger value="warnings" className="gw-tab gw-tab-warn">Warnings<span className="gw-tab-count">{gateway.warnings.length}</span></TabsPrimitive.Trigger> : null}
          </TabsPrimitive.List>

          <TabsContent value="overview">
            <div className="flex flex-col gap-4">
              <div className="gw-stats">
                <div className="gw-mini" title="Retained upstream calls · last 24h">
                  <span className="gw-eyebrow">Calls · 24 h</span>
                  <span className="gw-metric">{usage.data?.filtered ?? DETAIL_NO_DATA}</span>
                  <span className="gw-meta">{usage.data ? `${usage.data.analytics.failed} failed` : 'last 24 h'}</span>
                </div>
                <div className="gw-mini" title="Median retained call duration over the last 24 hours">
                  <span className="gw-eyebrow">p50</span>
                  <span className="gw-metric">{usageMetrics.data ? `${usageMetrics.data.p50_elapsed_ms} ms` : DETAIL_NO_DATA}</span>
                  <span className="gw-meta">last 24 h</span>
                </div>
                <div className="gw-mini" title="95th-percentile retained call duration over the last 24 hours">
                  <span className="gw-eyebrow">p95</span>
                  <span className="gw-metric">{usageMetrics.data ? `${usageMetrics.data.p95_elapsed_ms} ms` : DETAIL_NO_DATA}</span>
                  <span className="gw-meta">last 24 h</span>
                </div>
                <button type="button" className="gw-mini" onClick={() => setActiveTab('catalog')} aria-label="Open catalog" title={capabilityDescription(gateway.status, 'tools')}>
                  <span className="gw-eyebrow">{toolsTabLabel}</span>
                  <span className="gw-metric">{capabilityLabel(gateway.status, 'tools')}</span>
                  <span className="gw-meta">
                    {(['resources', 'prompts', 'skills'] as const).map((kind, index) => (
                      <span key={kind}>{index > 0 ? ' · ' : ''}<span>{kind === 'resources' ? 'Resources' : kind === 'prompts' ? 'Prompts' : 'Skills'}</span> {capabilityLabel(gateway.status, kind)}</span>
                    ))}
                    {toolsValue.state === 'known' && (toolsValue.exposed ?? 0) === 0 && (toolsValue.discovered ?? 0) > 0 ? <span className="text-aurora-accent-pink"> · Enable</span> : null}
                  </span>
                </button>
              </div>
              <div className="gw-kv-grid">
                <OrbitCard title={<span className="gw-eyebrow">Connection</span>}>
                  <div className="gw-fields">
                    {connectionFields.map((field) => (
                      <div key={field.label} className="gw-field"><span>{field.label}</span><span className={field.mono ? 'orbit-mono' : undefined}>{field.value}</span></div>
                    ))}
                  </div>
                </OrbitCard>
                <GatewayActivityPanels data={usage.data} metrics={usageMetrics.data} error={usage.error} metricsError={usageMetrics.error} isLoading={usage.isLoading} onRetry={() => { void usage.mutate(); void usageMetrics.mutate() }} onOpenActivity={(callId) => router.push(`/usage?upstream=${encodeURIComponent(gateway.id)}${callId ? `&focus=${encodeURIComponent(callId)}` : ''}`)} />
              </div>
            </div>
          </TabsContent>


          <TabsContent value="catalog">
            <GatewayCompactCatalog gateway={gateway} onSave={(config) => config.expose_tools ? setExposurePolicy(gateway.id, buildExposurePolicyFromDraft(allToolNames, config.expose_tools)) : updateGateway(gateway.id, { config })} onAdvanced={() => setCatalogEditorOpen((value) => !value)} />
            {catalogEditorOpen ? <div className="mt-3.5 space-y-3.5">
              <DetailCard padding="14px 20px 16px">
                <div className="space-y-3">
                  <div className="relative">
                    <Search className="absolute left-3 top-1/2 size-4 -translate-y-1/2 text-aurora-text-muted" />
                    <input
                      value={inventorySearch}
                      onChange={(event) => setInventorySearch(event.target.value)}
                      placeholder={`Search ${inventoryFilter}...`}
                      name="catalog-search"
                      aria-label="Search tools, resources, and prompts"
                      className="flex h-10 w-full rounded-md border bg-aurora-page-bg px-3 py-1 pl-9 text-sm shadow-xs outline-none transition-colors focus-visible:border-[var(--aurora-accent-primary)] focus-visible:ring-[3px] focus-visible:ring-[var(--aurora-accent-primary)]/34"
                    />
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5">
                    {([
                      ['tools', toolsTabLabel, Wrench, capabilityValue(gateway.status, 'tools').state === 'known' ? capabilityValue(gateway.status, 'tools').discovered : '…'],
                      ['prompts', 'Prompts', MessageSquare, capabilityValue(gateway.status, 'prompts').state === 'known' ? capabilityValue(gateway.status, 'prompts').discovered : '…'],
                      ['resources', 'Resources', FileText, capabilityValue(gateway.status, 'resources').state === 'known' ? capabilityValue(gateway.status, 'resources').discovered : '…'],
                      ['ui-resources', 'UI Resources', Braces, gateway.config.proxy_apps ? 1 : 0],
                    ] as const).map(([value, label, Icon, count]) => (
                      <button
                        key={value}
                        type="button"
                        onClick={() => setInventoryFilter(value)}
                        className={cn(
                          'inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1.5 text-[13px] font-medium transition-colors',
                          inventoryFilter === value
                            ? 'border-aurora-accent-primary/28 bg-[linear-gradient(180deg,rgba(16,35,48,0.96),rgba(11,25,35,0.98))] text-aurora-text-primary shadow-[var(--aurora-active-glow)]'
                            : 'border-aurora-border-strong bg-aurora-page-bg text-aurora-text-muted',
                        )}
                        aria-pressed={inventoryFilter === value}
                        aria-label={label}
                        title={label}
                      >
                        <Icon className="size-3.5" />
                        <Badge variant="secondary" className="rounded-full px-2 py-0.5 text-[11px]">{count}</Badge>
                      </button>
                    ))}
                    {inventoryFilter === 'tools' ? (
                      <Button
                        type="button"
                        variant="outline"
                        size="icon"
                        onClick={() => setManageToolsMode((current) => !current)}
                        className={cn(
                          'size-8 rounded-full',
                          manageToolsMode
                            ? 'border-aurora-accent-primary/28 bg-[linear-gradient(180deg,rgba(16,35,48,0.96),rgba(11,25,35,0.98))] text-aurora-text-primary shadow-[var(--aurora-active-glow)]'
                            : 'border-aurora-border-strong bg-aurora-page-bg text-aurora-text-muted',
                        )}
                        aria-pressed={manageToolsMode}
                        aria-label="Manage tools"
                        title="Manage tools"
                      >
                        <SlidersHorizontal className="size-3.5" />
                      </Button>
                    ) : null}
                    {gateway.warnings.length > 0 ? (
                      <Tooltip>
                        <TooltipTrigger asChild>
                          <Button
                            type="button"
                            variant="outline"
                            size="icon"
                            onClick={() => setActiveTab('warnings')}
                            className="size-8 rounded-full border-aurora-warn/30 bg-aurora-warn/10 text-aurora-warn hover:bg-aurora-warn/14 hover:text-aurora-warn"
                            aria-label={`Open warnings (${gateway.warnings.length})`}
                            title={`Open warnings (${gateway.warnings.length})`}
                          >
                            <AlertTriangle className="size-3.5" />
                          </Button>
                        </TooltipTrigger>
                        <TooltipContent side="bottom" className="max-w-xs">
                          {gateway.warnings[0].message}
                          {gateway.warnings.length > 1 && (
                            <span className="block mt-1 text-xs opacity-70">+{gateway.warnings.length - 1} more — see Warnings tab</span>
                          )}
                        </TooltipContent>
                      </Tooltip>
                    ) : null}
                  </div>
                </div>
              </DetailCard>

              {inventoryFilter === 'tools' ? (
                <DetailCard padding="14px 20px 16px">
                  <div className="mb-4 flex items-center gap-2">
                    <Wrench className="size-4 text-aurora-text-muted" />
                    <h2 className="text-lg font-semibold">{toolsTabLabel}</h2>
                  </div>
                  {gateway.status.capability_observation && displayedTools.length === 0 && capabilityValue(gateway.status, 'tools').state !== 'known' ? <p role="status" className="text-xs text-aurora-text-muted">{capabilityLabel(gateway.status, 'tools')}. Refresh discovery to load tools.</p> : null}
                  {manageToolsMode && exposureChangedRemotely ? (
                    <Alert variant="warn" className="mb-4">
                      <AlertTriangle />
                      <AlertTitle>Tool catalog or exposure changed while you were editing</AlertTitle>
                      <AlertDescription>Your draft is preserved. Review the current catalog before saving, or cancel to use the latest server exposure.</AlertDescription>
                    </Alert>
                  ) : null}
                  <ToolExposureTable
                    emptyLabel={capabilityValue(gateway.status, 'tools').state !== 'known' ? capabilityLabel(gateway.status, 'tools') : capabilityValue(gateway.status, 'tools').discovered ? 'Catalog entries are unavailable. Refresh discovery.' : 'No tools discovered'}
                    tools={displayedTools}
                    exposureLabel={exposureSummary.label}
                    exposeAll={exposeAllTools}
                    manageMode={manageToolsMode}
                    hasDraftChanges={hasDraftChanges}
                    isSaving={isSavingExposure}
                    selectedRowToolNames={selectedRowToolNames}
                    currentExposedToolNames={currentExposedToolNames}
                    draftSelectedToolNames={draftSelectedToolNames}
                    saveErrorMessage={exposureSaveError}
                    onExposeAllChange={handleExposeAllChange}
                    onManageModeChange={setManageToolsMode}
                    onRowSelectionChange={setSelectedRowToolNames}
                    onBulkEnableSelected={handleBulkEnableSelected}
                    onBulkDisableSelected={handleBulkDisableSelected}
                    onSaveChanges={handleSaveExposureDraft}
                    onCancelChanges={handleCancelExposureDraft}
                    searchValue={inventorySearch}
                    onSearchValueChange={setInventorySearch}
                    hideSearchAndFilterControls
                    hideManageModeToggle
                  />
                </DetailCard>
              ) : null}

              {inventoryFilter === 'resources' ? (
                <PrimitiveExposureTable
                  key={`${gateway.id}:resources`}
                  title="Discovered MCP Resources"
                  description="Search and manage which upstream resources are exposed through this server."
                  searchPlaceholder="Search resources"
                  manageLabel="Manage resources"
                  emptyLabel={capabilityValue(gateway.status, 'resources').state !== 'known' ? capabilityLabel(gateway.status, 'resources') : capabilityValue(gateway.status, 'resources').discovered ? 'Catalog entries are unavailable. Refresh discovery.' : 'No resources discovered'}
                  exposureEnabled={resourceExposureEnabled}
                  icon={FileText}
                  items={gateway.discovery.resources.map((resource) => ({
                    name: resource.name,
                    selectionId: resource.uri,
                    description: resource.description,
                    secondary: resource.uri,
                    exposed: resource.exposed ?? false,
                  }))}
                  searchValue={inventorySearch}
                  onSearchValueChange={setInventorySearch}
                  onSaveSelection={async (selectedNames) => {
                    try {
                      await updateGateway(gateway.id, {
                        config: {
                          expose_resources: selectedNames,
                        },
                      })
                      toast.success('Resource exposure updated.')
                    } catch (error) {
                      toast.error(getErrorMessage(error, 'Failed to update resource exposure'))
                      throw error
                    }
                  }}
                />
              ) : null}

              {inventoryFilter === 'prompts' ? (
                <PrimitiveExposureTable
                  key={`${gateway.id}:prompts`}
                  title="Discovered MCP Prompts"
                  description="Search and manage which upstream prompts are exposed through this server."
                  searchPlaceholder="Search prompts"
                  manageLabel="Manage prompts"
                  emptyLabel={capabilityValue(gateway.status, 'prompts').state !== 'known' ? capabilityLabel(gateway.status, 'prompts') : capabilityValue(gateway.status, 'prompts').discovered ? 'Catalog entries are unavailable. Refresh discovery.' : 'No prompts discovered'}
                  exposureEnabled={promptExposureEnabled}
                  icon={MessageSquare}
                  items={gateway.discovery.prompts.map((prompt) => ({
                    name: prompt.name,
                    description: prompt.description,
                    secondary:
                      prompt.arguments && prompt.arguments.length > 0
                        ? `${prompt.arguments.length} arg${prompt.arguments.length === 1 ? '' : 's'}`
                        : undefined,
                    exposed: prompt.exposed ?? false,
                  }))}
                  searchValue={inventorySearch}
                  onSearchValueChange={setInventorySearch}
                  onSaveSelection={async (selectedNames) => {
                    try {
                      await updateGateway(gateway.id, {
                        config: {
                          expose_prompts: selectedNames,
                        },
                      })
                      toast.success('Prompt exposure updated.')
                    } catch (error) {
                      toast.error(getErrorMessage(error, 'Failed to update prompt exposure'))
                      throw error
                    }
                  }}
                />
              ) : null}
              {inventoryFilter === 'ui-resources' ? (
                <DetailCard padding="18px 20px">
                  <div className="flex items-center gap-2"><Braces className="size-4 text-aurora-accent-primary"/><h2 className="text-lg font-semibold">UI Resources</h2></div>
                  <p className="mt-2 text-sm text-aurora-text-muted">{gateway.config.proxy_apps ? 'UI resource proxying is enabled, but no individual UI resources were returned.' : 'Nothing of this type discovered.'}</p>
                </DetailCard>
              ) : null}
            </div> : null}
            {toolCheckEndpoint ? (
              <DetailCard padding="18px 20px" className="mt-4">
                {toolCheckOpen ? <FirstToolCheck server={gateway.name} endpoint={toolCheckEndpoint} /> : (
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <p className="text-sm text-aurora-text-muted">Approve one read-only tool call to confirm this server works. It completes the first-use step.</p>
                    <Button variant="outline" onClick={() => setToolCheckOpen(true)}>Verify a tool call</Button>
                  </div>
                )}
              </DetailCard>
            ) : null}
          </TabsContent>

          <TabsContent value="config">
            <DetailCard padding="0" className="overflow-hidden border-aurora-accent-primary/40">
              <div className="flex h-12 items-center justify-between border-b border-aurora-border-subtle px-4" style={{ background: 'var(--gw0-0_38)' }}>
                <div className="flex items-center gap-2 text-xs text-aurora-text-muted"><span>{gateway.name}</span><span>/</span><strong className="text-aurora-text-primary">.env</strong><Badge variant="outline" className="text-[9px] uppercase">Virtual</Badge></div>
                <div className="flex gap-2"><Button variant="outline" size="sm" className="h-[26px] rounded-lg px-2 text-[11px]" title="Values are hidden; use Edit server to replace variables" disabled>Revert</Button><Button size="sm" className="h-[26px] rounded-lg px-2 text-[11px]" title="Values are hidden; use Edit server to replace variables" disabled>Save &amp; Restart</Button></div>
              </div>
              <div className="gateway-env-editor h-[380px]" style={{ background: 'var(--gw1-0_62)' }}>
                <EnvTextSurface path={`${gateway.name}/.env`} value={envDraft || '# Environment values are not returned by the gateway API.\n# Use Edit server to replace variables safely.'} mode="view" language="dotenv" embedded showToolbar={false}/>
              </div>
              <div className="flex h-8 items-center justify-between border-t border-aurora-border-subtle px-4 text-[10px] text-aurora-text-muted"><span>Values hidden</span><span>Secrets stay on the gateway; this view never interprets hidden values as empty.</span></div>
            </DetailCard>
          </TabsContent>

          <TabsContent value="activity">
            <div className="space-y-3">
              <GatewayActivityPanels detailed data={usage.data} metrics={usageMetrics.data} error={usage.error} metricsError={usageMetrics.error} isLoading={usage.isLoading} onRetry={() => { void usage.mutate(); void usageMetrics.mutate() }} onOpenActivity={(callId) => router.push(`/usage?upstream=${encodeURIComponent(gateway.id)}${callId ? `&focus=${encodeURIComponent(callId)}` : ''}`)} />

            </div>
          </TabsContent>

          <TabsContent value="routes">
            <ProtectedMcpRoutesPanel upstreamNames={[gateway.id, gateway.name]} />
          </TabsContent>

          <TabsContent value="settings">
            <DetailCard padding="16px 20px 18px" className="space-y-5">
              <div>
                <h2 className="text-lg font-semibold">Server settings</h2>
                <p className="mt-1 text-sm text-aurora-text-muted">
                  Control server availability, exposure of MCP resources and prompts, and individual lab surface toggles.
                </p>
              </div>

              <div className="grid gap-5 xl:grid-cols-[minmax(0,1fr)_minmax(0,1fr)]">
                <DetailInset style={{ padding: 16 }}>
                  <div className="flex items-center gap-2">
                    <Power className="size-4 text-aurora-text-muted" />
                    <h3 className="text-sm font-semibold text-aurora-text-primary">Server state</h3>
                  </div>
                  <div className="mt-4">
                    <GatewayEnabledSetting
                      enabled={gateway.enabled ?? true}
                      onEnable={handleEnableGateway}
                      onDisable={handleDisableGateway}
                    />
                  </div>
                </DetailInset>

                <DetailInset style={{ padding: 16 }}>
                  <div className="flex items-center gap-2">
                    <Settings className="size-4 text-aurora-text-muted" />
                    <h3 className="text-sm font-semibold text-aurora-text-primary">Exposure surfaces</h3>
                  </div>
                  <div className="mt-4 space-y-3">
                    <SettingRow
                      title="Expose resources"
                      description="Allow discovered MCP resources to be exposed through this server."
                      checked={resourceExposureEnabled}
                      onCheckedChange={handleProxyResourcesToggle}
                    />
                    <SettingRow
                      title="Expose prompts"
                      description="Allow discovered MCP prompts to be exposed through this server."
                      checked={promptExposureEnabled}
                      onCheckedChange={handleProxyPromptsToggle}
                    />
                    {!isLabGateway ? (
                      <>
                        <SettingRow
                          title="Trust Agent Skills"
                          description="Opt in to aggregating Skills from this upstream. Skill instructions can direct agent behavior."
                          checked={skillExposureEnabled}
                          onCheckedChange={handleProxySkillsToggle}
                        />
                        <div className="rounded-lg border bg-aurora-control-surface/10 p-4">
                          <div className="flex flex-wrap items-center gap-2">
                            <BookOpen className="size-4 text-aurora-text-muted" />
                            <p className="text-sm font-semibold text-aurora-text-primary">Skill exposure patterns</p>
                            <Badge variant="outline">{skillSupportLabel}</Badge>
                            <Badge variant={skillExposureEnabled ? 'secondary' : 'outline'}>
                              {skillExposureEnabled ? 'trusted' : 'not trusted'}
                            </Badge>
                            <div className="flex-1" />
                            <Button
                              type="button"
                              variant="outline"
                              size="sm"
                              onClick={() => router.push(`/skills?upstream=${encodeURIComponent(gateway.name)}`)}
                            >
                              View Skills
                            </Button>
                          </div>
                          <p className="mt-1 text-sm text-aurora-text-muted">
                            {gateway.config.expose_skills == null
                              ? 'All validated skills are eligible for exposure.'
                              : gateway.config.expose_skills.length === 0
                                ? 'No skills are currently exposed.'
                                : `${gateway.config.expose_skills.length} exposure pattern${gateway.config.expose_skills.length === 1 ? '' : 's'} configured.`}
                            {' '}Use the Skills catalog to manage individual skills; wildcard patterns remain available in Edit Server.
                          </p>
                        </div>
                      </>
                    ) : null}
                  </div>
                </DetailInset>
              </div>

              {surfaceEntries.length > 0 ? (
                <DetailInset style={{ padding: 16 }}>
                  <div className="flex items-center gap-2">
                    <Wrench className="size-4 text-aurora-text-muted" />
                    <h3 className="text-sm font-semibold text-aurora-text-primary">Lab surfaces</h3>
                  </div>
                  <div className="mt-4 grid gap-3 md:grid-cols-2 xl:grid-cols-3">
                    {surfaceEntries.map(([surface, state]) => (
                      <div key={surface} className="flex items-start justify-between gap-4 rounded-lg border bg-aurora-control-surface/10 p-4">
                        <div className="min-w-0">
                          <div className="flex items-center gap-2">
                            <span
                              className={`size-2 rounded-full ${state.connected ? 'bg-aurora-success' : 'bg-aurora-error'}`}
                              aria-hidden="true"
                            />
                            <p className="text-sm font-semibold uppercase text-aurora-text-primary">{surface}</p>
                          </div>
                          <p className="mt-1 text-sm text-aurora-text-muted">
                            {state.connected ? 'Connected and reachable.' : 'Configured but not currently connected.'}
                          </p>
                        </div>
                        <Switch
                          aria-label={`${surface.toUpperCase()} surface`}
                          checked={state.enabled}
                          onCheckedChange={(enabled) => handleSurfaceToggle(surface, enabled)}
                        />
                      </div>
                    ))}
                  </div>
                </DetailInset>
              ) : null}
            </DetailCard>
          </TabsContent>

          <TabsContent value="runtime">
            <DetailCard padding="16px 20px 18px" className="space-y-5">
              <div>
                <h2 className="text-lg font-semibold">Runtime details</h2>
                <p className="text-sm text-aurora-text-muted mt-1">
                  Live process metadata comes from the active server pool. If the server restarted, orphaned upstream
                  processes are reconciled from the persisted runtime snapshot and shown here as stale runtime state.
                </p>
              </div>

              <div style={DETAIL_STAT_GRID_STYLE}>
                <DetailStatCard
                  icon={<Network size={11} />}
                  label="Connection"
                  value={gateway.status.connected ? 'Connected' : 'Not connected'}
                  sub={gateway.enabled ?? false ? 'Server enabled' : 'Server disabled'}
                />
                <DetailStatCard
                  icon={<Cpu size={11} />}
                  label="Process"
                  value={gateway.status.pid ? `pid ${gateway.status.pid}` : 'No active pid'}
                  sub={gateway.status.pgid ? `pgid ${gateway.status.pgid}` : 'No process group recorded'}
                />
                <DetailStatCard
                  icon={<Clock size={11} />}
                  label="Process age"
                  value={runtimeAgeLabel ?? 'Unknown'}
                  sub="upstream process start time"
                />
                <DetailStatCard
                  icon={<AlertTriangle size={11} />}
                  label="Stale processes"
                  value={gateway.status.likely_stale_count ?? 0}
                  sub="orphaned runtimes after reconciliation"
                />
              </div>

              {/*
                The mock's detail panel carries a live-telemetry row
                (CPU / RAM / STORAGE / NETWORK) and CLIENTS · 24H /
                TOP TOOLS · 24H / CALLS · 24H panels. The gateway API exposes
                none of those, so every value dashes rather than being faked.
              */}
              <div className="space-y-3">
                <div className="flex items-center gap-2">
                  <Activity className="size-4 text-aurora-text-muted" />
                  <h3 className="text-sm font-semibold text-aurora-text-primary">Live telemetry</h3>
                  <span className="text-xs text-aurora-text-muted">
                    Not reported by the gateway API yet
                  </span>
                </div>
                <div style={DETAIL_STAT_GRID_STYLE}>
                  <DetailStatCard
                    icon={<Cpu size={11} />}
                    label="CPU"
                    value={DETAIL_NO_DATA}
                    sub="proxy share"
                    title="CPU — gateway time spent proxying this server. Not reported by the gateway API."
                  />
                  <DetailStatCard
                    icon={<MemoryStick size={11} />}
                    label="RAM"
                    value={DETAIL_NO_DATA}
                    sub="buffers + session state"
                    title="Memory. Not reported by the gateway API."
                  />
                  <DetailStatCard
                    icon={<HardDrive size={11} />}
                    label="Storage"
                    value={DETAIL_NO_DATA}
                    sub="runtime · logs + cache"
                    title="Disk used by runtime snapshots, logs, and cache for this server. Not reported by the gateway API."
                  />
                  <DetailStatCard
                    icon={<Network size={11} />}
                    label="Network"
                    value={DETAIL_NO_DATA}
                    sub="ingress / egress"
                    title="Network — ingress / egress through the gateway. Not reported by the gateway API."
                  />
                </div>
                <div style={DETAIL_PANEL_GRID_STYLE}>
                  <DetailMiniList
                    label="Clients · 24h"
                    rows={(usageMetrics.data?.top_actors ?? []).map((actor) => ({ name: actor.actor, value: actor.calls }))}
                    title="Retained calls by client identity"
                  />
                  <DetailMiniList
                    label="Top tools · 24h"
                    rows={(usageMetrics.data?.top_tools ?? []).map((tool) => ({ name: tool.tool, value: tool.calls }))}
                    title="Retained calls by upstream tool"
                  />
                  <DetailMiniList
                    label="Calls · 24h"
                    rows={usageMetrics.data ? [{ name: 'Total', value: usageMetrics.data.total_calls }, { name: 'Errors', value: usageMetrics.data.error_calls }] : []}
                    title="Retained call volume over the last 24 hours"
                  />
                </div>
              </div>

              {!isLabGateway ? (
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => handleCleanupRuntime(false, false)}
                    disabled={isCleaningRuntime}
                  >
                    {isCleaningRuntime && !isAggressiveCleanup ? (
                      <Loader2 className="size-4 mr-2 animate-spin" />
                    ) : (
                      <RefreshCw className="size-4 mr-2" />
                    )}
                    Cleanup runtime
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => handleCleanupRuntime(false, true)}
                    disabled={isCleaningRuntime}
                  >
                    {isCleaningRuntime && !isAggressiveCleanup ? (
                      <Loader2 className="size-4 mr-2 animate-spin" />
                    ) : (
                      <Search className="size-4 mr-2" />
                    )}
                    Preview cleanup
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => handleCleanupRuntime(true, false)}
                    disabled={isCleaningRuntime}
                  >
                    {isCleaningRuntime && isAggressiveCleanup ? (
                      <Loader2 className="size-4 mr-2 animate-spin" />
                    ) : (
                      <AlertTriangle className="size-4 mr-2" />
                    )}
                    Aggressive cleanup
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => handleCleanupRuntime(true, true)}
                    disabled={isCleaningRuntime}
                  >
                    {isCleaningRuntime && isAggressiveCleanup ? (
                      <Loader2 className="size-4 mr-2 animate-spin" />
                    ) : (
                      <Search className="size-4 mr-2" />
                    )}
                    Preview aggressive cleanup
                  </Button>
                </div>
              ) : null}

              {/*
                Mock: the detail Overview tab pairs a transport-conditional
                "Process & Storage" / "Connection & Network" card with a
                "Server Metadata" card, both in the same panel-medium chrome
                with an uppercase header band and baseline-aligned rows. Ported
                here with our fields; catalog exposure is not repeated, it now
                lives in the header strip.
              */}
              <div className="gw-kv-grid">
                {[
                  { title: gateway.transport === 'stdio' ? 'Process & storage' : 'Connection & network', rows: runtimeFactRows },
                  { title: 'Server metadata', rows: serverMetadataRows },
                ].map((card) => (
                  <OrbitCard key={card.title} title={<span className="gw-eyebrow">{card.title}</span>}>
                    <div className="gw-fields">{card.rows.map((row) => <div key={row.label} className="gw-field"><span>{row.label}</span><span>{row.value}</span></div>)}</div>
                  </OrbitCard>
                ))}
              </div>

              <ul className="space-y-2 text-sm text-aurora-text-muted">
                <li>Active runtime metadata is recorded when the server spawns stdio upstreams.</li>
                <li>Runtime snapshots are written to disk beside the server config and survive server restarts.</li>
                <li>Dead PIDs are pruned during runtime reconciliation; surviving non-current PIDs count as stale runtime state.</li>
              </ul>
            </DetailCard>
          </TabsContent>

          {gateway.warnings.length > 0 && (
            <TabsContent value="warnings">
              <DetailCard padding="16px 20px 18px">
                <h2 className="text-lg font-semibold mb-4">Server Warnings</h2>
                <div className="space-y-2">
                  {gateway.warnings.map((warning, index) => (
                    <div
                      key={index}
                      className="flex items-start gap-3 rounded-lg border border-aurora-warn/20 bg-aurora-warn/5 p-4"
                    >
                      <AlertTriangle className="size-4 text-aurora-warn mt-0.5 shrink-0" />
                      <div className="flex-1">
                        <p className="text-sm font-medium text-aurora-warn">
                          {warning.code}
                        </p>
                        <p className="text-sm text-aurora-text-muted mt-0.5">{warning.message}</p>
                        <p className="text-xs text-aurora-text-muted mt-2">
                          {formatGatewayTimestamp(warning.timestamp)}
                        </p>
                      </div>
                    </div>
                  ))}
                </div>
              </DetailCard>
            </TabsContent>
          )}
          <TabsContent value="logs"><LogsPageContent embedded upstream={gateway.name}/></TabsContent>
        </Tabs>
      </div>

      {/* Dialogs */}
      {editOpen && (
        <GatewayFormDialog
          open
          onOpenChange={setEditOpen}
          gateway={gateway}
          onSave={handleSave}
        />
      )}

      <TestResultPanel
        result={testResult}
        onClose={closeProbe}
      />
      <CleanupResultPanel
        result={cleanupResult}
        onClose={() => setCleanupResult(null)}
      />
      <ActionConfirmationDialog
        open={removeConfirmationOpen}
        title={REMOVE_GATEWAY_TITLE}
        description={removeGatewayDescription(gateway.name, gateway.config.imported_from?.client)}
        confirmLabel={REMOVE_GATEWAY_CONFIRM_LABEL}
        confirmPhrase={gateway.name}
        onOpenChange={setRemoveConfirmationOpen}
        onConfirm={confirmDelete}
      />
    </>
  )
}
