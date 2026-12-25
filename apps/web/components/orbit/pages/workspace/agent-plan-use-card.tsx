'use client'

import { useEffect, useState } from 'react'

import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { listAgentAccounts, readAgentAccountUsage, type AgentAccount, type AgentAccountUsage } from '@/lib/api/agent-accounts-client'
import { getErrorMessage } from '@/lib/utils'
import { AgentUsageLines } from '@/components/orbit/pages/settings/agent-usage-lines'

const NAMES = { claude: 'Claude', codex: 'Codex' } as const

/**
 * How much of each account's plan is used, as its provider says it. It counts
 * what ran outside Labby too, so it is no sum of the tokens on the page.
 */
export function AgentPlanUseCard(): React.ReactElement | null {
  const [accounts, setAccounts] = useState<AgentAccount[]>()
  const [error, setError] = useState<string>()
  const [usage, setUsage] = useState<Record<string, AgentAccountUsage>>({})

  useEffect(() => {
    const controller = new AbortController()
    const read = async (): Promise<void> => {
      const listed = await listAgentAccounts(controller.signal)
      if (controller.signal.aborted) return
      setAccounts(listed)
      // Each on its own, so a slow or failing one holds up no other. Asking
      // Codex starts it, so this is done once each time the page opens.
      for (const { id } of listed) {
        void readAgentAccountUsage(id)
          .catch((reason: unknown): AgentAccountUsage => ({ account_id: id, windows: [], message: getErrorMessage(reason, 'could not be read') }))
          .then((answer) => { if (!controller.signal.aborted) setUsage((all) => ({ ...all, [id]: answer })) })
      }
    }
    read().catch((reason: unknown) => { if (!controller.signal.aborted) setError(getErrorMessage(reason, 'Your accounts could not be read.')) })
    return () => controller.abort()
  }, [])

  if (!error && !accounts?.length) return null
  return (
    <SettingsCard title="Left in your plans" description="What Claude and Codex say about each account. It includes what you used outside Labby.">
      {error ? <p role="alert" className="hs-result text-xs">{error}</p> : null}
      {accounts?.map((account) => (
        <SettingsRow
          key={account.id}
          label={`${NAMES[account.provider]} ${account.label}`}
          meta={<AgentUsageLines name={`${NAMES[account.provider]} ${account.label}`} usage={usage[account.id]} />}
        />
      ))}
    </SettingsCard>
  )
}
