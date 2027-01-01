'use client'

import { useEffect, useState } from 'react'
import { Loader2 } from 'lucide-react'

import { SettingsScalarSection } from '@/components/settings/SettingsScalarSection'
import { setupApi, type SettingsSchemaResponse, type SettingsState } from '@/lib/api/setup-client'
import { fieldsForSection } from '@/lib/settings/schema'
import { SettingsPageHead } from '@/components/orbit/pages/settings/settings-nav'

export default function FeaturesPage(): React.ReactElement {
  const [schema, setSchema] = useState<SettingsSchemaResponse | undefined>()
  const [settings, setSettings] = useState<SettingsState | undefined>()
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | undefined>()

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([
      setupApi.settingsSchema(controller.signal),
      setupApi.settingsState('features', controller.signal),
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

  const fields = schema ? fieldsForSection(schema.fields, 'features') : []

  return (
    <>
      <SettingsPageHead />
      <h2 className="sr-only">Feature settings</h2>
      {loading ? (
        <div className="flex items-center gap-2 text-[11.5px] text-aurora-text-muted">
          <Loader2 className="h-4 w-4 animate-spin" /> loading feature settings
        </div>
      ) : null}
      {error ? <p className="text-[11.5px] text-destructive">{error}</p> : null}
      {settings ? (
        <SettingsScalarSection
          title="Features"
          description="Turn gateway capabilities on or off. Each field explains what changes for users and whether a restart is required."
          section="features"
          state={settings}
          fields={fields}
          schema={schema}
          onSaved={setSettings}
        />
      ) : null}
    </>
  )
}
