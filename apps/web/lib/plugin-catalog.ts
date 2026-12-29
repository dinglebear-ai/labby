import type { ListedPlugin, PluginHooks, PluginServer, SkillSource } from './api/skill-sources-client'

export type ItemKind = 'skill' | 'agent'

/** One skill or subagent of a plugin. */
export interface CatalogItem {
  kind: ItemKind
  name: string
  description?: string
  /** Whether clients list the skill, or chats get the subagent. */
  on: boolean
  /** What to know before turning it on, or why it is not given out. */
  notes: string[]
}

/** One plugin of a source, or what the source holds outside any plugin. */
export interface CatalogPlugin {
  source: string
  name: string
  items: CatalogItem[]
  servers: PluginServer[]
  hooks?: PluginHooks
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
    const pluginOf = (name: string): CatalogPlugin => {
      const known = plugins.get(name) ?? { source: source.name, name, items: [], servers: [] }
      plugins.set(name, known)
      return known
    }
    const add = (plugin: string, item: CatalogItem) => pluginOf(plugin).items.push(item)
    for (const hooks of source.hooks ?? []) pluginOf(hooks.plugin).hooks = hooks
    for (const server of source.servers ?? []) pluginOf(server.plugin).servers.push(server)
    for (const skill of source.skills) {
      add(skill.plugin ?? source.name, {
        kind: 'skill',
        name: skill.name,
        description: skill.description,
        on: skill.status !== 'unlisted',
        notes: skill.reason ? [`${skill.status === 'shadowed' ? 'Not listed' : 'Not served'}: ${skill.reason}.`] : [],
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
 * gets something new. A newly enabled command or marketplace needs an explicit
 * selection even when it is the only skill in the source.
 */
export function exposeList(
  plugins: readonly CatalogPlugin[],
  source: string,
  kind: ItemKind,
  changed: { plugin: string; names: ReadonlySet<string>; on: boolean },
): string[] | null {
  const list: string[] = []
  let everything = true
  for (const plugin of plugins) {
    if (plugin.source !== source) continue
    const items = plugin.items.filter((item) => item.kind === kind)
    const on = items.filter((item) => plugin.name === changed.plugin && changed.names.has(item.name) ? changed.on : item.on)
    if (on.length < items.length || items.some((item) => !item.on)) everything = false
    if (!on.length) continue
    if (on.length === items.length) list.push(`${plugin.name}:*`)
    else list.push(...on.map((item) => `${plugin.name}:${item.name}`))
  }
  return kind === 'skill' && everything ? null : list
}

/** What a server runs or connects to, as one line. */
export function serverTarget(server: PluginServer): string {
  const { command, args = [], url } = server.spec ?? {}
  return command ? [command, ...args].join(' ') : url ?? ''
}

/** What `gateway.add` takes for a server, with `values` for what it asks. */
export function serverParams(server: PluginServer, values: Readonly<Record<string, string>>) {
  const given = (goesTo: string) => server.asks.filter((ask) => ask.goes_to === goesTo)
  const fill = (text: string) => given('text').reduce((filled, { name }) => filled.replaceAll(`\${${name}}`, () => values[name] ?? ''), text)
  const { command, args, url, ...rest } = server.spec ?? { name: server.name }
  const token = given('bearer_token')[0]
  const secrets = given('secret_env')
  return {
    spec: {
      ...rest,
      ...(command === undefined ? {} : { command: fill(command), args: args?.map(fill) ?? [] }),
      ...(url === undefined ? {} : { url: fill(url) }),
    },
    ...(token ? { bearer_token_value: values[token.name] } : {}),
    ...(secrets.length ? { secret_env_values: Object.fromEntries(secrets.map(({ name }) => [name, values[name] ?? ''])) } : {}),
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
