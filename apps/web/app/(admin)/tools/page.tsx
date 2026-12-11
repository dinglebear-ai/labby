'use client'

import { Suspense } from 'react'
import { useSearchParams } from 'next/navigation'

import { CapabilitiesPage } from '@/components/orbit/pages/gateway/capabilities-page'

/** `/tools?q=<name>` (the palette's Tools rows) opens Capabilities with that search run. */
function ToolsWithQuery() {
  const query = useSearchParams()?.get('q') ?? ''
  return <CapabilitiesPage key={query} initialQuery={query} />
}

export default function ToolsRoute() {
  return <Suspense fallback={null}><ToolsWithQuery /></Suspense>
}
