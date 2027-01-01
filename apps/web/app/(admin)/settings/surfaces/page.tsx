'use client'

import { useEffect, useState } from 'react'
import { Loader2 } from 'lucide-react'

import { ProtectedMcpRoutesPanel } from '@/components/gateway/protected-mcp-routes-panel'
import { ExternalClientSetup } from '@/components/settings/ExternalClientSetup'
import { SettingsScalarSection } from '@/components/settings/SettingsScalarSection'
import { setupApi, type SettingsSchemaResponse, type SettingsState } from '@/lib/api/setup-client'
import { fieldsForSection } from '@/lib/settings/schema'
import { SettingsPageHead } from '@/components/orbit/pages/settings/settings-nav'

export default function SurfacesPage(): React.ReactElement {
  const [schema, setSchema] = useState<SettingsSchemaResponse | undefined>()
  const [settings, setSettings] = useState<SettingsState | undefined>()
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | undefined>()

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([
      setupApi.settingsSchema(controller.signal),
      setupApi.settingsState('surfaces', controller.signal),
    ])
      .then(([schemaResponse, stateResponse]) => {
        if (controller.signal.aborted) return
        setSchema(schemaResponse)
        setSettings(stateResponse)
      })
      .catch((err) => {
        if (!controller.signal.aborted) setError(err instanceof Error ? err.message : 'load failed')
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false)
      })
    return () => controller.abort()
  }, [])

  const fields = schema ? fieldsForSection(schema.fields, 'surfaces') : []

  return (
    <>
      <SettingsPageHead />
      <h2 className="sr-only">Ways to connect</h2>
      {loading ? (
        <div className="flex items-center gap-2 text-[11.5px] text-aurora-text-muted">
          <Loader2 className="h-4 w-4 animate-spin" /> loading ways to connect
        </div>
      ) : null}
      {error ? <p className="text-[11.5px] text-destructive">{error}</p> : null}
      <div className="hs-stack">
        {settings ? (
          <SettingsScalarSection
            title="Ways to connect"
            description="Set the public app and MCP addresses, accepted request hosts, and browser origins. Changes that could bypass authentication are shown for inspection and require a separate security flow."
            section="surfaces"
            state={settings}
            fields={fields}
            schema={schema}
            onSaved={setSettings}
          />
        ) : null}
        <ExternalClientSetup mcpEndpoint={settings?.values['public_urls.mcp_gateway']} />
        <ProtectedMcpRoutesPanel />
      </div>
    </>
  )
}
