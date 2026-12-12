'use client'

import Link from 'next/link'
import { useTheme } from 'next-themes'

import { ConsoleThemeControl, isConsoleTheme } from '@/components/settings/ConsolePreferences'
import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from './settings-nav'

/** Settings › Design system: the Aurora reference and this console's theme. */
export function DesignSystemSettingsPage(): React.ReactElement {
  const { theme, setTheme } = useTheme()
  return (
    <>
      <SettingsPageHead />
      <SettingsCard title="Design system">
        <SettingsRow label="Design system" description="Labby Aurora: tokens, shell and components." control={<Link href="/design-system" className="orbit-btn orbit-btn-outline">Open</Link>} />
        <SettingsRow label="Theme" description="Dark is canonical; light is a remap. System follows the OS preference." control={<ConsoleThemeControl theme={isConsoleTheme(theme) ? theme : undefined} onTheme={setTheme} />} />
      </SettingsCard>
    </>
  )
}
