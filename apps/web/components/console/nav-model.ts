import {
  Activity,
  Archive,
  Bot,
  Brain,
  Cable,
  ChartColumn,
  CirclePlus,
  Cpu,
  Download,
  FileCode2,
  GitBranch,
  Layers,
  LayoutDashboard,
  LibraryBig,
  MessageSquareText,
  MonitorSmartphone,
  NotebookPen,
  Package,
  Plug,
  RadioTower,
  Route,
  ScrollText,
  Server,
  Shapes,
  SquareCode,
  TriangleAlert,
  Wrench,
  type LucideIcon,
} from 'lucide-react'

/**
 * Unified Labby information architecture, grouped into the five Orbit spaces
 * the dock shows. Labby owns Create and Library; Loadouts and
 * Snippets are Library tabs rather than parallel products. Workspace collects
 * the agent-facing execution surfaces, and Observe keeps operational
 * investigation apart from control-plane configuration.
 */

export type SpaceId = 'home' | 'gateway' | 'catalog' | 'workspace' | 'observe' | 'settings'

export type MapKind = 'gateway' | 'fleet'

export type ConsoleNavItem = {
  /** Stable key for the destination. */
  id: string
  label: string
  href: string
  icon: LucideIcon
  tooltip: string
  /** Sub-label rendered under the label while the item is the active route. */
  contextLine?: string
  /** Server-projected capability required to expose this destination. */
  capability?: string
  /** Map pages show a live map with the sheet closed instead of a page. */
  map?: MapKind
}

export type ConsoleSpace = {
  id: SpaceId
  label: string
  icon: LucideIcon
  /** Bound as ⌘/Ctrl+key; fixed per space, so a hidden space leaves a gap. Settings is ⌘, in the dock. */
  key: '1' | '2' | '3' | '4' | '5' | ','
  items: ConsoleNavItem[]
}

type ConsoleNavItemSource = Omit<ConsoleNavItem, 'tooltip'> & {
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
    items: [
      { id: 'Overview', label: 'Map', href: '/', icon: Cable, capability: 'scope.read', tooltipDetail: 'a live map of your servers', map: 'gateway' },
      { id: 'Attention', label: 'Needs attention', href: '/attention', icon: TriangleAlert, capability: 'scope.read', tooltipDetail: 'servers and features that need a look' },
      { id: 'Requests', label: 'Agent requests', href: '/requests', icon: MessageSquareText, capability: 'scope.operate', tooltipDetail: 'approvals and questions from agents' },
    ],
  },
  {
    id: 'gateway',
    label: 'Gateway',
    icon: Cable,
    key: '2',
    alsoResolves: ['/gateway'],
    items: [
      { id: 'Servers', label: 'Servers', href: '/gateways', icon: Server, capability: 'scope.manage', tooltipDetail: 'your MCP servers' },
      { id: 'GatewaySkills', label: 'Skills', href: '/skill-sources', icon: Brain, capability: 'platform.manage', tooltipDetail: 'skills from git repositories' },
      { id: 'Plugins', label: 'Plugins', href: '/plugins', icon: Package, capability: 'platform.manage', tooltipDetail: 'pick what your repositories give out' },
      { id: 'Imports', label: 'Import queue', href: '/imports', icon: Download, capability: 'platform.manage', tooltipDetail: 'servers that your other apps use' },
      { id: 'Browsers', label: 'Browsers', href: '/browsers', icon: MonitorSmartphone, capability: 'platform.manage', tooltipDetail: 'browsers connected to Labby' },
      { id: 'Clients', label: 'Apps', href: '/clients', icon: Plug, capability: 'platform.manage', tooltipDetail: 'apps connected to this Labby' },
      { id: 'Capabilities', label: 'Tools', href: '/tools', icon: Wrench, capability: 'scope.read', tooltipDetail: 'tools, resources and prompts' },
      { id: 'Loadouts', label: 'Loadouts', href: '/loadouts', icon: Layers, capability: 'scope.read', tooltipDetail: 'saved choices of tools' },
      { id: 'Routes', label: 'Addresses', href: '/routes', icon: Route, capability: 'platform.manage', tooltipDetail: 'public addresses with sign-in' },
      { id: 'CodeMode', label: 'Code Mode', href: '/code-mode', icon: SquareCode, capability: 'platform.manage', tooltipDetail: 'scripts that use your tools' },
    ],
  },
  {
    id: 'catalog',
    label: 'Catalog',
    icon: LibraryBig,
    key: '3',
    alsoResolves: [],
    items: [
      { id: 'Create', label: 'Create', href: '/create', icon: CirclePlus, capability: 'scope.create', tooltipDetail: 'make something new' },
      { id: 'Skills', label: 'Skills', href: '/skills', icon: Brain, capability: 'scope.read', tooltipDetail: 'Agent Skills' },
      { id: 'Artifacts', label: 'Artifacts', href: '/library', icon: Shapes, capability: 'scope.read', tooltipDetail: 'your library' },
      { id: 'Snippets', label: 'Snippets', href: '/snippets', icon: FileCode2, capability: 'scope.read', tooltipDetail: 'saved Code Mode scripts' },
    ],
  },
  {
    id: 'workspace',
    label: 'Workspace',
    icon: Bot,
    key: '4',
    alsoResolves: [],
    items: [
      { id: 'Devices', label: 'Devices', href: '/devices', icon: RadioTower, capability: 'platform.manage', tooltipDetail: 'devices, agents and servers', map: 'fleet' },
      { id: 'Sessions', label: 'Sessions', href: '/agents', icon: Bot, capability: 'scope.operate', tooltipDetail: 'agent sessions' },
      { id: 'AgentUsage', label: 'Agent usage', href: '/agent-usage', icon: ChartColumn, capability: 'scope.operate', tooltipDetail: 'sessions, tokens and cost of agent chats' },
      { id: 'Stash', label: 'Stash', href: '/stash', icon: Archive, capability: 'scope.read', tooltipDetail: 'shared files' },
      { id: 'Memory', label: 'Memory', href: '/memory', icon: NotebookPen, capability: 'scope.read', tooltipDetail: 'what your agents remember between chats' },
    ],
  },
  {
    id: 'observe',
    label: 'Observe',
    icon: Activity,
    key: '5',
    alsoResolves: [],
    items: [
      { id: 'Activity', label: 'Activity', href: '/usage', icon: Activity, capability: 'audit.read', tooltipDetail: 'calls and how fast they are', map: 'gateway' },
      { id: 'Logs', label: 'Logs', href: '/logs', icon: ScrollText, capability: 'platform.manage', tooltipDetail: 'what Labby and your servers are doing, live' },
      { id: 'Traces', label: 'Requests', href: '/traces', icon: GitBranch, capability: 'audit.read', tooltipDetail: 'one request from start to end' },
      { id: 'Host', label: 'This machine', href: '/host', icon: Cpu, capability: 'platform.manage', tooltipDetail: 'how the machine is doing' },
    ],
  },
]

export const consoleSpaces: ConsoleSpace[] = CONSOLE_SPACE_SOURCE.map((space) => ({
  id: space.id,
  label: space.label,
  icon: space.icon,
  key: space.key,
  items: space.items.map((item) => ({
    id: item.id,
    label: item.label,
    href: item.href,
    icon: item.icon,
    capability: item.capability,
    contextLine: item.contextLine,
    ...(item.map ? { map: item.map } : {}),
    tooltip: item.tooltipDetail ? `${item.label} · ${item.tooltipDetail}` : item.label,
  })),
}))

export const consoleNavItems: ConsoleNavItem[] = consoleSpaces.flatMap((space) => space.items)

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

/** Names for routes that belong to no space. */
const SPACELESS_TITLES: ReadonlyArray<readonly [prefix: string, title: string]> = [
  ['/settings', 'Settings'],
  ['/docs', 'Docs'],
  ['/design-system', 'Design system'],
  ['/approve', 'Approve'],
]

export function spacelessTitle(pathname: string): string {
  return SPACELESS_TITLES.find(([prefix]) => pathname === prefix || pathname.startsWith(`${prefix}/`))?.[1] ?? 'Labby'
}

/**
 * Routes that ship under `app/(admin)` without a sidebar entry, keyed by the
 * path prefix that `usePathname` reports for them. Every shipped route must
 * resolve here or through the sidebar model: `capabilityForPath` returning
 * `undefined` fails closed, so a missing entry locks a real page out
 * (`/stash` shipped that way once). `nav-model.test.ts`
 * enumerates `app/(admin)/**\/page.tsx` to keep this manifest complete.
 */
const DIRECT_ROUTE_MANIFEST: ReadonlyArray<readonly [prefix: string, capability: string]> = [
  ['/gateway', 'platform.manage'],
  ['/docs', 'platform.manage'],
  ['/design-system', 'platform.manage'],
  // Where a person answers for their agent.
  ['/approve', 'scope.read'],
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
  return pathname === href || pathname.startsWith(`${href}/`)
}

/** The map a route shows behind a closed sheet, if any. */
export function mapKindForPath(pathname: string): MapKind | null {
  return consoleNavItems.find((item) => item.map && isNavItemActive(item.href, pathname))?.map ?? null
}

/** Where a sheet's close button goes: the space's map page, else the Home map. */
export function mapHrefForSpace(space: SpaceId | null): string {
  return consoleSpaces.find((candidate) => candidate.id === space)?.items.find((item) => item.map)?.href ?? '/'
}
