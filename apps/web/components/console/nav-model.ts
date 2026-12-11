import {
  Activity,
  Archive,
  Bot,
  Boxes,
  Brain,
  Cable,
  CirclePlus,
  Clock3,
  Container,
  Cpu,
  Download,
  FileBadge,
  FileCode2,
  Folder,
  FolderKanban,
  GitBranch,
  Layers,
  LayoutDashboard,
  LibraryBig,
  ListChecks,
  MessageSquareText,
  MonitorSmartphone,
  Package,
  Plug,
  RadioTower,
  Route,
  ScrollText,
  Send,
  Server,
  Sparkles,
  SquareCode,
  TriangleAlert,
  Upload,
  Warehouse,
  Wrench,
  type LucideIcon,
} from 'lucide-react'

/**
 * Unified Labby information architecture, grouped into the five Orbit spaces
 * the dock shows. Labby owns Discover, Create, and Library; Loadouts and
 * Snippets are Library tabs rather than parallel products. Workspace collects
 * the agent-facing execution surfaces, and Observe keeps operational
 * investigation apart from control-plane configuration.
 */

export type SpaceId = 'home' | 'gateway' | 'catalog' | 'workspace' | 'observe' | 'settings'

export type MapKind = 'gateway' | 'fleet' | 'galaxy'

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
      { id: 'Overview', label: 'Map', href: '/', icon: Cable, capability: 'scope.read', tooltipDetail: 'the live gateway map', map: 'gateway' },
      { id: 'Attention', label: 'Needs attention', href: '/attention', icon: TriangleAlert, capability: 'scope.read', tooltipDetail: 'servers and capabilities that need a look' },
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
      { id: 'Servers', label: 'Servers', href: '/gateways', icon: Server, capability: 'scope.manage', tooltipDetail: 'upstream MCP servers' },
      { id: 'GatewaySkills', label: 'Skills', href: '/skill-sources', icon: Brain, capability: 'platform.manage', tooltipDetail: 'skills synced from git repositories' },
      { id: 'Imports', label: 'Import queue', href: '/imports', icon: Download, capability: 'platform.manage', tooltipDetail: 'servers found in local MCP configs' },
      { id: 'Browsers', label: 'Browsers', href: '/browsers', icon: MonitorSmartphone, capability: 'platform.manage', tooltipDetail: 'paired WebMCP browser bridges' },
      { id: 'Clients', label: 'Clients', href: '/clients', icon: Plug, capability: 'platform.manage', tooltipDetail: 'MCP clients connected to this gateway' },
      { id: 'Capabilities', label: 'Capabilities', href: '/tools', icon: Wrench, capability: 'scope.read', tooltipDetail: 'tools, resources and prompts' },
      { id: 'Loadouts', label: 'Loadouts', href: '/loadouts', icon: Layers, capability: 'scope.read', tooltipDetail: 'curated tool sets' },
      { id: 'Routes', label: 'Routes', href: '/routes', icon: Route, capability: 'platform.manage', tooltipDetail: 'protected MCP routes' },
      { id: 'Virtual', label: 'Virtual servers', href: '/virtual-servers', icon: Boxes, capability: 'platform.manage', tooltipDetail: 'built-in Labby services' },
      { id: 'CodeMode', label: 'Code Mode', href: '/code-mode', icon: SquareCode, capability: 'platform.manage', tooltipDetail: 'sandboxed tool scripting' },
    ],
  },
  {
    id: 'catalog',
    label: 'Catalog',
    icon: LibraryBig,
    key: '3',
    alsoResolves: ['/administration'],
    items: [
      { id: 'Discover', label: 'Discover', href: '/depot', icon: Sparkles, capability: 'scope.read', tooltipDetail: 'search the Labby catalog', map: 'galaxy' },
      { id: 'Create', label: 'Create', href: '/create', icon: CirclePlus, capability: 'scope.create', tooltipDetail: 'author artifacts and bundles' },
      { id: 'Skills', label: 'Skills', href: '/skills', icon: Brain, capability: 'scope.read', tooltipDetail: 'Agent Skills' },
      { id: 'Artifacts', label: 'Artifacts', href: '/library', icon: Warehouse, capability: 'scope.read', tooltipDetail: 'your library' },
      { id: 'Snippets', label: 'Snippets', href: '/snippets', icon: FileCode2, capability: 'scope.read', tooltipDetail: 'saved Code Mode scripts' },
      { id: 'Bundles', label: 'Bundles', href: '/bundles', icon: Package, capability: 'scope.read', tooltipDetail: 'artifact bundles' },
      { id: 'Sources', label: 'Sources', href: '/sources', icon: GitBranch, capability: 'platform.manage', tooltipDetail: 'catalog sources' },
      { id: 'Publishing', label: 'Publishing', href: '/publishing', icon: Send, capability: 'platform.manage', tooltipDetail: 'publish requests' },
      { id: 'Jobs', label: 'Jobs', href: '/jobs', icon: ListChecks, capability: 'platform.manage', tooltipDetail: 'catalog jobs' },
      { id: 'Uploads', label: 'Uploads', href: '/uploads', icon: Upload, capability: 'platform.manage', tooltipDetail: 'uploaded packages' },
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
      { id: 'Definitions', label: 'Definitions', href: '/definitions', icon: FileBadge, capability: 'scope.operate', tooltipDetail: 'agent definitions' },
      { id: 'Tasks', label: 'Tasks', href: '/tasks', icon: Clock3, capability: 'scope.operate', tooltipDetail: 'scheduled agent tasks' },
      { id: 'Projects', label: 'Projects', href: '/projects', icon: FolderKanban, capability: 'scope.read', tooltipDetail: 'project workspaces' },
      { id: 'DevContainers', label: 'Dev containers', href: '/dev-containers', icon: Container, capability: 'scope.operate', tooltipDetail: 'development containers' },
      { id: 'Stash', label: 'Stash', href: '/stash', icon: Archive, capability: 'scope.read', tooltipDetail: 'shared files' },
      { id: 'Files', label: 'Files', href: '/files', icon: Folder, capability: 'scope.read', tooltipDetail: 'workspace files' },
    ],
  },
  {
    id: 'observe',
    label: 'Observe',
    icon: Activity,
    key: '5',
    alsoResolves: [],
    items: [
      { id: 'Activity', label: 'Activity', href: '/usage', icon: Activity, capability: 'audit.read', tooltipDetail: 'calls, latency and throughput', map: 'gateway' },
      { id: 'Logs', label: 'Logs', href: '/logs', icon: ScrollText, capability: 'platform.manage', tooltipDetail: 'live control-plane and upstream events' },
      { id: 'Traces', label: 'Traces', href: '/traces', icon: GitBranch, capability: 'audit.read', tooltipDetail: 'correlated request flows' },
      { id: 'Host', label: 'Host', href: '/host', icon: Cpu, capability: 'platform.manage', tooltipDetail: 'gateway host health' },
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
  ['/administration', 'platform.manage'],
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
