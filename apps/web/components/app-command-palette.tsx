'use client'

import { useCallback, useEffect, useMemo, useReducer, useRef, useState, useSyncExternalStore } from 'react'
import { usePathname, useRouter } from 'next/navigation'
import * as DialogPrimitive from '@radix-ui/react-dialog'
import { Command as CommandPrimitive } from 'cmdk'
import useSWR from 'swr'
import { useTheme } from 'next-themes'
import {
  ArrowLeft,
  BookOpen,
  Check,
  Copy,
  Keyboard,
  Loader2,
  MessageSquareText,
  MonitorSmartphone,
  Play,
  Plus,
  Power,
  RefreshCw,
  ScrollText,
  Search,
  Settings,
  Sparkles,
  SunMoon,
  Wrench,
  X,
  Zap,
  type LucideIcon,
} from 'lucide-react'
import { toast } from 'sonner'

import { Command, CommandEmpty, CommandItem, CommandList } from '@/components/ui/command'
import {
  Dialog,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogTitle,
} from '@/components/ui/dialog'
import { Kbd, KbdGroup } from '@/components/ui/kbd'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { REMOVE_GATEWAY_CONFIRM_LABEL, removeGatewayDescription } from '@/components/gateway/gateway-confirmations'
import { PaletteAddServer } from '@/components/palette/palette-add-server'
import { PaletteDot, PaletteSectionHeader } from '@/components/palette/palette-parts'
import { PaletteStyles } from '@/components/palette/palette-styles'
import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { capabilityForPath, visibleSpaces } from '@/components/console/nav-model'
import { useStashSupported } from '@/components/console/use-stash-supported'
import { settingsPagesFor } from '@/components/orbit/pages/settings/settings-nav'
import {
  type PaletteEntry,
  type PaletteTone,
  buildPaletteActionParams,
  buildPaletteList,
  describeGatewayConnection,
  paletteCatalogSummary,
  paletteConfirmPhrase,
  paletteResultText,
  paletteSpaceMeta,
} from '@/lib/app-command-palette'
import type { CatalogAction, CatalogParam } from '@/lib/types/command-catalog'
import { useCommandCatalog } from '@/lib/hooks/use-command-catalog'
import { useCopyTimeout } from '@/lib/hooks/use-copy-timeout'
import { connectedClientsKey } from '@/lib/hooks/use-connected-clients'
import { useGateways, useGatewayMutations } from '@/lib/hooks/use-gateways'
import { confirmGatewayParams } from '@/lib/api/gateway-request'
import { gatewayDetailHref, normalizeGatewayApiBase } from '@/lib/api/gateway-config'
import { buildGatewayClientConfig } from '@/lib/api/gateway-client-config'
import { buildGatewayEndpointPreview } from '@/lib/api/gateway-mobile'
import { fetchConnectedClients } from '@/lib/api/metrics-client'
import { searchCodeModeTools } from '@/lib/api/tool-browser-client'
import { skillLibrary } from '@/lib/api/skill-library-client'
import {
  isAbortError,
  performServiceAction,
  type ServiceActionError,
} from '@/lib/api/service-action-client'
import { buildFleetModel, devicePlatform } from '@/lib/fleet/fleet-model'
import type { ConnectedClient, CreateGatewayInput, Gateway } from '@/lib/types/gateway'
import { isComposing, keepOpenWhileComposing } from '@/lib/composing'
import { isCommandK, OPEN_COMMAND_PALETTE_EVENT, OPEN_PHOENIX_EVENT } from '@/lib/command-palette-events'
import { getBrowserSessionContextIdentity, useBrowserSession } from '@/lib/auth/session'
import { getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'

export { OPEN_COMMAND_PALETTE_EVENT }

// ── Mode state (discriminated union) ─────────────────────────────────────────

type PaletteMode =
  | { kind: 'browse' }
  | { kind: 'add_server' }
  | { kind: 'param_prompt'; service: string; action: CatalogAction }
  | { kind: 'result'; service: string; action: CatalogAction; text: string }

type PaletteAction =
  | { type: 'BROWSE' }
  | { type: 'ADD_SERVER' }
  | { type: 'PARAM_PROMPT'; service: string; action: CatalogAction }
  | { type: 'RESULT'; service: string; action: CatalogAction; text: string }

function paletteReducer(_state: PaletteMode, action: PaletteAction): PaletteMode {
  switch (action.type) {
    case 'BROWSE':
      return { kind: 'browse' }
    case 'ADD_SERVER':
      return { kind: 'add_server' }
    case 'PARAM_PROMPT':
      return { kind: 'param_prompt', service: action.service, action: action.action }
    case 'RESULT':
      return { kind: 'result', service: action.service, action: action.action, text: action.text }
  }
}

/** A destructive action waiting on its typed confirmation. */
type PendingConfirmation = {
  service: string
  action: CatalogAction
  params: Record<string, unknown>
  phrase: string
}

/** One palette row: the shared entry plus what it shows and runs. */
type PaletteRow = PaletteEntry & {
  icon?: LucideIcon
  /** Server rows show a status dot instead of an icon. */
  tone?: PaletteTone
  mono?: boolean
  danger?: boolean
  /** Server rows: hover controls and ⌘↵ inspect. */
  gateway?: Gateway
  run: () => void
}

/** The search box drives the tool and skill searches after a short pause. */
const SEARCH_DEBOUNCE_MS = 200

// ── Helpers ───────────────────────────────────────────────────────────────────

function isMacOS(): boolean {
  return typeof navigator !== 'undefined' && /Mac|iPhone|iPad|iPod/.test(navigator.platform)
}

/**
 * Where a catalog service takes its actions: `/v1/{service}`, except the access
 * service, whose dispatch route is nested (docs/services/ACCESS.md).
 */
function serviceActionUrl(service: string): string {
  return `${normalizeGatewayApiBase()}/${service === 'access' ? 'access/admin' : service}`
}

/** Simple error factory for palette dispatched actions (no typed error class needed). */
function makePaletteError(message: string, status: number, code?: string): ServiceActionError {
  return Object.assign(new Error(message), { status, code }) as ServiceActionError
}

/**
 * Parse instance labels from a param description.
 * Handles patterns like "Valid labels: default, node2" or "one of: default, node2".
 * Returns [] when no recognisable pattern is found.
 */
function parseInstanceLabels(description: string): string[] {
  // Look for text after a colon, then split on commas
  const match = description.match(/:\s*([a-zA-Z0-9_,\s-]+)$/)
  if (!match) return []
  return match[1]
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s.length > 0 && s.length <= 64)
}



// ── Public components ─────────────────────────────────────────────────────────

export function AppCommandPaletteTrigger() {
  const modKey = isMacOS() ? '⌘' : 'Ctrl'
  return (
    <button
      type="button"
      onClick={() => window.dispatchEvent(new Event(OPEN_COMMAND_PALETTE_EVENT))}
      className="hidden min-w-[220px] items-center justify-between gap-3 rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface px-3 py-1.5 text-left text-xs text-aurora-text-muted transition hover:border-aurora-border-strong hover:bg-aurora-hover-bg hover:text-aurora-text-primary md:flex"
      aria-label="Open command palette"
    >
      <span className="inline-flex items-center gap-2">
        <Search className="size-3.5" />
        Search or jump...
      </span>
      <KbdGroup>
        <Kbd className="border border-aurora-border-default bg-aurora-panel-medium text-[10px] text-aurora-text-muted">
          {modKey}
        </Kbd>
        <Kbd className="border border-aurora-border-default bg-aurora-panel-medium text-[10px] text-aurora-text-muted">
          K
        </Kbd>
      </KbdGroup>
    </button>
  )
}

export interface AppCommandPaletteProps { initialOpen?: boolean }

export function AppCommandPalette({ initialOpen = false }: AppCommandPaletteProps = {}) {
  const router = useRouter()
  const pathname = usePathname()
  const shell = useOptionalConsoleShell()
  const { resolvedTheme, setTheme } = useTheme()
  const [open, setOpen] = useState(initialOpen)
  const openRef = useRef(open)
  openRef.current = open
  const openerRef = useRef<HTMLElement | null>(
    initialOpen && typeof document !== 'undefined' && document.activeElement instanceof HTMLElement ? document.activeElement : null,
  )
  const [query, setQueryState] = useState('')
  const [searchQuery, setSearchQuery] = useState('')
  const [activeItemId, setActiveItemId] = useState<string | null>(null)
  // A new query starts the cursor at the top, as in the prototype.
  const setQuery = useCallback((next: string) => {
    setQueryState(next)
    setActiveItemId(null)
  }, [])
  const [mode, dispatch] = useReducer(paletteReducer, { kind: 'browse' })
  const [confirmation, setConfirmation] = useState<PendingConfirmation | null>(null)
  const [showAdvanced, setShowAdvanced] = useState(false)
  const [formError, setFormError] = useState<string | null>(null)
  const [isDispatching, setIsDispatching] = useState(false)
  /** Servers with a row operation running. Each leaves when its own operation ends. */
  const [pendingGatewayIds, setPendingGatewayIds] = useState<ReadonlySet<string>>(new Set())
  const [copiedId, setCopiedId] = useState<string | null>(null)
  const [isCopied, markCopied] = useCopyTimeout(1500)
  const abortRef = useRef<AbortController | null>(null)
  /** The add-server request the open palette is waiting for. Closing the palette lets go of it. */
  const pendingAddRef = useRef<object | null>(null)
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const capabilities = useMemo(
    () => session.status === 'authenticated' ? session.authority?.capabilities ?? [] : [],
    [session],
  )
  // Mock data shows every surface unfiltered, as the shell's dock does.
  const mock = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'
  const can = useCallback((capability: string) => mock || capabilities.includes(capability), [mock, capabilities])
  const canManageGateways = can('scope.manage') || can('platform.manage')
  const canOperate = can('scope.operate')
  const canManagePlatform = can('platform.manage')
  const canRead = can('scope.read')

  // Any authority or project-context change — a local workspace switch or a
  // server-side change observed on session refresh — discards the palette's
  // query, form, and pending mutation. The shared browser context
  // identity also covers project-bound sessions without an authority projection.
  const workspaceIdentity = getBrowserSessionContextIdentity()
  const sessionEpoch = useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const lastWorkspaceIdentity = useRef(workspaceIdentity)
  useEffect(() => {
    if (lastWorkspaceIdentity.current === workspaceIdentity) return
    lastWorkspaceIdentity.current = workspaceIdentity
    abortRef.current?.abort()
    abortRef.current = null
    pendingAddRef.current = null
    openerRef.current = null
    setOpen(false)
    setQuery('')
    dispatch({ type: 'BROWSE' })
    setConfirmation(null)
    setFormError(null)
    setIsDispatching(false)
  }, [workspaceIdentity, setQuery])

  // Issue 4: destructure error so we can surface catalog fetch failures
  const { data: catalogServices, isLoading: catalogLoading, error: catalogError } = useCommandCatalog()
  // Gateway rows only exist inside the open palette, and `gateway.list` warms
  // the whole upstream pool — cold-spawning every stdio server. The palette is
  // mounted by the admin layout on every page, so fetching on mount undid the
  // deliberate gating the Loadouts page added and made each navigation spawn
  // the fleet. Fetch when the operator actually opens the palette.
  const { data: gateways = [], isLoading: gatewaysLoading } = useGateways(open && canManageGateways)
  const { createGateway, testGateway, reloadGateway, enableGateway, disableGateway } =
    useGatewayMutations()

  // Fleet devices come from `gateway.clients.list`, the source the Devices map
  // groups by network origin. `useConnectedClients` always fetches, so the
  // palette reads the same SWR key only while it is open.
  const { data: clients } = useSWR<ConnectedClient[]>(
    open && canManagePlatform ? connectedClientsKey(normalizeGatewayApiBase(), workspaceIdentity, sessionEpoch) : null,
    () => fetchConnectedClients(),
    { revalidateOnFocus: false, shouldRetryOnError: false },
  )

  // Tools and skills are searched server-side, as the Capabilities and Skills
  // pages do. Neither has a mock backend, so mock mode leaves them out.
  useEffect(() => {
    const timer = window.setTimeout(() => setSearchQuery(query), SEARCH_DEBOUNCE_MS)
    return () => window.clearTimeout(timer)
  }, [query])
  const searchTerm = searchQuery.trim().startsWith('>') ? null : searchQuery.trim()
  const searchable = open && mode.kind === 'browse' && searchTerm !== null && !mock
  const { data: toolHits } = useSWR(
    searchable && canRead ? (['palette-tools', workspaceIdentity, sessionEpoch, searchTerm] as const) : null,
    ([, , , term]) => searchCodeModeTools(term).then((response) => response.results),
    { revalidateOnFocus: false, shouldRetryOnError: false, keepPreviousData: true },
  )
  const { data: skillItems } = useSWR(
    searchable && canRead ? (['palette-skills', workspaceIdentity, sessionEpoch, searchTerm] as const) : null,
    ([, , , term]) => skillLibrary.list(term).then((page) => page.items.filter((item) => !item.archived)),
    { revalidateOnFocus: false, shouldRetryOnError: false, keepPreviousData: true },
  )

  const stashSupported = useStashSupported(authority)
  const spaces = useMemo(() => visibleSpaces(capabilities, stashSupported, mock), [capabilities, stashSupported, mock])

  // ── Abort management ───────────────────────────────────────────────────────

  const abortPending = useCallback(() => {
    if (abortRef.current) {
      abortRef.current.abort()
      abortRef.current = null
    }
    pendingAddRef.current = null
  }, [])

  // ── Open/close ─────────────────────────────────────────────────────────────

  const openPalette = useCallback(() => {
    if (!openRef.current && document.activeElement instanceof HTMLElement && !document.activeElement.closest('[data-palette="1"]')) openerRef.current = document.activeElement
    abortPending()
    setQuery('')
    dispatch({ type: 'BROWSE' })
    setConfirmation(null)
    setShowAdvanced(false)
    setFormError(null)
    setIsDispatching(false)
    setOpen(true)
  }, [abortPending, setQuery])

  const closePalette = useCallback((restoreFocus = true) => {
    if (!restoreFocus) openerRef.current = null
    abortPending()
    setOpen(false)
    setQuery('')
    dispatch({ type: 'BROWSE' })
    setConfirmation(null)
    setShowAdvanced(false)
    setFormError(null)
    setIsDispatching(false)
  }, [abortPending, setQuery])

  /**
   * The operator leaves a running request behind. Closing the palette stops
   * waiting for an action's answer; Back lets it run and only its notice follows.
   */
  const releasePending = useCallback((stopWaiting: boolean) => {
    if (pendingAddRef.current) {
      toast.info('The server is still being added.', { description: 'You will see a notice when it finishes.' })
    } else if (abortRef.current && stopWaiting) {
      toast.info('The action may still finish.', { description: 'Leaving it does not undo a request Labby has already received.' })
    } else if (abortRef.current) {
      toast.info('The action is still running.', { description: 'You will see a notice when it finishes.' })
      abortRef.current = null
    }
    abortPending()
    setIsDispatching(false)
  }, [abortPending])

  const dismissPalette = useCallback(() => {
    releasePending(true)
    closePalette()
  }, [releasePending, closePalette])

  const backToList = useCallback(() => {
    releasePending(false)
    dispatch({ type: 'BROWSE' })
  }, [releasePending])

  // ── Event listeners ────────────────────────────────────────────────────────

  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      if (!isCommandK(event)) return
      event.preventDefault()
      if (event.repeat) return // A held key is still the first press.
      if (open) {
        dismissPalette()
      } else {
        openPalette()
      }
    }
    function onOpenPalette() {
      openPalette()
    }

    window.addEventListener('keydown', onKeyDown)
    window.addEventListener(OPEN_COMMAND_PALETTE_EVENT, onOpenPalette)
    return () => {
      window.removeEventListener('keydown', onKeyDown)
      window.removeEventListener(OPEN_COMMAND_PALETTE_EVENT, onOpenPalette)
    }
  }, [open, openPalette, dismissPalette])

  // Close on pathname change. Use a ref so `open` is not a dep (avoids a
  // re-run every time closePalette flips open→false, which would re-trigger
  // this effect and create an infinite loop).
  const previousPathname = useRef(pathname)
  useEffect(() => {
    if (previousPathname.current !== pathname) {
      openerRef.current = null
      if (openRef.current) {
        releasePending(true)
        closePalette(false)
      }
    }
    previousPathname.current = pathname
  }, [pathname, releasePending, closePalette])

  // ── Navigation ─────────────────────────────────────────────────────────────

  const go = useCallback((href: string) => {
    closePalette(false)
    router.push(href)
  }, [closePalette, router])

  /** Open the Home map with this server's inspector (row ↵ and ⌘↵). */
  const inspectServer = useCallback((gatewayId: string) => {
    go(`/?server=${encodeURIComponent(gatewayId)}`)
  }, [go])

  // ── Dispatch (catalog action execution) ────────────────────────────────────

  async function executeAction(service: string, action: CatalogAction, params: Record<string, unknown>) {
    const controller = new AbortController()
    abortRef.current = controller
    // Once released, the request only gets a notice; it no longer owns the palette.
    const owned = () => abortRef.current === controller

    setIsDispatching(true)
    try {
      // Use performServiceAction so CSRF and error shaping stay consistent.
      const url = serviceActionUrl(service)
      const finalParams = action.destructive ? confirmGatewayParams(params) : params
      const result = await performServiceAction<unknown, ServiceActionError>({
        action: action.action,
        params: finalParams,
        signal: controller.signal,
        serviceLabel: service,
        url,
        createError: makePaletteError,
        source: 'palette',
      })
      const text = paletteResultText(result)
      if (text !== null && owned()) {
        setConfirmation(null)
        dispatch({ type: 'RESULT', service, action, text })
        return
      }
      toast.success(`${service} ${action.action}`, {
        description: 'Action completed successfully.',
      })
      if (owned()) closePalette()
    } catch (err) {
      if (isAbortError(err)) return
      const message = err instanceof Error ? err.message : 'Unknown error'
      toast.error(`${service} ${action.action} failed`, { description: message })
      if (!owned()) return
      setConfirmation(null)
      dispatch({ type: 'PARAM_PROMPT', service, action })
    } finally {
      if (owned()) {
        abortRef.current = null
        setIsDispatching(false)
      }
    }
  }

  // ── Gateway row operations (all backed by real mutations) ──────────────────

  async function runGatewayOp(
    gateway: Gateway,
    label: string,
    op: () => Promise<unknown>,
  ) {
    setPendingGatewayIds((ids) => new Set(ids).add(gateway.id))
    try {
      await op()
      toast.success(`${gateway.name} ${label}`)
    } catch (err) {
      if (isAbortError(err)) return
      const message = err instanceof Error ? err.message : 'Unknown error'
      toast.error(`${gateway.name} ${label} failed`, { description: message })
    } finally {
      setPendingGatewayIds((ids) => new Set([...ids].filter((id) => id !== gateway.id)))
    }
  }

  async function copyGatewayConfig(gateway: Gateway) {
    const json = JSON.stringify(buildGatewayClientConfig(gateway), null, 2)
    try {
      await navigator.clipboard.writeText(json)
      setCopiedId(gateway.id)
      markCopied()
    } catch {
      toast.error(`Could not copy ${gateway.name} connection JSON`)
    }
  }

  function togglePower(gateway: Gateway) {
    const enabled = gateway.enabled ?? true
    void runGatewayOp(gateway, enabled ? 'disabled' : 'enabled', () =>
      enabled ? disableGateway(gateway.id) : enableGateway(gateway.id),
    )
  }

  function testConnection(gateway: Gateway) {
    void runGatewayOp(gateway, 'tested', async () => {
      const result = await testGateway(gateway.id)
      if (!result.success) throw new Error(result.message)
    })
  }

  function reload(gateway: Gateway) {
    void runGatewayOp(gateway, 'reloaded', () => reloadGateway(gateway.id))
  }

  function submitAddServer(input: CreateGatewayInput) {
    // Enter in the form sends it too, and does not know that one is running.
    if (pendingAddRef.current) return
    const pendingAdd = {}
    pendingAddRef.current = pendingAdd
    setIsDispatching(true)
    void (async () => {
      try {
        const gateway = await createGateway(input)
        toast.success(`${gateway.name} added`, { description: 'Probing the upstream…' })
        // A closed palette only gets the notice; it no longer owns the page.
        if (pendingAddRef.current !== pendingAdd) return
        closePalette(false)
        router.push(gatewayDetailHref(gateway.id))
      } catch (err) {
        const message = err instanceof Error ? err.message : 'Unknown error'
        toast.error('Could not add server', { description: message })
      } finally {
        if (pendingAddRef.current === pendingAdd) {
          pendingAddRef.current = null
          setIsDispatching(false)
        }
      }
    })()
  }

  // ── Param prompt form submit ───────────────────────────────────────────────

  function handleParamSubmit(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (mode.kind !== 'param_prompt' || isDispatching) return

    const fields = [...new FormData(event.currentTarget)].filter((entry): entry is [string, string] => typeof entry[1] === 'string')
    const { params, problems } = buildPaletteActionParams(mode.action.params, fields)
    setFormError(problems.length ? problems.join('; ') : null)
    if (problems.length) return

    // Destructive actions wait for the operator to type the subject's name.
    if (mode.action.destructive) {
      setConfirmation({
        service: mode.service,
        action: mode.action,
        params,
        phrase: paletteConfirmPhrase(mode.action, params),
      })
      return
    }

    void executeAction(mode.service, mode.action, params)
  }

  // ── Rows (prototype `paletteItems`) ────────────────────────────────────────

  const rows = useMemo<PaletteRow[]>(() => {
    const items: PaletteRow[] = []

    for (const gateway of gateways) {
      const endpoint = buildGatewayEndpointPreview(gateway)
      items.push({
        id: `server:${gateway.id}`,
        group: 'Servers',
        label: gateway.name,
        meta: `Gateway · ${gateway.status.exposed_tool_count} tools`,
        keywords: [endpoint, gateway.transport, gateway.source ?? '', ...gateway.discovery.tools.map((tool) => tool.name)],
        tone: describeGatewayConnection(gateway).tone,
        mono: true,
        gateway,
        run: () => inspectServer(gateway.id),
      })
    }

    if (clients?.length) {
      for (const device of buildFleetModel({ clients, edges: [], servers: [] }).devices) {
        const agents = `${device.agentIds.length} ${device.agentIds.length === 1 ? 'agent' : 'agents'}`
        items.push({
          id: `device:${device.id}`,
          group: 'Devices',
          label: device.label,
          meta: `Device · ${[devicePlatform(device.userAgents), agents].filter(Boolean).join(' · ')}`,
          icon: MonitorSmartphone,
          run: () => go('/devices'),
        })
      }
    }

    if (canOperate && !catalogLoading && !catalogError) {
      for (const service of catalogServices) {
        for (const action of service.actions) {
          items.push({
            id: `action:${service.name}:${action.action}`,
            group: 'Actions',
            label: action.action,
            meta: action.description,
            keywords: [service.name],
            icon: Zap,
            mono: true,
            danger: action.destructive,
            run: () => {
              setShowAdvanced(false)
              setFormError(null)
              dispatch({ type: 'PARAM_PROMPT', service: service.name, action })
            },
          })
        }
      }
    }

    for (const hit of toolHits ?? []) {
      items.push({
        id: `tool:${hit.id}`,
        group: 'Tools',
        label: hit.name,
        meta: `Tool on ${hit.namespace}`,
        keywords: [hit.path, hit.description, ...hit.tags],
        icon: Wrench,
        mono: true,
        run: () => go(`/tools?q=${encodeURIComponent(hit.name)}`),
      })
    }

    for (const skill of skillItems ?? []) {
      items.push({
        id: `skill:${skill.artifact_id}`,
        group: 'Catalog',
        label: skill.name,
        meta: `Skill · ${skill.access_label}`,
        icon: Sparkles,
        run: () => go('/skills'),
      })
    }

    items.push({
      id: 'command:theme',
      group: 'Commands',
      label: 'Toggle light and dark',
      meta: 'Console',
      icon: SunMoon,
      run: () => {
        closePalette(false)
        setTheme(resolvedTheme === 'light' ? 'dark' : 'light')
      },
    })
    items.push({
      id: 'command:phoenix',
      group: 'Commands',
      label: 'Ask Phoenix about this',
      meta: 'Console',
      icon: MessageSquareText,
      run: () => {
        closePalette(false)
        window.dispatchEvent(new Event(OPEN_PHOENIX_EVENT))
      },
    })
    // The drawer and the shortcuts dialog belong to the console shell; the
    // drawer only exists for callers who may read the logs.
    if (shell && canManagePlatform) {
      items.push({
        id: 'command:logs',
        group: 'Commands',
        label: 'Open the logs drawer',
        meta: 'Console',
        icon: ScrollText,
        run: () => {
          closePalette(false)
          shell.setLogsOpen(true)
        },
      })
    }
    if (canManageGateways) {
      items.push({
        id: 'command:add-server',
        group: 'Commands',
        label: 'Add server',
        meta: 'Console',
        keywords: ['upstream', 'mcp'],
        icon: Plus,
        run: () => dispatch({ type: 'ADD_SERVER' }),
      })
    }
    if (shell) {
      items.push({
        id: 'command:shortcuts',
        group: 'Commands',
        label: 'Keyboard shortcuts',
        meta: 'Console',
        icon: Keyboard,
        run: () => {
          closePalette(false)
          shell.setShortcutsOpen(true)
        },
      })
    }

    for (const space of spaces) {
      for (const item of space.items) {
        items.push({
          id: `page:${item.href}`,
          group: 'Go to',
          label: item.label,
          meta: paletteSpaceMeta(space),
          keywords: [item.tooltip],
          icon: item.icon,
          run: () => go(item.href),
        })
      }
    }
    if (canManagePlatform) {
      for (const page of settingsPagesFor(session).filter((candidate) => !candidate.unlisted)) {
        items.push({
          id: `page:${page.href}`,
          group: 'Go to',
          label: page.label,
          meta: 'Settings',
          keywords: [page.sub],
          icon: page.icon ?? Settings,
          run: () => go(page.href),
        })
      }
    }
    const docsCapability = capabilityForPath('/docs')
    if (docsCapability && can(docsCapability)) {
      items.push({ id: 'page:/docs', group: 'Go to', label: 'Documentation', meta: 'Docs', icon: BookOpen, run: () => go('/docs') })
    }

    return items
  }, [
    gateways, clients, canOperate, catalogLoading, catalogError, catalogServices, toolHits, skillItems,
    shell, canManagePlatform, canManageGateways, spaces, session, can, resolvedTheme, setTheme,
    closePalette, go, inspectServer,
  ])

  const { scope, items: visibleRows } = useMemo(() => buildPaletteList(rows, query), [rows, query])

  // Keep the cursor on a visible row, else the first one.
  useEffect(() => {
    if (!open) return
    setActiveItemId((current) => (current && visibleRows.some((row) => row.id === current) ? current : visibleRows[0]?.id ?? null))
  }, [open, visibleRows])

  // ⌘↵ / Ctrl+↵ inspects the highlighted server on the map instead of running the row.
  function handleCommandKeyDown(event: React.KeyboardEvent) {
    if (event.key !== 'Enter' || !(event.metaKey || event.ctrlKey) || isComposing(event)) return
    const row = visibleRows.find((candidate) => candidate.id === activeItemId)
    if (!row?.gateway) return
    event.preventDefault()
    inspectServer(row.gateway.id)
  }

  // cmdk answers Enter, Home, End and the arrows for everything inside it. Only
  // the search box drives the list, so a form field or a focused button keeps
  // the browser's own behaviour for those keys. ⌘↵ / Ctrl+↵ acts on the
  // highlighted row wherever the focus is in the list.
  function keepNativeKeys(event: React.KeyboardEvent) {
    if (showList && (event.metaKey || event.ctrlKey)) return
    const listKeys = ['Enter', 'Home', 'End', 'ArrowUp', 'ArrowDown']
    const ownKeys = showList ? ['Enter'] : listKeys
    const onControl = !showList || (event.target instanceof Element && event.target.closest('button') !== null)
    if (onControl && ownKeys.includes(event.key)) event.stopPropagation()
  }

  // ── Render ─────────────────────────────────────────────────────────────────

  const showParamForm = mode.kind === 'param_prompt'
  const showAddForm = mode.kind === 'add_server'
  const showList = mode.kind === 'browse'
  const catalogSummary = catalogServices.length ? paletteCatalogSummary(catalogServices) : null
  const actionsInScope = canOperate

  const confirmGateway = confirmation?.action.action === 'gateway.remove'
    ? gateways.find((gateway) => gateway.name === confirmation.phrase)
    : undefined

  // Section headers sit between groups, as in the prototype's flat list.
  let lastGroup: string | null = null

  return (
    <>
    <Dialog open={open} onOpenChange={(next) => { if (!next) dismissPalette() }}>
      <DialogPortal>
        <PaletteStyles />
        <DialogOverlay className="z-50 bg-[rgba(3,9,14,0.62)]" />
        <DialogPrimitive.Content
          data-slot="dialog-content"
          data-palette="1"
          // A held Escape may already have closed the confirmation above.
          onEscapeKeyDown={keepOpenWhileComposing((event) => { if (event.repeat) event.preventDefault() })}
          onCloseAutoFocus={(event) => {
            event.preventDefault()
            const opener = openerRef.current
            openerRef.current = null
            const active = document.activeElement
            if (opener?.isConnected && (!active || active === document.body || active.closest('[data-palette="1"]'))) opener.focus()
          }}
          aria-label="Command palette"
          className="data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 text-aurora-text-primary duration-200"
        >
          <DialogTitle className="sr-only">Command Palette</DialogTitle>
          <DialogDescription className="sr-only">
            Search servers, tools, skills, pages, or run an action.
          </DialogDescription>

          <Command
            label="Search command palette"
            vimBindings={showList}
            shouldFilter={false}
            value={activeItemId ?? undefined}
            onValueChange={setActiveItemId}
            onKeyDown={handleCommandKeyDown}
            className="block h-auto w-full overflow-visible rounded-none bg-transparent text-aurora-text-primary"
          >
            <div onKeyDown={keepNativeKeys}>
            {/* Header — search field and scope chip (hidden while an action form or its result is open) */}
            {showList || showAddForm ? (
              <div className="pal-head">
                {showAddForm ? (
                  <button
                    type="button"
                    className="pal-back"
                    aria-label="Back"
                    title="Back to palette"
                    onClick={backToList}
                  >
                    <ArrowLeft size={14} />
                  </button>
                ) : null}
                <div className="pal-field">
                  <span className="pal-field-icon">
                    <Search size={14} />
                  </span>
                  {showList ? (
                    <PaletteInput
                      value={query}
                      onValueChange={setQuery}
                      activeItemId={activeItemId}
                      rows={visibleRows}
                      placeholder="Search servers, tools, skills, pages, or run an action"
                    />
                  ) : (
                    <span className="pal-input" style={{ color: 'var(--aurora-text-muted)' }}>Adding a server…</span>
                  )}
                  {showList && query ? (
                    <button
                      type="button"
                      className="pal-iconbtn"
                      aria-label="Clear search"
                      onClick={(event) => {
                        // This button goes away with the query; the search box takes the focus.
                        event.currentTarget.parentElement?.querySelector('input')?.focus()
                        setQuery('')
                      }}
                    >
                      <X size={13} />
                    </button>
                  ) : null}
                  {showList ? <span className="pal-scope-chip" data-palette-scope>{scope}</span> : null}
                </div>
                <kbd className="pal-kbd-esc">Esc</kbd>
              </div>
            ) : null}

            {/* Inline add-server flow */}
            {showAddForm ? (
              <PaletteAddServer isSubmitting={isDispatching} onSubmit={submitAddServer} />
            ) : null}

            {/* Action form — rendered OUTSIDE CommandList to avoid cmdk arrow-key interception.
                The `mode.kind === 'param_prompt'` check is needed for TypeScript narrowing even
                though showParamForm already captures this condition. */}
            {showParamForm && mode.kind === 'param_prompt' && (
              <ParamPromptForm
                service={mode.service}
                action={mode.action}
                endpoint={serviceActionUrl(mode.service)}
                error={formError}
                isDispatching={isDispatching}
                showAdvanced={showAdvanced}
                onToggleAdvanced={() => setShowAdvanced((v) => !v)}
                onSubmit={handleParamSubmit}
                onBack={backToList}
              />
            )}

            {mode.kind === 'result' ? (
              <ActionResult
                service={mode.service}
                action={mode.action}
                text={mode.text}
                onBack={backToList}
                onDone={() => closePalette()}
              />
            ) : null}

            {showList && (
              <div className="pal-listwrap">
                <CommandList label="Results" data-pallist="1" className="aurora-scrollbar">
                  {visibleRows.map((row) => {
                    const header = row.group !== lastGroup ? row.group : null
                    lastGroup = row.group
                    return (
                      <PaletteListRow
                        key={row.id}
                        row={row}
                        header={header}
                        copied={isCopied && copiedId === row.gateway?.id}
                        pending={Boolean(row.gateway && pendingGatewayIds.has(row.gateway.id))}
                        onCopy={() => row.gateway && void copyGatewayConfig(row.gateway)}
                        onTogglePower={() => row.gateway && togglePower(row.gateway)}
                        onTest={() => row.gateway && testConnection(row.gateway)}
                        onReload={() => row.gateway && reload(row.gateway)}
                      />
                    )
                  })}

                  {catalogLoading && actionsInScope ? (
                    <div className="pal-empty">
                      <Loader2 className="mr-2 inline size-4 animate-spin" />
                      Loading actions...
                    </div>
                  ) : null}

                  {/* Issue 4: surface catalog fetch error instead of silently showing empty list */}
                  {catalogError && !catalogLoading && actionsInScope ? (
                    <div className="pal-empty" style={{ color: 'var(--aurora-error)' }}>
                      Failed to load actions — check server connection
                    </div>
                  ) : null}

                  {/* Servers are fetched on first open, so say so rather
                      than rendering as if the fleet were empty. */}
                  {gatewaysLoading && scope === 'Everything' ? (
                    <div className="pal-empty">
                      <Loader2 className="mr-2 inline size-4 animate-spin" />
                      Loading servers...
                    </div>
                  ) : null}

                  {visibleRows.length === 0 && !catalogLoading && !gatewaysLoading ? (
                    <CommandEmpty className="pal-empty">Nothing matches “{query}”.</CommandEmpty>
                  ) : null}
                </CommandList>
              </div>
            )}

            {showList ? (
              <div className="pal-foot pal-keys" data-palette-foot>
                <span><kbd>↑↓</kbd>Move</span>
                <span><kbd>↵</kbd>Open</span>
                <span><kbd>⌘↵</kbd>Inspect</span>
                <span><kbd>&gt;</kbd>Actions</span>
                {catalogSummary ? <span className="pal-keys-count">{catalogSummary}</span> : null}
              </div>
            ) : null}
            </div>
          </Command>
        </DialogPrimitive.Content>
      </DialogPortal>
    </Dialog>
    <ActionConfirmationDialog
      open={confirmation !== null}
      title={
        confirmation?.action.action === 'gateway.remove'
          ? `Remove ${confirmation.phrase}?`
          : `Run ${confirmation?.action.action ?? ''}?`
      }
      description={
        confirmation?.action.action === 'gateway.remove'
          ? removeGatewayDescription(confirmation.phrase, confirmGateway?.config.imported_from?.client)
          : `${confirmation?.action.description ?? ''}. Labby marks this action destructive.`
      }
      confirmLabel={confirmation?.action.action === 'gateway.remove' ? REMOVE_GATEWAY_CONFIRM_LABEL : 'Run action'}
      confirmPhrase={confirmation?.phrase}
      busy={isDispatching}
      onOpenChange={(next) => { if (!next) setConfirmation(null) }}
      onConfirm={() => {
        if (confirmation) void executeAction(confirmation.service, confirmation.action, confirmation.params)
      }}
    />
    </>
  )
}

/**
 * cmdk's combobox input, styled as the mock's search line. cmdk does not track
 * the option element of a controlled value, so this names it: a screen reader
 * then announces the row Enter will run.
 */
function PaletteInput({
  value,
  onValueChange,
  activeItemId,
  rows,
  placeholder,
}: {
  value: string
  onValueChange: (next: string) => void
  activeItemId: string | null
  /** The rows in the list; a new set can hold the active one in a new element. */
  rows: readonly PaletteRow[]
  placeholder: string
}) {
  const inputRef = useRef<HTMLInputElement>(null)
  const [activeOptionId, setActiveOptionId] = useState<string>()
  useEffect(() => {
    const options = inputRef.current?.closest('[cmdk-root]')?.querySelectorAll('[cmdk-item]') ?? []
    setActiveOptionId([...options].find((option) => option.getAttribute('data-value') === activeItemId)?.id)
  }, [activeItemId, rows])
  return (
    <CommandPrimitive.Input
      asChild
      ref={inputRef}
      className="pal-input"
      value={value}
      onValueChange={onValueChange}
      name="app-command-palette-search"
      placeholder={placeholder}
    >
      <input autoFocus aria-activedescendant={activeOptionId} />
    </CommandPrimitive.Input>
  )
}

// ── Rows ──────────────────────────────────────────────────────────────────────

function stop(event: React.MouseEvent) {
  event.stopPropagation()
  event.preventDefault()
}

function PaletteListRow({
  row,
  header,
  copied,
  pending,
  onCopy,
  onTogglePower,
  onTest,
  onReload,
}: {
  row: PaletteRow
  header: string | null
  copied: boolean
  pending: boolean
  onCopy: () => void
  onTogglePower: () => void
  onTest: () => void
  onReload: () => void
}) {
  const Icon = row.icon
  const gateway = row.gateway
  const enabled = gateway?.enabled ?? true
  return (
    <>
      {header ? <PaletteSectionHeader label={header} /> : null}
      <CommandItem
        data-palrow="1"
        data-hoverrow={gateway ? '1' : undefined}
        data-palette-group={row.group}
        value={row.id}
        onSelect={row.run}
      >
        {row.tone ? (
          <span className="pal-chip" data-tone="bare"><PaletteDot tone={row.tone} variant="halo" /></span>
        ) : Icon ? (
          <span className="pal-chip" data-tone="muted"><Icon size={12} /></span>
        ) : null}
        <span className={row.mono ? 'pal-label pal-mono' : 'pal-label'}>{row.label}</span>
        {row.danger ? <span className="pal-danger-badge">Destructive</span> : null}
        <span className="pal-grow" />
        {gateway ? (
          <span className="inline-flex flex-shrink-0 items-center gap-[3px]">
            <button
              type="button"
              className="pal-rowbtn"
              data-hoverreveal="1"
              aria-label={`Copy connection JSON for ${gateway.name}`}
              title={`Copy .mcp.json entry for ${gateway.name}`}
              disabled={pending}
              onClick={(event) => { stop(event); onCopy() }}
            >
              {copied ? <Check size={12} /> : <Copy size={12} />}
            </button>
            <button
              type="button"
              className="pal-rowbtn"
              data-hoverreveal="1"
              aria-label={enabled ? `Disable ${gateway.name}` : `Enable ${gateway.name}`}
              title={enabled ? 'Disable server' : 'Enable server'}
              disabled={pending}
              onClick={(event) => { stop(event); onTogglePower() }}
            >
              <Power size={12} />
            </button>
            <button
              type="button"
              className="pal-rowbtn"
              data-hoverreveal="1"
              aria-label={`Test connection for ${gateway.name}`}
              title="Test connection"
              disabled={pending}
              onClick={(event) => { stop(event); onTest() }}
            >
              <Play size={12} />
            </button>
            <button
              type="button"
              className="pal-rowbtn"
              data-hoverreveal="1"
              aria-label={`Reload ${gateway.name}`}
              title="Reload server"
              disabled={pending}
              onClick={(event) => { stop(event); onReload() }}
            >
              <RefreshCw size={12} />
            </button>
          </span>
        ) : null}
        <span className="pal-meta">{row.meta}</span>
      </CommandItem>
    </>
  )
}

// ── ParamPromptForm (prototype action form) ───────────────────────────────────

type ParamPromptFormProps = {
  service: string
  action: CatalogAction
  /** The HTTP endpoint the action runs through. */
  endpoint: string
  /** What must change before the form can be sent. */
  error: string | null
  isDispatching: boolean
  showAdvanced: boolean
  onToggleAdvanced: () => void
  onSubmit: (event: React.FormEvent<HTMLFormElement>) => void
  onBack: () => void
}

function ParamPromptForm({
  service,
  action,
  endpoint,
  error,
  isDispatching,
  showAdvanced,
  onToggleAdvanced,
  onSubmit,
  onBack,
}: ParamPromptFormProps) {
  const requiredParams = action.params.filter((p) => p.required)
  const optionalParams = action.params.filter((p) => !p.required)
  const totalParams = action.params.length

  // Issue 8: when there are 5+ total params, hide optional params by default behind the
  // Advanced toggle. Also hide when 3+ required params (existing rule). Show when
  // toggle is open (showAdvanced).
  const showAllOptional = (requiredParams.length < 3 && totalParams < 5) || showAdvanced
  // Show the Advanced toggle whenever there are optional params AND they are hidden by default
  const showAdvancedToggle = optionalParams.length > 0 && (requiredParams.length >= 3 || totalParams >= 5)

  return (
    <form onSubmit={onSubmit} data-palette-action-form>
      <div className="pal-act-head">
        <button type="button" className="pal-rowbtn" aria-label="Back" title="Back to palette" onClick={onBack}>
          <ArrowLeft size={13} />
        </button>
        <span className="pal-chip"><Zap size={12} /></span>
        <span className="pal-act-name">{action.action}</span>
        {action.destructive ? <span className="pal-danger-badge">Destructive</span> : null}
        <span className="pal-meta">{service} service</span>
      </div>

      <div className="pal-form">
        {action.description ? (
          <p className="text-[13px] text-aurora-text-muted">{action.description}</p>
        ) : null}

        {/* Required params */}
        {requiredParams.map((param) => (
          <ParamField key={param.name} param={param} actionName={action.action} />
        ))}

        {/* Optional params */}
        {optionalParams.length > 0 && (
          <>
            {showAllOptional && optionalParams.map((param) => (
              <ParamField key={param.name} param={param} actionName={action.action} />
            ))}

            {/* Advanced toggle: shown when optional params are hidden by default */}
            {showAdvancedToggle && (
              <button
                type="button"
                className="text-left text-[12px] text-aurora-accent-primary hover:underline"
                onClick={onToggleAdvanced}
              >
                {showAdvanced
                  ? 'Hide advanced options'
                  : `Show ${optionalParams.length} optional parameter${optionalParams.length > 1 ? 's' : ''}`}
              </button>
            )}
          </>
        )}

        {totalParams === 0 ? <span className="pal-meta">No parameters.</span> : null}
        {error ? <p role="alert" className="text-[12px] text-aurora-error">{error}</p> : null}
      </div>

      <div className="pal-foot pal-keys">
        {/* The catalog does not say which CLI command, if any, runs an action
            (most have none), so the hint names the endpoint this form calls. */}
        <span data-palette-surface-hint>Same as <code className="pal-act-code">POST {endpoint}</code></span>
        <button type="submit" className="pal-btn" data-primary="1" data-danger={action.destructive ? '1' : undefined} disabled={isDispatching}>
          {isDispatching ? <Loader2 size={11} className="mr-1 inline animate-spin" /> : <Play size={11} className="mr-1 inline" />}
          {action.destructive ? 'Review and run' : 'Run'}
        </button>
      </div>
    </form>
  )
}

// ── ActionResult ──────────────────────────────────────────────────────────────

/** Longer answers are cut on screen only; Copy takes all of it. */
const RESULT_DISPLAY_LIMIT = 100_000

function ActionResult({ service, action, text, onBack, onDone }: {
  service: string
  action: CatalogAction
  text: string
  onBack: () => void
  onDone: () => void
}) {
  const [copied, markCopied] = useCopyTimeout(1500)
  const resultRef = useRef<HTMLPreElement>(null)
  // The form that held focus is gone.
  useEffect(() => { resultRef.current?.focus() }, [])
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text)
      markCopied()
    } catch {
      toast.error('Could not copy the result')
    }
  }
  return (
    <div data-palette-result>
      <div className="pal-act-head">
        <button type="button" className="pal-rowbtn" aria-label="Back" title="Back to palette" onClick={onBack}>
          <ArrowLeft size={13} />
        </button>
        <span className="pal-chip"><Check size={12} /></span>
        <span className="pal-act-name">{action.action}</span>
        <span className="pal-meta">{service} service</span>
      </div>
      <div className="pal-form">
        <pre
          ref={resultRef}
          tabIndex={0}
          role="region"
          aria-label={`Result of ${action.action}`}
          className="aurora-scrollbar max-h-[300px] overflow-auto whitespace-pre-wrap break-words font-mono text-[12px] text-aurora-text-primary outline-none focus-visible:ring-1 focus-visible:ring-aurora-accent-primary"
        >
          {text.slice(0, RESULT_DISPLAY_LIMIT)}
        </pre>
      </div>
      <div className="pal-foot pal-keys">
        <span role="status">{text.length > RESULT_DISPLAY_LIMIT ? 'Completed. The result is cut here; Copy takes all of it.' : 'Completed'}</span>
        <div className="ml-auto inline-flex gap-2">
          <button type="button" className="pal-btn" onClick={() => void copy()}>{copied ? 'Copied' : 'Copy'}</button>
          <button type="button" className="pal-btn" data-primary="1" onClick={onDone}>Done</button>
        </div>
      </div>
    </div>
  )
}

// ── ParamField ─────────────────────────────────────────────────────────────────

function ParamField({ param, actionName }: { param: CatalogParam; actionName: string }) {
  const isPassword = param.secret === true

  // Issue 6: for 'instance' params, parse labels from description and render a datalist
  const isInstanceParam = param.name === 'instance'
  const instanceLabels = isInstanceParam && param.description
    ? parseInstanceLabels(param.description)
    : []
  const datalistId = instanceLabels.length > 0 ? `instance-${actionName}` : undefined

  return (
    <div className="pal-add-col">
      <label htmlFor={`param-${param.name}`} className="pal-add-label">
        {param.name}
        {param.required && <span className="ml-1 text-aurora-error">*</span>}
        <span className="ml-2 font-normal normal-case tracking-normal">({param.ty})</span>
      </label>
      {param.description && (
        <p className="text-[11px] text-aurora-text-muted">{param.description}</p>
      )}
      <input
        id={`param-${param.name}`}
        name={param.name}
        type={isPassword ? 'password' : 'text'}
        required={param.required}
        autoComplete={isPassword ? 'current-password' : 'off'}
        list={datalistId}
        className="pal-add-input"
        placeholder={isPassword ? '••••••••' : param.description || param.name}
      />
      {datalistId && (
        <datalist id={datalistId}>
          {instanceLabels.map((label) => (
            <option key={label} value={label} />
          ))}
        </datalist>
      )}
    </div>
  )
}
