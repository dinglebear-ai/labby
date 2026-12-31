import { skillSourcesActionUrl } from './gateway-config'
import { performServiceAction, type ServiceActionError } from './service-action-client'

/** One skill folder in a source's served commit. */
export interface SourceSkill {
  name: string
  description?: string
  /** `skill://` URI clients load it by. */
  uri: string
  /** False while the skill is turned off; Labby then does not serve it. Absent from older servers. */
  agent_access?: boolean
  /** `shadowed`: an earlier source (or `$LABBY_HOME/skills`) serves the same name. */
  status: 'served' | 'off' | 'shadowed' | 'invalid'
  reason?: string
}

/** One skill's `SKILL.md` and file list, as `skill_sources.read` returns it. */
export interface SkillReadout {
  source: string
  skill: SourceSkill
  files: string[]
  skill_md: string
}

/** One git repository Labby ingests skills from, as `skill_sources.list` reports it. */
export interface SkillSource {
  name: string
  /** Configured remote with any `user:password@` removed. */
  url: string
  ref?: string
  path?: string
  interval_secs: number
  /** Commit currently served, once a fetch has succeeded. */
  commit?: string
  /** Skills in the served commit. */
  skills: SourceSkill[]
  syncing: boolean
  last_attempt_at?: string
  last_success_at?: string
  last_error?: string
}

export interface SkillSourceInput {
  name: string
  url: string
  ref?: string
  path?: string
  interval_secs?: number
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
    skills: [
      { name: 'code-review', description: 'Review a diff for correctness bugs and risky changes.', uri: 'skill://labby/code-review/SKILL.md', status: 'served' },
      { name: 'release-notes', description: 'Draft release notes from merged pull requests.', uri: 'skill://labby/release-notes/SKILL.md', status: 'served' },
      { name: 'triage', description: 'Label and route new issues.', uri: 'skill://labby/triage/SKILL.md', status: 'shadowed', reason: 'a skill with the same name from an earlier source is served' },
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
  if (input.path?.trim()) params.path = input.path.trim()
  if (input.interval_secs !== undefined) params.interval_secs = input.interval_secs
  return call('skill_sources.add', params)
}

/** Remove a source; its skills stop being served. */
export function removeSkillSource(name: string) {
  return call('skill_sources.remove', { name })
}
