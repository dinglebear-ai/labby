/** The workspace picked in the switcher. No ids means Personal. */
export type WorkspaceChoice = { teamId?: string; projectId?: string; name: string }

const STORAGE_KEY = 'labby:workspace-choice:v1'
type StoredChoice = WorkspaceChoice & { owner: string }

/** Covers a tab whose browser refuses storage: the choice then lasts until the reload. */
let remembered: StoredChoice | undefined

/**
 * Keep the choice for this tab only: other tabs and other signed-in people
 * never see it. It is a preference, not access. `owner` names the signed-in
 * identity it belongs to, and the caller must check it against the workspaces
 * the server offers before using it.
 */
export function rememberWorkspaceChoice(owner: string, choice: WorkspaceChoice) {
  remembered = { ...choice, owner }
  try {
    window.sessionStorage.setItem(STORAGE_KEY, JSON.stringify(remembered))
  } catch {
    // Kept in memory. An older choice must not come back after the reload.
    removeStored()
  }
}

/** The choice this identity made in this tab. A choice made by any other identity is erased, not returned. */
export function recallWorkspaceChoice(owner: string): WorkspaceChoice | undefined {
  const choice = remembered ?? readStored()
  if (choice && choice.owner === owner) return choice
  forgetWorkspaceChoice()
  return undefined
}

export function forgetWorkspaceChoice() {
  remembered = undefined
  removeStored()
}

function removeStored() {
  try { window.sessionStorage.removeItem(STORAGE_KEY) } catch { /* Nothing was stored. */ }
}

/** Start over as a reloaded page does: only what the tab stored is left. */
export function __reloadWorkspaceChoiceForTests() {
  remembered = undefined
}

function readStored(): StoredChoice | undefined {
  try {
    const value: unknown = JSON.parse(window.sessionStorage.getItem(STORAGE_KEY) ?? 'null')
    if (!value || typeof value !== 'object') return undefined
    const { owner, name, teamId, projectId } = value as Record<string, unknown>
    if (typeof owner !== 'string' || typeof name !== 'string' || !isOptionalId(teamId) || !isOptionalId(projectId)) return undefined
    return { owner, name, teamId, projectId }
  } catch { return undefined }
}

function isOptionalId(value: unknown): value is string | undefined {
  return value === undefined || (typeof value === 'string' && value.trim() !== '')
}
