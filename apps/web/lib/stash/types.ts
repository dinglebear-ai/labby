export interface StashFile {
  file_id: string
  uri: string
  folder?: string
  content_type?: string
  display_name: string
  size_bytes: number
  created_at: number
  updated_at: number
  /** When the file deletes itself, in Unix seconds; absent for one that stays. */
  expires_at?: number
  /** The agent or task that saved the file; only its owner is told. */
  saved_by?: string
  /** How many older copies the owner can go back to; absent from a server without them. */
  version_count?: number
  /** The text around the first match, only in a search inside files. */
  snippet?: string
  owned: boolean
  owner_ref?: string
  /** Whether the owner's agents may see and use the file; absent from a server without the choice. */
  agent_access?: boolean
  /** The address that opens the file on this page. */
  open_url?: string
}

/** Which part of a Stash to list: what its agents made, or the rest. */
export type StashSpace = 'agents' | 'yours'

/** An address at which anyone may open a file, as its owner sees it. */
export interface StashPublicLink {
  link_id: string
  url: string
  file_id: string
  display_name: string
  created_at: number
  expires_at?: number
  has_password: boolean
  email_domains: string[]
  max_uses?: number
  uses?: number
}

export interface NewStashPublicLink {
  expires_in_seconds?: number
  password?: string
  email_domains?: string[]
}

/** Where a search looks: at file names, or at the text inside files. */
export type StashSearchIn = 'name' | 'content'

/** What a file held before its content was replaced. */
export interface StashVersion {
  /** Its number, higher for newer content. */
  version: number
  size_bytes: number
  content_type: string
  /** When this content was saved, in Unix seconds. */
  created_at: number
  saved_by?: string
}

export interface StashPage {
  files: StashFile[]
  next_cursor: string | null
}

export interface StashStats {
  owned_file_count: number
  owned_shared_file_count: number
  owned_committed_bytes: number
  owned_reserved_bytes: number
  /** What counts against the quota, a little more than the files themselves. */
  quota_used_bytes?: number
  quota_bytes?: number
}

export interface StashGrant {
  grant_id: string
  file_id: string
  grantee_principal_id: string
  created_at: number
}

export interface GrantPage {
  grants: StashGrant[]
  next_cursor: string | null
}

export interface StashFolder { folder: string; file_count: number }
export interface StashFolderPage { folders: StashFolder[]; next_cursor: string | null }

/** What an agent asks the signed-in person to approve. */
export interface StashApproval {
  question: string
  state: 'waiting' | 'approved' | 'declined'
  expires_in_seconds: number
}
