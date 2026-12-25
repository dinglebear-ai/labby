'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import { CircleAlert, Loader2, Plus } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitButton } from '@/components/orbit/orbit-page'
import { SETTINGS_CONTROL_STYLE, SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { Input } from '@/components/ui/input'
import { AgentAccountsApiError } from '@/lib/api/agent-accounts-client'
import {
  DEVICE_STEPS,
  addAgentDevice,
  checkSshHost,
  listAgentDevices,
  removeAgentDevice,
  type AgentDevice,
  type SshCheck,
} from '@/lib/api/agent-devices-client'
import { gatewayAction } from '@/lib/api/gateway-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { getErrorMessage } from '@/lib/utils'
import { AgentAccounts } from './agent-accounts-settings-page'
import { SettingsPageHead } from './settings-nav'

const WORKING_POLL_MS = 2000
const IDLE_POLL_MS = 30_000

const STEP_NAMES: Record<string, string> = {
  checking: 'Checking the device',
  labby: 'Installing Labby',
  node: 'Installing Node.js',
  adapters: 'Installing the Claude and Codex adapters',
  service: 'Setting up the service',
  starting: 'Starting Labby',
}

const isWorking = (device: AgentDevice): boolean => device.state === 'installing' || device.state === 'removing'

/** Ready, but not tried yet. */
const isUntried = (device: AgentDevice): boolean => device.state === 'ready' && device.online === undefined

/** A name for a host such as `me@build.example.com:2222`: `build`. */
export function suggestedName(ssh: string): string {
  const host = ssh.trim().replace(/^ssh:\/\//, '').replace(/^.*@/, '').replace(/:\d+$/, '')
  const short = /^[\d.]+$|:/.test(host) ? host : host.split('.')[0]
  return short.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '')
}

function progress(device: AgentDevice): string {
  if (device.state === 'removing') return 'Removing Labby from the device…'
  const at = DEVICE_STEPS.findIndex((step) => step === device.step)
  return at < 0 ? 'Connecting…' : `Step ${at + 1} of ${DEVICE_STEPS.length}: ${STEP_NAMES[DEVICE_STEPS[at]]}…`
}

function StateBadge({ device }: { device: AgentDevice }): React.ReactElement {
  if (device.state === 'installing') return <OrbitBadge tone="accent" pulse>Installing</OrbitBadge>
  if (device.state === 'removing') return <OrbitBadge tone="accent" pulse>Removing</OrbitBadge>
  if (device.state === 'failed') return <OrbitBadge tone="error">Failed</OrbitBadge>
  if (isUntried(device)) return <OrbitBadge tone="accent" pulse>Checking</OrbitBadge>
  return device.online ? <OrbitBadge tone="success">Online</OrbitBadge> : <OrbitBadge tone="neutral">Offline</OrbitBadge>
}

function Problem({ children }: { children: React.ReactNode }): React.ReactElement {
  return <p role="alert" className="hs-result" style={{ paddingTop: 14, overflowWrap: 'anywhere' }}><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{children}</p>
}

/** Settings › Devices: other machines whose agent sessions open through this Labby. */
export function DevicesSettingsPage(): React.ReactElement {
  const [devices, setDevices] = useState<AgentDevice[]>()
  const [loadError, setLoadError] = useState<string>()
  const [hosts, setHosts] = useState<string[]>([])
  const [ssh, setSsh] = useState('')
  // Undefined until typed: then the name follows the host.
  const [typedName, setTypedName] = useState<string>()
  const [adding, setAdding] = useState(false)
  const [addError, setAddError] = useState<string>()
  // Why a failed device could not be tried again, said on its own row.
  const [retryError, setRetryError] = useState<{ name: string; text: string }>()
  const [newKey, setNewKey] = useState<{ ssh: string; name: string; key: SshCheck['host_key'] }>()
  const [removing, setRemoving] = useState<{ device: AgentDevice; forget: boolean }>()
  const [removeBusy, setRemoveBusy] = useState(false)
  const [removeError, setRemoveError] = useState<string>()
  // The device whose accounts are open.
  const [open, setOpen] = useState<string>()
  // Added on this page, so its accounts open once it is ready.
  const added = useRef(new Set<string>())
  // Only the newest list counts.
  const latestLoad = useRef(0)
  const fingerprint = useRef<HTMLElement>(null)
  const name = typedName ?? suggestedName(ssh)

  const load = useCallback(async (signal?: AbortSignal): Promise<void> => {
    const turn = ++latestLoad.current
    try {
      const listed = await listAgentDevices(signal)
      if (signal?.aborted || turn !== latestLoad.current) return
      setDevices(listed)
      setLoadError(undefined)
      const ready = listed.find((device) => device.state === 'ready' && device.online && added.current.has(device.name))
      if (ready) {
        added.current.delete(ready.name)
        setOpen(ready.name)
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
      timer = setTimeout(() => {
        if (document.hidden) return next()
        void load(controller.signal).then(() => { if (!controller.signal.aborted) next() })
      }, working ? WORKING_POLL_MS : IDLE_POLL_MS)
    }
    next()
    return () => { controller.abort(); clearTimeout(timer) }
  }, [load, working])

  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    // Only a help while typing, so nothing is said when it fails.
    gatewayAction<string[]>('gateway.ssh_hosts.list', {}, controller.signal).then((listed) => { if (!controller.signal.aborted) setHosts(listed) }, () => undefined)
    return () => controller.abort()
  }, [load])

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
    } finally {
      setAdding(false)
    }
  }

  async function install(host: string, as: string, trusted?: string): Promise<void> {
    const device = await addAgentDevice(host, as, trusted)
    added.current.add(device.name)
    setNewKey(undefined)
    setSsh('')
    setTypedName(undefined)
    // A list asked for before this one does not know the device.
    latestLoad.current++
    setDevices((all = []) => [...all.filter((other) => other.name !== device.name), device])
  }

  function connect(host: string, as: string, retried = false): Promise<void> {
    return attempt(async () => {
      setNewKey(undefined)
      const { host_key: key, signed_in: signedIn } = await checkSshHost(host)
      if (!key.known) {
        if (!key.fingerprint) throw new Error(`${host} did not show its SSH host key. Try again.`)
        return setNewKey({ ssh: host, name: as, key })
      }
      if (!signedIn) throw new Error(`This Labby’s SSH key cannot sign in to ${host}. Add the key to ~/.ssh/authorized_keys there, then try again.`)
      await install(host, as)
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
    } catch (reason) {
      setRemoveError(getErrorMessage(reason, 'Could not remove the device. Try again.'))
    } finally {
      setRemoveBusy(false)
    }
  }

  const opened = devices?.find((device) => device.name === open && device.state === 'ready')

  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Your devices">
        {loadError ? <Problem>{loadError}</Problem> : null}
        {!devices && !loadError ? <p className="hs-card-desc" style={{ paddingBottom: 14 }}>Loading your devices…</p> : null}
        {devices?.length === 0 ? <p className="hs-card-desc" style={{ paddingBottom: 14 }}>No devices yet. Add one that this Labby can reach over SSH.</p> : null}
        {devices?.map((device) => {
          const problem = retryError?.name === device.name ? retryError.text : device.error?.message
          return (
            <SettingsRow
              key={device.name}
              label={<>{device.name} <StateBadge device={device} /></>}
              description={<span className="[overflow-wrap:anywhere]">{[device.ssh, device.version && `Labby ${device.version}`].filter(Boolean).join(' · ')}</span>}
              meta={isWorking(device) ? (
                <p role="status" className="flex items-center gap-2 text-xs text-aurora-text-muted"><Loader2 aria-hidden="true" className="size-4 shrink-0 motion-safe:animate-spin" />{progress(device)}</p>
              ) : problem ? (
                <p role="alert" className="flex items-start gap-2 text-xs text-aurora-text-primary [overflow-wrap:anywhere]"><CircleAlert aria-hidden="true" className="size-4 shrink-0 text-aurora-error" />{problem}</p>
              ) : undefined}
              control={isWorking(device) ? undefined : (
                <>
                  {device.state === 'failed' ? <OrbitButton aria-label={`Try ${device.name} again`} disabled={adding} onClick={() => void connect(device.ssh, device.name, true)}>Try again</OrbitButton> : null}
                  {device.state === 'ready' && device.online ? (
                    <OrbitButton aria-label={`Accounts on ${device.name}`} aria-expanded={open === device.name} onClick={() => setOpen(open === device.name ? undefined : device.name)}>Accounts</OrbitButton>
                  ) : null}
                  <OrbitButton aria-label={`Remove ${device.name}`} onClick={() => setRemoving({ device, forget: false })}>Remove</OrbitButton>
                  {device.online || isUntried(device) ? null : <OrbitButton tone="ghost" aria-label={`Forget ${device.name}`} onClick={() => setRemoving({ device, forget: true })}>Forget</OrbitButton>}
                </>
              )}
            />
          )
        })}
      </SettingsCard>

      {opened ? <AgentAccounts key={opened.name} device={opened.name} /> : null}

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
                <OrbitButton disabled={adding} onClick={() => { setNewKey(undefined); setAddError(undefined) }}>Cancel</OrbitButton>
                <OrbitButton tone="primary" disabled={adding} icon={adding ? <Loader2 className="motion-safe:animate-spin" /> : undefined} onClick={() => void attempt(() => install(newKey.ssh, newKey.name, newKey.key.fingerprint))}>Trust it and add</OrbitButton>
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
              description="A host this Labby’s SSH key can sign in to. Labby installs everything else there."
              control={
                <>
                  <Input id="device-ssh" list="device-ssh-hosts" style={SETTINGS_CONTROL_STYLE} value={ssh} placeholder="host or user@host" autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={adding} onChange={(event) => { setSsh(event.target.value); setAddError(undefined) }} />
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
              control={<Input id="device-name" style={SETTINGS_CONTROL_STYLE} value={name} maxLength={64} autoComplete="off" autoCapitalize="none" autoCorrect="off" spellCheck={false} disabled={adding} onChange={(event) => setTypedName(event.target.value || undefined)} />}
            />
            <SettingsRow
              control={<OrbitButton type="submit" tone="primary" disabled={adding || !ssh.trim() || !name.trim()} icon={adding ? <Loader2 className="motion-safe:animate-spin" /> : <Plus aria-hidden="true" />}>{adding ? 'Connecting…' : 'Add device'}</OrbitButton>}
            />
            {addError ? <Problem>{addError}</Problem> : null}
          </SettingsCard>
        </form>
      )}

      <ActionConfirmationDialog
        open={removing !== undefined}
        title={`${removing?.forget ? 'Forget' : 'Remove'} ${removing?.device.name ?? 'this device'}?`}
        description={removing?.forget
          ? 'Labby only takes it off this list. If the device comes back, Labby still runs there.'
          : 'Labby stops on the device and is taken off it. Chats and accounts there stay.'}
        confirmLabel={removing?.forget ? 'Forget device' : 'Remove device'}
        busy={removeBusy}
        error={removeError ? { title: 'That did not work', detail: removeError } : undefined}
        onOpenChange={(next) => { if (!next) { setRemoving(undefined); setRemoveError(undefined) } }}
        onConfirm={() => void remove()}
      />
    </>
  )
}
