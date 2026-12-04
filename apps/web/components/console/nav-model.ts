import {
  Cable,
  Archive,
  CirclePlus,
  Clock3,
  Container,
  Bot,
  Activity,
  Logs,
  Warehouse,
  ShieldCheck,
  LayoutDashboard,
  MonitorSmartphone,
  SearchCode,
  GitBranch,
  LibraryBig,
  type LucideIcon,
} from 'lucide-react'

/**
 * Unified Labby information architecture, grouped into the five Orbit spaces
 * the dock shows. Labby owns Discover, Create, and Library; Loadouts and
 * Snippets are Library tabs rather than parallel products. Workspace collects
 * the agent-facing execution surfaces, and Observe keeps operational
 * investigation apart from control-plane configuration.
 */

export type SpaceId = 'home' | 'gateway' | 'catalog' | 'workspace' | 'observe'

export type ConsoleNavItem = {
  /** Stable key for the destination. */
  id: string
  label: string
  href: string
  icon: LucideIcon
  /** Accelerator of the item's flat position; only the legacy sidebar reads it. */
  kbd: string
  tooltip: string
  /** Sub-label rendered under the label while the item is the active route. */
  contextLine?: string
  /** Server-projected capability required to expose this destination. */
  capability?: string
}

export type ConsoleSpace = {
  id: SpaceId
  label: string
  icon: LucideIcon
  /** Bound as ⌘/Ctrl+key; fixed per space, so a hidden space leaves a gap. */
  key: '1' | '2' | '3' | '4' | '5'
  items: ConsoleNavItem[]
}

export type ConsoleNavSection = {
  id: string
  label: string
  items: ConsoleNavItem[]
}

type ConsoleNavItemSource = Omit<ConsoleNavItem, 'kbd' | 'tooltip'> & {
  /** Text appended after the label in the tooltip, e.g. "upstream MCP servers". */
  tooltipDetail?: string
}

type ConsoleSpaceSource = Omit<ConsoleSpace, 'items'> & {
  items: ConsoleNavItemSource[]
  /** Routes without a dock pill that still belong to this space. */
  alsoResolves: string[]
}

const CONSOLE_SPACE_SOURCE: ConsoleSpaceSource[] = [
  {
    id: 'home',
    label: 'Home',
    icon: LayoutDashboard,
    key: '1',
    alsoResolves: [],
    items: [{ id: 'Overview', label: 'Overview', href: '/', icon: LayoutDashboard, capability: 'scope.read' }],
  },
  {
    id: 'gateway',
    label: 'Gateway',
    icon: Cable,
    key: '2',
    alsoResolves: ['/gateway', '/tools'],
    items: [
      {
        id: 'Gateway',
        label: 'Gateway',
        href: '/gateways',
        icon: Cable,
        tooltipDetail: 'upstream MCP servers',
        capability: 'scope.manage',
      },
      {
        id: 'Browsers',
        label: 'Browsers',
        href: '/browsers',
        icon: MonitorSmartphone,
        tooltipDetail: 'paired WebMCP browser bridges',
        capability: 'platform.manage',
      },
    ],
  },
  {
    id: 'catalog',
    label: 'Catalog',
    icon: LibraryBig,
    key: '3',
    alsoResolves: ['/skills', '/loadouts', '/snippets'],
    items: [
      {
        id: 'Discover',
        label: 'Discover',
        href: '/depot',
        icon: SearchCode,
        tooltipDetail: 'search the Labby catalog',
        capability: 'scope.read',
      },
      {
        id: 'Create',
        label: 'Create',
        href: '/create',
        icon: CirclePlus,
        tooltipDetail: 'author artifacts and bundles',
        capability: 'scope.create',
      },
      {
        id: 'Library',
        label: 'Library',
        href: '/library',
        icon: Warehouse,
        tooltipDetail: 'artifacts, loadouts and snippets',
        capability: 'scope.read',
      },
      {
        id: 'Administration',
        label: 'Administration',
        href: '/administration',
        icon: ShieldCheck,
        tooltipDetail: 'Labby authority and canonical operations',
        capability: 'platform.manage',
      },
    ],
  },
  {
    id: 'workspace',
    label: 'Workspace',
    icon: Bot,
    key: '4',
    alsoResolves: ['/projects'],
    items: [
      { id: 'Agents', label: 'Agents', href: '/agents', icon: Bot, capability: 'scope.operate' },
      { id: 'Tasks', label: 'Tasks', href: '/tasks', icon: Clock3, capability: 'scope.operate' },
      { id: 'Dev Containers', label: 'Dev Containers', href: '/dev-containers', icon: Container, capability: 'scope.operate' },
      { id: 'Stash', label: 'Stash', href: '/stash', icon: Archive, capability: 'scope.read' },
    ],
  },
  {
    id: 'observe',
    label: 'Observe',
    icon: Activity,
    key: '5',
    alsoResolves: [],
    items: [
      {
        id: 'Activity',
        label: 'Activity',
        href: '/usage',
        icon: Activity,
        tooltipDetail: 'calls, latency, cost and throughput',
        capability: 'audit.read',
      },
      {
        id: 'Logs',
        label: 'Logs',
        href: '/logs',
        icon: Logs,
        tooltipDetail: 'live control-plane and upstream events',
        capability: 'platform.manage',
      },
      {
        id: 'Traces',
        label: 'Traces',
        href: '/traces',
        icon: GitBranch,
        tooltipDetail: 'correlated request flows',
        capability: 'audit.read',
      },
    ],
  },
]

let flatIndex = 0
export const consoleSpaces: ConsoleSpace[] = CONSOLE_SPACE_SOURCE.map((space) => ({
  id: space.id,
  label: space.label,
  icon: space.icon,
  key: space.key,
  items: space.items.map((item) => {
    flatIndex += 1
    return {
      id: item.id,
      label: item.label,
      href: item.href,
      icon: item.icon,
      capability: item.capability,
      contextLine: item.contextLine,
      kbd: `⌘${flatIndex}`,
      tooltip: item.tooltipDetail ? `${item.label} · ${item.tooltipDetail}` : item.label,
    }
  }),
}))

export const consoleNavItems: ConsoleNavItem[] = consoleSpaces.flatMap((space) => space.items)

/** Legacy section view for the sidebar, removed together with it. */
export const consoleNavSections: ConsoleNavSection[] = consoleSpaces.map((space) => ({
  id: space.id,
  label: space.label,
  items: space.items,
}))

/** Legacy filtered sections for the sidebar, removed together with it. */
export function capabilityAwareNavSections(capabilities: readonly string[], stashSupported = true): ConsoleNavSection[] {
  return visibleSpaces(capabilities, stashSupported, false).map((space) => ({ id: space.id, label: space.label, items: space.items }))
}

/**
 * Spaces the caller may open. Mock data shows everything unfiltered, as the
 * browser tests and design previews rely on; otherwise denied items drop out
 * first and then any space left empty. Each space keeps its own fixed key.
 */
export function visibleSpaces(capabilities: readonly string[], stashSupported: boolean, mock: boolean): ConsoleSpace[] {
  if (mock) return consoleSpaces
  const allowed = new Set(capabilities)
  return consoleSpaces
    .map((space) => ({
      ...space,
      items: space.items.filter((item) => (item.id !== 'Stash' || stashSupported) && (!item.capability || allowed.has(item.capability))),
    }))
    .filter((space) => space.items.length > 0)
}

/** Space a route belongs to; `null` for Settings, Docs and the design system. */
export function spaceForPath(pathname: string): SpaceId | null {
  for (const space of consoleSpaces) {
    if (space.items.some((item) => isNavItemActive(item.href, pathname))) return space.id
  }
  for (const space of CONSOLE_SPACE_SOURCE) {
    if (space.alsoResolves.some((prefix) => pathname === prefix || pathname.startsWith(`${prefix}/`))) return space.id
  }
  return null
}

/**
 * Routes that ship under `app/(admin)` without a sidebar entry, keyed by the
 * path prefix that `usePathname` reports for them. Every shipped route must
 * resolve here or through the sidebar model: `capabilityForPath` returning
 * `undefined` fails closed, so a missing entry locks a real page out
 * (`/projects` and `/stash` shipped that way once). `nav-model.test.ts`
 * enumerates `app/(admin)/**\/page.tsx` to keep this manifest complete.
 */
const DIRECT_ROUTE_MANIFEST: ReadonlyArray<readonly [prefix: string, capability: string]> = [
  ['/gateway', 'platform.manage'],
  ['/skills', 'scope.read'],
  ['/loadouts', 'scope.read'],
  ['/snippets', 'scope.read'],
  ['/projects', 'scope.read'],
  ['/tools', 'scope.read'],
  ['/docs', 'platform.manage'],
  ['/design-system', 'platform.manage'],
  ['/settings', 'platform.manage'],
]

/** Project-bound browser sessions may enter Skills without a durable authority projection. */
export function allowsProjectBoundSessionFallback(pathname: string): boolean {
  return pathname === '/skills' || pathname.startsWith('/skills/')
}

/**
 * Server-projected capability a route requires. `null` means the route is
 * open to every authenticated principal; `undefined` means the route is not a
 * known product route and the boundary must fail closed.
 */
export function capabilityForPath(pathname: string): string | null | undefined {
  // The selected Labby gateway uses a query parameter, which usePathname does
  // not expose, so `/gateway` is matched by prefix through the manifest as an
  // installation-admin surface; the backend remains the final authorization
  // boundary for every route.
  const direct = DIRECT_ROUTE_MANIFEST.find(([prefix]) => pathname === prefix || pathname.startsWith(`${prefix}/`))
  if (direct) return direct[1]
  const item = consoleNavItems.find((candidate) => isNavItemActive(candidate.href, pathname))
  if (item) return item.capability ?? null
  return undefined
}

export function isNavItemActive(href: string, pathname: string): boolean {
  if (href === '/') return pathname === '/'
  if (href === '/library') return ['/library', '/loadouts', '/snippets'].some(
    (route) => pathname === route || pathname.startsWith(`${route}/`),
  )
  return pathname === href || pathname.startsWith(`${href}/`)
}
