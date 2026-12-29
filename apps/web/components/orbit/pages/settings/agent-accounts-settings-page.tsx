'use client'

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { CheckCircle2, CircleAlert, Copy, KeyRound, Loader2, Plus } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import {
  AgentAccountsApiError,
  addAgentAccount,
  cancelAgentSignIn,
  checkAgentAccount,
  listAgentAccounts,
  readAgentAccountUsage,
  removeAgentAccount,
  setDefaultAgentAccount,
  startAgentSignIn,
  type AgentAccount,
  type AgentAccountUsage,
  type AgentProvider,
  type AgentSignIn,
  type AgentSignInFor,
  type SignInTarget,
} from '@/lib/api/agent-accounts-client'
import { shareWithMachines, type AgentMachine } from '@/lib/api/agent-relay-client'
import { useBrowserSession } from '@/lib/auth/session'
import { isAbortError } from '@/lib/api/service-action-client'
import { forgetKeptDraft, mayKeepText, readKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { getErrorMessage } from '@/lib/utils'
import { AgentAutomationsCard } from './agent-automations-card'
import { AgentMachinesCard } from './agent-machines-card'
import { AgentPoolsCard } from './agent-pools-card'
import { AgentSignInSteps } from './agent-sign-in'
import { AgentUsageLines } from './agent-usage-lines'
import { SettingsPageHead } from './settings-nav'

const PROVIDER_NAMES: Record<AgentProvider, string> = { claude: 'Claude', codex: 'Codex' }

/** A Claude and a Codex account can share a name, so both parts are said. */
const named = (account: AgentAccount): string => `${PROVIDER_NAMES[account.provider]} ${account.label}`

/** Coming back to the page reads plan use again once it is this old. */
const USAGE_FRESH_MS = 60_000

type Notice = { ok: boolean; text: string }

/** What is kept of the form for a new account. Its token never is. */
interface AccountDraft { provider: AgentProvider; label: string; byHand: boolean; onMachine: boolean }

function loadFailure(reason: unknown, device?: string): string {
  return reason instanceof AgentAccountsApiError && reason.status === 404
    ? `${device ?? 'This gateway'} does not run agent sessions, so it keeps no agent accounts.`
    : getErrorMessage(reason, 'Could not load your agent accounts.')
}

/** It ends by itself after a while if this does not reach the server. */
function stopSignIn(id: string, device?: SignInTarget): void {
  cancelAgentSignIn(id, device).catch(() => undefined)
}

/** Settings › Agent accounts: the caller's Claude and Codex logins for agent sessions. */
export function AgentAccountsSettingsPage(): React.ReactElement {
  return (
    <>
      <SettingsPageHead />
      <AgentAccounts />
    </>
  )
}

/** The caller's logins on this gateway, or on one of the caller's devices. */
export function AgentAccounts({ device }: { device?: string }): React.ReactElement {
  const host = device ?? 'the gateway’s host'
  const [accounts, setAccounts] = useState<AgentAccount[]>()
  const [loadError, setLoadError] = useState<string>()
  const draftKey = `settings:agent-account:${device ?? ''}`
  const [restored] = useState(() => readKeptDraft<AccountDraft>(draftKey))
  const [provider, setProvider] = useState<AgentProvider>(restored?.provider ?? 'claude')
  const [label, setLabel] = useState(restored?.label ?? '')
  const session = useBrowserSession()
  const email = session.status === 'authenticated' ? session.user.email : undefined
  const usedNames = new Set(accounts?.filter(item => item.provider === provider).map(item => item.label))
  // A Claude token, or Codex's command to run on the host, instead of the sign-in.
  const [byHand, setByHand] = useState(restored?.byHand ?? false)
  // The login the gateway's machine already has, instead of a new one.
  const [onMachine, setOnMachine] = useState(restored?.onMachine ?? false)
  const kept = useMemo(() => label.trim() && mayKeepText(label) ? { provider, label, byHand, onMachine } : null, [provider, label, byHand, onMachine])
  useKeptDraft(draftKey, kept)
  const [machines, setMachines] = useState<AgentMachine[]>([])
  const [signIn, setSignIn] = useState<{ start: AgentSignIn; name: string; accountId?: string; target?: SignInTarget }>()
  const [hasToken, setHasToken] = useState(false)
  const [adding, setAdding] = useState(false)
  const [addError, setAddError] = useState<string>()
  const [loginCommand, setLoginCommand] = useState<string>()
  const [copied, setCopied] = useState<string>()
  const [busy, setBusy] = useState<string>()
  const [notices, setNotices] = useState<Record<string, Notice>>({})
  const [usage, setUsage] = useState<Record<string, AgentAccountUsage>>({})
  const [removing, setRemoving] = useState<AgentAccount>()
  // The token stays in its field, out of React state, and is cleared once saved.
  const token = useRef<HTMLInputElement>(null)
  // Only the newest list counts, so a slow older one never brings back a removed account.
  const latestLoad = useRef(0)
  // The sign-in the server waits for, stopped when these accounts are closed.
  const waiting = useRef<{ id: string; target?: SignInTarget }>(undefined)
  const closed = useRef(false)

  // When each account's plan use was last asked for. Only the newest answer counts.
  const usageAsked = useRef<Record<string, { at: number }>>({})

  const readUsage = useCallback((id: string): void => {
    const asked = { at: Date.now() }
    usageAsked.current[id] = asked
    readAgentAccountUsage(id, device)
      .then(
        (read) => { if (usageAsked.current[id] === asked) setUsage((all) => ({ ...all, [id]: read })) },
        (reason: unknown) => {
          if (usageAsked.current[id] !== asked) return
          // Coming back to the page tries again at once.
          asked.at = 0
          if (isAbortError(reason)) return
          // What was read before says when, so it stays.
          setUsage((all) => ({ ...all, [id]: { account_id: id, windows: all[id]?.windows ?? [], message: getErrorMessage(reason, 'could not be read') } }))
        },
      )
  }, [device])

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    const turn = ++latestLoad.current
    try {
      const listed = await listAgentAccounts(signal, device)
      if (signal?.aborted || turn !== latestLoad.current) return
      setAccounts(listed)
      setLoadError(undefined)
      // Each on its own, so a slow or failing one holds up no other. Asking
      // Codex starts it, so only accounts that are new here are read.
      for (const { id } of listed) if (!usageAsked.current[id]) readUsage(id)
    } catch (reason) {
      if (signal?.aborted || turn !== latestLoad.current || isAbortError(reason)) return
      setLoadError(loadFailure(reason, device))
    }
  }, [readUsage, device])

  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  useEffect(() => {
    closed.current = false
    return () => {
      closed.current = true
      if (waiting.current) stopSignIn(waiting.current.id, waiting.current.target)
    }
  }, [device])

  useEffect(() => {
    const onFocus = (): void => {
      // Accounts and pools can change elsewhere, and a limit moves a pool on.
      void load()
      for (const { id } of accounts ?? []) {
        if (Date.now() - (usageAsked.current[id]?.at ?? 0) > USAGE_FRESH_MS) readUsage(id)
      }
    }
    window.addEventListener('focus', onFocus)
    return () => window.removeEventListener('focus', onFocus)
  }, [accounts, load, readUsage])

  /** Read plan use again after a sign-in, which can be to another login. */
  function forgetUsage(id: string): void {
    setUsage((all) => Object.fromEntries(Object.entries(all).filter(([key]) => key !== id)))
    readUsage(id)
  }

  /** With `here`, Codex signs in by itself and on this machine only. */
  async function add(event: React.SyntheticEvent, here = false): Promise<void> {
    event.preventDefault()
    const secret = token.current?.value.trim() ?? ''
    const name = label.trim()
    if (name.startsWith('sk-ant-')) {
      setAddError('That is a token, not a name. Paste it into the token field and give the account a name.')
      return
    }
    if (busy !== undefined || adding || !name) return
    if (!device && usedNames.has(name)) {
      setAddError('This agent already has an account with that name. Choose another name or sign in to the existing account.')
      return
    }
    if (!byHand && !onMachine) return startSignIn({ provider, label: name, method: provider === 'codex' && !here ? 'chatgpt' : undefined }, `${PROVIDER_NAMES[provider]} ${name}`)
    if (byHand && provider === 'claude' && !secret) return
    setAdding(true)
    setAddError(undefined)
    setLoginCommand(undefined)
    setCopied(undefined)
    try {
      const added = await addAgentAccount(
        onMachine ? { provider, label: name, machine_login: true }
          : provider === 'claude' ? { provider, label: name, token: secret } : { provider, label: name },
        device,
      )
      forgetKeptDraft(draftKey, kept)
      if (token.current) token.current.value = ''
      setHasToken(false)
      setLabel('')
      setLoginCommand(added.login?.command)
      await load()
    } catch (reason) {
      setAddError(getErrorMessage(reason, 'Could not add the account.'))
    } finally {
      setAdding(false)
    }
  }

  async function startSignIn(wanted: AgentSignInFor, name: string, target: SignInTarget | undefined = device): Promise<void> {
    setAdding(true)
    setAddError(undefined)
    setLoginCommand(undefined)
    try {
      const start = await startAgentSignIn(wanted, target)
      if (closed.current) return stopSignIn(start.sign_in_id, target)
      waiting.current = { id: start.sign_in_id, target }
      setSignIn({ start, name, target, accountId: 'account_id' in wanted ? wanted.account_id : undefined })
      // The form makes way for the steps, and its token goes with it.
      setHasToken(false)
    } catch (reason) {
      setAddError(getErrorMessage(reason, 'Could not start the sign-in.'))
    } finally {
      setAdding(false)
    }
  }

  function endSignIn(): void {
    waiting.current = undefined
    setSignIn(undefined)
  }

  async function run(account: AgentAccount, work: () => Promise<Notice | undefined>): Promise<void> {
    setBusy(account.id)
    setNotices((all) => Object.fromEntries(Object.entries(all).filter(([id]) => id !== account.id)))
    try {
      const notice = await work()
      if (notice) setNotices((all) => ({ ...all, [account.id]: notice }))
    } catch (reason) {
      setNotices((all) => ({ ...all, [account.id]: { ok: false, text: getErrorMessage(reason, 'That did not work. Try again.') } }))
    } finally {
      setBusy(undefined)
    }
  }

  async function copy(command: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(command)
      setCopied('Copied.')
    } catch {
      setCopied('Could not copy. Select and copy the command shown.')
    }
  }

  return (
    <>
      <SettingsCard title={device ? `Accounts on ${device}` : 'Your accounts'}>
        {loadError ? <p role="alert" className="hs-result" style={{ paddingTop: 14 }}><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{loadError}</p> : null}
        {!accounts && !loadError ? <p className="hs-card-desc" style={{ paddingBottom: 14 }}>Loading your accounts…</p> : null}
        {accounts?.length === 0 ? <p className="hs-card-desc" style={{ paddingBottom: 14 }}>No accounts yet. Add one below, then start an agent session.</p> : null}
        {accounts?.map((account) => {
          const notice = notices[account.id]
          return (
            <SettingsRow
              key={account.id}
              label={<>{account.label} {account.is_default ? <OrbitBadge tone="success">Default</OrbitBadge> : null} {account.shared ? <OrbitBadge tone="accent">Shared</OrbitBadge> : null}</>}
              description={`${PROVIDER_NAMES[account.provider]}${account.machine_login ? ' · the machine’s own login' : ''} · ${account.borrowed ? `${account.borrowed.withdrawn ? 'no longer shared by' : 'borrowed from'} ${account.borrowed.name} · ` : ''}added ${new Date(account.created_at).toLocaleDateString()}`}
              meta={<>
                <AgentUsageLines name={named(account)} usage={usage[account.id]} />
                {account.shared && account.provider === 'codex' && !account.chatgpt && !account.borrowed && !account.machine_login ? machines.filter(machine => !machine.connected || machine.codex_sign_in).map((machine) => (
                  <OrbitButton
                    key={machine.id}
                    aria-label={`Check and sign in to ${named(account)} on ${machine.name}`}
                    disabled={!machine.connected || busy !== undefined || adding || signIn !== undefined}
                    onClick={() => void run(account, async () => {
                      const target = { machine: machine.name, account_id: account.id }
                      const health = await checkAgentAccount(account.id, target)
                      if (health.ready) return { ok: true, text: `${machine.name} is already signed in to ${named(account)}.` }
                      if (!closed.current) await startSignIn({ account_id: account.id }, `${named(account)} on ${machine.name}`, target)
                    })}
                  >{machine.connected ? `Check and sign in on ${machine.name}` : `${machine.name} is offline`}</OrbitButton>
                )) : null}
                {notice ? <p role={notice.ok ? 'status' : 'alert'} className="flex items-start gap-2 text-xs text-aurora-text-primary [overflow-wrap:anywhere]">
                  {notice.ok ? <CheckCircle2 aria-hidden="true" className="size-4 shrink-0 text-aurora-success" /> : <CircleAlert aria-hidden="true" className="size-4 shrink-0 text-aurora-error" />}
                  {notice.text}
                </p> : null}
              </>}
              control={
                <>
                  <OrbitButton
                    aria-label={`Check ${named(account)}`}
                    disabled={busy !== undefined}
                    onClick={() => void run(account, async () => {
                      readUsage(account.id)
                      const health = await checkAgentAccount(account.id, device)
                      return { ok: health.ready, text: health.message }
                    })}
                  >Check</OrbitButton>
                  {account.machine_login || (account.borrowed && (account.provider === 'claude' || account.chatgpt)) ? null : <OrbitButton
                    aria-label={`Sign in to ${named(account)} again`}
                    disabled={busy !== undefined || adding || signIn !== undefined}
                    onClick={() => void startSignIn({ account_id: account.id }, named(account))}
                  >Sign in again</OrbitButton>}
                  {account.borrowed || account.machine_login || device ? null : (
                    <OrbitButton
                      aria-label={account.shared ? `Stop sharing ${named(account)}` : `Share ${named(account)} with your machines`}
                      disabled={busy !== undefined}
                      onClick={() => void run(account, async () => {
                        await shareWithMachines(account.id, !account.shared)
                        await load()
                        return account.shared
                          ? { ok: true, text: 'Your other machines can start no more chats with it.' }
                          : { ok: true, text: account.provider === 'codex' && !account.chatgpt ? 'Shared. Approve the same ChatGPT account on each connected machine.' : 'Every machine that joined this Labby can use it now.' }
                      })}
                    >{account.shared ? 'Stop sharing' : 'Share'}</OrbitButton>
                  )}
                  {account.is_default ? null : (
                    <OrbitButton
                      aria-label={`Make ${named(account)} the default`}
                      disabled={busy !== undefined}
                      onClick={() => void run(account, async () => {
                        await setDefaultAgentAccount(account.id, device)
                        await load()
                        return undefined
                      })}
                    >Make default</OrbitButton>
                  )}
                  {account.borrowed && !account.borrowed.withdrawn ? null : <OrbitButton aria-label={`Remove ${named(account)}`} disabled={busy !== undefined} onClick={() => setRemoving(account)}>Remove</OrbitButton>}
                </>
              }
            />
          )
        })}
      </SettingsCard>

      {accounts && !device ? <AgentPoolsCard accounts={accounts} providerNames={PROVIDER_NAMES} reloadAccounts={load} /> : null}

      {accounts && !device ? <AgentMachinesCard onMachines={setMachines} onChanged={() => void load()} /> : null}
      {accounts && !device ? <AgentAutomationsCard accounts={accounts} /> : null}

      {signIn ? (
        <SettingsCard title={`Sign in to ${signIn.name}`}>
          <AgentSignInSteps
            key={signIn.start.sign_in_id}
            signIn={signIn.start}
            agentName={PROVIDER_NAMES[signIn.start.provider]}
            device={signIn.target}
            onDone={(account) => {
              endSignIn()
              const target = signIn.target
              if (typeof target === 'object') {
                setNotices((all) => ({ ...all, [target.account_id]: { ok: true, text: `Signed in to ${signIn.name}.` } }))
                return
              }
              setLabel('')
              setNotices((all) => ({ ...all, [account.id]: { ok: true, text: `Signed in to ${named(account)}.` } }))
              forgetUsage(account.id)
              void load()
            }}
            onFailed={(message) => {
              endSignIn()
              setAddError(message)
              // The account can be there even so, when only the answer was lost.
              if (signIn.accountId) forgetUsage(signIn.accountId)
              void load()
            }}
            onCancel={() => { endSignIn(); stopSignIn(signIn.start.sign_in_id, signIn.target) }}
          />
        </SettingsCard>
      ) : accounts ? <form onSubmit={(event) => void add(event)}>
        <SettingsCard title={device ? `Add an account on ${device}` : 'Add an account'}>
          <SettingsRow
            label="Agent"
            htmlFor="agent-account-provider"
            control={
              <Select value={provider} disabled={adding} onValueChange={(next) => { setProvider(next as AgentProvider); setHasToken(false); setAddError(undefined) }}>
                <SelectTrigger id="agent-account-provider" className="w-[180px]" style={SETTINGS_CONTROL_STYLE}><SelectValue>{PROVIDER_NAMES[provider]}</SelectValue></SelectTrigger>
                <SelectContent>
                  <SelectItem value="claude">Claude</SelectItem>
                  <SelectItem value="codex">Codex</SelectItem>
                </SelectContent>
              </Select>
            }
          />
          <SettingsRow
            layout="stacked"
            label="Name"
            htmlFor="agent-account-label"
            description={usedNames.has(label.trim())
              ? 'This name is already in use. To renew a login, choose Sign in again on that account.'
              : 'Your name for this login, such as personal or work.'}
            control={<>
              <Input list="agent-account-label-choices" id="agent-account-label" style={SETTINGS_CONTROL_STYLE} value={label} maxLength={64} autoComplete="off" disabled={adding} onChange={(event) => setLabel(event.target.value)} />
              <datalist id="agent-account-label-choices">
                {[email, 'personal', 'work'].map(name => name && name.length <= 64 && !usedNames.has(name) ? <option key={name} value={name} /> : null)}
              </datalist>
            </>}
          />
          {!onMachine && !byHand && provider === 'codex' ? (
            <SettingsRow label="Sign-in" description="With ChatGPT you sign in once: Labby keeps the login and every machine you share the account with can use it. Codex’s own sign-in stays on one machine, so each needs its own." />
          ) : null}
          {onMachine ? (
            <SettingsRow label="Sign-in" description={`Sessions use the ${PROVIDER_NAMES[provider]} login and folder ${device ?? 'the gateway’s machine'} already has. The machine’s owner has to allow you first.`} />
          ) : !byHand ? null : provider === 'claude' ? (
            <SettingsRow
              layout="stacked"
              label="Token"
              htmlFor="agent-account-token"
              description={<>Run <code>claude setup-token</code> on any computer and paste what it prints, or give a 1Password <code>op://vault/item/field</code> reference. Labby encrypts it and never shows it again.</>}
              control={<Input id="agent-account-token" style={SETTINGS_CONTROL_STYLE} ref={token} type="password" autoComplete="new-password" spellCheck={false} disabled={adding} onChange={(event) => setHasToken(event.target.value.trim() !== '')} />}
            />
          ) : (
            <SettingsRow label="Sign-in" description={`After you add it, Labby shows one command to run on ${host}. It prints a link and a code to sign in with.`} />
          )}
          <SettingsRow
            control={
              <>
                <OrbitButton tone="ghost" disabled={adding} onClick={() => { setByHand(!byHand && !onMachine); setOnMachine(false); setHasToken(false); setAddError(undefined) }}>
                  {byHand || onMachine ? 'Sign in instead' : provider === 'claude' ? 'Paste a token instead' : 'Sign in on the host instead'}
                </OrbitButton>
                {onMachine ? null : (
                  <OrbitButton tone="ghost" disabled={adding} onClick={() => { setOnMachine(true); setByHand(false); setHasToken(false); setAddError(undefined) }}>
                    Use the machine’s login
                  </OrbitButton>
                )}
                {byHand || onMachine ? (
                  <OrbitButton type="submit" tone="primary" disabled={busy !== undefined || adding || !label.trim() || (byHand && provider === 'claude' && !hasToken)} icon={adding ? <Loader2 className="animate-spin" /> : <Plus aria-hidden="true" />}>
                    Add account
                  </OrbitButton>
                ) : (
                  <>
                    {provider === 'codex' ? <OrbitButton disabled={busy !== undefined || adding || !label.trim()} onClick={(event) => void add(event, true)}>Sign in to Codex on one machine</OrbitButton> : null}
                    <OrbitButton type="submit" tone="primary" disabled={busy !== undefined || adding || !label.trim()} icon={adding ? <Loader2 className="animate-spin" /> : <KeyRound aria-hidden="true" />}>
                      {adding ? 'Getting the link…' : provider === 'codex' ? 'Continue with ChatGPT' : 'Sign in to Claude'}
                    </OrbitButton>
                  </>
                )}
              </>
            }
          />
          {addError ? <p role="alert" className="hs-result"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{addError}</p> : null}
          {loginCommand ? (
            <SettingsRow
              layout="stacked"
              label="Finish signing in"
              description={`Run this on ${host}, as the user Labby runs as. Then use Check above.`}
              control={
                <>
                  <code className="hs-value">{loginCommand}</code>
                  <OrbitButton className="w-fit" icon={<Copy aria-hidden="true" />} onClick={() => void copy(loginCommand)}>Copy command</OrbitButton>
                  {copied ? <span role="status" className="text-xs text-aurora-text-muted">{copied}</span> : null}
                </>
              }
            />
          ) : null}
        </SettingsCard>
      </form> : null}

      <ActionConfirmationDialog
        open={removing !== undefined}
        title={`Remove ${removing ? named(removing) : 'this account'}?`}
        description={`${removing?.machine_login
          ? 'Chats that are running go on with the login until their agent stops. After that none of its chats can go on until you add this login again. Until then they cannot be deleted from the agent either. The machine itself stays signed in.'
          : removing?.provider === 'codex'
          ? 'Labby deletes this Codex login and the chat history in its folder. Chats that are running go on with the login until their agent stops, and Labby then deletes what they left. After that none of its chats can go on.'
          : 'Labby deletes the stored token. Chats that are running go on with the login until their agent stops. After that none of its chats can go on. Claude keeps their history, and Labby can no longer delete it there, also not after you add the login again. The token itself stays valid at Anthropic.'} A pool it is in goes on with its other accounts.`}
        confirmLabel="Remove account"
        busy={busy !== undefined}
        onOpenChange={(open) => { if (!open) setRemoving(undefined) }}
        onConfirm={() => {
          if (!removing) return
          void run(removing, async () => {
            await removeAgentAccount(removing.id, device)
            await load()
            return undefined
          }).finally(() => setRemoving(undefined))
        }}
      />
    </>
  )
}
