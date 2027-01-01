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
import { PageTitle } from '@/components/console/page-title'
import { Button } from '@/components/ui/button'
import { Alert, AlertTitle, AlertDescription } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Switch } from '@/components/ui/switch'
import * as TabsPrimitive from '@radix-ui/react-tabs'
import { Tabs, TabsContent } from '@/components/ui/tabs'
import { OrbitBanner, OrbitButton, OrbitCard, OrbitPageHead } from '@/components/orbit/orbit-page'
import { serverStatus } from '@/components/gateway/server-state'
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
    timeZoneName: 'short',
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
    disableGateway,
    enableGateway,
    cleanupGateway,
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
    setExposureSaveError(null)
  }, [currentExposedToolNames, gateway?.id, toolExposureSignature, manageToolsMode])

  useEffect(() => {
    setEnvDraft(Object.entries(gateway?.config.env ?? {}).map(([key, value]) => `${key}=${value}`).join('\n'))
  }, [gateway?.config.env, gateway?.id])

  if (!gatewayId) {
    return (
      <DetailState
        crumb="Missing Server"
        title="No server selected"
        message="Open this page from the list of servers."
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
      toast.error(getErrorMessage(error, 'The test could not run'))
    }
  }

  const handleReload = async () => {
    if (!gateway || !(gateway.enabled ?? true)) return
    setIsReloading(true)
    try {
      const result = await reloadGateway(gateway.id)
      if (result.success) {
        toast.success(`Server reloaded: ${result.new_tool_count} tools found`)
      } else if (result.pending) {
        toast.info(result.message)
      } else {
        toast.error(result.message)
      }
    } catch (error) {
      toast.error(getErrorMessage(error, 'The server could not be reloaded'))
    } finally {
      setIsReloading(false)
    }
  }

  const handleCopyConfig = async () => {
    try {
      await navigator.clipboard.writeText(clientConfigJson)
      toast.success('Settings copied')
    } catch {
      toast.error('The settings could not be copied')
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
      toast.success('Server removed')
      router.push('/gateways')
    } catch (error) {
      toast.error(getErrorMessage(error, 'The server could not be removed'))
    }
  }

  const confirmDelete = () => {
    setRemoveConfirmationOpen(false)
    void handleDelete()
  }

  const handleEnableGateway = async () => {
    if (!gateway) return
    try {
      await enableGateway(gateway.id)
      toast.success('The server is on. Connected apps were told.')
    } catch (error) {
      toast.error(getErrorMessage(error, 'The server could not be changed'))
    }
  }

  const handleDisableGateway = async () => {
    if (!gateway || !(gateway.enabled ?? true)) return

    try {
      await disableGateway(gateway.id)
      toast.success('The server is off. Connected apps were told, and its processes are being stopped.')
    } catch (error) {
      toast.error(getErrorMessage(error, 'The server could not be changed'))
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
        title="The server could not be loaded"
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
  const runtimeAgeLabel = gateway.status.age_seconds !== undefined
    ? gateway.status.age_seconds < 60
      ? `${gateway.status.age_seconds}s old`
      : gateway.status.age_seconds < 3600
        ? `${Math.floor(gateway.status.age_seconds / 60)}m old`
        : gateway.status.age_seconds < 86400
          ? `${Math.floor(gateway.status.age_seconds / 3600)}h old`
          : `${Math.floor(gateway.status.age_seconds / 86400)}d old`
    : null

  const handleCleanupRuntime = async (aggressive: boolean, dryRun: boolean) => {
    if (!gateway) return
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
            ? `Checked what a full clean-up would stop. ${totalMatched} processes found.`
            : `Checked what a clean-up would stop. ${totalMatched} processes found.`,
        )
      } else {
        toast.success(
          aggressive
            ? `Full clean-up done. ${totalKilled} processes stopped.`
            : `Clean-up done. ${totalKilled} processes stopped.`,
        )
      }
    } catch (error) {
      toast.error(getErrorMessage(error, 'The leftovers could not be cleaned up'))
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
    // The answer can arrive after another server was opened in this same page.
    const stillOpen = () => exposureSnapshot.current.id === gateway.id
    setIsSavingExposure(true)
    setExposureSaveError(null)
    try {
      const policy = buildExposurePolicyFromDraft(allToolNames, draftSelectedToolNames)
      await setExposurePolicy(gateway.id, policy)
      toast.success('Tools saved')
      if (!stillOpen()) return
      setManageToolsMode(false)
      setSelectedRowToolNames([])
    } catch (error) {
      const message = getErrorMessage(error, 'The tools could not be saved')
      if (stillOpen()) setExposureSaveError(`These changes could not be saved. They are still here. ${message}`)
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
      toast.success(enabled ? 'Resources are shared' : 'Resources are not shared')
    } catch (error) {
      toast.error(getErrorMessage(error, 'The resources could not be changed'))
    }
  }

  const handleProxyPromptsToggle = async (enabled: boolean) => {
    try {
      await updateGateway(gateway.id, {
        config: {
          proxy_prompts: enabled,
        },
      })
      toast.success(enabled ? 'Prompts are shared' : 'Prompts are not shared')
    } catch (error) {
      toast.error(getErrorMessage(error, 'The prompts could not be changed'))
    }
  }

  const handleProxySkillsToggle = async (enabled: boolean) => {
    try {
      await updateGateway(gateway.id, {
        config: {
          proxy_skills: enabled,
        },
      })
      toast.success(enabled ? 'Skills are trusted and shared' : 'Skills are not shared')
    } catch (error) {
      toast.error(getErrorMessage(error, 'The skills could not be changed'))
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
        toast.error("You don't need to sign in to this server.")
        return
      }
      const { authorization_url } = await upstreamOauthApi.start(probe.upstream)
      if (!authTab || authTab.closed) {
        toast.error('The OAuth tab was blocked. Allow popups and try again.')
        return
      }
      authTab.location.href = authorization_url
      toast.success('Sign-in opened in a new tab.')
    } catch (error) {
      authTab?.close()
      toast.error(getErrorMessage(error, 'The sign-in could not start'))
    } finally {
      setIsStartingOauth(false)
    }
  }

  const isEnabledForActions = gateway.enabled ?? true
  const headerActions = (
    <>
      {gateway.transport === 'http' && gateway.config.oauth_enabled ? (
        <OrbitButton icon={isStartingOauth ? <Loader2 className="animate-spin" /> : <KeyRound />} onClick={handleOauthReconnect} disabled={isStartingOauth} aria-label="Sign in again" title="Sign in again">OAuth</OrbitButton>
      ) : null}
      <OrbitButton icon={isTesting ? <Loader2 className="animate-spin" /> : <Zap />} onClick={handleTest} disabled={isTesting || !isEnabledForActions} aria-label="Test server" title="Test connection">Test</OrbitButton>
      <OrbitButton icon={<RefreshCw className={isReloading ? 'animate-spin' : undefined} />} onClick={handleReload} disabled={isReloading || !isEnabledForActions} aria-label="Reload server" title="Reload server">Reload</OrbitButton>
      <OrbitButton icon={<Pencil />} onClick={() => setEditOpen(true)} aria-label="Edit server" title="Edit server">Edit</OrbitButton>
      <OrbitButton icon={<Trash2 />} onClick={() => setRemoveConfirmationOpen(true)} aria-label="Remove server" title="Remove server">Remove</OrbitButton>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button type="button" className="orbit-icon-btn" aria-label="More server actions" title="More actions"><MoreHorizontal size={16} aria-hidden="true" /></button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-48">
          <DropdownMenuItem onSelect={() => setActiveTab('logs')}><AlignLeft />View in Logs</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => router.push(`/create?gateway=${encodeURIComponent(gateway.id)}&intent=generate-skill`)} title="Write a SKILL.md from this server's tools" className="text-aurora-accent-pink focus:text-aurora-accent-pink"><Sparkles className="text-aurora-accent-pink" />Generate skill</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => setActiveTab('settings')}><Settings />Server settings</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => void handleCopyConfig()}><Copy />Copy settings for your app</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  )

  // The Warnings tab goes away with the last warning.
  const shownTab = activeTab === 'warnings' && gateway.warnings.length === 0 ? 'overview' : activeTab
  const updatedAtLabel = formatGatewayTimestamp(gateway.updated_at)
  const isEnabled = gateway.enabled ?? true
  const operationalStatus = describeGatewayOperationalState(gateway)
  const displayName = gateway.display_name?.trim() ? gatewayLabel(gateway) : gatewayDisplayName(gateway.name)
  const transportLabel = gateway.transport === 'http' ? 'HTTP' : 'STDIO'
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
            label: 'Process number',
            value: `${gateway.status.pid ?? DETAIL_NO_DATA} / ${gateway.status.pgid ?? DETAIL_NO_DATA}`,
          },
          { label: 'Uptime', value: runtimeAgeLabel?.replace(' old', '') ?? DETAIL_NO_DATA },
          {
            label: 'Process details',
            value: gateway.status.runtime_state_path ?? DETAIL_NO_DATA,
          },
        ]
      : [
          { label: 'Address', value: gateway.config.url || DETAIL_NO_DATA },
          { label: 'Origin', value: httpOrigin },
          {
            label: 'Sign-in',
            value: gateway.config.oauth_enabled
              ? 'OAuth'
              : gateway.config.bearer_token_env
                ? `Access token · ${gateway.config.bearer_token_env}`
                : 'None',
          },
          {
            label: 'Process details',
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
      value: <div className="space-y-2"><span>{operationalStatus.label} · {gatewayRecoverySummary(operationalStatus, gateway)}</span>{operationalStatus.needsAttention ? <><Button variant="outline" size="sm" onClick={() => setEditOpen(true)}>Review connection settings</Button><details className="text-left"><summary className="cursor-pointer rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">Technical details</summary><p className="mt-2 whitespace-pre-wrap break-words text-xs text-aurora-text-muted">{operationalStatus.reason}</p></details></> : null}</div>,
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
      : [gateway.config.command, ...(gateway.config.args ?? [])].join(' ')

  const authLabel = gateway.config.oauth_enabled
    ? 'OAuth'
    : gateway.config.bearer_token_env
      ? `Access token · ${gateway.config.bearer_token_env}`
      : 'No sign-in'
  const statusBadge = serverStatus(gateway)
  const toolsValue = capabilityValue(gateway.status, 'tools')
  const routeCount = protectedRoutes.filter((route) => route.upstream === gateway.id || route.upstream === gateway.name).length
  const catalogCount = gateway.status.capability_observation && ['tools', 'resources', 'prompts'].some(kind => capabilityValue(gateway.status, kind as 'tools' | 'resources' | 'prompts').state !== 'known')
    ? '…' : ['tools', 'resources', 'prompts'].reduce((sum, kind) => sum + (capabilityValue(gateway.status, kind as 'tools' | 'resources' | 'prompts').discovered ?? 0), 0)
  const connectionFields: Array<{ label: string; value: ReactNode; mono?: boolean }> = [
    ...runtimeFactRows.map((row) => ({ ...row, mono: ['Address', 'Command', 'Args', 'Origin', 'Process details'].includes(row.label) })),
    { label: 'Connection type', value: <>{transportLabel}{capabilityScopeLabel(gateway.status) ? ` · ${capabilityScopeLabel(gateway.status)}` : ''}</> },
    { label: 'Server version', value: gateway.status.server_name ? `${gateway.status.server_name} ${gateway.status.server_version ?? DETAIL_NO_DATA}` : gateway.status.server_version ?? DETAIL_NO_DATA },
    { label: 'Protocol', value: gateway.status.protocol_version ?? DETAIL_NO_DATA, mono: true },
    { label: 'Health', value: serverMetadataRows.find((row) => row.label === 'Health')?.value },
  ]
  const tabs: Array<{ value: typeof activeTab; label: string; count?: ReactNode }> = [
    { value: 'overview', label: 'Overview' },
    { value: 'catalog', label: 'Catalog', count: catalogCount },
    { value: 'activity', label: 'Activity', count: usage.data?.filtered },
    { value: 'routes', label: 'Addresses', count: routeCount },
    { value: 'config', label: 'Variables' },
    { value: 'runtime', label: 'Process' },
    { value: 'logs', label: 'Logs' },
  ]

  return (
    <>
      <PageTitle name={displayName} />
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
                    toast.error('It could not be copied')
                  }
                }}
                aria-label={gateway.transport === 'http' ? 'Copy address' : 'Copy command'}
                title={endpointDisplay}
              >
                {gateway.transport === 'http' ? <Globe size={13} aria-hidden="true" /> : <Terminal size={13} aria-hidden="true" />}
                <span className="break-all">{endpointDisplay || transportLabel}</span>
              </button>
              <span aria-hidden="true">·</span>
              <span>{authLabel}</span>
            </span>
          }
          badge={statusBadge}
          actions={headerActions}
        />

        {error ? (
          <OrbitBanner
            title="Connection status may be out of date."
            action={<OrbitButton disabled={isValidating} onClick={() => { void refreshGateway().catch(() => undefined) }}>{isValidating ? 'Refreshing connection status…' : 'Retry connection status'}</OrbitButton>}
          >
            Showing what Labby last read from the server. {getErrorMessage(error, 'The latest status refresh failed.')}
          </OrbitBanner>
        ) : null}
        {!isEnabled ? (
          <OrbitBanner title="This server is off.">Your apps don&apos;t see its tools, resources or prompts until you turn it on again.</OrbitBanner>
        ) : null}
        {operationalStatus.kind === 'degraded' ? (
          <OrbitBanner title={`${operationalStatus.label}.`} action={<OrbitButton onClick={() => setEditOpen(true)}>Review connection settings</OrbitButton>}>{gatewayRecoverySummary(operationalStatus, gateway)}</OrbitBanner>
        ) : null}
        {gateway.warnings.length > 0 ? (
          <OrbitBanner title={`${gateway.warnings.length} warning${gateway.warnings.length === 1 ? '' : 's'}.`} action={<OrbitButton onClick={() => setActiveTab('warnings')}>Open warnings</OrbitButton>}>{gateway.warnings[0].message}</OrbitBanner>
        ) : null}

        <Tabs value={shownTab} onValueChange={(value) => setActiveTab(value as typeof activeTab)} className="gap-4">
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
                <div className="gw-mini" title="Calls · last 24 hours">
                  <span className="gw-eyebrow">Calls · 24 h</span>
                  <span className="gw-metric">{usage.data?.filtered ?? DETAIL_NO_DATA}</span>
                  <span className="gw-meta">{usage.data ? `${usage.data.analytics.failed} failed` : 'last 24 h'}</span>
                </div>
                <div className="gw-mini" title="Half of the calls in the last 24 hours were answered within this time">
                  <span className="gw-eyebrow">Usual time</span>
                  <span className="gw-metric">{usageMetrics.data ? `${usageMetrics.data.p50_elapsed_ms} ms` : DETAIL_NO_DATA}</span>
                  <span className="gw-meta">last 24 h</span>
                </div>
                <div className="gw-mini" title="95% of the calls in the last 24 hours were answered within this time">
                  <span className="gw-eyebrow">Slow calls</span>
                  <span className="gw-metric">{usageMetrics.data ? `${usageMetrics.data.p95_elapsed_ms} ms` : DETAIL_NO_DATA}</span>
                  <span className="gw-meta">last 24 h</span>
                </div>
                <button type="button" className="gw-mini" onClick={() => setActiveTab('catalog')} aria-label="Open the list" title={capabilityDescription(gateway.status, 'tools')}>
                  <span className="gw-eyebrow">Tools</span>
                  <span className="gw-metric">{capabilityLabel(gateway.status, 'tools')}</span>
                  <span className="gw-meta">
                    {(['resources', 'prompts', 'skills'] as const).map((kind, index) => (
                      <span key={kind}>{index > 0 ? ' · ' : ''}<span>{kind === 'resources' ? 'Resources' : kind === 'prompts' ? 'Prompts' : 'Skills'}</span> {capabilityLabel(gateway.status, kind)}</span>
                    ))}
                    {toolsValue.state === 'known' && (toolsValue.exposed ?? 0) === 0 && (toolsValue.discovered ?? 0) > 0 ? <span className="text-aurora-accent-pink"> · Turn on</span> : null}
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
                      ['tools', 'Tools', Wrench, capabilityValue(gateway.status, 'tools').state === 'known' ? capabilityValue(gateway.status, 'tools').discovered : '…'],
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
                            ? 'border-aurora-accent-primary/45 bg-aurora-accent-primary/14 text-aurora-accent-strong shadow-[var(--aurora-active-glow)]'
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
                            ? 'border-aurora-accent-primary/45 bg-aurora-accent-primary/14 text-aurora-accent-strong shadow-[var(--aurora-active-glow)]'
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
                            <span className="block mt-1 text-xs">+{gateway.warnings.length - 1} more — see Warnings tab</span>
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
                    <h2 className="text-lg font-semibold">Tools</h2>
                  </div>
                  {gateway.status.capability_observation && displayedTools.length === 0 && capabilityValue(gateway.status, 'tools').state !== 'known' ? <p role="status" className="text-xs text-aurora-text-muted">{capabilityLabel(gateway.status, 'tools')}. Refresh to load the tools.</p> : null}
                  {manageToolsMode && exposureChangedRemotely ? (
                    <Alert variant="warn" className="mb-4">
                      <AlertTriangle />
                      <AlertTitle>The tools changed while you were editing</AlertTitle>
                      <AlertDescription>Your changes are still here. Look at the tools again before you save, or cancel to use the saved ones.</AlertDescription>
                    </Alert>
                  ) : null}
                  <ToolExposureTable
                    emptyLabel={capabilityValue(gateway.status, 'tools').state !== 'known' ? capabilityLabel(gateway.status, 'tools') : capabilityValue(gateway.status, 'tools').discovered ? 'This list is not available. Refresh to try again.' : 'No tools yet'}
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
                  title="Resources"
                  description="Choose which of this server’s resources your agents can see."
                  searchPlaceholder="Search resources"
                  manageLabel="Manage resources"
                  emptyLabel={capabilityValue(gateway.status, 'resources').state !== 'known' ? capabilityLabel(gateway.status, 'resources') : capabilityValue(gateway.status, 'resources').discovered ? 'This list is not available. Refresh to try again.' : 'No resources yet'}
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
                      toast.success('Resources saved.')
                    } catch (error) {
                      toast.error(getErrorMessage(error, 'The resources could not be changed'))
                      throw error
                    }
                  }}
                />
              ) : null}

              {inventoryFilter === 'prompts' ? (
                <PrimitiveExposureTable
                  key={`${gateway.id}:prompts`}
                  title="Prompts"
                  description="Choose which of this server’s prompts your agents can see."
                  searchPlaceholder="Search prompts"
                  manageLabel="Manage prompts"
                  emptyLabel={capabilityValue(gateway.status, 'prompts').state !== 'known' ? capabilityLabel(gateway.status, 'prompts') : capabilityValue(gateway.status, 'prompts').discovered ? 'This list is not available. Refresh to try again.' : 'No prompts yet'}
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
                      toast.success('Prompts saved.')
                    } catch (error) {
                      toast.error(getErrorMessage(error, 'The prompts could not be changed'))
                      throw error
                    }
                  }}
                />
              ) : null}
              {inventoryFilter === 'ui-resources' ? (
                <DetailCard padding="18px 20px">
                  <div className="flex items-center gap-2"><Braces className="size-4 text-aurora-accent-primary"/><h2 className="text-lg font-semibold">UI Resources</h2></div>
                  <p className="mt-2 text-sm text-aurora-text-muted">{gateway.config.proxy_apps ? 'Sharing cards is on, but this server has no cards.' : 'Nothing of this kind was found.'}</p>
                </DetailCard>
              ) : null}
            </div> : null}
            {toolCheckEndpoint ? (
              <DetailCard padding="18px 20px" className="mt-4">
                {toolCheckOpen ? <FirstToolCheck server={gateway.name} endpoint={toolCheckEndpoint} /> : (
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <p className="text-sm text-aurora-text-muted">Approve one read-only tool call to confirm this server works. It completes the first-use step.</p>
                    <Button variant="outline" onClick={() => setToolCheckOpen(true)}>Try a tool</Button>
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
                <EnvTextSurface path={`${gateway.name}/.env`} value={envDraft || '# Labby never shows the values here.\n# Use Edit server to replace variables safely.'} mode="view" language="dotenv" embedded showToolbar={false}/>
              </div>
              <div className="flex h-8 items-center justify-between border-t border-aurora-border-subtle px-4 text-[10px] text-aurora-text-muted"><span>Values hidden</span><span>Secrets stay in Labby. A hidden value is not an empty one.</span></div>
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
                  Turn the server on or off, and choose what apps can see of it.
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
                    <h3 className="text-sm font-semibold text-aurora-text-primary">What apps can see</h3>
                  </div>
                  <div className="mt-4 space-y-3">
                    <SettingRow
                      title="Share resources"
                      description="Let agents use the resources this server has."
                      checked={resourceExposureEnabled}
                      onCheckedChange={handleProxyResourcesToggle}
                    />
                    <SettingRow
                      title="Share prompts"
                      description="Let agents use the prompts this server has."
                      checked={promptExposureEnabled}
                      onCheckedChange={handleProxyPromptsToggle}
                    />
                    <SettingRow
                      title="Trust its skills"
                      description="Also share the skills this server has. Agents follow what skills say, so only do this for servers you trust."
                      checked={skillExposureEnabled}
                      onCheckedChange={handleProxySkillsToggle}
                    />
                    <div className="rounded-lg border bg-aurora-control-surface/10 p-4">
                      <div className="flex flex-wrap items-center gap-2">
                        <BookOpen className="size-4 text-aurora-text-muted" />
                        <p className="text-sm font-semibold text-aurora-text-primary">Skills to share</p>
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
                          ? 'Every skill that passed the check can be shared.'
                          : gateway.config.expose_skills.length === 0
                            ? 'No skills are shared right now.'
                            : `${gateway.config.expose_skills.length} rule${gateway.config.expose_skills.length === 1 ? '' : 's'} for which skills to share.`}
                        {' '}Choose single skills on the Skills page. For rules with *, use Edit server.
                      </p>
                    </div>
                  </div>
                </DetailInset>
              </div>
            </DetailCard>
          </TabsContent>

          <TabsContent value="runtime">
            <DetailCard padding="16px 20px 18px" className="space-y-5">
              <div>
                <h2 className="text-lg font-semibold">Process details</h2>
                <p className="text-sm text-aurora-text-muted mt-1">
                  These are the processes Labby is running for this server. When Labby restarts, processes that were left behind show up here too.
                </p>
              </div>

              <div style={DETAIL_STAT_GRID_STYLE}>
                <DetailStatCard
                  icon={<Network size={11} />}
                  label="Connection"
                  value={gateway.status.connected ? 'Connected' : 'Not connected'}
                  sub={gateway.enabled ?? false ? 'Server is on' : 'Server is off'}
                />
                <DetailStatCard
                  icon={<Cpu size={11} />}
                  label="Process"
                  value={gateway.status.pid ? `pid ${gateway.status.pid}` : 'Not running'}
                  sub={gateway.status.pgid ? `pgid ${gateway.status.pgid}` : 'No process known'}
                />
                <DetailStatCard
                  icon={<Clock size={11} />}
                  label="Process age"
                  value={runtimeAgeLabel ?? 'Unknown'}
                  sub="when the server's process started"
                />
                <DetailStatCard
                  icon={<AlertTriangle size={11} />}
                  label="Leftover processes"
                  value={gateway.status.likely_stale_count ?? 0}
                  sub="left behind by an earlier start"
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
                  <h3 className="text-sm font-semibold text-aurora-text-primary">Live numbers</h3>
                  <span className="text-xs text-aurora-text-muted">
                    Labby does not report this yet
                  </span>
                </div>
                <div style={DETAIL_STAT_GRID_STYLE}>
                  <DetailStatCard
                    icon={<Cpu size={11} />}
                    label="CPU"
                    value={DETAIL_NO_DATA}
                    sub="proxy share"
                    title="Processor time for this server. Labby does not report it yet."
                  />
                  <DetailStatCard
                    icon={<MemoryStick size={11} />}
                    label="RAM"
                    value={DETAIL_NO_DATA}
                    sub="buffers + session state"
                    title="Memory. Labby does not report it yet."
                  />
                  <DetailStatCard
                    icon={<HardDrive size={11} />}
                    label="Storage"
                    value={DETAIL_NO_DATA}
                    sub="logs and cache"
                    title="Disk space this server uses. Labby does not report it yet."
                  />
                  <DetailStatCard
                    icon={<Network size={11} />}
                    label="Network"
                    value={DETAIL_NO_DATA}
                    sub="in / out"
                    title="Network traffic in and out. Labby does not report it yet."
                  />
                </div>
                <div style={DETAIL_PANEL_GRID_STYLE}>
                  <DetailMiniList
                    label="Clients · 24h"
                    rows={(usageMetrics.data?.top_actors ?? []).map((actor) => ({ name: actor.actor, value: actor.calls }))}
                    title="Calls by app"
                  />
                  <DetailMiniList
                    label="Top tools · 24h"
                    rows={(usageMetrics.data?.top_tools ?? []).map((tool) => ({ name: tool.tool, value: tool.calls }))}
                    title="Calls by tool"
                  />
                  <DetailMiniList
                    label="Calls · 24h"
                    rows={usageMetrics.data ? [{ name: 'Total', value: usageMetrics.data.total_calls }, { name: 'Errors', value: usageMetrics.data.error_calls }] : []}
                    title="Number of calls in the last 24 hours"
                  />
                </div>
              </div>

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
                  Clean up processes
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
                  See what a clean-up would stop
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
                  Full clean-up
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
                  See what a full clean-up would stop
                </Button>
              </div>

              {/*
                Mock: the detail Overview tab pairs a transport-conditional
                "Process & Storage" / "Connection & Network" card with a
                "About this server" card, both in the same panel-medium chrome
                with an uppercase header band and baseline-aligned rows. Ported
                here with our fields; catalog exposure is not repeated, it now
                lives in the header strip.
              */}
              <div className="gw-kv-grid">
                {[
                  { title: gateway.transport === 'stdio' ? 'Process & storage' : 'Connection & network', rows: runtimeFactRows },
                  { title: 'About this server', rows: serverMetadataRows },
                ].map((card) => (
                  <OrbitCard key={card.title} title={<span className="gw-eyebrow">{card.title}</span>}>
                    <div className="gw-fields">{card.rows.map((row) => <div key={row.label} className="gw-field"><span>{row.label}</span><span>{row.value}</span></div>)}</div>
                  </OrbitCard>
                ))}
              </div>

              <ul className="space-y-2 text-sm text-aurora-text-muted">
                <li>Labby writes down the processes it starts for a server.</li>
                <li>The list is saved on disk, so it is still there after a restart.</li>
                <li>Processes that ended are taken off the list. Older ones that still run count as leftovers.</li>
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
