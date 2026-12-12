'use client'

import { Suspense } from 'react'
import { useSearchParams } from 'next/navigation'

import { AppHeader } from '@/components/app-header'
import { Skeleton } from '@/components/ui/skeleton'
import { ServerDetailPage } from '@/components/orbit/pages/gateway/server-detail-page'

function GatewayDetailPageContent() {
  const searchParams = useSearchParams()
  const gatewayId = searchParams.get('id')

  return <ServerDetailPage gatewayId={gatewayId} />
}

export default function GatewayDetailPage() {
  return (
    <Suspense
      fallback={
        <>
          <AppHeader breadcrumbs={[{ label: 'Gateway', href: '/gateways' }, { label: 'Loading...' }]} />
          <div className="orbit-page" data-orbit-gateway data-gateway-detail-page>
            <Skeleton className="h-16 w-72" />
            <Skeleton className="h-[400px] w-full rounded-[24px]" />
          </div>
        </>
      }
    >
      <GatewayDetailPageContent />
    </Suspense>
  )
}
