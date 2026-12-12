'use client'

import { useEffect, useState } from 'react'
import { Loader2 } from 'lucide-react'

import { CodeModeSearchSettings } from '@/components/gateway/code-mode-search-settings'
import { SettingsPageHead } from '@/components/orbit/pages/settings/settings-nav'
import { SettingsScalarSection } from '@/components/settings/SettingsScalarSection'
import { isAbortError } from '@/lib/api/service-action-client'
import { setupApi, type SettingsSchemaResponse, type SettingsState } from '@/lib/api/setup-client'
import { fieldsForSection } from '@/lib/settings/schema'

export default function CorePage(): React.ReactElement {
  const [schema, setSchema] = useState<SettingsSchemaResponse | undefined>()
  const [settings, setSettings] = useState<SettingsState | undefined>()
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | undefined>()

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([
      setupApi.settingsSchema(controller.signal),
      setupApi.settingsState('core', controller.signal),
    ])
      .then(([schemaResponse, stateResponse]) => {
        if (controller.signal.aborted) return
        setSchema(schemaResponse)
        setSettings(stateResponse)
      })
      .catch((err: unknown) => {
        if (controller.signal.aborted || isAbortError(err)) return
        setError(`Core settings: ${err instanceof Error ? err.message : 'load failed'}`)
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false)
      })
    return () => controller.abort()
  }, [])

  const fields = schema ? fieldsForSection(schema.fields, 'core') : []

  return (
    <>
      <SettingsPageHead />
      <h2 className="sr-only">Core settings</h2>
      {loading ? (
        <div className="flex items-center gap-2 text-[11.5px] text-aurora-text-muted">
          <Loader2 className="h-4 w-4 animate-spin" /> loading core settings
        </div>
      ) : null}
      {error ? <p role="alert" className="text-[11.5px] text-destructive">{error}</p> : null}
      {settings ? (
        <SettingsScalarSection
          title="Core"
          description="Choose where the gateway listens and stores workspace files, how it writes logs, and how CLI results appear. Each field says when a restart is required."
          section="core"
          state={settings}
          fields={fields}
          onSaved={setSettings}
        />
      ) : null}
      <CodeModeSearchSettings />
    </>
  )
}
