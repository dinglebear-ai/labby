'use client'

import { AppHeader } from '@/components/app-header'
import { OrbitPageHead } from '@/components/orbit/orbit-page'
import { SkillLibraryPageContent } from '@/components/skills/skill-library-page'

/** Catalog · Library · Artifacts: the revisioned artifacts this Labby owns. */
export function CatalogArtifactsPage() {
  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Artifacts' }]} />
      <div className="orbit-page" data-catalog-page="artifacts">
        <OrbitPageHead
          eyebrow="Catalog · Library"
          title="Artifacts"
          sub="Everything in your library, private and shared. Create, import, validate, activate and archive revisions."
        />
        <SkillLibraryPageContent />
      </div>
    </>
  )
}
