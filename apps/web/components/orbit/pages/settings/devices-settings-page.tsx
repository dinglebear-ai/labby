'use client'

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import { Check, Circle, CircleAlert, Loader2, Plus } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton, type OrbitTone } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { AgentAccountsApiError } from '@/lib/api/agent-accounts-client'
import {
  DEVICE_STEPS,
  addAgentDevice,
  checkSshHost,
  listNewDeviceHosts,
  loadAgentDevices,
  removeAgentDevice,
  shareWithDevice,
  type AgentDevice,
  type DeviceDownloads,
  type SshCheck,
} from '@/lib/api/agent-devices-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { forgetKeptDraft, mayKeepText, readKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { getErrorMessage } from '@/lib/utils'
import { AgentAccounts } from './agent-accounts-settings-page'
import { SettingsPageHead } from './settings-nav'

/** What turning it on means, said wherever it can be. */
const SHARING = 'The device can then use the accounts and pools marked Shared under Agent accounts. So can anybody who uses that machine as the SSH user, and the agents that run there.'

/** What is typed for a new device. Sharing accounts with it is not kept: that is turned on for each device anew. */
interface DeviceDraft { ssh: string; name?: string }
const DRAFT_KEY = 'settings:agent-device'

const WORKING_POLL_MS = 2000
const IDLE_POLL_MS = 30_000

const STEP_NAMES: Record<string, string> = {
  checking: 'Checking the device',
  downloads: 'Downloading Node.js, Claude and Codex to this Labby',
  sending: 'Sending them to the device',
  labby: 'Installing Labby',
  node: 'Installing Node.js',
  adapters: 'Installing the Claude and Codex adapters',
  service: 'Setting up the service',
  starting: 'Starting Labby',
}

const isWorking = (device: AgentDevice): boolean => device.state === 'installing' || device.state === 'removing'

/** Ready, but not tried yet. */
const isUntried = (device: AgentDevice): boolean => device.state === 'ready' && device.online === undefined

/**
 * A failed device can be set up again. One with a version was installed, so what
 * failed is its removal, and Remove is what tries that again.
 */
const canInstallAgain = (device: AgentDevice): boolean => device.state === 'failed' && !device.version

/** A name for a host such as `me@build.example.com`: `build`. */
export function suggestedName(ssh: string): string {
  const host = ssh.trim().replace(/^.*@/, '')
  const short = /^[\d.]+$/.test(host) ? host : host.split('.')[0]
  return short.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '')
}

/** `405 MB`, or `1.2 GB`. */
const size = (bytes: number): string => bytes < 1e9 ? `${Math.ceil(bytes / 1e6)} MB` : `${(bytes / 1e9).toFixed(1)} GB`

/** Why a machine needs no adding, or nothing when it is a new one. */
export function alreadyHere(ssh: string, already: SshCheck['already']): string | undefined {
  if (already?.as === 'this') return `${ssh} is the machine this Labby runs on. It needs no adding.`
  if (already?.as === 'linked') return `${ssh} is already linked to this Labby, as ${already.name}. It needs no adding.`
  if (already?.as === 'device') return `${ssh} is already a device of yours, as ${already.name}.`
  return undefined
}

/** Where the device's setup is in the steps, or -1. */
const stepOf = (device: AgentDevice): number => DEVICE_STEPS.findIndex((step) => step === device.step)

function progress(device: AgentDevice): string {
  if (device.state === 'removing') return 'Removing Labby from the device…'
  const at = stepOf(device)
  return at < 0 ? 'Connecting…' : `Step ${at + 1} of ${DEVICE_STEPS.length}: ${STEP_NAMES[DEVICE_STEPS[at]]}…`
}

function badge(device: AgentDevice): { tone: OrbitTone; label: string; pulse?: boolean } {
  if (device.state === 'installing') return { tone: 'accent', label: 'Installing', pulse: true }
  if (device.state === 'removing') return { tone: 'accent', label: 'Removing', pulse: true }
  if (device.state === 'failed') return { tone: 'error', label: 'Failed' }
  if (isUntried(device)) return { tone: 'accent', label: 'Checking', pulse: true }
  return device.online ? { tone: 'success', label: 'Online' } : { tone: 'neutral', label: 'Offline' }
}

/** What is done, what is under way or went wrong, and what is still to come. */
function Steps({ device }: { device: AgentDevice }): React.ReactElement {
  const at = stepOf(device)
  return (
    <ol aria-label={`Setting up ${device.name}`} className="grid gap-1.5 text-xs">
      {DEVICE_STEPS.map((step, index) => {
        const [says, icon] = index < at ? ['done', <Check key="i" className="size-4 text-aurora-success" />]
          : index > at ? ['not started', <Circle key="i" className="size-4 text-aurora-border-strong" />]
            : device.state === 'failed' ? ['stopped here', <CircleAlert key="i" className="size-4 text-aurora-error" />]
              : ['under way', <Loader2 key="i" className="size-4 text-aurora-accent-primary motion-safe:animate-spin" />]
        return <li key={step} aria-current={index === at ? 'step' : undefined} className={`flex items-center gap-2 ${index === at ? 'text-aurora-text-primary' : 'text-aurora-text-muted'}`}><span aria-hidden="true" className="shrink-0">{icon}</span>{STEP_NAMES[step]}<span className="sr-only">, {says}</span></li>
      })}
    </ol>
  )
}

function Problem({ children }: { children: React.ReactNode }): React.ReactElement {
  return <p role="alert" className="hs-result" style={{ paddingTop: 14, overflowWrap: 'anywhere' }}><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{children}</p>
}

/** Settings › Agent devices: other machines whose agent sessions open through this Labby. */
export function DevicesSettingsPage(): React.ReactElement {
  const [devices, setDevices] = useState<AgentDevice[]>()
  const [downloads, setDownloads] = useState<DeviceDownloads>()
  const [loadError, setLoadError] = useState<string>()
  const [hosts, setHosts] = useState<string[]>([])
  const [restored] = useState(() => readKeptDraft<DeviceDraft>(DRAFT_KEY))
  const [ssh, setSsh] = useState(restored?.ssh ?? '')
  // Undefined until typed: then the name follows the host.
  const [typedName, setTypedName] = useState(restored?.name)
  const kept = useMemo(() => (ssh.trim() || typedName?.trim()) && mayKeepText(ssh, typedName ?? '') ? { ssh, name: typedName } : null, [ssh, typedName])
  useKeptDraft(DRAFT_KEY, kept)
  const [adding, setAdding] = useState(false)
  const [addError, setAddError] = useState<string>()
  // Why a failed device could not be tried again, said on its own row.
  const [retryError, setRetryError] = useState<{ name: string; text: string }>()
  // Off until the person turns it on, for each device anew.
  const [share, setShare] = useState(false)
  const [sharing, setSharing] = useState<{ device: AgentDevice; busy?: boolean; error?: string }>()
  const [shareError, setShareError] = useState<{ name: string; text: string }>()
  const [newKey, setNewKey] = useState<{ ssh: string; name: string; key: SshCheck['host_key']; retried: boolean }>()
  const [removing, setRemoving] = useState<{ device: AgentDevice; forget: boolean }>()
  const [removeBusy, setRemoveBusy] = useState(false)
  const [removeError, setRemoveError] = useState<string>()
  // The device whose accounts are open.
  const [open, setOpen] = useState<string>()
  // Added on this page, so its accounts open once it is ready.
  const added = useRef(new Set<string>())
  // Of those, the ones to share accounts with.
  const toShare = useRef(new Set<string>())
  // Only the newest list counts.
  const latestLoad = useRef(0)
  const fingerprint = useRef<HTMLElement>(null)
  const host = useRef<HTMLInputElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const name = typedName ?? suggestedName(ssh)

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    const turn = ++latestLoad.current
    try {
      const { devices: listed, downloads: kept } = await loadAgentDevices(signal)
      if (signal?.aborted || turn !== latestLoad.current) return
      setDownloads(kept)
      setDevices(listed)
      setLoadError(undefined)
      const ready = listed.find((device) => device.state === 'ready' && device.online && added.current.has(device.name))
      if (ready) {
        added.current.delete(ready.name)
        if (toShare.current.delete(ready.name)) {
          shareWithDevice(ready.name, true).then(() => load(signal), (reason: unknown) => {
            if (!isAbortError(reason)) setShareError({ name: ready.name, text: `It shares no accounts yet. ${getErrorMessage(reason, 'Try it with Share accounts.')}` })
          })
        }
        // Accounts that are open can have a sign-in under way.
        setOpen((current) => listed.some((device) => device.name === current && device.state === 'ready') ? current : ready.name)
      }
    } catch (reason) {
      if (signal?.aborted || turn !== latestLoad.current || isAbortError(reason)) return
      setLoadError(reason instanceof AgentAccountsApiError && reason.status === 404
        ? 'This gateway does not run agent sessions, so it has no devices.'
        : getErrorMessage(reason, 'Could not load your devices.'))
    }
  }, [])

  const working = devices?.some((device) => isWorking(device) || isUntried(device)) ?? false
  useEffect(() => {
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined
    const next = (): void => {
      clearTimeout(timer)
      timer = setTimeout(poll, working ? WORKING_POLL_MS : IDLE_POLL_MS)
    }
    // A hidden page stops here, and goes on at once when it is shown again.
    const poll = (): void => {
      clearTimeout(timer)
      if (!document.hidden) void load(controller.signal).then(() => { if (!controller.signal.aborted) next() })
    }
    next()
    document.addEventListener('visibilitychange', poll)
    return () => {
      controller.abort()
      clearTimeout(timer)
      document.removeEventListener('visibilitychange', poll)
    }
  }, [load, working])

  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  // A host that becomes a device leaves the suggestions, and one that is removed
  // is back. A failed one is set up again from its own row.
  const known = devices?.map((device) => `${device.name} ${device.ssh}`).sort().join('\n')
  useEffect(() => {
    if (known === undefined) return
    const controller = new AbortController()
    // Only a help while typing, so nothing is said when it fails.
    listNewDeviceHosts(controller.signal).then((listed) => { if (!controller.signal.aborted) setHosts(listed) }, () => undefined)
    return () => controller.abort()
  }, [known])

  // The key can open below what was clicked.
  useEffect(() => { if (newKey) fingerprint.current?.focus() }, [newKey])

  async function attempt(work: () => Promise<void>, retried?: string): Promise<void> {
    if (adding) return
    setAdding(true)
    setAddError(undefined)
    setRetryError(undefined)
    try {
      await work()
    } catch (reason) {
      if (isAbortError(reason)) return
      const text = getErrorMessage(reason, 'Could not add the device.')
      if (retried) setRetryError({ name: retried, text })
      else setAddError(text)
      // It can be on its way even so, when only the answer was lost.
      void load()
    } finally {
      setAdding(false)
    }
  }

  async function install(ssh: string, as: string, retried: boolean, trusted?: string): Promise<void> {
    const device = await addAgentDevice(ssh, as, trusted)
    added.current.add(device.name)
    toShare.current.delete(device.name)
    if (share && !retried) toShare.current.add(device.name)
    setNewKey(undefined)
    // Trying a device again leaves what is typed for another one.
    if (!retried) {
      forgetKeptDraft(DRAFT_KEY, kept)
      setSsh('')
      setShare(false)
      setTypedName(undefined)
    }
    // A list asked for before this one does not know the device.
    latestLoad.current++
    setDevices((all = []) => [...all.filter((other) => other.name !== device.name), device])
    // What was clicked is gone; the progress is in the list.
    list.current?.focus()
  }

  function connect(ssh: string, as: string, retried = false): Promise<void> {
    return attempt(async () => {
      setNewKey(undefined)
      if (!retried && devices?.some((device) => device.name === as && device.state === 'ready')) throw new Error(`You already have a device named ${as}. Give this one another name.`)
      const { host_key: key, signed_in: signedIn, already } = await checkSshHost(ssh)
      if (!key.known) {
        if (!key.fingerprint) throw new Error(`${ssh} did not show its SSH host key. Try again.`)
        return setNewKey({ ssh, name: as, key, retried })
      }
      if (!signedIn) throw new Error(`This Labby’s SSH key cannot sign in to ${ssh}. On the machine this Labby runs on, as its user, run: ssh-copy-id ${ssh}. Then try again.`)
      const known = retried ? undefined : alreadyHere(ssh, already)
      if (known) throw new Error(known)
      await install(ssh, as, retried)
    }, retried ? as : undefined)
  }

  async function remove(): Promise<void> {
    if (!removing || removeBusy) return
    const { device, forget } = removing
    setRemoveBusy(true)
    setRemoveError(undefined)
    try {
      await removeAgentDevice(device.name, forget)
      setOpen((current) => current === device.name ? undefined : current)
      setRemoving(undefined)
      await load()
      list.current?.focus()
    } catch (reason) {
      setRemoveError(getErrorMessage(reason, 'Could not remove the device. Try again.'))
    } finally {
      setRemoveBusy(false)
    }
  }

  async function changeSharing(device: AgentDevice, on: boolean): Promise<void> {
    if (sharing?.busy) return
    setShareError(undefined)
    setSharing({ device, busy: true })
    try {
      await shareWithDevice(device.name, on)
      setSharing(undefined)
      await load()
    } catch (reason) {
      const text = getErrorMessage(reason, 'That did not work. Try again.')
      if (on) return setSharing({ device, error: text })
      setSharing(undefined)
      setShareError({ name: device.name, text })
    }
  }

  const opened = devices?.find((device) => device.name === open && device.state === 'ready')

  return (
    <>
      <SettingsPageHead />
      <div ref={list} tabIndex={-1} className="outline-none">
        <p role="status" aria-atomic="false" className="sr-only">
          {devices?.map((device) => <span key={device.name}>{`${device.name}: ${isWorking(device) ? progress(device) : badge(device).label}. `}</span>)}
        </p>
        <SettingsCard title="Your devices">
          {loadError ? <Problem>{loadError}</Problem> : null}
          {!devices && !loadError ? <p className="hs-card-desc" style={{ paddingBottom: 14 }}>Loading your devices…</p> : null}
          {devices?.length === 0 ? <p className="hs-card-desc" style={{ paddingBottom: 14 }}>No devices yet. Add one that this Labby can reach over SSH.</p> : null}
          {devices?.map((device) => {
            const state = badge(device)
            const problem = retryError?.name === device.name ? retryError.text : device.error?.message ?? (shareError?.name === device.name ? shareError.text : undefined)
            return (
              <SettingsRow
                key={device.name}
                label={<span className="[overflow-wrap:anywhere]">{device.name} <OrbitBadge tone={state.tone} pulse={state.pulse}>{state.label}</OrbitBadge></span>}
                description={<span className="[overflow-wrap:anywhere]">{[device.ssh, device.version && `Labby ${device.version}`, device.sharing && (device.sharing.loans.length ? `uses ${device.sharing.loans.map((loan) => loan.label).join(', ')}` : 'can use your shared accounts')].filter(Boolean).join(' · ')}</span>}
                meta={device.state === 'ready' && !problem ? undefined : (
                  <div className="grid gap-2">
                    {isWorking(device) && stepOf(device) < 0 ? <p className="flex items-center gap-2 text-xs text-aurora-text-muted"><Loader2 aria-hidden="true" className="size-4 shrink-0 motion-safe:animate-spin" />{progress(device)}</p> : null}
                    {stepOf(device) >= 0 ? <Steps device={device} /> : null}
                    {device.note ? <p className="text-xs text-aurora-text-muted [overflow-wrap:anywhere]">{device.note}</p> : null}
                    {!isWorking(device) && problem ? <p role="alert" className="flex items-start gap-2 text-xs text-aurora-text-primary [overflow-wrap:anywhere]"><CircleAlert aria-hidden="true" className="size-4 shrink-0 text-aurora-error" />{problem}</p> : null}
                    {canInstallAgain(device) ? <p className="text-xs text-aurora-text-muted">Setting up again keeps what is already installed there.</p> : null}
                  </div>
                )}
                control={isWorking(device) ? undefined : (
                  <>
                    {canInstallAgain(device) ? <OrbitButton aria-label={`Set up ${device.name} again`} disabled={adding || newKey !== undefined} onClick={() => void connect(device.ssh, device.name, true)}>Set up again</OrbitButton> : null}
                    {device.state === 'ready' && (device.online || open === device.name) ? (
                      <OrbitButton aria-label={`Accounts on ${device.name}`} aria-expanded={open === device.name} onClick={() => setOpen(open === device.name ? undefined : device.name)}>Accounts</OrbitButton>
                    ) : null}
                    {device.sharing ? (
                      <OrbitButton aria-label={`Stop sharing accounts with ${device.name}`} disabled={sharing !== undefined} onClick={() => void changeSharing(device, false)}>Stop sharing</OrbitButton>
                    ) : device.state === 'ready' && device.online ? (
                      <OrbitButton aria-label={`Share accounts with ${device.name}`} disabled={sharing !== undefined} onClick={() => { setShareError(undefined); setSharing({ device }) }}>Share accounts</OrbitButton>
                    ) : null}
                    <OrbitButton aria-label={`Remove ${device.name}`} onClick={() => setRemoving({ device, forget: false })}>Remove</OrbitButton>
                    {device.online || isUntried(device) ? null : <OrbitButton tone="ghost" aria-label={`Forget ${device.name}`} onClick={() => setRemoving({ device, forget: true })}>Forget</OrbitButton>}
                  </>
                )}
              />
            )
          })}
          {downloads?.bytes ? <p className="hs-card-desc" style={{ paddingBlock: 14 }}>This Labby keeps {size(downloads.bytes)} of downloads to set up devices with, and never more than {size(downloads.limit_bytes)}.</p> : null}
        </SettingsCard>
      </div>

      {opened ? <AgentAccounts key={`${opened.name} ${opened.ssh}`} device={opened.name} /> : null}

      {!devices ? null : newKey ? (
        <SettingsCard title={`Is this ${newKey.name}?`}>
          <SettingsRow
            layout="stacked"
            label="Fingerprint"
            description={`This Labby has not connected to ${newKey.ssh} before. Continue only if this is its SSH key.`}
            control={<code ref={fingerprint} tabIndex={-1} className="hs-value outline-none">{[newKey.key.type, newKey.key.fingerprint].filter(Boolean).join(' ')}</code>}
          />
          <SettingsRow
            control={
              <>
                <OrbitButton disabled={adding} onClick={() => { flushSync(() => { setNewKey(undefined); setAddError(undefined) }); host.current?.focus() }}>Cancel</OrbitButton>
                <OrbitButton tone="primary" disabled={adding} icon={adding ? <Loader2 className="motion-safe:animate-spin" /> : undefined} onClick={() => void attempt(() => install(newKey.ssh, newKey.name, newKey.retried, newKey.key.fingerprint))}>Trust it and add</OrbitButton>
              </>
            }
          />
          {addError ? <Problem>{addError}</Problem> : null}
        </SettingsCard>
      ) : (
        <form onSubmit={(event) => { event.preventDefault(); if (ssh.trim() && name.trim()) void connect(ssh.trim(), name.trim()) }}>
          <SettingsCard title="Add a device">
            <SettingsRow
              layout="stacked"
              label="SSH host"
              htmlFor="device-ssh"
              description="A host this Labby’s SSH key can sign in to. Labby installs itself there. Agents and terminals you open on it run as that SSH user, with that user’s files."
              control={
                <>
                  <Input ref={host} id="device-ssh" list="device-ssh-hosts" style={SETTINGS_CONTROL_STYLE} value={ssh} placeholder="host or user@host" autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={adding} onChange={(event) => { setSsh(event.target.value); setAddError(undefined) }} />
                  <datalist id="device-ssh-hosts">
                    {hosts.map((host) => <option key={host} value={host} />)}
                  </datalist>
                </>
              }
            />
            <SettingsRow
              layout="stacked"
              label="Name"
              htmlFor="device-name"
              control={<><Input list="device-name-choices" id="device-name" style={SETTINGS_CONTROL_STYLE} value={name} maxLength={64} autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={adding} onChange={(event) => setTypedName(event.target.value)} /><datalist id="device-name-choices"><option value="laptop" /><option value="desktop" /><option value="build" /></datalist></>}
            />
            <SettingsRow
              label="Share my accounts with it"
              htmlFor="device-share"
              description={`${SHARING} You can also do this later.`}
              control={<Switch id="device-share" checked={share} disabled={adding} onCheckedChange={setShare} />}
            />
            <SettingsRow
              control={<OrbitButton type="submit" tone="primary" disabled={adding || !ssh.trim() || !name.trim()} icon={adding ? <Loader2 className="motion-safe:animate-spin" /> : <Plus aria-hidden="true" />}>{adding ? 'Connecting…' : 'Add device'}</OrbitButton>}
            />
            {addError ? <Problem>{addError}</Problem> : null}
          </SettingsCard>
        </form>
      )}

      <ActionConfirmationDialog
        open={sharing !== undefined && !sharing.device.sharing}
        title={`Share accounts with ${sharing?.device.name ?? 'this device'}?`}
        description={SHARING}
        confirmLabel="Share accounts"
        busy={sharing?.busy ?? false}
        error={sharing?.error ? { title: 'That did not work', detail: sharing.error } : undefined}
        onOpenChange={(next) => { if (!next && !sharing?.busy) setSharing(undefined) }}
        onConfirm={() => { if (sharing) void changeSharing(sharing.device, true) }}
      />
      <ActionConfirmationDialog
        open={removing !== undefined}
        title={`${removing?.forget ? 'Forget' : 'Remove'} ${removing?.device.name ?? 'this device'}?`}
        description={removing?.forget
          ? 'Labby only takes it off this list. If the device comes back, Labby still runs there.'
          : 'Labby removes what it installed there. Chats and accounts on the device stay, and so does a Labby that is still used by somebody else.'}
        confirmLabel={removing?.forget ? 'Forget device' : 'Remove device'}
        busy={removeBusy}
        error={removeError ? { title: 'That did not work', detail: removeError } : undefined}
        onOpenChange={(next) => { if (!next) { setRemoving(undefined); setRemoveError(undefined) } }}
        onConfirm={() => void remove()}
      />
    </>
  )
}
