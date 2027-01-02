import { Fragment } from 'react'

import type { SettingsFieldSpec, SettingsSchemaResponse, SettingsState } from '@/lib/api/setup-client'
import { groupFields, relatedSetting, settingRowId } from '@/lib/settings/schema'
import { SettingsExplanation } from './SettingsExplanation'
import {
  SettingsCard,
  SettingsGroupHead,
  SettingsRow,
  SETTINGS_MULTILINE_CONTROL_STYLE,
} from './SettingsChrome'

export function AdvancedReadOnlyBlock({
  state,
  fields,
  schema,
}: {
  state: SettingsState
  fields: SettingsFieldSpec[]
  schema?: SettingsSchemaResponse
}): React.ReactElement {
  return (
    <SettingsCard
      title="Advanced settings, to look at only"
      description="Complex and dangerous settings are visible here redacted. Typed editors are separate follow-up work."
    >
      {groupFields(fields, schema?.groups).map((group) => (
        <Fragment key={group.name ?? ''}>
          {group.name ? <SettingsGroupHead name={group.name} description={group.description} /> : null}
          {group.fields.map((field) => (
            <SettingsRow
              key={field.key}
              id={settingRowId(field.key)}
              layout="stacked"
              label={field.label}
              description={<>{field.description}<SettingsExplanation field={field} related={relatedSetting(field, schema?.fields, state.section)} /></>}
              control={
                <pre
                  className="max-h-72 overflow-auto"
                  style={{ ...SETTINGS_MULTILINE_CONTROL_STYLE, fontSize: 11, margin: 0 }}
                >
                  {JSON.stringify(state.values[field.key] ?? null, null, 2)}
                </pre>
              }
            />
          ))}
        </Fragment>
      ))}
    </SettingsCard>
  )
}
