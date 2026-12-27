'use client'

import { usePathname } from 'next/navigation'

import { consoleNavItems, consoleSpaces, isNavItemActive, spaceForPath, spacelessTitle } from '@/components/console/nav-model'
import { activeSettingsPage, SETTINGS_PAGES } from '@/components/orbit/pages/settings/settings-nav'

/**
 * A route's browser title: the page, its space, then Labby, in the words the
 * navigation uses. The space keeps pages with the same label apart (Gateway
 * and Catalog both have Skills). `name` is what the page shows when its query
 * selects it, such as a server or a document.
 */
export function pageTitle(pathname: string, name?: string): string {
  const spaceId = spaceForPath(pathname)
  const space = consoleSpaces.find((candidate) => candidate.id === spaceId)?.label ?? spacelessTitle(pathname)
  const page = name?.trim()
    || consoleNavItems.find((item) => isNavItemActive(item.href, pathname))?.label
    || activeSettingsPage(pathname, SETTINGS_PAGES)?.label
  return [page, space, 'Labby'].filter((part, index, parts) => part && part !== parts[index + 1]).join(' - ')
}

/**
 * Sets the browser title for the current route. The admin layout renders one
 * for every page; a page whose query selects something renders a second with
 * its `name`. React puts the title mounted last first in `<head>`, and the
 * first one there is the document's title, so the page's own name wins while
 * it is mounted. A Next `metadata` title on these routes would compete with both.
 */
export function PageTitle({ name }: { name?: string }): React.ReactElement {
  return <title>{pageTitle(usePathname() ?? '/', name)}</title>
}
