/**
 * Shared confirmation copy for destructive gateway actions.
 *
 * `gateway.remove` is `destructive: true` in the shared action catalog, and the
 * remove dialog is reachable from two places — the server row menu and the
 * server detail page. Both rendered the same sentence, hand-duplicated, which
 * is exactly the shape that drifts into two subtly different warnings for one
 * irreversible action.
 */

/** Title for the remove-server confirmation, on every surface that offers it. */
export const REMOVE_GATEWAY_TITLE = 'Remove server?'

/** Confirm-button label for the remove-server confirmation. */
export const REMOVE_GATEWAY_CONFIRM_LABEL = 'Remove server'

/**
 * Body copy naming the server being deleted.
 *
 * Callers pass the resolved name; there is deliberately no "this server"
 * fallback, because every entry point opens the dialog from a row or page that
 * already knows which server it is, and quietly dropping the name would weaken
 * the one thing the dialog exists to state.
 */
export function removeGatewayDescription(name: string, importedFrom?: string): string {
  // Removing an imported server records an import tombstone (its source, not
  // its config), so the Import queue can bring it back from that source.
  if (importedFrom) {
    return (
      `${name} leaves Labby, and its tools leave every Loadout and route. ` +
      `It was imported from ${importedFrom}, so Labby will not import it again until you restore it from the Import queue.`
    )
  }
  return (
    `This deletes ${name} for good. ` +
    "Connected apps lose it right away, and you can't get the settings back."
  )
}

/** Title for the remove-route confirmation, on every surface that offers it. */
export const REMOVE_PROTECTED_ROUTE_TITLE = 'Remove protected address?'

/** Confirm-button label for the remove-route confirmation. */
export const REMOVE_PROTECTED_ROUTE_CONFIRM_LABEL = 'Remove address'

/** When removing a protected route reaches its clients. */
export type ProtectedRouteRemovalEffect =
  | 'now'
  | 'disabled'
  | 'after-restart'
  /** The route itself has a saved change, so only the backend knows whether a restart is still needed afterwards. */
  | 'pending-change'
  | 'never-mounted'
  /** Never mounted, and dropping it can release the other saved changes from waiting. */
  | 'never-mounted-with-others'

/** Body copy naming the route and saying when clients lose it. */
export function removeProtectedRouteDescription(name: string, resource: string, effect: ProtectedRouteRemovalEffect): string {
  switch (effect) {
    case 'never-mounted':
      return `This deletes the saved settings of ${name}. ${resource} was not in use yet, so no app needs it.`
    case 'never-mounted-with-others':
      return `This deletes the saved settings of ${name}, which was not in use yet. If no other saved change needs a restart, the other changes work right away.`
    case 'pending-change':
      return `This deletes the settings of ${name} (${resource}), which has a change saved for restart. Its apps lose it right away, or after the next restart if the saved changes still need one.`
    case 'after-restart':
      return `This deletes the settings of ${name}. ${resource} stops working after the next Labby restart, and its apps lose it.`
    case 'disabled':
      return `This deletes the settings of ${name} (${resource}). The address is off, so no app loses anything.`
    case 'now':
      return `This deletes the settings of ${name}. ${resource} stops working right away, and its apps lose it.`
  }
}
