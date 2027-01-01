'use client'

import { Suspense } from 'react'
import { useSearchParams } from 'next/navigation'

import { ApprovePage } from '@/components/orbit/pages/approve/approve-page'

function Content() {
  const id = useSearchParams().get('id') ?? ''
  return <ApprovePage key={id} id={id} />
}

export default function Page() {
  return <Suspense fallback={null}><Content /></Suspense>
}
