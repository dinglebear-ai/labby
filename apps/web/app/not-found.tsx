import type { Metadata } from 'next'
import Link from 'next/link'

import { AURORA_DISPLAY_1, AURORA_PAGE_SHELL, AURORA_STRONG_PANEL } from '@/components/aurora/tokens'
import { LabbyIcon } from '@/components/labby-icon'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

export const metadata: Metadata = {
  title: 'Page not found - Labby',
}

/**
 * Exported as `404.html`, which the Rust host sends to a browser at any address
 * without a page. It renders outside the console shell, so it needs no session.
 */
export default function NotFound() {
  return (
    <main className={cn(AURORA_PAGE_SHELL, 'flex min-h-screen items-center justify-center px-4 py-8 sm:px-6')}>
      <div className={cn(AURORA_STRONG_PANEL, 'w-full max-w-sm p-6 sm:p-7')}>
        <LabbyIcon size={34} />
        <h1 className={cn(AURORA_DISPLAY_1, 'mt-5 text-aurora-text-primary')}>Page not found</h1>
        <p className="mt-2 text-sm leading-[1.5] text-aurora-text-muted">
          Labby has no page at this address. It may have been removed, or the address may be mistyped.
        </p>
        <Button asChild className="mt-6 w-full" size="lg">
          <Link href="/">Go to Home</Link>
        </Button>
      </div>
    </main>
  )
}
