'use client'

import { Suspense } from 'react'

import { CatalogSkillsPage } from '@/components/orbit/pages/catalog/skills-page'

export default function SkillsPage() {
  return <Suspense fallback={null}><CatalogSkillsPage /></Suspense>
}
