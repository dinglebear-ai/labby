'use client'

import Link from 'next/link'
import { useEffect, useRef, useState } from 'react'
import { ArrowUpRight, CheckCircle2, CircleAlert, Loader2 } from 'lucide-react'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from '@/components/orbit/pages/settings/settings-nav'
import { SettingsScalarSection } from '@/components/settings/SettingsScalarSection'
import { isAbortError } from '@/lib/api/service-action-client'
import { setupApi, type SettingsSchemaResponse, type SettingsState } from '@/lib/api/setup-client'
import { listAgentModels } from '@/lib/agent-tasks/client'
import { useBrowserSession } from '@/lib/auth/session'
import { fieldsForSection } from '@/lib/settings/schema'

export default function AgentProviderSettingsPage(): React.ReactElement {
  const session = useBrowserSession()
  const principalId = session.status === 'authenticated' ? session.authority?.principalId : undefined
  const [schema, setSchema] = useState<SettingsSchemaResponse>()
  const [settings, setSettings] = useState<SettingsState>()
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string>()
  const [checking, setChecking] = useState(false)
  const [checkResult, setCheckResult] = useState<string>()
  const [checkFailed, setCheckFailed] = useState(false)

  const probe = useRef<{ generation: number; controller?: AbortController }>({ generation: 0 })

  function invalidateProbe(): void {
    probe.current.generation++
    probe.current.controller?.abort()
    setChecking(false)
    setCheckResult(undefined)
    setCheckFailed(false)
  }

  useEffect(() => {
    invalidateProbe()
    const activeProbe = probe.current
    return () => {
      activeProbe.generation++
      activeProbe.controller?.abort()
    }
  }, [principalId])

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([
      setupApi.settingsSchema(controller.signal),
      setupApi.settingsState('agents', controller.signal),
    ])
      .then(([nextSchema, nextState]) => {
        if (controller.signal.aborted) return
        setSchema(nextSchema)
        setSettings(nextState)
      })
      .catch((reason: unknown) => {
        if (!controller.signal.aborted && !isAbortError(reason)) {
          setError(reason instanceof Error ? reason.message : 'Could not load Agent provider settings.')
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false)
      })
    return () => controller.abort()
  }, [])

  async function checkProvider(): Promise<void> {
    if (!principalId) return
    const generation = ++probe.current.generation
    probe.current.controller?.abort()
    const controller = new AbortController()
    probe.current.controller = controller
    const current = () => generation === probe.current.generation && !controller.signal.aborted
    setChecking(true)
    setCheckResult(undefined)
    setCheckFailed(false)
    try {
      const models = await listAgentModels('personal', principalId, controller.signal)
      if (!current()) return
      setCheckResult(models.length > 0
        ? `The running Labby server reached the Agent provider and listed ${models.length} available model${models.length === 1 ? '' : 's'}. Select one when creating an Agent.`
        : 'The running Labby server reached the Agent provider, but it returned no available models.')
    } catch (reason) {
      if (!current() || isAbortError(reason)) return
      setCheckFailed(true)
      setCheckResult(reason instanceof Error ? reason.message : 'Could not check the Agent provider from the Labby server.')
    } finally {
      if (current()) setChecking(false)
    }
  }

  return <>
    <SettingsPageHead />
    {loading ? <p className="flex items-center gap-2 text-sm text-aurora-text-muted"><Loader2 className="size-4 animate-spin" />Loading Agent provider settings…</p> : null}
    {error ? <p role="alert" className="text-sm text-aurora-error">{error}</p> : null}
    {schema && settings ? <>
      <SettingsScalarSection
        title="Connect an Agent provider"
        description="Connect the API that Labby’s built-in Agents call from this server. Choose OpenAI-compatible API for standard providers, or Phoenix for its session extension. Existing connections retain Phoenix until you choose a protocol. Save the connection, check its models, then run a test Agent."
        section="agents"
        state={settings}
        fields={fieldsForSection(schema.fields, 'agents')}
        onSaved={(next) => { invalidateProbe(); setSettings(next) }}
      />
      <SettingsCard title="Models">
        <SettingsRow
          label="Available models"
          description="Ask the provider which models it serves, using the saved connection and any service environment overrides. New Agent runs use this connection immediately; existing runs keep their original connection. A model list confirms access to models; run an Agent to verify generation."
          control={<OrbitButton disabled={checking || !principalId} icon={checking ? <Loader2 className="animate-spin" /> : undefined} onClick={() => void checkProvider()}>Check models</OrbitButton>}
        />
        {checkResult ? <p role={checkFailed ? "alert" : "status"} className="hs-result">{checkFailed ? <CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" /> : <CheckCircle2 aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-text-muted" />}{checkResult}</p> : null}
        <SettingsRow
          label="Verify with an Agent"
          description="Run an Agent to confirm the provider generates a response."
          control={<Link href="/agents/" className="orbit-btn orbit-btn-outline">Open Agents<ArrowUpRight aria-hidden="true" /></Link>}
        />
      </SettingsCard>
    </> : null}
  </>
}
