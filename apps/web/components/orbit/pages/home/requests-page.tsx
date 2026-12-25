'use client'

import * as React from 'react'
import { useRouter } from 'next/navigation'
import { MonitorSmartphone } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { useMayOpenPage } from '@/components/auth/page-access'
import { OrbitBadge, OrbitBanner, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { browserApi } from '@/lib/api/browser-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { formatUiRelativeTime } from '@/lib/format-ui-time'
import type { BrowserPairing } from '@/lib/types/browser'

type Chip = 'all' | 'pending'

const STATUS: Record<BrowserPairing['status'], { label: string; tone: OrbitTone }> = {
  pending: { label: 'Pending', tone: 'accent' },
  approved: { label: 'Done', tone: 'success' },
  rejected: { label: 'Rejected', tone: 'neutral' },
  expired: { label: 'Expired', tone: 'neutral' },
}

/**
 * Home › Agent requests: approvals waiting on the operator. The only request
 * feed this gateway reports is browser-bridge pairing; it opens on Browsers,
 * where pairings are approved with their fingerprint.
 */
export function RequestsPage(): React.ReactElement {
  const router = useRouter()
  const mayOpen = useMayOpenPage()
  const [pairings, setPairings] = React.useState<BrowserPairing[]>()
  const [error, setError] = React.useState<string>()
  const [search, setSearch] = React.useState('')
  const [chip, setChip] = React.useState<Chip>('all')

  React.useEffect(() => {
    const controller = new AbortController()
    browserApi.pairings(controller.signal).then((next) => { if (!controller.signal.aborted) setPairings(next) }, (reason: unknown) => {
      if (controller.signal.aborted || isAbortError(reason)) return
      setError(reason instanceof Error ? reason.message : 'Pairing requests are unavailable.')
    })
    return () => controller.abort()
  }, [])

  const all = pairings ?? []
  const query = search.trim().toLowerCase()
  const rows = all.filter((pairing) =>
    (chip === 'all' || pairing.status === 'pending')
    && (!query || `${pairing.display_name} ${pairing.extension_id}`.toLowerCase().includes(query)))

  const columns: OrbitColumn<BrowserPairing>[] = [
    { id: 'request', label: 'Request', width: '1.8fr', render: (pairing) => <OrbitCellName icon={<MonitorSmartphone />} tone="pink">Pair browser {pairing.display_name}?</OrbitCellName> },
    { id: 'agent', label: 'Agent', width: '1fr', render: () => <span className="orbit-muted">Browser bridge</span> },
    { id: 'status', label: 'Status', width: '1fr', render: (pairing) => <OrbitBadge tone={STATUS[pairing.status].tone} pulse={pairing.status === 'pending'}>{STATUS[pairing.status].label}</OrbitBadge> },
    { id: 'expires', label: 'Expires', width: '.8fr', render: (pairing) => <span className="orbit-muted">{formatUiRelativeTime(pairing.expires_at * 1000)}</span> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Agent requests' }]} />
      <div className="orbit-page" data-requests-page>
        <OrbitPageHead eyebrow="Home" title="Agent requests" sub="Questions and approvals agents are waiting on. Answer here or in the thread." />
        {error ? <OrbitBanner title="Pairing requests could not be read.">{error}</OrbitBanner> : null}
        <OrbitToolbar
          search={search}
          onSearch={setSearch}
          placeholder="Filter requests"
          chips={[
            { id: 'all', label: 'All', count: all.length },
            { id: 'pending', label: 'Pending', count: all.filter((pairing) => pairing.status === 'pending').length },
          ]}
          active={chip}
          onChip={(id) => setChip(id as Chip)}
        />
        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={(pairing) => pairing.id}
          rowLabel={(pairing) => `Pair browser ${pairing.display_name}, ${STATUS[pairing.status].label}`}
          onOpen={() => router.push('/browsers')}
          canOpen={() => mayOpen('/browsers')}
          minWidth={640}
          empty={error ? 'Requests could not be read.' : pairings === undefined ? 'Loading requests…' : all.length === 0 ? 'No agent is waiting on you.' : undefined}
        />
        <p className="hs-not-reported">Browser pairing is the only request feed this gateway reports. Phoenix and Agent approvals are not listed here yet.</p>
      </div>
    </>
  )
}
