import * as React from 'react'

/**
 * Section ids carry this prefix so that a heading in untrusted markdown can
 * neither take an id the page or a footnote already uses nor shadow a property
 * of `window`. Links and the address bar keep the plain GitHub anchor.
 */
const SECTION_ID_PREFIX = 'md-section-'

type MarkdownNode = {
  type: string
  value?: string
  children?: MarkdownNode[]
  data?: { hProperties?: Record<string, unknown> }
}

/** Everything but letters, marks, decimal digits, connector punctuation, space and hyphen. */
const NOT_IN_ANCHOR = /[^\p{Alphabetic}\p{M}\p{Nd}\p{Pc} -]/gu

/** Heading text as GitHub reads it: raw HTML and images add nothing. */
function headingText(node: MarkdownNode): string {
  if (node.type === 'text' || node.type === 'inlineCode') return node.value ?? ''
  return node.children?.map(headingText).join('') ?? ''
}

/** Answers GitHub's anchor for each heading of one document, taken in order. */
export function createAnchorNamer() {
  const used = new Map<string, number>()
  return (text: string) => {
    const base = text.toLowerCase().replace(NOT_IN_ANCHOR, '').replaceAll(' ', '-')
    let anchor = base
    let repeat = used.get(base) ?? 0
    while (used.has(anchor)) anchor = `${base}-${++repeat}`
    used.set(base, repeat)
    used.set(anchor, used.get(anchor) ?? 0)
    return anchor
  }
}

/** Remark plugin: gives every heading the id its GitHub anchor resolves to. */
export function remarkSectionIds() {
  return (tree: MarkdownNode) => {
    const nameAnchor = createAnchorNamer()
    const visit = (node: MarkdownNode) => {
      if (node.type === 'heading') {
        const anchor = nameAnchor(headingText(node))
        if (anchor) {
          node.data = { ...node.data, hProperties: { ...node.data?.hProperties, id: SECTION_ID_PREFIX + anchor } }
        }
        return
      }
      node.children?.forEach(visit)
    }
    visit(tree)
  }
}

function decodeFragment(fragment: string) {
  try {
    return decodeURIComponent(fragment)
  } catch {
    return fragment
  }
}

/** The element inside `container` that `hash` points at; an empty hash or `#top` is its start. */
function findSection(container: HTMLElement, hash: string) {
  const fragment = decodeFragment(hash.slice(1))
  const elements = [...container.querySelectorAll<HTMLElement>('[id]')]
  return (
    elements.find((element) => element.id === SECTION_ID_PREFIX + fragment) ??
    elements.find((element) => element.id === fragment) ??
    (fragment === '' || fragment.toLowerCase() === 'top' ? container : null)
  )
}

/** Scrolls to a section and moves focus there, so that reading and Tab go on from it. */
function goToSection(container: HTMLElement, hash: string) {
  const section = findSection(container, hash)
  if (!section) return
  if (!section.hasAttribute('tabindex')) section.tabIndex = -1
  section.focus({ preventScroll: true })
  section.scrollIntoView({ block: 'start' })
}

/**
 * Makes `#section` links work inside `containerRef`, and follows the section in
 * the page address when the text appears and when the address changes.
 */
export function useSectionLinks(
  containerRef: React.RefObject<HTMLElement | null>,
  text: string,
  enabled: boolean,
) {
  React.useEffect(() => {
    if (!enabled) return
    const followAddress = () => {
      if (containerRef.current) goToSection(containerRef.current, window.location.hash)
    }
    if (window.location.hash) followAddress()
    // Back to the address without a section goes to the start: the browser
    // restores the scroll position of the window only, and pages scroll in a panel.
    window.addEventListener('hashchange', followAddress)
    return () => window.removeEventListener('hashchange', followAddress)
  }, [containerRef, enabled, text])

  return React.useCallback((event: React.MouseEvent<HTMLElement>) => {
    if (event.defaultPrevented || event.button !== 0) return
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
    const hash = (event.target as Element).closest('a')?.getAttribute('href')
    if (!hash?.startsWith('#')) return

    event.preventDefault()
    // Not a native jump: Next.js cannot return to a history entry it did not record.
    if (new URL(hash, window.location.href).href !== window.location.href) {
      window.history.pushState(null, '', hash)
    }
    goToSection(event.currentTarget, hash)
  }, [])
}
