'use client'

import { Suspense } from 'react'
import { ActivityPage } from '@/components/orbit/pages/observe/activity-page'

export default function UsageExplorerPage() {
  return (
    <Suspense fallback={null}>
      <ActivityPage />
    </Suspense>
  )
}
