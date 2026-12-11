'use client'

import Link from 'next/link'

import { OrbitBadge } from '@/components/orbit/orbit-page'
import { SettingsCard, SettingsRow, SettingsValue } from '@/components/settings/SettingsChrome'
import { useBrowserSession } from '@/lib/auth/session'
import { SettingsPageHead } from './settings-nav'
import { SettingsNotReported } from './settings-empty'

/** Settings › Teams: the Teams in this account's authority snapshot. */
export function TeamsSettingsPage(): React.ReactElement {
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  const teams = authority?.teams ?? []
  return (
    <>
      <SettingsPageHead actions={<Link href="/projects" className="orbit-btn orbit-btn-outline">Open Projects</Link>} />
      <SettingsCard title="Your Teams">
        {session.status === 'loading' ? <SettingsNotReported>Reading your account…</SettingsNotReported> : null}
        {session.status !== 'loading' && !authority ? <SettingsNotReported>Team membership is not reported for this session.</SettingsNotReported> : null}
        {authority && teams.length === 0 ? <SettingsNotReported>You are not a member of any Team.</SettingsNotReported> : null}
        {teams.map((team) => (
          <SettingsRow
            key={team.id}
            label={<span className="orbit-mono">{team.id}</span>}
            description={team.id === authority?.activeTeamId ? 'The Team this console is working in.' : 'You are a member of this Team.'}
            control={<OrbitBadge tone={team.role === 'owner' || team.role === 'admin' ? 'accent' : 'neutral'}>{team.role}</OrbitBadge>}
          />
        ))}
        {authority ? (
          <SettingsRow label="Active owner" description="Whose catalog and Agents this console is showing." control={<SettingsValue>{`${authority.activeOwner.kind} · ${authority.activeOwner.id}`}</SettingsValue>} />
        ) : null}
      </SettingsCard>
    </>
  )
}
