import { skillSourcesActionUrl } from './gateway-config'
import { performServiceAction, type ServiceActionError } from './service-action-client'

/** A copy of a skill in another folder of the same source, which is not used. */
export interface SkillCopy {
  folder: string
  /** The plugin that folder is in. Absent from an older Labby. */
  plugin?: string
  /** Whether its SKILL.md is the same file. A build for another tool usually differs, and so does a different skill. */
  same_skill_md: boolean
  /** Its description, when that differs from the one in use. */
  description?: string
  /** Why it could not be served, when it was tried. */
  reason?: string
}

/** One folder of a source's served commit that holds skills. */
export interface SourceFolder {
  /** Path in the repository; `.` is its top level. */
  path: string
  /** Skills in it, including copies of ones in earlier folders. */
  skills: number
  /** Why nothing of this folder is served, if it was left out. */
  reason?: string
}

/** One skill in a source's served commit. */
export interface SourceSkill {
  name: string
  /** Folder the copy in use is in. Absent from a Labby that serves one folder per source. */
  folder?: string
  description?: string
  /** `skill://` URI clients load it by. */
  uri: string
  /** The plugin it is in, or else its source's name. */
  plugin?: string
  /** False while the skill is turned off; Labby then does not serve it. Absent from older servers. */
  agent_access?: boolean
  /** `off`: turned off, so no agent gets it. `unlisted`: not in `expose_skills`, so only Code Mode finds it. `shadowed`: an earlier source (or `$LABBY_HOME/skills`) serves the same name. */
  status: 'served' | 'off' | 'unlisted' | 'shadowed' | 'invalid'
  /** Whether `expose_skills` picks it, also when it is off, shadowed or invalid. */
  exposed?: boolean
  reason?: string
  /** Copies in other folders, in order of preference. */
  copies?: SkillCopy[]
}

/** One subagent in a source's served commit. */
export interface SourceAgent {
  name: string
  /** The plugin it is in, or else its source's name. */
  plugin: string
  /** Its file in the repository. */
  path: string
  description: string
  model?: string
  /** The only tools it may use, when it names some. */
  tools?: string[]
  /** `shadowed`: an earlier source gives the same subagent of the same plugin. */
  status: 'exposed' | 'off' | 'shadowed'
  /** Its name in Codex, when Codex chats get it. */
  codex_name?: string
  /** Whether the repository has its own Codex version. */
  codex_native: boolean
  /** Fields that a copy converted for Codex lacks. */
  codex_lost?: string[]
  notes?: string[]
}

/** One skill's `SKILL.md` and file list, as `skill_sources.read` returns it. */
export interface SkillReadout {
  source: string
  skill: SourceSkill
  files: string[]
  skill_md: string
}

/** A marketplace's plugin in another repository, with what adding it as a source takes. */
export interface ListedPlugin {
  name: string
  description?: string
  category?: string
  url: string
  ref?: string
  root?: string
  /** The source that already has it. */
  added_as?: string
}

/** One value a server needs, and where it goes. `labby_env`: Labby sends its own variable of that name. */
export interface PluginServerAsk {
  name: string
  goes_to: 'text' | 'bearer_token' | 'secret_env' | 'labby_env'
}

/** An MCP server of a plugin. It runs only once `gateway.add` has added it. */
export interface PluginServer {
  plugin: string
  name: string
  /** What `gateway.add` takes as `spec`, with `${NAME}` left in for each `text` ask. */
  spec: PluginServerSpec | null
  /** Values its files leave to whoever turns it on. */
  asks: PluginServerAsk[]
  /** The copy of its plugin's files that `spec` runs. */
  files?: string
  /** The upstream made from it. */
  upstream?: PluginServerUpstream
  /** Why Labby cannot run it. */
  refusal?: string
}

export interface PluginServerUpstream {
  name: string
  enabled: boolean
  /** What it runs or connects to: what was turned on. */
  target: string
  /** Whether the plugin would now have Labby run something else. */
  outdated: boolean
  /** Whether an update goes to another address, which gets no stored credential. */
  moved: boolean
  /** What an update needs and Labby does not have. */
  asks: PluginServerAsk[]
}

export interface PluginServerSpec {
  name: string
  command?: string
  args?: string[]
  env?: Record<string, string>
  url?: string
  headers?: Record<string, string>
  headers_env?: Record<string, string>
}

/** One git repository Labby ingests skills from, as `skill_sources.list` reports it. */
export interface SkillSource {
  name: string
  /** Configured remote with any `user:password@` removed. */
  url: string
  ref?: string
  /** The one folder of the repository that is used. */
  root?: string
  path?: string
  interval_secs: number
  /** Commit currently served, once a fetch has succeeded. */
  commit?: string
  /** Folders of the served commit that hold skills, in order of preference. */
  folders?: SourceFolder[]
  /** Skills in the served commit. */
  skills: SourceSkill[]
  /** Subagents in the served commit. Absent from an older Labby. */
  agents?: SourceAgent[]
  /** Plugins that its marketplace lists from other repositories. */
  remote_plugins?: ListedPlugin[]
  /** MCP servers of its plugins. */
  servers?: PluginServer[]
  /** The skills that clients list: every one when absent. */
  expose_skills?: string[]
  /** The subagents that chats get. */
  expose_agents?: string[]
  syncing: boolean
  last_attempt_at?: string
  last_success_at?: string
  last_error?: string
}

export interface SkillSourceInput {
  name: string
  url: string
  ref?: string
  root?: string
  path?: string
  interval_secs?: number
  expose_skills?: string[]
  /** Refuse when a source has that name, instead of updating it. */
  create?: boolean
}

interface SkillSourceList {
  sources: SkillSource[]
}

export class SkillSourcesApiError extends Error implements ServiceActionError {
  status: number
  code?: string
  param?: string

  constructor(message: string, status: number, code?: string, param?: string) {
    super(message)
    this.name = 'SkillSourcesApiError'
    this.status = status
    this.code = code
    this.param = param
  }
}

const MOCK_SOURCES: SkillSource[] = [
  {
    name: 'team',
    url: 'https://github.com/acme/agent-skills.git',
    ref: 'main',
    interval_secs: 300,
    commit: '4f2c9a1e0b7d3c5a8e6f1b2d9c0a7e3f5b8d1c2a',
    folders: [{ path: 'skills', skills: 2 }, { path: '.claude/skills', skills: 2 }],
    skills: [
      { name: 'code-review', description: 'Review a diff for correctness bugs and risky changes.', folder: 'skills', uri: 'skill://labby/code-review/SKILL.md', status: 'served', copies: [{ folder: '.claude/skills', same_skill_md: false }] },
      { name: 'release-notes', description: 'Draft release notes from merged pull requests.', folder: '.claude/skills', uri: 'skill://labby/release-notes/SKILL.md', status: 'served' },
      { name: 'triage', description: 'Label and route new issues.', folder: 'skills', uri: 'skill://labby/triage/SKILL.md', status: 'shadowed', reason: 'a skill with the same name from an earlier source is served' },
    ],
    syncing: false,
    last_attempt_at: new Date(Date.now() - 120_000).toISOString(),
    last_success_at: new Date(Date.now() - 120_000).toISOString(),
  },
]

async function call(action: string, params: object = {}, signal?: AbortSignal): Promise<SkillSource[]> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') return MOCK_SOURCES
  const result = await performServiceAction<SkillSourceList, SkillSourcesApiError>({
    action,
    params,
    signal,
    serviceLabel: 'Skill sources',
    url: skillSourcesActionUrl(),
    createError: (message, status, code, param) => new SkillSourcesApiError(message, status, code, param),
  })
  return result.sources
}

/** One skill's SKILL.md and file list from a source's served commit. */
export async function readSourceSkill(source: string, skill: string, signal?: AbortSignal): Promise<SkillReadout> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') {
    const found = MOCK_SOURCES.find((item) => item.name === source)?.skills.find((item) => item.name === skill)
    if (!found) throw new SkillSourcesApiError(`that source serves no skill named \`${skill}\``, 404, 'not_found')
    return { source, skill: found, files: ['SKILL.md', 'references/checklist.md'], skill_md: `---\nname: ${skill}\ndescription: ${found.description ?? ''}\n---\n\n# ${skill}\n\nSteps the agent follows.\n` }
  }
  return performServiceAction<SkillReadout, SkillSourcesApiError>({
    action: 'skill_sources.read',
    params: { name: source, skill },
    signal,
    serviceLabel: 'Skill sources',
    url: skillSourcesActionUrl(),
    createError: (message, status, code, param) => new SkillSourcesApiError(message, status, code, param),
  })
}

/** Every configured source with its served commit, skills, and last sync result. */
export function listSkillSources(signal?: AbortSignal) {
  return call('skill_sources.list', {}, signal)
}

/** Fetch one source, or all of them, now. A failed fetch comes back in `last_error`. */
export function syncSkillSources(name?: string) {
  return call('skill_sources.sync', name ? { name } : {})
}

/** Add a source, or update the one with the same name. Blank optional fields are omitted. */
export function addSkillSource(input: SkillSourceInput) {
  const params: SkillSourceInput = { name: input.name.trim(), url: input.url.trim() }
  if (input.ref?.trim()) params.ref = input.ref.trim()
  if (input.root?.trim()) params.root = input.root.trim()
  if (input.path?.trim()) params.path = input.path.trim()
  if (input.expose_skills) params.expose_skills = input.expose_skills
  if (input.create) params.create = true
  if (input.interval_secs !== undefined) params.interval_secs = input.interval_secs
  return call('skill_sources.add', params)
}

/** Pick what one source gives out. `null` goes back to the default; a list left out stays. */
export function exposeSkillSource(name: string, change: { skills?: string[] | null; agents?: string[] | null }) {
  return call('skill_sources.expose', { name, ...change })
}

/** Copy the files that a plugin's server runs, as they were listed. Its `spec` can be used after that. */
export function keepServerFiles(source: string, server: PluginServer) {
  return call('skill_sources.keep_server', { name: source, plugin: server.plugin, server: server.name, ...(server.files ? { files: server.files } : {}) })
}

/** Remove a source; its skills stop being served. */
export function removeSkillSource(name: string) {
  return call('skill_sources.remove', { name })
}
