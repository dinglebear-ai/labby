// Gateway data model types

export type TransportType = 'http' | 'stdio'

export interface GatewayConfig {
  url?: string
  command?: string
  args?: string[]
  env?: Record<string, string>
  bearer_token_env?: string | null
  oauth_enabled?: boolean
  proxy_resources?: boolean
  proxy_prompts?: boolean
  proxy_skills?: boolean
  proxy_apps?: boolean
  /** Lets people who are not administrators use a server that runs with the installation's own access. */
  share_with_members?: boolean
  /** Kept for administrators, since it runs with the installation's own access and is not shared. */
  admin_only?: boolean
  // All four are the same tri-state: absent/null = no filter (expose all),
  // [] = an allowlist matching nothing (expose none), values = allowlist.
  // `expose_tools` lacked `| null`, so `buildGatewayPatch` could not express
  // "clear the tool filter" through the typed path and `setExposurePolicy`
  // had to hand-roll that patch.
  expose_tools?: string[] | null
  expose_resources?: string[] | null
  expose_prompts?: string[] | null
  expose_skills?: string[] | null
}

/** Read-side config returned by the API. Extends the write form with server-assigned, read-only fields. */
export interface GatewayConfigView extends GatewayConfig {
  /** Set when this server was imported from an external MCP config file; absent for manually added servers. */
  imported_from?: GatewayImportSource
}

/** Extended config for create/update payloads only. `bearer_token_value` is write-only and never returned by the API. */
export interface GatewayWriteConfig extends GatewayConfig {
  bearer_token_value?: string
  /** OAuth spec — write-only, never returned by the API. Set when auth mode is 'oauth'. */
  oauth?: { registration_strategy: string; scopes?: string[] } | null
}

export type CapabilityKind = 'tools' | 'resources' | 'prompts' | 'skills'
export interface CapabilityObservationValue {
  state: 'unknown' | 'known' | 'stale' | 'failed'
  discovered: number | null
  exposed: number | null
  error?: string | null
}
export type CapabilityObservation = { scope: 'global' | 'credential' } & Record<CapabilityKind, CapabilityObservationValue>

export interface GatewayStatus {
  capability_observation?: CapabilityObservation
  healthy: boolean
  connected: boolean
  /** Connected, but the runtime capability snapshot is still being populated. */
  catalog_warming?: boolean
  last_error?: string
  discovered_tool_count: number
  exposed_tool_count: number
  discovered_resource_count: number
  exposed_resource_count: number
  discovered_prompt_count: number
  exposed_prompt_count: number
  /** Skills counts are optional for compatibility with pre-Skills gateway payloads. */
  discovered_skill_count?: number
  exposed_skill_count?: number
  supports_skills?: boolean
  /** Negotiated upstream MCP identity/version for the current live connection. */
  server_name?: string
  server_version?: string
  protocol_version?: string
  likely_stale_count?: number
  pid?: number
  pgid?: number
  age_seconds?: number
  origin?: string
  owner?: {
    surface: string
    subject?: string
    request_id?: string
    session_id?: string
    client_name?: string
    raw?: string
  }
  runtime_state_path?: string
  reconciled_at?: string
}

export interface SurfaceState {
  enabled: boolean
  connected: boolean
}

export interface SurfaceStates {
  cli: SurfaceState
  api: SurfaceState
  mcp: SurfaceState
  webui: SurfaceState
}

export interface DiscoveredTool {
  name: string
  description?: string
  exposed: boolean
  matched_by: string | null
}

export interface DiscoveredResource {
  name: string
  uri: string
  description?: string
  exposed?: boolean
}

export interface DiscoveredPrompt {
  name: string
  description?: string
  exposed?: boolean
  arguments?: Array<{
    name: string
    description?: string
    required?: boolean
  }>
}

export interface GatewayDiscovery {
  tools: DiscoveredTool[]
  resources: DiscoveredResource[]
  prompts: DiscoveredPrompt[]
}

export interface GatewayWarning {
  occurrence_id?: string
  code: string
  message: string
  timestamp: string
}

export interface Gateway {
  id: string
  name: string
  /** Operator-facing label. Presentation only — address the server by `name`. */
  display_name?: string
  transport: TransportType
  source?: string
  configured?: boolean
  enabled?: boolean
  surfaces?: SurfaceStates
  config: GatewayConfigView
  status: GatewayStatus
  discovery: GatewayDiscovery
  warnings: GatewayWarning[]
  /** ISO timestamp from the backend. Absent for synthesized/adapter-only views where the backend does not provide it. */
  created_at?: string
  /** ISO timestamp from the backend. Absent for synthesized/adapter-only views where the backend does not provide it. */
  updated_at?: string
}

/** Provenance record for a gateway imported from an external MCP config file. */
export interface GatewayImportSource {
  client: string
  path: string
  server_name?: string
  transport_fingerprint?: string
  imported_at: string
}

export type DiscoveredMcpServerTransport = 'http' | 'stdio'

export interface DiscoveredMcpServer {
  name: string
  source_client: string
  source_path: string
  transport: DiscoveredMcpServerTransport
  command_preview?: string
  url_preview?: string
  env_key_count: number
  already_configured: boolean
  transport_fingerprint?: string
  tombstoned: boolean
}

export interface GatewayImportTombstone {
  name: string
  source_client: string
  source_path: string
  server_name?: string
  transport_fingerprint?: string
  removed_at: string
}

export interface GatewayImportSkip {
  name: string
  reason: 'already_configured' | 'conflict' | 'tombstoned'
}

export interface GatewayImportError {
  name: string
  message: string
}

export interface GatewayImportResult {
  imported: Array<{
    config: {
      name: string
      enabled: boolean
    }
  }>
  skipped: GatewayImportSkip[]
  errors: GatewayImportError[]
}

/** Applied atomically with the upstream configuration, including private OAuth state. */
export type GatewayProtectedRouteChange =
  | { operation: 'upsert'; name?: string; route: ProtectedMcpRouteInput }
  | { operation: 'remove'; name: string }

export type GatewayRegistrationAdapter =
  | { kind: 'cli'; manifest_path: string }
  | { kind: 'openapi'; spec_path: string; base_url: string; allowed_operations: string[]; allow_write?: boolean }

export interface CreateGatewayInput {
  /** Add-only convenience input; the backend resolves a standard MCP upstream. */
  adapter?: GatewayRegistrationAdapter
  name: string
  /** Optional free-form label; `name` stays the stable identifier. */
  display_name?: string | null
  transport: TransportType
  config: GatewayWriteConfig
  protected_route?: GatewayProtectedRouteChange
}

export interface UpdateGatewayInput {
  name?: string
  /** `null` or blank clears the label; absent leaves it unchanged. */
  display_name?: string | null
  transport?: TransportType
  config?: Omit<Partial<GatewayWriteConfig>, 'url'> & { url?: string | null }
  protected_route?: GatewayProtectedRouteChange
}

export interface TestGatewayResult {
  capability_observation?: CapabilityObservation
  success: boolean
  severity?: 'success' | 'warning' | 'failure'
  message: string
  latency_ms?: number
  discovered_tools?: number
  discovered_resources?: number
  discovered_prompts?: number
  error?: string
  detail?: string
}

export interface ReloadGatewayResult {
  success: boolean
  pending?: boolean
  message: string
  previous_tool_count: number
  new_tool_count: number
}

export interface GatewayCleanupResult {
  upstream: string
  aggressive: boolean
  dry_run: boolean
  gateway_matched: number
  local_matched: number
  aggressive_matched: number
  gateway_killed: number
  local_killed: number
  aggressive_killed: number
  gateway_matches: Array<{ pattern: string; pids: number[] }>
  local_matches: Array<{ pattern: string; pids: number[] }>
  aggressive_matches: Array<{ pattern: string; pids: number[] }>
}

export interface SupportedServiceField {
  name: string
  description: string
  example: string
  secret: boolean
}

export interface SupportedService {
  key: string
  display_name: string
  category: string
  description: string
  required_env: SupportedServiceField[]
  optional_env: SupportedServiceField[]
  default_port?: number | null
}

export type CodeModeSearchSource = 'personal_labby'

export type CodeModeSearchKind = 'tool' | 'skill' | 'command' | 'prompt' | 'subagent' | 'snippet'

export interface CodeModeSearchConfig {
  sources: CodeModeSearchSource[]
  kinds: CodeModeSearchKind[]
}

export interface CodeModeConfig {
  enabled: boolean
  timeout_ms: number
  max_tool_calls: number
  max_response_bytes: number
  max_response_tokens: number
  search: CodeModeSearchConfig
}

export interface CodeModeConfigInput {
  enabled?: boolean
  timeout_ms?: number
  max_tool_calls?: number
  max_response_bytes?: number
  max_response_tokens?: number
  search_sources?: CodeModeSearchSource[]
  search_kinds?: CodeModeSearchKind[]
}

export type LoadoutServer = { id: string } & (
  | { connect: 'oauth' | 'bearer' }
  | { connect: 'plugin'; source: string; plugin: string }
)

export interface LoadoutApp {
  icon: string
  theme: string
  skills: string[]
  agents: string[]
  servers: LoadoutServer[]
  pages: {
    tools: string[]
    a2ui: [{
      version: '1.0'
      createSurface: {
        surfaceId: string
        catalogId: 'urn:labby:desktop:v1'
        components: ({ id: string; component: 'Text'; text: string }
          | { id: string; component: 'Stack' | 'Row'; children: string[] })[]
      }
    }]
  }[]
}

export interface LoadoutPreview {
  file: { name: string; app: LoadoutApp }
  local: string[]
  linked: Record<string, string>
  missing: string[]
}

export interface GatewayLoadout {
  app?: LoadoutApp
  name: string
  description?: string | null
  upstreams: string[]
  services: string[]
  expose_code_mode: boolean
  expose_tools: boolean
  expose_resources: boolean
  expose_prompts: boolean
  expose_skills: boolean
  restart_required?: boolean
  pending_operation?: 'add' | 'update' | 'remove' | null
  runtime_present?: boolean
  desired_present?: boolean
}

export type GatewayLoadoutInput = Omit<GatewayLoadout, 'restart_required' | 'pending_operation' | 'runtime_present' | 'desired_present'>

export interface GatewayLoadoutStageResult {
  loadout: GatewayLoadout
  restart_required: boolean
  pending_operation: 'add' | 'update' | 'remove' | null
  restart_note: string
}

export interface GatewayLoadoutPatch {
  name?: string
  description?: string | null
  upstreams?: string[]
  services?: string[]
  expose_code_mode?: boolean
  expose_tools?: boolean
  expose_resources?: boolean
  expose_prompts?: boolean
  expose_skills?: boolean
}

export interface ProtectedGatewaySubsetTarget {
  kind: 'gateway_subset'
  loadout?: string
  upstreams?: string[]
  services?: string[]
  expose_code_mode?: boolean
}

export interface ProtectedMcpRoute {
  name: string
  enabled: boolean
  public_host: string
  public_path: string
  upstream?: string | null
  backend_url?: string
  backend_mcp_path?: string
  scopes: string[]
  health_path?: string | null
  target?: ProtectedGatewaySubsetTarget | null
  /** IDs pinned by an enabled subset in either the desired or running configuration. */
  protected_upstream_ids?: string[]
  /** Desired config differs from the gateway-subset routes mounted by this process. */
  restart_required?: boolean
  pending_operation?: 'add' | 'update' | 'remove' | null
  runtime_present?: boolean
  desired_present?: boolean
}

export type ProtectedMcpRouteInput = Omit<ProtectedMcpRoute, 'protected_upstream_ids' | 'restart_required' | 'pending_operation' | 'runtime_present' | 'desired_present'>

export interface ProtectedMcpRouteStageResult {
  route: ProtectedMcpRoute
  restart_required: boolean
  pending_operation: 'add' | 'update' | 'remove' | null
  restart_note: string
}

export interface ProtectedMcpRouteTestResult {
  ok: boolean
  route: ProtectedMcpRoute
  resource: string
  metadata_url: string
}

// Exposure policy types
export interface ExposurePolicy {
  mode: 'expose_all' | 'allowlist'
  patterns: string[]
}

export interface ExposurePolicyPreview {
  matched_tools: Array<{
    name: string
    matched_by: string
  }>
  unmatched_patterns: string[]
  filtered_tools: string[]
  exposed_count: number
  filtered_count: number
}

/** Serialized `GatewayClientView` from `gateway.clients.list`; connected_at is the first observation. */
export interface ConnectedClient {
  /** Redacted actor tag — the same value usage rows carry as `inbound_actor`. */
  subject: string | null
  authorized_client_id: string | null
  client_name: string | null
  client_version: string | null
  transport: string
  connected_at: string
  last_seen_at?: string | null
  observation_count?: number
  /** Client IP as text, or `local`; descriptive only. Absent on older gateways. */
  network_origin?: string | null
  /** Self-declared HTTP User-Agent. */
  user_agent?: string | null
}
