'use client'

import { useEffect, useState } from 'react'
import { Loader2 } from 'lucide-react'

import { SettingsPageHead } from '@/components/orbit/pages/settings/settings-nav'
import { SettingsScalarSection } from '@/components/settings/SettingsScalarSection'
import { isAbortError } from '@/lib/api/service-action-client'
import { setupApi, type SettingsSchemaResponse, type SettingsState } from '@/lib/api/setup-client'
import { fieldsForSection } from '@/lib/settings/schema'

export default function PhoenixProviderSettingsPage(): React.ReactElement {
  const [schema, setSchema] = useState<SettingsSchemaResponse>()
  const [settings, setSettings] = useState<SettingsState>()
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string>()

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
          setError(reason instanceof Error ? reason.message : 'Could not load Phoenix provider settings.')
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false)
      })
    return () => controller.abort()
  }, [])

  return <>
    <SettingsPageHead />
    {loading ? <p className="flex items-center gap-2 text-sm text-aurora-text-muted"><Loader2 className="size-4 animate-spin" />Loading Phoenix provider settings…</p> : null}
    {error ? <p role="alert" className="text-sm text-aurora-error">{error}</p> : null}
    {schema && settings ? <SettingsScalarSection
      title="Connect a Phoenix provider"
      description="Connect an OpenAI-compatible API that Phoenix can use when this server's agent host is not available. Restart Labby after saving."
      section="agents"
      state={settings}
      fields={fieldsForSection(schema.fields, 'agents')}
      onSaved={setSettings}
    /> : null}
  </>
}
