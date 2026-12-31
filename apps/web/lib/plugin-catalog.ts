import type { ListedPlugin, PluginServer, PluginServerAsk, PluginServerUpstream, SkillSource } from './api/skill-sources-client'

export type ItemKind = 'skill' | 'agent'

/** One skill or subagent of a plugin. */
export interface CatalogItem {
  kind: ItemKind
  name: string
  description?: string
  /** Whether clients list the skill, or chats get the subagent. */
  on: boolean
  /** Turned off for every agent, whatever `on` says. */
  off?: boolean
  /** What to know before turning it on, or why it is not given out. */
  notes: string[]
  /** Other plugins of the source with a copy of it, which is used when this one is off. */
  copies?: string[]
}

/** One plugin of a source, or what the source holds outside any plugin. */
export interface CatalogPlugin {
  source: string
  name: string
  items: CatalogItem[]
  servers: PluginServer[]
}

/** A plugin that a source's marketplace lists from another repository. */
export interface RemotePlugin extends ListedPlugin {
  /** The source whose marketplace lists it. */
  marketplace: string
}

/** Every plugin in the repositories this gateway has, in source order, then by name. */
export function catalogPlugins(sources: readonly SkillSource[]): CatalogPlugin[] {
  return sources.flatMap((source) => {
    const plugins = new Map<string, CatalogPlugin>()
    const pluginOf = (name: string) => {
      const known = plugins.get(name) ?? { source: source.name, name, items: [], servers: [] }
      plugins.set(name, known)
      return known
    }
    const add = (plugin: string, item: CatalogItem) => pluginOf(plugin).items.push(item)
    for (const server of source.servers ?? []) pluginOf(server.plugin).servers.push(server)
    for (const skill of source.skills) {
      add(skill.plugin ?? source.name, {
        kind: 'skill',
        name: skill.name,
        description: skill.description,
        on: skill.exposed ?? skill.status !== 'unlisted',
        copies: skill.copies?.flatMap((copy) => copy.plugin ?? []),
        off: skill.agent_access === false,
        notes: skill.status === 'off' ? ['Turned off: no agent gets it, not even through Code Mode.'] : skill.reason ? [`${skill.status === 'shadowed' ? 'Not listed' : 'Not served'}: ${skill.reason}.`] : [],
      })
    }
    for (const agent of source.agents ?? []) {
      const notes = [...(agent.notes ?? [])]
      if (agent.codex_lost?.includes('tools')) notes.push('Codex does not hold it to its tools.')
      if (agent.status === 'shadowed') notes.push('An earlier repository already gives this subagent.')
      add(agent.plugin, { kind: 'agent', name: agent.name, description: agent.description, on: agent.status !== 'off', notes })
    }
    return [...plugins.values()].sort((a, b) => a.name.localeCompare(b.name))
  })
}

/** Plugins that the marketplaces list from other repositories, each name once. */
export function remotePlugins(sources: readonly SkillSource[]): RemotePlugin[] {
  const seen = new Set<string>()
  return sources
    .flatMap((source) => (source.remote_plugins ?? []).map((plugin) => ({ ...plugin, marketplace: source.name })))
    .filter((plugin) => {
      const key = `${plugin.url} ${plugin.root ?? ''}`
      return seen.has(key) ? false : Boolean(seen.add(key))
    })
    .sort((a, b) => a.name.localeCompare(b.name))
}

/**
 * The `expose_` list that turns `changed` of one plugin on or off and leaves the
 * rest of its source as it is. A plugin that is on as a whole stays so when it
 * gets something new, unless that would turn on its copy of a skill that is off
 * elsewhere. `null` is the default for skills: every one is listed.
 */
export function exposeList(
  plugins: readonly CatalogPlugin[],
  source: string,
  kind: ItemKind,
  changed: { plugin: string; names: ReadonlySet<string>; on: boolean },
): string[] | null {
  const list: string[] = []
  let everything = true
  const isOn = (plugin: CatalogPlugin, item: CatalogItem) => plugin.name === changed.plugin && changed.names.has(item.name) ? changed.on : item.on
  const holdsOff = new Set(plugins.filter((plugin) => plugin.source === source).flatMap((plugin) =>
    plugin.items.filter((item) => item.kind === kind && !isOn(plugin, item)).flatMap((item) => item.copies ?? [])))
  for (const plugin of plugins) {
    if (plugin.source !== source) continue
    const items = plugin.items.filter((item) => item.kind === kind)
    const on = items.filter((item) => isOn(plugin, item))
    if (on.length < items.length) everything = false
    if (!on.length) continue
    if (on.length === items.length && !holdsOff.has(plugin.name)) list.push(`${plugin.name}:*`)
    else list.push(...on.map((item) => `${plugin.name}:${item.name}`))
  }
  return kind === 'skill' && everything ? null : list
}

/** What a server runs or connects to, as one line. */
export function serverTarget(server: PluginServer): string {
  const { command, args = [], url } = server.spec ?? {}
  return command ? [command, ...args].join(' ') : url ?? ''
}

/** The host a server's address leads to, or the whole address while a part of it is still open. */
export function serverHost(server: PluginServer): string {
  const url = server.spec?.url ?? ''
  return url.includes('${') || !URL.canParse(url) ? url : new URL(url).host
}

/** One name can go to two places, so each value is kept under both. */
export const askKey = ({ name, goes_to }: PluginServerAsk) => `${goes_to}/${name}`

type Values = Readonly<Record<string, string>>

/** What `gateway.add` takes for a server, with `values` for what `asks` names. */
export function serverParams(server: PluginServer, values: Values, asks: readonly PluginServerAsk[] = server.asks) {
  const given = (goesTo: PluginServerAsk['goes_to']) => asks.filter((ask) => ask.goes_to === goesTo).map((ask) => ({ name: ask.name, value: values[askKey(ask)] ?? '' }))
  const texts = new Map(given('text').map(({ name, value }) => [name, value]))
  const fill = (text: string) => text.replace(/\$\{([^}]*)\}/g, (whole, name: string) => texts.get(name) ?? whole)
  const { command, args, url, ...rest } = server.spec ?? { name: server.name }
  const token = given('bearer_token')[0]
  const secrets = given('secret_env')
  return {
    spec: {
      ...rest,
      ...(command === undefined ? {} : { command: fill(command), args: args?.map(fill) ?? [] }),
      ...(url === undefined ? {} : { url: fill(url) }),
    },
    ...(token ? { bearer_token_value: token.value } : {}),
    ...(secrets.length ? { secret_env_values: Object.fromEntries(secrets.map(({ name, value }) => [name, value])) } : {}),
  }
}

/** What `gateway.update` takes to have the upstream made of a server run what the plugin holds now. */
export function serverUpdate(server: PluginServer, made: PluginServerUpstream, values: Values) {
  const { spec, ...credentials } = serverParams(server, values, made.asks)
  const { command = null, args = [], url = null, env = {}, headers = {}, headers_env = {} } = spec
  // A new token gets a variable of its own, which an old one may share with other servers.
  const variable = `LABBY_GW_${made.name.toUpperCase().split(/[^A-Z0-9]+/).filter(Boolean).join('_')}_AUTH_HEADER`
  const bearer = credentials.bearer_token_value === undefined ? {} : { bearer_token_env: variable }
  return {
    name: made.name,
    patch: { command, args, url, env, headers, headers_env, ...(made.moved ? { bearer_token_env: null, oauth: null } : {}), ...bearer },
    ...credentials,
  }
}

/** A source name for a plugin that no other source has. */
export function sourceNameFor(plugin: string, taken: readonly string[]): string {
  const base = plugin.toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 60) || 'plugin'
  if (!taken.includes(base)) return base
  let at = 2
  while (taken.includes(`${base}-${at}`)) at += 1
  return `${base}-${at}`
}
