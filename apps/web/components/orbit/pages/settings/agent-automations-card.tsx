import { useEffect, useRef, useState } from 'react'
import { automationReducer, SUPPORTED_PROTOCOL_VERSIONS, type AutomationDefinition, type AutomationEntry, type AutomationState, type AutomationTrigger, type StateAction } from '@microsoft/agent-host-protocol'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitButton } from '@/components/orbit/orbit-page'
import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { agentHostAction, listAgentPools, type AgentPool, type AgentAccount } from '@/lib/api/agent-accounts-client'
import { hasMockDataAuthMode } from '@/lib/auth/auth-mode'
import { setupApi } from '@/lib/api/setup-client'
import { folderUri, openBrowserClient, type AgentHostClient } from '@/lib/api/phoenix-agent-host'
import { getErrorMessage } from '@/lib/utils'

const channel = 'ahp-automations://'
type Webhook = { path: string; url?: string; key: string }

export function AgentAutomationsCard({ accounts }: { accounts: AgentAccount[] }) {
  const [open, setOpen] = useState(false)
  return (
    <SettingsCard title="Automations and webhooks">
      <SettingsRow label="Agent tasks" description="Start a chat on this gateway on a schedule, from a signed webhook or on demand."
        control={<OrbitButton onClick={() => setOpen(!open)} aria-expanded={open}>{open ? 'Close automations' : 'Manage automations'}</OrbitButton>} />
      {open ? <Catalogue accounts={accounts} /> : null}
    </SettingsCard>
  )
}

function Catalogue({ accounts }: { accounts: AgentAccount[] }) {
  const [recent, setRecent] = useState<string[]>([])
  const [advertised, setAdvertised] = useState<string[]>([])
  const [catalogue, setCatalogue] = useState<AutomationState>()
  const [editing, setEditing] = useState<AutomationEntry | 'new'>()
  const [confirm, setConfirm] = useState<{ entry: AutomationEntry; trigger?: string }>()
  const [hook, setHook] = useState<Webhook>()
  const [error, setError] = useState<string>()
  const [busy, setBusy] = useState(false)
  const connection = useRef<AgentHostClient | null>(null)
  const pending = useRef<number | undefined>(undefined)

  useEffect(() => {
    let closed = false
    const clientId = crypto.randomUUID()
    async function watch() {
      const client = await openBrowserClient()
      if (closed) return client.shutdown()
      connection.current = client
      const init = await client.initialize({ clientId, protocolVersions: SUPPORTED_PROTOCOL_VERSIONS, initialSubscriptions: ['ahp-root://'] })
      const root = init.snapshots?.find(snapshot => snapshot.resource === 'ahp-root://')?.state
      if (root && 'agents' in root && Array.isArray(root.agents)) setAdvertised(root.agents.map(agent => agent.provider))
      const { result, subscription } = await client.subscribe(channel)
      const state = result.snapshot?.state
      if (!state || !('entries' in state) || !Array.isArray(state.entries)) throw new Error('This agent host did not return an automation list.')
      setCatalogue({ entries: state.entries })
      for await (const event of subscription) {
        if (closed || event.type !== 'action') continue
        const { action, origin, rejectionReason } = event.params
        if (!rejectionReason && (action.type === 'automation/set' || action.type === 'automation/removed')) {
          setCatalogue(previous => previous && automationReducer(previous, action))
        }
        if (origin?.clientId === clientId && origin.clientSeq === pending.current) {
          pending.current = undefined
          setBusy(false)
          if (rejectionReason) setError(rejectionReason)
          else setEditing(undefined)
        }
      }
      throw new Error('Agent host disconnected. Close and reopen automations to reload them.')
    }
    void watch().catch(reason => {
      if (closed) return
      setCatalogue(undefined)
      setError(getErrorMessage(reason, 'Could not load automations.'))
    })
    return () => {
      closed = true
      void connection.current?.shutdown().catch(() => undefined)
    }
  }, [])

  useEffect(() => {
    if (!editing || !connection.current) return
    void connection.current.request('listSessions', { channel: 'ahp-root://', limit: 25 }).then(
      page => setRecent(page.items.flatMap(item => item.workingDirectories ?? []).filter(path => path.startsWith('file:///'))),
      () => setRecent([]),
    )
  }, [editing])

  function change(action: StateAction) {
    if (!connection.current || busy) return
    setError(undefined)
    try {
      pending.current = connection.current.dispatch(channel, action).clientSeq
      setBusy(true)
    } catch (cause) {
      setError(getErrorMessage(cause, 'Could not send change.'))
    }
  }

  async function request(work: () => Promise<void>) {
    setError(undefined)
    setBusy(true)
    try { await work() } catch (cause) { setError(getErrorMessage(cause, 'Request failed.')) } finally { setBusy(false) }
  }

  function save(definition: AutomationDefinition) {
    if (!editing) return
    if (editing === 'new') {
      change({ type: 'automation/createRequested', resource: 'ahp-automation:/' + crypto.randomUUID(), definition } as StateAction)
    } else {
      if (catalogue?.entries.find(item => item.resource === editing.resource)?.modifiedAt !== editing.modifiedAt) {
        setError('This automation changed elsewhere. Cancel and reopen it before saving.')
        return
      }
      change({ type: 'automation/updateRequested', resource: editing.resource, changes: definition } as StateAction)
    }
  }

  return <>
    {!catalogue && !error ? <p role="status" className="hs-card-desc px-4">Loading automations…</p> : null}
    {hook ? <>
      <p role="status" className="hs-card-desc px-4">Save this signing key in the sender now. You can only see it once.</p>
      <SettingsRow label="Webhook URL" htmlFor="hook-url" control={<Input id="hook-url" readOnly value={hook.url ?? new URL(hook.path, window.location.origin).href} />} />
      <SettingsRow label="Signing key" htmlFor="hook-key" control={<Input id="hook-key" readOnly autoComplete="off" value={hook.key} />} />
      <SettingsRow control={<OrbitButton onClick={() => setHook(undefined)}>Dismiss key</OrbitButton>} />
    </> : null}
    {catalogue && !hook && !editing ? <>
      {catalogue.entries.map(entry => {
        const { resource, definition } = entry
        return <div key={resource}>
          <SettingsRow label={definition.title}
            description={[definition.session.provider, definition.enabled ? 'Enabled' : 'Paused', entry.nextRunAt && 'Next run ' + new Date(entry.nextRunAt).toLocaleString(), entry.runs[0] && 'Last run ' + entry.runs[0].lifecycle.status].filter(Boolean).join(' · ')}
            control={<>
              <OrbitButton disabled={busy} onClick={() => { setError(undefined); setEditing(entry) }}>Edit</OrbitButton>
              <OrbitButton disabled={busy} onClick={() => void request(async () => {
                await connection.current?.request('runAutomation', { channel, automation: resource, requestId: crypto.randomUUID() })
              })}>Run now</OrbitButton>
              <OrbitButton disabled={busy} onClick={() => setConfirm({ entry })}>Remove</OrbitButton>
            </>} />
          {definition.triggers.map(trigger => trigger.kind === 'event' ?
            <SettingsRow key={trigger.id} label={trigger.title} description={trigger.id}
              control={<OrbitButton disabled={busy} onClick={() => setConfirm({ entry, trigger: trigger.id })}>Generate signing key</OrbitButton>} /> : null)}
        </div>
      })}
      <SettingsRow control={<OrbitButton disabled={busy} onClick={() => { setError(undefined); setEditing('new') }}>New automation</OrbitButton>} />
    </> : null}
    {catalogue && editing ? <AutomationEditor recent={recent} accounts={accounts} advertised={advertised} original={editing === 'new' ? undefined : editing.definition} busy={busy}
      cancel={() => { setEditing(undefined); setError(undefined) }} save={save} /> : null}
    {error ? <p role="alert" className="hs-result">{error}</p> : null}
    <ActionConfirmationDialog open={!!confirm} busy={busy}
      title={confirm?.trigger ? 'Generate a new signing key?' : 'Remove ' + confirm?.entry.definition.title + '?'}
      description={confirm?.trigger ? 'Any old key stops working immediately. Update the sender with the new key.' : 'This stops its runs and removes its schedules and webhook addresses.'}
      confirmLabel={confirm?.trigger ? 'Generate key' : 'Remove automation'}
      onOpenChange={open => { if (!open) setConfirm(undefined) }}
      onConfirm={() => {
        if (!confirm) return
        const resource = confirm.entry.resource
        const trigger = confirm.trigger
        setConfirm(undefined)
        if (trigger) void request(async () => setHook(await agentHostAction<Webhook>('webhooks.open', { automation: resource, trigger_id: trigger })))
        else change({ type: 'automation/removed', resource } as StateAction)
      }} />
  </>
}

export function AutomationEditor({ recent = [], accounts, advertised, original, busy, save, cancel }: {
  recent?: string[]
  advertised: string[]
  accounts: AgentAccount[]
  original?: AutomationDefinition
  busy: boolean
  save: (value: AutomationDefinition) => void
  cancel: () => void
}) {
  const [folders, setFolders] = useState<string[]>([])
  const [pools, setPools] = useState<AgentPool[]>([])
  useEffect(() => {
    const controller = new AbortController()
    void listAgentPools(controller.signal).then(setPools).catch(cause => {
      if (!controller.signal.aborted) setError(getErrorMessage(cause, 'Could not load account pools.'))
    })
    return () => controller.abort()
  }, [])
  // A missing provider follows the host’s first advertised agent, regardless of account order.
  const [provider, setProvider] = useState(original?.session.provider ?? 'default')
  const selectedAgent = provider === 'default' ? advertised[0] : provider
  const [account, setAccount] = useState(String(original?.session.config?.account ?? 'default'))
  const [enabled, setEnabled] = useState(original?.enabled ?? false)
  const [triggers, setTriggers] = useState(original?.triggers ?? [])
  const [error, setError] = useState<string>()
  const providers = new Set(['default', ...advertised, provider])

  function submit(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const data = new FormData(event.currentTarget)
    const field = (key: string) => String(data.get(key) ?? '').trim()
    const config = { ...original?.session.config }
    if (account === 'default') delete config.account
    else config.account = account
    const folder = field('folder')
    if (folder && !folder.startsWith('/') && !folder.startsWith('file:///')) {
      setError('Use an absolute folder path on the gateway.')
      return
    }
    setError(undefined)
    const directories = original?.session.workingDirectories ?? []
    const path = folder ? [folderUri(folder).replaceAll('#', '%23').replaceAll('?', '%3F')] : []
    try {
      save({
        ...original,
        enabled,
        title: field('title'),
        message: { ...original?.message, text: String(data.get('message') ?? ''), origin: original?.message.origin ?? { kind: 'automation' } },
        session: { ...original?.session, provider: provider === 'default' ? undefined : provider, config, workingDirectories: [...path, ...directories.slice(1)] },
        triggers: triggers.map(trigger => {
          if (trigger.kind === 'schedule') return { ...trigger, schedule: {
            ...trigger.schedule, expression: field('cron-' + trigger.id), timeZone: field('zone-' + trigger.id),
          } }
          const options = JSON.parse(field('options-' + trigger.id))
          if (!options?.only || Array.isArray(options.only) || typeof options.only !== 'object' || !Object.keys(options.only).length) {
            throw new Error('Specify at least one allowed event field in “only”.')
          }
          return { ...trigger, config: { ...options, signature: field('signature-' + trigger.id) || trigger.config?.signature || 'standard' } }
        }),
      } as AutomationDefinition)
    } catch (cause) {
      setError(cause instanceof SyntaxError ? 'Check the JSON in webhook filters.' : getErrorMessage(cause, 'Could not save the automation.'))
    }
  }

  return <form aria-label={original ? 'Edit automation' : 'New automation'} onSubmit={submit}>
    <fieldset disabled={busy} className="grid min-w-0 gap-3 py-4">
      <label className="hs-setting-title mx-4 grid gap-1">Name<Input required name="title" list="automation-names" pattern=".*\S.*" defaultValue={original?.title} /></label>
      <label className="hs-setting-title mx-4 grid gap-1">Message<Textarea required name="message" placeholder="Summarize changes since yesterday and list open questions." defaultValue={original?.message.text} /></label>
      <label className="hs-setting-title mx-4 grid gap-1">Working folder on the gateway<Input name="folder" list="automation-folders" onFocus={() => {
        if (hasMockDataAuthMode()) return
        void setupApi.folders().then(result => setFolders(result.folders.map(item => item.path)),
          reason => setError(getErrorMessage(reason, 'Could not list gateway folders. Enter an absolute path.')))
      }} placeholder="/home/user/project" defaultValue={original?.session.workingDirectories?.[0]} /></label>
      <datalist id="automation-names"><option value="Daily summary" /><option value="Weekly review" /></datalist>
      <datalist id="automation-folders">{[...new Set([...recent, ...folders])].map(path => <option key={path} value={path} />)}</datalist>
      <datalist id="automation-times">
        <option value="0 9 * * 1-5">Weekdays at 9 am</option>
        <option value="0 9 * * *">Every day at 9 am</option>
        <option value="0 9 * * 1">Mondays at 9 am</option>
      </datalist>
      <datalist id="automation-zones">
        {[...new Set([Intl.DateTimeFormat().resolvedOptions().timeZone, 'UTC', ...Intl.supportedValuesOf('timeZone')])].map(zone => <option key={zone} value={zone} />)}
      </datalist>
      <SettingsRow label="Agent" htmlFor="automation-agent" control={
        <Select value={provider} onValueChange={next => { setProvider(next); setAccount('default') }}>
          <SelectTrigger id="automation-agent"><SelectValue /></SelectTrigger>
          <SelectContent>{[...providers].map(name => <SelectItem key={name} value={name}>{name === 'default' ? advertised[0] ? `Host default (${advertised[0]})` : 'Host default' : name}</SelectItem>)}</SelectContent>
        </Select>
      } />
      <SettingsRow label="Account" htmlFor="automation-account" control={
        <Select value={account} onValueChange={setAccount}>
          <SelectTrigger id="automation-account"><SelectValue placeholder="Saved account or pool" /></SelectTrigger>
          <SelectContent>
            <SelectItem value="default">Agent default</SelectItem>
            {pools.filter(pool => pool.provider === selectedAgent).map(pool => <SelectItem key={pool.id} value={pool.id}>{pool.label} (pool)</SelectItem>)}
            {accounts.filter(a => a.provider === selectedAgent).map(a => <SelectItem key={a.id} value={a.id}>{a.label}</SelectItem>)}
          </SelectContent>
        </Select>
      } />
      {!triggers.length ? <p className="hs-card-desc px-4">Runs on demand until you add a trigger.</p> : null}
      {triggers.map((trigger, index) => {
        const id = trigger.id
        const options = trigger.kind === 'event' ? { ...trigger.config } : {}
        const signature = String(options.signature ?? 'standard')
        delete options.signature
        return <fieldset className="grid min-w-0 gap-2 py-2" key={id}>
          <legend className="orbit-card-title mx-4 pb-2">{trigger.kind === 'schedule' ? 'Schedule' : 'Webhook'} {index + 1}</legend>
          {trigger.kind === 'schedule' ? <>
            <label className="hs-setting-title mx-4 grid gap-1">Cron expression<Input required list="automation-times" name={'cron-' + id} defaultValue={trigger.schedule.expression} /></label>
            <p className="hs-card-desc px-4">Minute, hour, day of month, month and day of week. Use 0 9 * * 1-5 for weekdays at 9 am.</p>
            <label className="hs-setting-title mx-4 grid gap-1">Time zone<Input required list="automation-zones" name={'zone-' + id} defaultValue={trigger.schedule.timeZone} /></label>
          </> : <>
            <SettingsRow label="Signature" htmlFor={'signature-' + id} control={
              <Select name={'signature-' + id} defaultValue={signature}>
                <SelectTrigger id={'signature-' + id}><SelectValue /></SelectTrigger>
                <SelectContent><SelectItem value="standard">Standard Webhooks</SelectItem><SelectItem value="github">GitHub</SelectItem></SelectContent>
              </Select>
            } />
            <label className="hs-setting-title mx-4 grid gap-1">Webhook filters and options (JSON)<Textarea required name={'options-' + id} defaultValue={JSON.stringify(options, null, 2)} /></label>
            <p className="hs-card-desc px-4">Limit who can trigger a chat with “only”, for example {JSON.stringify({ only: { '/sender/login': ['alice'] } })}. Save first, then generate a signing key for the sender.</p>
            <p className="hs-card-desc px-4">Only Claude supports read-only webhooks. {selectedAgent !== 'claude' ? 'To use this agent, set “readOnly” to false in the options. ' : ''}Turning off read-only access lets events prompt file changes and commands. Only allow events you control.</p>
          </>}
          <OrbitButton className="mr-4 justify-self-end" onClick={() => setTriggers(triggers.filter(item => item.id !== id))}>Remove trigger</OrbitButton>
        </fieldset>
      })}
      <SettingsRow control={<>
        <OrbitButton onClick={() => setTriggers([...triggers, {
          id: crypto.randomUUID(), kind: 'schedule', schedule: { expression: '0 9 * * 1-5', timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone },
        } as AutomationTrigger])}>Add schedule</OrbitButton>
        <OrbitButton onClick={() => setTriggers([...triggers, {
          id: crypto.randomUUID(), kind: 'event', type: 'webhook', title: 'Webhook', events: [{ id: 'received', title: 'Received' }], config: { only: {} },
        } as AutomationTrigger])}>Add webhook</OrbitButton>
      </>} />
      <SettingsRow label="Enabled" htmlFor="automation-enabled" description="Enabled triggers can start agent sessions without you present."
        control={<Switch id="automation-enabled" checked={enabled} onCheckedChange={setEnabled} />} />
      {error ? <p role="alert" className="hs-result">{error}</p> : null}
      <SettingsRow control={<>
        <OrbitButton onClick={cancel}>Cancel</OrbitButton>
        <OrbitButton type="submit" tone="primary">Save automation</OrbitButton>
      </>} />
    </fieldset>
  </form>
}
