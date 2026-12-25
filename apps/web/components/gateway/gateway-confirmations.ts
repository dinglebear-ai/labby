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
      `${name} leaves the gateway, and its tools leave every loadout and route. ` +
      `It was imported from ${importedFrom}, so Labby will not import it again until you restore it from the Import queue.`
    )
  }
  return (
    `This permanently deletes ${name} from the gateway configuration. ` +
    'Connected clients lose access immediately and the configuration cannot be recovered.'
  )
}

/** Title for the remove-route confirmation, on every surface that offers it. */
export const REMOVE_PROTECTED_ROUTE_TITLE = 'Remove protected route?'

/** Confirm-button label for the remove-route confirmation. */
export const REMOVE_PROTECTED_ROUTE_CONFIRM_LABEL = 'Remove route'

/** Body copy naming the route and saying when clients lose it. */
export function removeProtectedRouteDescription(name: string, resource: string, when: 'now' | 'after-restart' | 'never-mounted'): string {
  if (when === 'never-mounted') return `This deletes the saved configuration of ${name}. ${resource} was not mounted yet, so no client uses it.`
  if (when === 'after-restart') return `This deletes the configuration of ${name}. ${resource} stops answering after the next Labby restart, and its clients lose access.`
  return `This deletes the configuration of ${name}. ${resource} stops answering immediately, and its clients lose access.`
}
