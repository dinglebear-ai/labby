import type { GatewayOperationalInput } from './gateway-operational-state'
import { parseStdioCommandLine } from '@/lib/stdio-command'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import type { CreateGatewayInput } from '@/lib/types/gateway'

// ── Result list (Orbit prototype `paletteItems`) ─────────────────────────────

/** The prototype's groups, in the order the palette lists them. */
export const PALETTE_GROUPS = ['Servers', 'Devices', 'Actions', 'Tools', 'Catalog', 'Commands', 'Go to'] as const

export type PaletteGroup = (typeof PALETTE_GROUPS)[number]

/** Without a query, each group shows at most this many rows. */
export const PALETTE_GROUP_CAP = 4

/** The whole list is capped, as in the prototype. */
export const PALETTE_RESULT_LIMIT = 40

/** The minimum every row carries; the palette attaches what it runs. */
export type PaletteEntry = {
  id: string
  group: PaletteGroup
  label: string
  meta: string
  /** Extra text the query also matches (descriptions, endpoints, tool names). */
  keywords?: readonly string[]
}

/** The label on the input's right edge. */
export type PaletteScope = 'Everything' | 'Actions'

/** A leading `>` narrows the palette to Actions and Commands. */
export function parsePaletteQuery(raw: string): { scope: PaletteScope; query: string } {
  const trimmed = raw.trim()
  if (trimmed.startsWith('>')) return { scope: 'Actions', query: trimmed.slice(1).trim().toLowerCase() }
  return { scope: 'Everything', query: trimmed.toLowerCase() }
}

/**
 * Filter, order and cap the palette's rows. A query matches the label, the
 * meta line or a keyword; with no query each group keeps its first four rows.
 */
export function buildPaletteList<T extends PaletteEntry>(items: readonly T[], raw: string): { scope: PaletteScope; items: T[] } {
  const { scope, query } = parsePaletteQuery(raw)
  const order = (item: T) => PALETTE_GROUPS.indexOf(item.group)
  let list = [...items].sort((a, b) => order(a) - order(b))
  if (scope === 'Actions') list = list.filter((item) => item.group === 'Actions' || item.group === 'Commands')
  if (query) {
    list = list.filter((item) =>
      [item.label, item.meta, ...(item.keywords ?? [])].some((field) => field.toLowerCase().includes(query)),
    )
  } else {
    const seen = new Map<PaletteGroup, number>()
    list = list.filter((item) => {
      const count = (seen.get(item.group) ?? 0) + 1
      seen.set(item.group, count)
      return count <= PALETTE_GROUP_CAP
    })
  }
  return { scope, items: list.slice(0, PALETTE_RESULT_LIMIT) }
}

function plural(count: number, one: string, many: string): string {
  return `${count} ${count === 1 ? one : many}`
}

/** Footer count, e.g. `320 actions · 21 services`, from the live action catalog. */
export function paletteCatalogSummary(services: ReadonlyArray<{ actions: readonly unknown[] }>): string {
  const actions = services.reduce((sum, service) => sum + service.actions.length, 0)
  return `${plural(actions, 'action', 'actions')} · ${plural(services.length, 'service', 'services')}`
}

/** Go-to meta line: the page's space and its dock shortcut. */
export function paletteSpaceMeta(space: { label: string; key: string }): string {
  return /^[1-9]$/.test(space.key) ? `${space.label} · ⌘${space.key}` : space.label
}

/**
 * What a destructive action's typed confirmation asks for: the first required
 * parameter's value (the server name for `gateway.remove`), as the prototype
 * confirms against the action's subject. Falls back to the action name.
 */
export function paletteConfirmPhrase(
  action: { action: string; params: ReadonlyArray<{ name: string; required: boolean }> },
  params: Record<string, unknown>,
): string {
  const first = action.params.find((param) => param.required)
  const value = first ? params[first.name] : undefined
  return typeof value === 'string' && value.trim() ? value.trim() : action.action
}

// ── Action form values ───────────────────────────────────────────────────────

type PaletteParam = { name: string; ty: string; required: boolean }

/** The most characters one field sends. A longer value is reported, never cut. */
const PALETTE_VALUE_LIMIT = 2000

/** Coerce one non-blank form value to its declared type; anything the type does not explain goes through as typed. */
function coercePaletteParam(raw: string, ty: string): { value: unknown } | { problem: string } {
  const type = ty.toLowerCase().replace(/\s*\|\s*null$/, '')
  if (type === 'integer' || type === 'number') {
    const parsed = Number(raw)
    // An integer that a JavaScript number cannot hold would be sent as another one.
    const exact = type === 'integer' ? Number.isSafeInteger(parsed) : Number.isFinite(parsed)
    return { value: exact ? parsed : raw }
  }
  if (type === 'boolean') {
    const word = raw.trim().toLowerCase()
    if (word === 'true' || word === '1') return { value: true }
    if (word === 'false' || word === '0') return { value: false }
    return { value: raw }
  }
  // `string`, and unions of literals such as `personal|team`.
  if (type === 'string' || type.includes('|')) return { value: raw }
  // Everything else (`object`, `json`, `string[]`, `DraftEntry[]`, …) is structured.
  try {
    const parsed: unknown = JSON.parse(raw)
    if (type !== 'string[]' || Array.isArray(parsed)) return { value: parsed }
  } catch {
    if (type !== 'string[]' || raw.trim().startsWith('[')) return { problem: 'enter valid JSON' }
  }
  return { value: raw.split(',').map((item) => item.trim()).filter(Boolean) }
}

/**
 * Turn an action form's text fields into request params. A blank optional
 * field is left out, so the action applies its own default; a blank required
 * field, malformed JSON and an overlong value are reported instead of being sent.
 */
export function buildPaletteActionParams(
  declared: readonly PaletteParam[],
  values: Iterable<readonly [string, string]>,
): { params: Record<string, unknown>; problems: string[] } {
  const entered = new Map(values)
  const params: Record<string, unknown> = {}
  const problems: string[] = []
  for (const param of declared) {
    const raw = entered.get(param.name) ?? ''
    if (raw.trim() === '') {
      if (param.required) problems.push(`${param.name}: required`)
      continue
    }
    if (raw.length > PALETTE_VALUE_LIMIT) {
      problems.push(`${param.name}: use at most ${PALETTE_VALUE_LIMIT} characters (${raw.length} entered)`)
      continue
    }
    const result = coercePaletteParam(raw, param.ty)
    if ('problem' in result) problems.push(`${param.name}: ${result.problem}`)
    else params[param.name] = result.value
  }
  return { params, problems }
}

/** An action's answer as text, or null when it carried no data. */
export function paletteResultText(result: unknown): string | null {
  if (result === null || result === undefined || result === '') return null
  if (typeof result === 'string') return result
  if (typeof result === 'object' && !Array.isArray(result) && Object.keys(result).length === 0) return null
  return JSON.stringify(result, null, 2)
}

export type PaletteCount = { key: string; value: number }

// ── Gateway connection status (mock parity: the per-service detail header) ────

export type PaletteTone = 'success' | 'info' | 'warn' | 'error' | 'muted'

export type GatewayConnection = {
  /** Lowercase status word, matching the mock's `healthy` / `needs auth` copy. */
  label: string
  tone: PaletteTone
}

/** Minimal structural shape needed to describe a gateway's connection state. */
export type GatewayConnectionInput = {
  enabled?: boolean
  status: GatewayOperationalInput['status']
  warnings?: ReadonlyArray<{ code: string; message: string }>
}

function mentionsAuth(gateway: GatewayConnectionInput): boolean {
  const haystack = [
    gateway.status.last_error ?? '',
    ...(gateway.warnings ?? []).flatMap((w) => [w.code, w.message]),
  ]
    .join(' ')
    .toLowerCase()
  return /\bauth|unauthori[sz]ed|401\b/.test(haystack)
}

/**
 * Map a gateway to the palette's compact operational vocabulary.
 * The mock distinguishes `token expired` from `needs auth`; this console has no
 * token-expiry field, so an auth-flavoured failure collapses to `needs auth`.
 */
export function describeGatewayConnection(gateway: GatewayConnectionInput): GatewayConnection {
  const operational = describeGatewayOperationalState(gateway)

  if (operational.kind === 'idle') return { label: operational.label.toLowerCase(), tone: 'muted' }
  if (operational.kind === 'disabled') return { label: 'disabled', tone: 'muted' }
  if (operational.kind === 'disconnected') {
    return mentionsAuth(gateway)
      ? { label: 'needs auth', tone: 'warn' }
      : { label: 'disconnected', tone: 'error' }
  }
  if (operational.kind === 'degraded') {
    return mentionsAuth(gateway)
      ? { label: 'needs auth', tone: 'warn' }
      : { label: 'needs attention', tone: 'warn' }
  }
  if (operational.kind === 'discovering') return { label: 'discovering', tone: 'info' }
  return { label: 'healthy', tone: 'success' }
}


// ── Inline "Add Server" flow (mock parity: the palette's add-server sheet) ────

export type PaletteAddAuth = 'none' | 'bearer' | 'oauth'

export type PaletteAddForm = {
  name: string
  /** Endpoint URL or stdio command line. */
  target: string
  auth: PaletteAddAuth
  tokenEnv: string
  /** `KEY=value, KEY=value` for stdio upstreams. */
  env: string
  proxyResources: boolean
  proxyPrompts: boolean
}

/** `https://…` targets are HTTP upstreams; anything else is a stdio command. */
export function detectPaletteAddTransport(target: string): 'http' | 'stdio' | null {
  const value = target.trim()
  if (!value) return null
  return /^https?:\/\//i.test(value) ? 'http' : 'stdio'
}

/** Parse `KEY=value, KEY=value` into an env map. Malformed entries are dropped. */
export function parsePaletteEnvPairs(raw: string): Record<string, string> {
  const env: Record<string, string> = {}
  for (const pair of raw.split(',')) {
    const eq = pair.indexOf('=')
    if (eq <= 0) continue
    const key = pair.slice(0, eq).trim()
    const value = pair.slice(eq + 1).trim()
    if (key) env[key] = value
  }
  return env
}

/**
 * Turn the inline add-server form into a `CreateGatewayInput`.
 * Returns null when there is no target to add — the caller surfaces the error.
 */
export function buildAddServerInput(form: PaletteAddForm): CreateGatewayInput | null {
  const transport = detectPaletteAddTransport(form.target)
  if (!transport) return null

  const target = form.target.trim()
  const fallbackName =
    transport === 'http' ? hostnameOf(target) : target.trim().split(/\s+/)[0]
  const name = form.name.trim() || fallbackName

  if (transport === 'http') {
    const tokenEnv = form.tokenEnv.trim()
    return {
      name,
      transport: 'http',
      config: {
        url: target,
        ...(form.auth === 'bearer' && tokenEnv ? { bearer_token_env: tokenEnv } : {}),
        ...(form.auth === 'oauth' ? { oauth_enabled: true } : {}),
        proxy_resources: form.proxyResources,
        proxy_prompts: form.proxyPrompts,
      },
    }
  }

  // Reuse the console's shared tokenizer so quoted args and leading env
  // assignments behave exactly as they do in the full add-server dialog.
  let command: string
  let args: string[]
  try {
    ;({ command, args } = parseStdioCommandLine(target))
  } catch {
    return null
  }
  if (!command) return null

  const env = parsePaletteEnvPairs(form.env)
  return {
    name,
    transport: 'stdio',
    config: {
      command,
      ...(args.length ? { args } : {}),
      ...(Object.keys(env).length ? { env } : {}),
      proxy_resources: form.proxyResources,
      proxy_prompts: form.proxyPrompts,
    },
  }
}

function hostnameOf(url: string): string {
  try {
    return new URL(url).hostname
  } catch {
    return url
  }
}
