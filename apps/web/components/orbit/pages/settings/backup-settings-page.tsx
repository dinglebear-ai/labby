import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

/** Settings › Backup and restore: recovery bundles are made on the host with the CLI. */
export function BackupSettingsPage(): React.ReactElement {
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Backup and restore">
        <SettingsRow label="Export state" description="A full backup of Labby, signed so that you can tell if someone changed it. The key is the file in LABBY_RECOVERY_KEY_PATH." control={<SettingsValue>labby state export --output &lt;file&gt;</SettingsValue>} />
        <SettingsRow label="Verify" description="Checks that a backup is complete, unchanged and works with this Labby." control={<SettingsValue>labby state verify --bundle &lt;file&gt;</SettingsValue>} />
        <SettingsRow label="Restore" description="Puts a backup back. Stop Labby first." control={<SettingsValue>labby state restore --bundle &lt;file&gt;</SettingsValue>} />
        <SettingsNotReported>Exports run on the machine that runs Labby. Past exports are not listed here.</SettingsNotReported>
      </SettingsCard>
    </>
  )
}
