'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import { CircleAlert, Plus } from 'lucide-react'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { AgentAccountsApiError } from '@/lib/api/agent-accounts-client'
import {
  allowCommand,
  readApprovals,
  removeApproval,
  switchApproval,
  trustFolder,
  type ApprovalRule,
  type Approvals,
} from '@/lib/api/agent-approvals-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { getErrorMessage } from '@/lib/utils'
import { SettingsPageHead } from './settings-nav'

const day = (time: number): string => new Date(time).toLocaleDateString(undefined, { dateStyle: 'medium' })

/** What a rule allows, in the person's terms. */
function ruleName(rule: ApprovalRule): string {
  if (rule.tool === 'Bash') return rule.match
  const [, server, ...tool] = rule.tool.split('__')
  return tool.length ? `${tool.join('__')} from ${server}` : rule.tool
}

/** An MCP tool can only be allowed from its question, which knows the tool's server. */
function kind(rule: ApprovalRule): string {
  if (rule.tool !== 'Bash') return 'MCP tool'
  return rule.exact ? 'Exactly this command' : 'Command with its usual options'
}

function loadFailure(reason: unknown): string {
  return reason instanceof AgentAccountsApiError && reason.status === 404
    ? 'This gateway does not run agent sessions, so there is nothing to approve.'
    : getErrorMessage(reason, 'Could not load your approval rules. Until they can be read, Claude asks about everything.')
}

function Problem({ text }: { text: string }): React.ReactElement {
  return <p role="alert" className="hs-result"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{text}</p>
}

/** A field with its button, which says under itself why the server refused. */
function AddForm({ label, hint, placeholder, action, add }: {
  label: string
  hint: string
  placeholder: string
  action: string
  add: (text: string) => Promise<void>
}): React.ReactElement {
  const [text, setText] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string>()
  const id = `approval-${action.toLowerCase().replaceAll(' ', '-')}`

  async function submit(event: React.FormEvent): Promise<void> {
    event.preventDefault()
    if (busy || !text.trim()) return
    setBusy(true)
    setError(undefined)
    try {
      await add(text.trim())
      setText('')
    } catch (reason) {
      setError(getErrorMessage(reason, 'That could not be saved. Try again.'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <form aria-label={action} onSubmit={(event) => void submit(event)}>
      <SettingsRow
        label={label}
        htmlFor={id}
        description={hint}
        control={
          <>
            <Input id={id} className="font-mono" autoComplete="off" autoCapitalize="off" spellCheck={false} placeholder={placeholder} value={text} aria-invalid={error ? true : undefined} aria-describedby={error ? `${id}-error` : undefined} onChange={(event) => setText(event.target.value)} />
            <OrbitButton type="submit" disabled={busy || !text.trim()}><Plus aria-hidden="true" size={14} />{action}</OrbitButton>
          </>
        }
      />
      {error ? <div id={`${id}-error`}><Problem text={error} /></div> : null}
    </form>
  )
}

/** What the caller has allowed Claude for good. It holds in every app that shows their chats. */
export function ApprovalsSettingsPage(): React.ReactElement {
  const [approvals, setApprovals] = useState<Approvals>()
  const [loadError, setLoadError] = useState<string>()
  const [error, setError] = useState<string>()
  const [busy, setBusy] = useState(false)
  // Only the newest answer counts, so a slow older one never undoes a change.
  const latestLoad = useRef(0)

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    const turn = ++latestLoad.current
    try {
      const read = await readApprovals(signal)
      if (signal?.aborted || turn !== latestLoad.current) return
      setApprovals(read)
      setLoadError(undefined)
    } catch (reason) {
      if (signal?.aborted || turn !== latestLoad.current || isAbortError(reason)) return
      setLoadError(loadFailure(reason))
    }
  }, [])

  useEffect(() => {
    const controller = new AbortController()
    // A rule can be made in a chat or another app meanwhile.
    const reload = (): void => { if (!document.hidden) void load(controller.signal) }
    void load(controller.signal)
    document.addEventListener('visibilitychange', reload)
    return () => {
      controller.abort()
      document.removeEventListener('visibilitychange', reload)
    }
  }, [load])

  async function change(work: () => Promise<unknown>): Promise<void> {
    if (busy) return
    setBusy(true)
    setError(undefined)
    try {
      await work()
    } catch (reason) {
      setError(getErrorMessage(reason, 'That did not work. Try again.'))
    } finally {
      await load()
      setBusy(false)
    }
  }

  async function add(work: () => Promise<unknown>): Promise<void> {
    await work()
    await load()
  }

  const own = approvals?.rules.filter((rule) => !rule.followed) ?? []
  const followed = approvals?.rules.filter((rule) => rule.followed) ?? []
  const from = approvals?.from ?? 'your main Labby'

  return (
    <>
      <SettingsPageHead />
      {loadError ? <Problem text={loadError} /> : null}
      {error ? <Problem text={error} /> : null}
      {!approvals && !loadError ? <p role="status" className="hs-card-desc">Loading your approval rules…</p> : null}
      {approvals ? (
        <>
          <SettingsCard title="Always allowed">
            <p className="hs-card-desc" style={{ paddingBottom: 14 }}>Claude does these without asking, in every app that shows your chats and with none open. It still asks in plan mode, when Claude’s own safety checks or your Claude settings ask, and for commands that chain or run others. Codex questions aren’t covered: Codex always asks.</p>
            {own.map((rule) => (
              <SettingsRow
                key={rule.id}
                label={<span className="font-mono [overflow-wrap:anywhere]">{ruleName(rule)}</span>}
                htmlFor={`approval-${rule.id}`}
                description={`${kind(rule)} · added ${rule.made_in ? `in ${rule.made_in}, ` : ''}${day(rule.made_at)}`}
                control={
                  <>
                    <Switch id={`approval-${rule.id}`} checked={rule.on} disabled={busy} onCheckedChange={(on) => void change(() => switchApproval({ id: rule.id }, on))} />
                    <OrbitButton aria-label={`Remove ${ruleName(rule)}`} disabled={busy} onClick={() => void change(() => removeApproval({ id: rule.id }))}>Remove</OrbitButton>
                  </>
                }
              />
            ))}
            {own.length ? null : <p className="hs-card-desc" style={{ paddingBottom: 14 }}>No rules yet. Choose “Always allow” on a question in a chat, or add a command here.</p>}
            <AddForm label="Allow a command" hint="Common ones such as git status come with their usual options. Any other is allowed only in exactly these words." placeholder="git status" action="Add command" add={(match) => add(() => allowCommand(match))} />
          </SettingsCard>
          {followed.length ? (
            <SettingsCard title={`From ${from}`}>
              <p className="hs-card-desc" style={{ paddingBottom: 14 }}>{`These are used here because this machine uses ${from}’s settings. Change them there. To stop one on this machine only, add the same rule here and turn it off.`}</p>
              {followed.map((rule) => <SettingsRow key={rule.id} label={<span className="font-mono [overflow-wrap:anywhere]">{ruleName(rule)}</span>} description={kind(rule)} />)}
            </SettingsCard>
          ) : null}
          <SettingsCard title="Trusted folders">
            <p className="hs-card-desc" style={{ paddingBottom: 14 }}>Claude reads and changes files in these folders without asking, except settings and keys such as .git, .claude and .env. A search of the whole folder can still show lines of them. These folders count on this machine only.</p>
            {approvals.folders.map((folder) => (
              <SettingsRow
                key={folder.path}
                label={<span className="font-mono [overflow-wrap:anywhere]">{folder.path}</span>}
                htmlFor={`approval-${folder.path}`}
                description={`Added ${day(folder.made_at)}`}
                control={
                  <>
                    <Switch id={`approval-${folder.path}`} checked={folder.on} disabled={busy} onCheckedChange={(on) => void change(() => switchApproval({ folder: folder.path }, on))} />
                    <OrbitButton aria-label={`Stop trusting ${folder.path}`} disabled={busy} onClick={() => void change(() => removeApproval({ folder: folder.path }))}>Remove</OrbitButton>
                  </>
                }
              />
            ))}
            {approvals.folders.length ? null : <p className="hs-card-desc" style={{ paddingBottom: 14 }}>No trusted folders.</p>}
            <AddForm label="Trust a folder" hint="Its whole path on this gateway. Your home folder is too wide." placeholder="/home/user/project" action="Add folder" add={(folder) => add(() => trustFolder(folder))} />
          </SettingsCard>
        </>
      ) : null}
    </>
  )
}
