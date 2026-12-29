import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { CircleAlert, Copy, Loader2 } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton, type OrbitTone } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import {
  followSettings,
  inviteAgentMachine,
  joinLabby,
  leaveLabby,
  readAgentRelay,
  removeAgentMachine,
  retryLabby,
  type AgentJoinCode,
  type AgentLoan,
  type AgentMachine,
  type AgentRelayStatus,
  type JoinedLabby,
} from '@/lib/api/agent-relay-client'
import { setupApi } from '@/lib/api/setup-client'
import { hasMockDataAuthMode } from '@/lib/auth/auth-mode'
import { isAbortError } from '@/lib/api/service-action-client'
import { forgetKeptDraft, mayKeepText, readKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { getErrorMessage } from '@/lib/utils'

/** While a code is out, the machine that uses it should show up soon. */
const WAITING_POLL_MS = 3000
const POLL_MS = 30_000

const at = (time: string): string => new Date(time).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })

const borrows = (loans: AgentLoan[]): string => loans.length ? `uses ${loans.map((loan) => loan.label).join(', ')}` : 'uses no account now'

const JOINED_STATES: Record<JoinedLabby['state'], { tone: OrbitTone; label: string }> = {
  connecting: { tone: 'accent', label: 'Connecting' },
  connected: { tone: 'success', label: 'Connected' },
  waiting: { tone: 'warn', label: 'Trying again' },
  ended: { tone: 'error', label: 'Ended' },
}

/** What is kept of an open form. Neither its join code nor its leave to open chats is: both are given anew. */
interface FormDraft { form: 'invite' | 'join'; text: string }
const DRAFT_KEY = 'settings:agent-machine'

/** The caller's machines that use this Labby's accounts, and the Labby whose accounts this one uses. */
export function AgentMachinesCard({ onChanged, onMachines }: { onChanged: () => void; onMachines?: (machines: AgentMachine[]) => void }): React.ReactElement {
  const [status, setStatus] = useState<AgentRelayStatus>()
  const [loadError, setLoadError] = useState<string>()
  const [restored] = useState(() => readKeptDraft<FormDraft>(DRAFT_KEY))
  const [form, setForm] = useState<'invite' | 'join' | undefined>(restored?.form)
  const [name, setName] = useState(restored?.form === 'invite' ? restored.text : '')
  const [choices, setChoices] = useState<string[]>([])
  const [opensChats, setOpensChats] = useState(false)
  const [invite, setInvite] = useState<AgentJoinCode>()
  const [address, setAddress] = useState(restored?.form === 'join' ? restored.text : '')
  const text = form === 'invite' ? name : address
  const kept = useMemo(() => form && text.trim() && mayKeepText(text) ? { form, text } : null, [form, text])
  useKeptDraft(DRAFT_KEY, kept)
  const [hasCode, setHasCode] = useState(false)
  // The code stays in its field, out of React state, and goes with the form.
  const code = useRef<HTMLInputElement>(null)
  const [removing, setRemoving] = useState<AgentMachine | 'leave'>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string>()
  const [notice, setNotice] = useState<string>()
  // Only the newest answer counts, so a slow older one never undoes a change.
  const latestLoad = useRef(0)

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    const turn = ++latestLoad.current
    try {
      const read = await readAgentRelay(signal)
      if (signal?.aborted || turn !== latestLoad.current) return
      setStatus(read)
      onMachines?.(read.machines)
      setLoadError(undefined)
      // It did its work once the machine is in. A code for a machine that is in already gives it a new key.
      setInvite((open) => open && (Date.parse(open.expires_at) < Date.now() || read.machines.some((machine) => machine.name === open.machine && machine.connected)) ? undefined : open)
    } catch (reason) {
      if (signal?.aborted || turn !== latestLoad.current || isAbortError(reason)) return
      setLoadError(getErrorMessage(reason, 'Could not load your machines.'))
    }
  }, [onMachines])

  const waiting = invite !== undefined
  useEffect(() => {
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined
    // A hidden page stops here, and goes on at once when it is shown again.
    const poll = (): void => {
      clearTimeout(timer)
      if (document.hidden) return
      void load(controller.signal).then(() => {
        if (controller.signal.aborted) return
        clearTimeout(timer)
        timer = setTimeout(poll, waiting ? WAITING_POLL_MS : POLL_MS)
      })
    }
    poll()
    document.addEventListener('visibilitychange', poll)
    return () => {
      controller.abort()
      clearTimeout(timer)
      document.removeEventListener('visibilitychange', poll)
    }
  }, [load, waiting])

  async function run(work: () => Promise<unknown>): Promise<void> {
    if (busy) return
    setBusy(true)
    setError(undefined)
    setNotice(undefined)
    try {
      await work()
      await load()
    } catch (reason) {
      setError(getErrorMessage(reason, 'That did not work. Try again.'))
    } finally {
      setBusy(false)
    }
  }

  function show(next: 'invite' | 'join' | undefined): void {
    setForm(next)
    setHasCode(false)
    // A choice for one machine, never carried over to the next.
    setOpensChats(false)
    setError(undefined)
  }

  function submit(event: React.FormEvent): void {
    event.preventDefault()
    if (form === 'invite') {
      const machine = name.trim()
      if (machine) void run(async () => {
        setInvite(await inviteAgentMachine(machine, opensChats))
        forgetKeptDraft(DRAFT_KEY, kept)
        setName('')
        show(undefined)
      })
      return
    }
    const secret = code.current?.value.trim()
    if (secret) void run(async () => {
      await joinLabby(secret, address.trim() || undefined, opensChats)
      forgetKeptDraft(DRAFT_KEY, kept)
      setAddress('')
      show(undefined)
      onChanged()
    })
  }

  function confirmed(): void {
    const target = removing
    if (!target) return
    void run(async () => {
      if (target === 'leave') setNotice((await leaveLabby()).message)
      else await removeAgentMachine(target.name)
      setRemoving(undefined)
      if (target === 'leave') onChanged()
    })
  }

  async function copy(text: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text)
      setNotice('Copied.')
    } catch {
      setNotice('Could not copy. Select and copy the code shown.')
    }
  }

  const joined = status?.joined
  const problem = removing ? undefined : error

  return (
    <SettingsCard title="Your other machines">
      <p className="hs-card-desc" style={{ paddingBottom: 14 }}>Joined machines can use shared accounts and pools. Claude, and Codex accounts added with “Continue with ChatGPT”, need one sign-in here. A Codex account with Codex’s own sign-in needs an approval once per machine. Machines that allow incoming chats can start it here. On other machines, sign in locally.</p>
      {loadError ? <p role="alert" className="hs-result"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{loadError}</p> : null}
      {joined ? (
        <SettingsRow
          label={<span className="[overflow-wrap:anywhere]">{joined.labby} <OrbitBadge tone={JOINED_STATES[joined.state].tone}>{JOINED_STATES[joined.state].label}</OrbitBadge></span>}
          description={<span className="[overflow-wrap:anywhere]">{`This Labby is ${joined.machine} there · ${borrows(joined.loans)}`}</span>}
          meta={joined.reason ? <p className="flex items-start gap-2 text-xs text-aurora-text-primary [overflow-wrap:anywhere]"><CircleAlert aria-hidden="true" className="size-4 shrink-0 text-aurora-error" />{joined.reason}</p> : undefined}
          control={
            <>
              {joined.state === 'waiting' ? <OrbitButton aria-label={`Try ${joined.labby} now`} disabled={busy} onClick={() => void run(retryLabby)}>Try now</OrbitButton> : null}
              <OrbitButton aria-label={`Leave ${joined.labby}`} disabled={busy} onClick={() => { setError(undefined); setRemoving('leave') }}>Leave</OrbitButton>
            </>
          }
        />
      ) : null}
      {joined?.settings && joined.state !== 'ended' ? (
        <SettingsRow
          label={<span className="[overflow-wrap:anywhere]">{`Use ${joined.labby}’s settings`}</span>}
          htmlFor="agent-follow-settings"
          description="ACP v2, when idle agents stop, Code Mode limits, MCP Apps and upstream timeouts come from there and replace the ones here, now and whenever they change. Paths, ports, sign-ins, servers and schedules stay this machine’s own."
          meta={joined.settings.following && (joined.settings.problem || joined.settings.needs_restart.length) ? <p className="flex items-start gap-2 text-xs text-aurora-text-primary [overflow-wrap:anywhere]"><CircleAlert aria-hidden="true" className="size-4 shrink-0 text-aurora-error" />{joined.settings.problem ?? `Restart this Labby to use ${joined.settings.needs_restart.join(', ')} too.`}</p> : undefined}
          control={<Switch id="agent-follow-settings" checked={joined.settings.following} disabled={busy} onCheckedChange={(follow) => void run(() => followSettings(follow))} />}
        />
      ) : null}
      {status?.machines.map((machine) => (
        <SettingsRow
          key={machine.id}
          label={<span className="[overflow-wrap:anywhere]">{machine.name} <OrbitBadge tone={machine.connected ? 'success' : 'neutral'}>{machine.connected ? 'Connected' : 'Away'}</OrbitBadge></span>}
          description={<span className="[overflow-wrap:anywhere]">{[borrows(machine.loans), !machine.connected && `last seen ${at(machine.seen_at)}`, machine.accounts_only ? 'accounts only' : 'can open chats here', `joined ${new Date(machine.joined_at).toLocaleDateString()}`].filter(Boolean).join(' · ')}</span>}
          control={<OrbitButton aria-label={`Remove ${machine.name}`} disabled={busy} onClick={() => { setError(undefined); setRemoving(machine) }}>Remove</OrbitButton>}
        />
      ))}
      {invite ? (
        <SettingsRow
          layout="stacked"
          label={`Join code for ${invite.machine}`}
          description={<>{`Good once, until ${new Date(invite.expires_at).toLocaleTimeString(undefined, { timeStyle: 'short' })}. Whoever has it can join as ${invite.machine}, so do not post it. There, open this page and choose Join another Labby, or run `}<code>labby auth account relay join</code>{invite.needs_url ? ' and give this Labby’s https:// address too.' : '.'}</>}
          control={
            <>
              <code className="hs-value [overflow-wrap:anywhere]">{invite.code}</code>
              <OrbitButton className="w-fit" icon={<Copy aria-hidden="true" />} onClick={() => void copy(invite.code)}>Copy code</OrbitButton>
              <OrbitButton className="w-fit" tone="ghost" onClick={() => { setInvite(undefined); setNotice(undefined) }}>Hide code</OrbitButton>
            </>
          }
        />
      ) : null}
      {notice ? <p role="status" className="hs-card-desc">{notice}</p> : null}
      {form ? (
        <form aria-label={form === 'invite' ? 'Add a machine' : 'Join another Labby'} onSubmit={submit}>
          {form === 'invite' ? (
            <>
              <SettingsRow
                layout="stacked"
                label="Machine name"
                htmlFor="agent-machine-name"
                description="Choose a known machine or give it a short name such as laptop."
                control={<>
                  <Input list="agent-machine-name-choices" id="agent-machine-name" style={SETTINGS_CONTROL_STYLE} value={name} maxLength={64}
                    autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={busy}
                    onFocus={() => {
                      if (hasMockDataAuthMode()) return
                      void setupApi.suggest('machines').then(result => setChoices(result.choices.map(item => item.label)),
                        reason => setError(getErrorMessage(reason, 'Could not list machines.')))
                    }}
                    onChange={(event) => setName(event.target.value)} />
                  <datalist id="agent-machine-name-choices">{[...new Set([...(status?.machines.map(machine => machine.name) ?? []), ...choices])].map(choice => <option key={choice} value={choice} />)}</datalist>
                </>}
              />
              <SettingsRow
                label="Let it open chats here"
                htmlFor="agent-machine-opens-chats"
                description="Not needed to use your accounts. A chat can run any command, so whoever controls that machine could also reach this Labby, your other machines and every account they hold, shared or not."
                control={<Switch id="agent-machine-opens-chats" checked={opensChats} disabled={busy} onCheckedChange={setOpensChats} />}
              />
            </>
          ) : (
            <>
              <SettingsRow
                layout="stacked"
                label="Join code"
                htmlFor="agent-join-code"
                description="Made on the Labby that holds the accounts, under Agent accounts."
                control={<Input id="agent-join-code" style={SETTINGS_CONTROL_STYLE} ref={code} type="password" autoComplete="off" spellCheck={false} disabled={busy} onChange={(event) => setHasCode(event.target.value.trim() !== '')} />}
              />
              <SettingsRow
                layout="stacked"
                label="Its address"
                htmlFor="agent-join-address"
                description="Only when the code does not start with an address."
                control={<><Input id="agent-join-address" list="joined-addresses" type="url" style={SETTINGS_CONTROL_STYLE} value={address} placeholder="https://labby.example" autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={busy} onChange={(event) => setAddress(event.target.value)} />
                  <datalist id="joined-addresses">{joined && <option value={joined.url}>{joined.labby}</option>}</datalist>
                </>}
              />
              <SettingsRow
                label="Let it open chats here"
                htmlFor="agent-join-opens-chats"
                description="Not needed to use its accounts. That Labby, and the machines it lets open chats, could then run any command on this machine."
                control={<Switch id="agent-join-opens-chats" checked={opensChats} disabled={busy} onCheckedChange={setOpensChats} />}
              />
            </>
          )}
          <SettingsRow
            control={
              <>
                <OrbitButton tone="ghost" disabled={busy} onClick={() => show(undefined)}>Cancel</OrbitButton>
                <OrbitButton type="submit" tone="primary" disabled={busy || (form === 'invite' ? !name.trim() : !hasCode)} icon={busy ? <Loader2 className="motion-safe:animate-spin" /> : undefined}>{form === 'invite' ? 'Make join code' : 'Join'}</OrbitButton>
              </>
            }
          />
        </form>
      ) : status ? (
        <SettingsRow
          control={
            <>
              {joined && joined.state !== 'ended' ? null : <OrbitButton disabled={busy} onClick={() => show('join')}>Join another Labby</OrbitButton>}
              <OrbitButton disabled={busy} onClick={() => show('invite')}>Add a machine</OrbitButton>
            </>
          }
        />
      ) : null}
      {problem ? <p role="alert" className="hs-result"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{problem}</p> : null}

      <ActionConfirmationDialog
        open={removing !== undefined}
        title={removing === 'leave' ? `Leave ${joined?.labby ?? 'this Labby'}?` : `Remove ${removing?.name ?? 'this machine'}?`}
        description={removing === 'leave'
          ? 'The accounts borrowed from it start no more chats here. Chats that already run keep the login they started with.'
          : 'It loses access at once: it can borrow nothing more, and what it opened through this Labby closes. Chats that already run there keep the login they started with until they stop.'}
        confirmLabel={removing === 'leave' ? 'Leave' : 'Remove machine'}
        busy={busy}
        error={removing && error ? { title: 'That did not work', detail: error } : undefined}
        onOpenChange={(next) => { if (!next) { setRemoving(undefined); setError(undefined) } }}
        onConfirm={confirmed}
      />
    </SettingsCard>
  )
}
