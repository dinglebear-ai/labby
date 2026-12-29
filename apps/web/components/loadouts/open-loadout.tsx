'use client'

import { useRef, useState } from 'react'
import { FolderOpen } from 'lucide-react'
import { toast } from 'sonner'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { gatewayAction, gatewayApi } from '@/lib/api/gateway-client'
import { assertGatewayAuthorityCurrent, confirmGatewayParams } from '@/lib/api/gateway-request'
import { listSkillSources, type PluginServer } from '@/lib/api/skill-sources-client'
import { upstreamOauthApi } from '@/lib/api/upstream-oauth-client'
import { getBrowserSessionEpoch, getSessionAuthority } from '@/lib/auth/session-store'
import { openIsolatedOauthPopup } from '@/lib/oauth-popup'
import { serverParams, serverTarget } from '@/lib/plugin-catalog'
import { buildGatewayCreatePayload } from '@/lib/server/gateway-adapter'
import type { GatewayLoadout, GatewayLoadoutInput, GatewayWriteConfig, LoadoutPreview } from '@/lib/types/gateway'
import { getErrorMessage } from '@/lib/utils'

type Review = LoadoutPreview & { epoch: number; plugins: Map<string, PluginServer> }

export function OpenLoadout({ loadouts, onSave }: {
  loadouts: GatewayLoadout[]
  onSave: (draft: GatewayLoadoutInput) => Promise<unknown>
}) {
  const input = useRef<HTMLInputElement>(null)
  const [review, setReview] = useState<Review>()
  const [busy, setBusy] = useState(false)

  async function preview(file: File) {
    setBusy(true)
    const epoch = getBrowserSessionEpoch()
    try {
      const plan = await gatewayApi.previewLoadout(file)
      if (loadouts.some(row => row.name === plan.file.name)) throw new Error('This loadout already exists.')
      const plugins = new Map<string, PluginServer>()
      const missing = plan.file.app.servers.filter(s => plan.missing.includes(s.id))
      const sources = missing.some(s => s.connect === 'plugin') ? await listSkillSources() : []
      for (const server of missing) {
        if (server.connect !== 'plugin') continue
        const entry = sources.find(row => row.name === server.source)?.servers?.find(s =>
          s.plugin === server.plugin && s.name === server.id)
        if (!entry?.spec || entry.refusal || entry.upstream || entry.spec.name !== server.id) {
          throw new Error('Check ' + server.id + ' in Plugins before opening this loadout.')
        }
        plugins.set(server.id, entry)
      }
      assertGatewayAuthorityCurrent(epoch)
      setReview({ ...plan, plugins, epoch })
    } catch (error) {
      toast.error(getErrorMessage(error, 'Could not preview the loadout.'))
    } finally {
      setBusy(false)
    }
  }

  async function open(plan: Review, data: FormData) {
    setBusy(true)
    const missing = plan.file.app.servers.filter(s => plan.missing.includes(s.id))
    const popup = missing.some(s => s.connect === 'oauth') ? openIsolatedOauthPopup() : null
    try {
      for (const { id, connect } of missing) {
        assertGatewayAuthorityCurrent(plan.epoch)
        const plugin = plan.plugins.get(id)
        const value = (field: string) => String(data.get(id + ':' + field) ?? '')
        if (plugin) {
          const values = Object.fromEntries(plugin.asks.map(ask => [ask.name, value(ask.name)]))
          await gatewayAction('gateway.add', confirmGatewayParams(serverParams(plugin, values)))
          continue
        }
        const url = new URL(value('endpoint'))
        if (url.protocol !== 'https:' || url.username || url.password || url.search || url.hash) {
          throw new Error('Enter an HTTPS endpoint without credentials, query or fragment.')
        }
        const config: GatewayWriteConfig = { url: url.href }
        if (connect === 'oauth') {
          if (!popup || popup.closed) throw new Error('Allow sign-in popups and reopen the file.')
          const probe = await upstreamOauthApi.probe(url.href, undefined, id)
          if (!probe.oauth_discovered || probe.upstream !== id) throw new Error(id + ' did not offer sign-in.')
          assertGatewayAuthorityCurrent(plan.epoch)
          const start = await upstreamOauthApi.start(id)
          assertGatewayAuthorityCurrent(plan.epoch)
          popup.location.href = start.authorization_url
          const result = await gatewayAction<{ authenticated: boolean }>('gateway.oauth.wait', { upstream: id })
          if (!result.authenticated) throw new Error('Sign-in timed out for ' + id)
          config.oauth = { registration_strategy: probe.registration_strategy ?? 'dynamic', scopes: probe.scopes }
        } else {
          if (!value('key').trim()) throw new Error('Enter an API key for ' + id)
          config.bearer_token_value = value('key')
        }
        assertGatewayAuthorityCurrent(plan.epoch)
        const params = buildGatewayCreatePayload({ name: id, transport: 'http', config })
        await gatewayAction('gateway.add', confirmGatewayParams(params))
      }
      assertGatewayAuthorityCurrent(plan.epoch)
      // Team policy can only grant separately bound upstreams. Never share a
      // personal connection or an entire link by importing a file.
      await onSave({
        ...plan.file, upstreams: getSessionAuthority()?.activeTeamId ? [] : [...plan.local, ...plan.missing],
        services: [], expose_tools: true, expose_prompts: true, expose_resources: true,
        expose_skills: true, expose_code_mode: false,
      })
      toast.success('Opened ' + plan.file.name)
    } catch {
      // A failed connection can include user input. Never display its raw response.
      toast.error('Could not open the loadout. Check the servers and reopen the file to see what remains.')
    } finally {
      popup?.close()
      setReview(undefined)
      setBusy(false)
    }
  }

  return <>
    <input hidden type="file" ref={input} accept=".json" onChange={event => {
      const file = event.currentTarget.files?.[0]
      event.currentTarget.value = ''
      if (file) void preview(file)
    }} />
    <OrbitButton icon={<FolderOpen />} disabled={busy} onClick={() => input.current?.click()}>Open file</OrbitButton>
    {review && <Dialog open onOpenChange={next => { if (!next && !busy) setReview(undefined) }}>
      <DialogContent className="max-h-[85vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>Open {review.file.name}?</DialogTitle>
          <DialogDescription>Review the servers this loadout uses. New connections stay in Labby when the loadout is removed.</DialogDescription>
        </DialogHeader>
        <form className="grid gap-4" onSubmit={event => {
          event.preventDefault()
          if (!busy) void open(review, new FormData(event.currentTarget))
        }}>
          {getSessionAuthority()?.activeTeamId && <p>Only the app is saved for the team. Server access stays unchanged.</p>}
          {review.local.map(id => <p key={id}>Use {id}</p>)}
          {Object.entries(review.linked).map(([id, link]) => <p key={id}>Use {id} through {link}</p>)}
          {review.file.app.servers.filter(s => review.missing.includes(s.id)).map(({ id, connect }) => {
            const plugin = review.plugins.get(id)
            return <fieldset key={id} className="grid gap-2" disabled={busy}>
              <legend>Add {id}{connect === 'oauth' && ' and sign in'}</legend>
              {plugin ? <>
                <code className="break-all">{plugin.spec?.command ? 'Runs ' : 'Connects to '}{serverTarget(plugin)}</code>
                {plugin.asks.map(ask => ask.goes_to === 'labby_env'
                  ? <p key={ask.name}>Requires {ask.name} in Labby’s environment</p>
                  : <label key={ask.name}>{ask.name}<Input required autoComplete="off" name={id + ':' + ask.name} type={ask.goes_to === 'text' ? 'text' : 'password'} /></label>)}
              </> : <>
                <label>HTTPS MCP endpoint<Input required type="url" name={id + ':endpoint'} /></label>
                {connect === 'bearer' && <label>API key<Input required autoComplete="off" type="password" name={id + ':key'} /></label>}
              </>}
            </fieldset>
          })}
          <DialogFooter>
            <OrbitButton type="button" disabled={busy} onClick={() => setReview(undefined)}>Cancel</OrbitButton>
            <OrbitButton tone="primary" type="submit" disabled={busy}>{busy ? 'Opening…' : 'Open loadout'}</OrbitButton>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>}
  </>
}
