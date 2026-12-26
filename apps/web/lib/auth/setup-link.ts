/**
 * Take the local setup capability out of the address bar and return it, or
 * `null` when the address holds none.
 */
export function takeSetupHandoff(): string | null {
  const address = new URL(window.location.href)
  const handoff = new URLSearchParams(address.hash.slice(1)).get('setup_handoff')
  if (!handoff) return null
  address.hash = ''
  // Next.js keeps its own copy of the address and writes it back on a later
  // refresh. It updates that copy, and keeps its history state, only when the
  // state passed here is not its own.
  window.history.replaceState(null, '', address.href)
  return handoff
}
