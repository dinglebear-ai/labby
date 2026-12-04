'use client'

import Link from 'next/link'
import { usePathname } from 'next/navigation'

import { LabbyIcon } from '@/components/labby-icon'
import { WorkspaceSwitcher } from '@/components/console/account-menu'
import { consoleSpaces, spaceForPath } from '@/components/console/nav-model'

/** Top-left identity from the prototype: the mark, "labby", and the workspace · space switcher. */
export function BrandMark() {
  const pathname = usePathname() ?? '/'
  const space = consoleSpaces.find((candidate) => candidate.id === spaceForPath(pathname))
  return (
    <div className="orbit-brand" data-brand>
      <Link href="/" aria-label="Labby home" className="orbit-brand-mark">
        <LabbyIcon size={34} />
      </Link>
      <div className="orbit-brand-text">
        <Link href="/" className="orbit-brand-name" aria-label="labby">lab<span>by</span></Link>
        <WorkspaceSwitcher variant="brand" suffix={space?.label ?? (pathname.startsWith('/settings') ? 'Settings' : undefined)} />
      </div>
    </div>
  )
}
