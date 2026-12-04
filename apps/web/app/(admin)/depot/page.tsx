'use client'

import { Suspense } from 'react'

import { CatalogDiscoverPage } from '@/components/orbit/pages/catalog/discover-page'

export default function DepotPage() {
  return <Suspense fallback={null}><CatalogDiscoverPage /></Suspense>
}
