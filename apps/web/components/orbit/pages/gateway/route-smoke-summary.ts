/** Disabled routes are intentionally unavailable. Only explicitly disabled rows are skipped. */
export function smokeRoutePlan<T extends { enabled?: boolean }>(routes: T[]) {
  const checked = routes.filter(route => route.enabled !== false)
  return { checked, skipped: routes.length - checked.length }
}

/** Report the observations from the existing smoke action without counting disabled routes as failures. */
export function smokeRouteSummary(checked: number, failed: number, skipped: number): { tone: 'success' | 'error' | 'info', message: string } {
  const suffix = skipped ? `; ${skipped} disabled route${skipped === 1 ? '' : 's'} skipped` : ''
  if (!checked) return { tone: 'info', message: `No enabled routes to check${suffix}` }
  if (failed) return { tone: 'error', message: `${failed} of ${checked} routes failed the proxy smoke check${suffix}` }
  return { tone: 'success', message: `${checked} route${checked === 1 ? '' : 's'} passed the proxy smoke check${suffix}` }
}
