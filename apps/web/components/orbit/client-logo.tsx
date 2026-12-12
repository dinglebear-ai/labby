'use client'

import { clientLogoSlug, type ClientLogoSlug } from './client-logo-slug'

/**
 * Brand icons from @lobehub/icons-static-svg. `new URL(..., import.meta.url)`
 * makes the bundler emit each SVG as a static asset, so no loader is needed
 * and the unit tests (plain Node) never try to import an SVG.
 */
const LOGOS: Record<ClientLogoSlug, string> = {
  'claudecode-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/claudecode-color.svg', import.meta.url).href,
  'claude-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/claude-color.svg', import.meta.url).href,
  'codex-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/codex-color.svg', import.meta.url).href,
  'antigravity-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/antigravity-color.svg', import.meta.url).href,
  'geminicli-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/geminicli-color.svg', import.meta.url).href,
  'opencode': new URL('../../node_modules/@lobehub/icons-static-svg/icons/opencode.svg', import.meta.url).href,
  'cursor': new URL('../../node_modules/@lobehub/icons-static-svg/icons/cursor.svg', import.meta.url).href,
  'windsurf': new URL('../../node_modules/@lobehub/icons-static-svg/icons/windsurf.svg', import.meta.url).href,
  'cline': new URL('../../node_modules/@lobehub/icons-static-svg/icons/cline.svg', import.meta.url).href,
  'goose': new URL('../../node_modules/@lobehub/icons-static-svg/icons/goose.svg', import.meta.url).href,
  'copilot-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/copilot-color.svg', import.meta.url).href,
  'kiro-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/kiro-color.svg', import.meta.url).href,
  'roocode': new URL('../../node_modules/@lobehub/icons-static-svg/icons/roocode.svg', import.meta.url).href,
  'trae-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/trae-color.svg', import.meta.url).href,
  'qwen-color': new URL('../../node_modules/@lobehub/icons-static-svg/icons/qwen-color.svg', import.meta.url).href,
}

/** A client's brand mark in a dark disc, or null when the client has no known brand. */
export function ClientLogo({ name, size = 18 }: { name: string; size?: number }) {
  const slug = clientLogoSlug(name)
  if (!slug) return null
  const src = LOGOS[slug]
  return (
    <span className="orbit-client-logo" style={{ width: size + 8, height: size + 8 }} aria-hidden="true" data-client-logo={slug}>
      {slug.endsWith('-color')
        // eslint-disable-next-line @next/next/no-img-element -- a static brand SVG; next/image adds nothing in a static export
        ? <img src={src} alt="" width={size} height={size} />
        : <span className="mono" style={{ width: size, height: size, maskImage: `url(${src})`, WebkitMaskImage: `url(${src})` }} />}
    </span>
  )
}
