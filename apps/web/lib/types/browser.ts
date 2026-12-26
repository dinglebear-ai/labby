export interface BrowserIdentity {
  id: string
  display_name: string
  extension_id: string
  paired_at: number
  last_seen_at: number | null
  revoked_at: number | null
  connected: boolean
}

export interface BrowserPairing {
  id: string
  display_name: string
  extension_id: string
  status: 'pending' | 'approved' | 'rejected' | 'expired'
  expires_at: number
  browser_id: string | null
}

export interface BrowserToolDescriptor {
  name: string
  title?: string
  description: string
  input_schema: unknown
  annotations: unknown
  /** Origin of the document that registered the tool. Absent when the browser did not report it. */
  origin?: string
}

export interface BrowserSession {
  id: string
  browser_id: string
  tab_id: number
  document_id: string
  origin: string
  sanitized_path: string
  page_title: string
  catalog_revision: number
  catalog_fingerprint: string
  catalog_digest: string
  tools: BrowserToolDescriptor[]
  enabled: boolean
  status: 'active' | 'replaced' | 'closed'
  last_seen_at: number
}

export interface BrowserStatusResponse {
  available: boolean
  database: string
  connected_browser_ids: string[]
}

export interface BrowserListResponse { browsers: BrowserIdentity[] }
export interface BrowserPairingListResponse { pairings: BrowserPairing[] }
export interface BrowserSessionSummary extends Omit<BrowserSession, 'tools' | 'catalog_digest'> { tool_count: number }
export interface BrowserSessionListResponse { sessions: BrowserSessionSummary[]; next_cursor?: string | null }
