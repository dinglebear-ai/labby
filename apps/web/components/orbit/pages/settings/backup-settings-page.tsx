import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

/** Settings › Backup and restore: recovery bundles are made on the host with the CLI. */
export function BackupSettingsPage(): React.ReactElement {
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Backup and restore">
        <SettingsRow label="Export state" description="An authenticated disaster-recovery bundle, signed with LABBY_RECOVERY_KEY_PATH." control={<SettingsValue>labby state export --output &lt;file&gt;</SettingsValue>} />
        <SettingsRow label="Verify" description="Checks a bundle’s signature, schema, compatibility, paths, sizes and digests." control={<SettingsValue>labby state verify --bundle &lt;file&gt;</SettingsValue>} />
        <SettingsRow label="Restore" description="Restores a bundle offline, with the gateway stopped." control={<SettingsValue>labby state restore --bundle &lt;file&gt;</SettingsValue>} />
        <SettingsNotReported>Exports run on the gateway host. This gateway does not report past exports to the browser.</SettingsNotReported>
      </SettingsCard>
    </>
  )
}
