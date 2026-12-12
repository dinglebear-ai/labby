import React from 'react'

import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

export const pushed: string[] = []
export const testRouter = { push: (href: string) => { pushed.push(href) }, replace: () => {}, back: () => {}, forward: () => {}, refresh: () => {}, prefetch: () => {} }

/** Router + pathname providers the shell components read. */
export function ShellRoute({ pathname, children }: { pathname: string; children: React.ReactNode }) {
  return (
    <AppRouterContext.Provider value={testRouter as never}>
      <PathnameContext.Provider value={pathname}>{children}</PathnameContext.Provider>
    </AppRouterContext.Provider>
  )
}
