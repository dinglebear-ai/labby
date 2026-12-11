import { Suspense } from 'react'

import { CatalogArtifactsPage } from '@/components/orbit/pages/catalog/artifacts-page'

export default function Page() {
  return (
    <Suspense fallback={null}>
      <CatalogArtifactsPage />
    </Suspense>
  )
}
