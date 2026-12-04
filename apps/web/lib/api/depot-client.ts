import { DISCOVERY_KINDS } from '../depot/provider-model.ts'
import { z } from 'zod'

import { getBrowserSessionEpoch, getBrowserSessionState, getSessionCsrfToken } from '../auth/session-store'
import { assertGatewayAuthorityCurrent, gatewayRequestInit } from './gateway-request'
import { refreshBrowserSession } from './service-action-client'
import { mockDepotLibraryArtifactIds, mockDepotProviderOptions, mockGetArtifact, mockListArtifacts } from './depot-mock-data'

const USE_MOCK_DATA = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

const COMPATIBILITY_SCHEMA = 'labby.depot-compatibility/v1'
const FEDERATED_SCHEMA = 'labby.depot-compatibility/v2'
const bounded = (max: number) => z.string().max(max)
const optionalCatalogText = z.string().nullish().transform(value => value ?? undefined).optional()
const rawId = bounded(2048).refine(value => new TextEncoder().encode(value).length <= 2048, 'artifact ID exceeds 2048 UTF-8 bytes')
const cursorSchema = z.string().length(43).regex(/^[A-Za-z0-9_-]+$/)
const descriptorTags = z.array(z.string().refine(value => {
  const bytes = new TextEncoder().encode(value).length
  return bytes >= 1 && bytes <= 64 && !value.includes('\0')
}, 'tag must contain 1–64 UTF-8 bytes without NUL')).max(64)
  .refine(tags => new Set(tags).size === tags.length, 'tags must be unique')

const contractSchema = z.object({
  schemaVersion: z.literal(COMPATIBILITY_SCHEMA),
  contractVersion: z.literal(1).optional(),
}).passthrough()

// Schema numbers may be fractional; Zod 4 safe() accepts integers only.
const schemaNumber = z.number().min(Number.MIN_SAFE_INTEGER).max(Number.MAX_SAFE_INTEGER)
const schemaScalar = z.union([z.string().max(4096), schemaNumber])
const schemaBaseType = z.enum(['string', 'boolean', 'integer', 'number', 'object', 'array'])
const nullableSchemaType = z.union([
  z.tuple([schemaBaseType, z.literal('null')]),
  z.tuple([z.literal('null'), schemaBaseType]),
])
const schemaType = z.union([schemaBaseType, nullableSchemaType])
const schemaItem = z.object({
  type: schemaType,
  description: bounded(4096).optional(),
  enum: z.array(schemaScalar).max(100).optional(),
  minimum: schemaNumber.optional(), maximum: schemaNumber.optional(),
  minLength: z.number().int().min(0).max(16_384).optional(), maxLength: z.number().int().min(0).max(16_384).optional(),
  pattern: bounded(512).optional(),
  minProperties: z.number().int().min(0).max(256).optional(), maxProperties: z.number().int().min(0).max(256).optional(),
}).strict()
const unconstrainedSchemaItem = z.object({}).strict()
const operationPropertySchema = schemaItem.extend({
  description: bounded(4096).optional(),
  default: z.union([schemaScalar, z.boolean(), z.null(), z.array(schemaScalar).max(100), z.record(z.string(), schemaScalar)]).optional(),
  minItems: z.number().int().min(0).max(1000).optional(), maxItems: z.number().int().min(0).max(1000).optional(),
  uniqueItems: z.boolean().optional(), items: z.union([schemaItem, unconstrainedSchemaItem]).optional(),
}).strict().superRefine((property, context) => {
  if (property.minimum !== undefined && property.maximum !== undefined && property.minimum > property.maximum) context.addIssue({ code: 'custom', message: 'minimum exceeds maximum' })
  if (property.minLength !== undefined && property.maxLength !== undefined && property.minLength > property.maxLength) context.addIssue({ code: 'custom', message: 'minLength exceeds maxLength' })
  if (property.minItems !== undefined && property.maxItems !== undefined && property.minItems > property.maxItems) context.addIssue({ code: 'custom', message: 'minItems exceeds maxItems' })
  if (property.minProperties !== undefined && property.maxProperties !== undefined && property.minProperties > property.maxProperties) context.addIssue({ code: 'custom', message: 'minProperties exceeds maxProperties' })
  if (property.pattern !== undefined) try { new RegExp(property.pattern) } catch { context.addIssue({ code: 'custom', message: 'pattern is not a valid regular expression' }) }
  const type = Array.isArray(property.type) ? property.type.find(value => value !== 'null') : property.type
  const hasNumeric = property.minimum !== undefined || property.maximum !== undefined
  const hasString = property.minLength !== undefined || property.maxLength !== undefined || property.pattern !== undefined
  const hasArray = property.minItems !== undefined || property.maxItems !== undefined || property.uniqueItems !== undefined || property.items !== undefined
  const hasObject = property.minProperties !== undefined || property.maxProperties !== undefined
  if (hasNumeric && type !== 'integer' && type !== 'number') context.addIssue({ code: 'custom', message: 'numeric constraints require a numeric type' })
  if (hasString && type !== 'string') context.addIssue({ code: 'custom', message: 'string constraints require a string type' })
  if (hasArray && type !== 'array') context.addIssue({ code: 'custom', message: 'array constraints require an array type' })
  if (hasObject && type !== 'object') context.addIssue({ code: 'custom', message: 'object constraints require an object type' })
})
const operationPropertiesSchema = z.record(bounded(128), operationPropertySchema).superRefine((properties, context) => {
  if (Object.keys(properties).length > 128) context.addIssue({ code: 'custom', message: 'schema contains more than 128 properties' })
})
const operationSchema = z.object({
  name: bounded(256),
  title: bounded(512),
  description: bounded(4096),
  inputSchema: z.object({
    type: z.literal('object'),
    properties: operationPropertiesSchema.optional(),
    required: z.array(bounded(128)).max(128).optional(),
    additionalProperties: z.boolean().optional(),
  }).strict().superRefine((schema, context) => {
    const names = new Set(Object.keys(schema.properties ?? {}))
    for (const required of schema.required ?? []) if (!names.has(required)) context.addIssue({ code: 'custom', path: ['required'], message: `required property ${required} is not declared` })
    if (schema.additionalProperties === true) context.addIssue({ code: 'custom', path: ['additionalProperties'], message: 'additional properties are not supported' })
  }),
  annotations: z.object({ readOnlyHint: z.boolean().optional(), destructiveHint: z.boolean().optional(), idempotentHint: z.boolean().optional(), openWorldHint: z.boolean().optional() }).passthrough().optional(),
  outputSchema: z.record(z.string(), z.unknown()).refine(schema => new TextEncoder().encode(JSON.stringify(schema)).length <= 65_536, 'output schema exceeds 65536 bytes').optional(),
  group: z.enum(['catalog', 'access', 'operations']).optional(),
  requiredScope: z.enum(['none', 'read', 'write', 'operator', 'local']).optional(),
  transports: z.array(z.enum(['api', 'cli', 'mcp', 'ui'])).max(8).optional(),
  transportAvailable: z.boolean().optional(),
  authorized: z.boolean().optional(),
  // Depot control-plane contract (docs/contracts/depot-control-plane.md):
  // every public operation may declare the contract version it was published
  // under and the sha256 of its canonical `inputSchema`. The browser only
  // validates their shape; labby-apis performs the fingerprint cross-check.
  contractVersion: z.number().int().min(1).optional(),
  schemaFingerprint: z.string().regex(/^[0-9a-f]{64}$/, 'schemaFingerprint must be 64 lowercase hex characters').optional(),
}).strict()
const operationsSchema = z.object({ operations: z.array(operationSchema).max(1000) }).passthrough()
const genericResultSchema = contractSchema.extend({ result: z.unknown() })

export type DepotOperation = z.infer<typeof operationSchema>

const depotStatusSchema = z.object({
  configured: z.boolean(), enabled: z.boolean(), mutationAuthority: z.boolean().optional(),
  authority: z.enum(['unknown', 'read', 'write']).optional(),
  maxResponseBytes: z.number().int().nonnegative(),
})

const depotSessionSchema = z.object({
  contractVersion: z.literal(1),
  authenticated: z.boolean(),
  backend: z.object({
    deploymentId: bounded(128).min(1),
    backendId: bounded(128).min(1),
    kind: bounded(64).min(1),
    mode: bounded(64).min(1),
    accountId: bounded(128).nullable(),
    tenantId: bounded(128).nullable(),
    teamId: bounded(128).nullable(),
  }).strict(),
  principal: z.unknown().nullable(),
  authority: z.object({
    generation: z.string().regex(/^[0-9a-f]{64}$/),
    audience: bounded(2048).nullable(),
    actor: z.unknown().nullable(),
    delegated: z.boolean(),
  }).strict(),
  mutationPolicy: z.enum(['read_only', 'delegated', 'service']),
}).passthrough()

export type DepotSession = z.infer<typeof depotSessionSchema>

export type DepotArtifact = {
  providerId?: string
  id?: string
  kind?: string
  namespace?: string
  name?: string
  title?: string
  description?: string
  currentRevisionId?: string
  contentDigest?: string
  revisionCount?: number
  sourceOrigin?: string | null
  publisherVerified?: boolean
  metrics?: { stars?: number; installs?: number; forks?: number }
  readme?: { state: 'available'; kind: 'readme' | 'skill'; path: 'README.md' | 'SKILL.md'; revisionId: string; content: string } | { state: 'unavailable'; reason: 'absent' | 'not_distributable' | 'too_large' | 'storage_unavailable' | 'invalid_text' }
  provenance?: { originalFormat?: string | null; originalVersion?: string | null }
  upstreamBehind?: number
  updatedLabel?: string
  descriptor?: {
    id?: string
    kind?: string
    namespace?: string
    name?: string
    title?: string
    description?: string
    tags?: string[]
  }
  currentRevision?: {
    id?: string
    contentDigest?: string
    createdAt?: string
    fileCount?: number
    components?: Array<{ id?: string; kind?: string; path?: string; mediaType?: string; size?: number }>
  }
  publication?: { state?: string; visibility?: string; distribution?: string }
  license?: { declared?: string | null; redistribution?: string; reviewState?: string; takedownState?: string }
  lineage?: { following?: boolean; upstreamArtifactId?: string; forkedFromArtifactId?: string | null }
}

const controlReadmeSchema = z.discriminatedUnion('state', [
  z.object({ state: z.literal('available'), kind: z.enum(['readme', 'skill']), path: z.enum(['README.md', 'SKILL.md']), revisionId: bounded(512).min(1), content: z.string().max(65_536) }).passthrough(),
  z.object({ state: z.literal('unavailable'), reason: z.enum(['absent', 'not_distributable', 'too_large', 'storage_unavailable', 'invalid_text']) }).passthrough(),
])

const artifactSchema: z.ZodType<DepotArtifact, unknown> = z.object({
  providerId: bounded(64).min(1).refine(value => value !== 'all').optional(),
  id: z.string().optional(), kind: z.string().optional(), namespace: z.string().optional(),
  name: z.string().optional(), title: optionalCatalogText, description: optionalCatalogText,
  currentRevisionId: z.string().optional(), contentDigest: z.string().optional(),
  revisionCount: z.number().int().nonnegative().optional(),
  sourceOrigin: optionalCatalogText, publisherVerified: z.boolean().optional(),
  metrics: z.object({ stars: z.number().safe().int().nonnegative().optional(), installs: z.number().safe().int().nonnegative().optional(), forks: z.number().safe().int().nonnegative().optional() }).passthrough().optional(),
  readme: controlReadmeSchema.optional(),
  provenance: z.object({ originalFormat: optionalCatalogText, originalVersion: optionalCatalogText }).passthrough().optional(),
  upstreamBehind: z.number().int().nonnegative().optional(), updatedLabel: optionalCatalogText,
  descriptor: z.object({ id: z.string().optional(), kind: z.string().optional(), namespace: z.string().optional(), name: z.string().optional(), title: optionalCatalogText, description: optionalCatalogText, tags: descriptorTags.optional() }).passthrough().optional(),
  currentRevision: z.object({ id: z.string().optional(), contentDigest: z.string().optional(), createdAt: optionalCatalogText, fileCount: z.number().int().nonnegative().optional(), components: z.array(z.object({ id: z.string().optional(), kind: z.string().optional(), path: z.string().optional(), mediaType: optionalCatalogText, size: z.number().nonnegative().optional() }).passthrough()).optional() }).passthrough().optional(),
  publication: z.object({ state: z.string().optional(), visibility: z.string().optional(), distribution: z.string().optional() }).passthrough().optional(),
  license: z.object({ declared: optionalCatalogText, redistribution: z.string().optional(), reviewState: z.string().optional(), takedownState: z.string().optional() }).passthrough().optional(),
  lineage: z.object({ following: z.boolean().optional(), upstreamArtifactId: optionalCatalogText, forkedFromArtifactId: optionalCatalogText.nullable() }).passthrough().optional(),
}).passthrough().refine((artifact) => Boolean(artifact.id?.trim() || artifact.descriptor?.id?.trim()), { message: 'artifact identity is missing' })

const listSchema = contractSchema.extend({ result: z.object({ artifacts: z.array(artifactSchema), nextCursor: z.string().optional(), total: z.number().int().nonnegative().optional() }).passthrough() })
const detailSchema = contractSchema.extend({ result: z.object({ artifact: artifactSchema }).passthrough() })

export type DepotStatus = z.infer<typeof depotStatusSchema>

async function parse(response: Response): Promise<unknown> {
  const requestId = response.headers.get('x-request-id') ?? undefined
  let body: unknown
  try { body = await response.json() } catch { throw new DepotClientError(response.status, 'invalid_response', response.ok ? `Labby catalog returned invalid JSON (${response.status})` : `Labby catalog request failed (${response.status}). Check the Depot connection and retry.`, undefined, requestId) }
  if (!response.ok) {
    const error = body && typeof body === 'object' ? body as Record<string, unknown> : {}
    const summary = typeof error.error === 'string' ? error.error : typeof error.message === 'string' ? error.message : `Labby catalog request failed (${response.status})`
    const kind = typeof error.error === 'string' && /^[a-z][a-z0-9_]{0,127}$/.test(error.error) ? error.error : 'request_failed'
    throw new DepotClientError(response.status, kind, safeDepotError(summary, response.status), undefined, requestId)
  }
  return body
}

function safeDepotError(value: string, status: number): string {
  return /^[a-z][a-z0-9_]{0,127}$/.test(value) ? `Labby catalog request failed (${status}, ${value})` : `Labby catalog request failed (${status})`
}

function validate<T>(schema: z.ZodType<T, unknown>, value: unknown, label: string): T {
  const result = schema.safeParse(value)
  if (result.success) return result.data
  const issue = result.error.issues[0]
  const path = issue?.path.length ? ` at ${issue.path.join('.')}` : ''
  throw new Error(`Labby catalog returned an incompatible ${label}${path}: ${issue?.message ?? 'invalid response'}`)
}

export async function depotStatus(signal?: AbortSignal): Promise<DepotStatus> {
  const response = await fetch('/v1/depot/status', { credentials: 'same-origin', signal })
  return validate(z.object({ depot: depotStatusSchema }).passthrough(), await parse(response), 'status response').depot
}

export async function depotSession(signal?: AbortSignal): Promise<DepotSession> {
  const response = await fetch('/v1/depot/session', { credentials: 'same-origin', cache: 'no-store', signal })
  return validate(depotSessionSchema, await parse(response), 'control session response')
}

const publishCapabilitySchema = z.object({
  available: z.boolean(), reason: bounded(4096).optional(), projectId: bounded(256).optional(),
})
const publishReceiptSchema = z.object({ jobId: bounded(512).min(1), status: bounded(128).min(1) })
export type DepotPublishCapability = z.infer<typeof publishCapabilitySchema>
export type DepotPublishReceipt = z.infer<typeof publishReceiptSchema>

export async function depotPublishCapability(signal?: AbortSignal): Promise<DepotPublishCapability> {
  return requestV2('/v1/depot/publish', { signal }, publishCapabilitySchema, 'publishing capability')
}

export async function consumeOwnerLinkApproval(): Promise<{ linked: true; projectId: string }> {
  const csrf = getSessionCsrfToken()
  if (!csrf) throw new Error('Sign in again before confirming the owner link.')
  // Identity and target come exclusively from the verified session and operator approval.
  // Never retry this one-use mutation automatically after an uncertain response.
  return requestV2('/v1/access/owner-link/consume', {
    method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': csrf },
    body: JSON.stringify({}),
  }, z.object({ linked: z.literal(true), projectId: bounded(256).min(1) }).strict(), 'owner link receipt')
}

export async function publishDepotSkill(name: string, source: string): Promise<DepotPublishReceipt> {
  const csrf = getSessionCsrfToken()
  if (!csrf) throw new Error('Sign in again before publishing.')
  // A successful mutation whose response is lost must never be replayed automatically.
  return requestV2('/v1/depot/publish', {
    method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': csrf },
    body: JSON.stringify({ name, source }),
  }, publishReceiptSchema, 'publish receipt')
}

export async function depotOperations(signal?: AbortSignal): Promise<DepotOperation[]> {
  const response = await fetch('/v1/depot/operations', { credentials: 'same-origin', cache: 'no-store', signal })
  return validate(operationsSchema, await parse(response), 'operation catalog response').operations
}

const operationPreflightSchema = z.object({
  operations: z.array(z.object({ name: bounded(256).min(1) }).passthrough()).max(1000),
}).passthrough()

async function primeDepotOperationCatalog(): Promise<void> {
  const response = await fetch('/v1/depot/operations', { credentials: 'same-origin', cache: 'no-store' })
  validate(operationPreflightSchema, await parse(response), 'operation catalog preflight response')
}

function waitForSharedPreflight(promise: Promise<void>, signal?: AbortSignal): Promise<void> {
  if (!signal) return promise
  signal.throwIfAborted()
  return new Promise<void>((resolve, reject) => {
    const aborted = () => reject(signal.reason ?? new DOMException('The operation was aborted.', 'AbortError'))
    signal.addEventListener('abort', aborted, { once: true })
    promise.then(
      () => { signal.removeEventListener('abort', aborted); resolve() },
      (error) => { signal.removeEventListener('abort', aborted); reject(error) },
    )
  })
}

let depotCatalogPreflight: { epoch: number; promise: Promise<void> } | undefined

async function ensureDepotOperationCatalog(epoch: number, signal?: AbortSignal): Promise<void> {
  let preflight = depotCatalogPreflight
  if (!preflight || preflight.epoch !== epoch) {
    const promise = (async () => {
      // The shared fetch is independent of any one caller's AbortSignal. Individual
      // callers stop waiting when cancelled without aborting catalog establishment
      // for another concurrent operation.
      await primeDepotOperationCatalog()
      assertGatewayAuthorityCurrent(epoch)
    })()
    preflight = { epoch, promise }
    depotCatalogPreflight = preflight
    const clear = () => { if (depotCatalogPreflight?.promise === promise) depotCatalogPreflight = undefined }
    void promise.then(clear, clear)
  }
  await waitForSharedPreflight(preflight.promise, signal)
}

function mockControlArtifact(item: FederatedArtifact): DepotArtifact {
  return {
    providerId: item.providerId,
    id: item.id ?? item.artifactId, kind: item.kind, namespace: item.namespace, name: item.name, title: item.title, description: item.description,
    currentRevisionId: item.currentRevisionId, contentDigest: item.contentDigest, revisionCount: item.revisionCount,
    sourceOrigin: item.sourceOrigin, publisherVerified: item.publisherVerified, metrics: item.metrics, readme: item.readme, provenance: item.provenance,
    upstreamBehind: item.upstreamBehind, updatedLabel: item.updatedLabel, descriptor: item.descriptor, publication: item.publication, license: item.license,
    lineage: item.lineage ? { following: item.lineage.following, upstreamArtifactId: item.lineage.upstreamArtifactId ?? undefined, forkedFromArtifactId: item.lineage.forkedFromArtifactId } : undefined,
    currentRevision: item.currentRevision ? { id: item.currentRevision.id, contentDigest: item.currentRevision.contentDigest, createdAt: item.updatedAt ?? item.currentRevision.authoredAt ?? undefined, fileCount: item.currentRevision.fileCount } : undefined,
  }
}

async function dispatchDepotOperation<T>(operation: string, params: Record<string, unknown>, signal?: AbortSignal, destructiveIntent?: { confirmed: true; idempotencyKey: string }): Promise<T> {
  const init = gatewayRequestInit(operation, params, undefined, signal)
  init.body = JSON.stringify({ operation, params, ...(destructiveIntent ? { destructiveIntent } : {}) })
  const value = await parse(await fetch('/v1/depot/operations', init))
  if (operation === 'depot.artifacts.list') return validate(listSchema, value, 'artifact list response') as T
  if (operation === 'depot.artifacts.get') return validate(detailSchema, value, 'artifact detail response') as T
  return validate(genericResultSchema, value, 'operation response') as T
}

export async function depotCall<T>(operation: string, params: Record<string, unknown>, signal?: AbortSignal, destructiveIntent?: { confirmed: true; idempotencyKey: string }): Promise<T> {
  if (USE_MOCK_DATA && operation === 'depot.artifacts.list') {
    const query = typeof params.query === 'string' ? params.query : undefined
    const artifacts = mockListArtifacts({ query }).items.filter(item => mockDepotLibraryArtifactIds.has(item.artifactId)).map(mockControlArtifact)
    return validate(listSchema, { schemaVersion: COMPATIBILITY_SCHEMA, result: { artifacts, total: artifacts.length } }, 'mock artifact list response') as T
  }
  if (USE_MOCK_DATA && operation === 'depot.artifacts.get') {
    const artifactId = typeof params.artifactId === 'string' ? params.artifactId : ''
    const found = mockListArtifacts().items.find(item => item.artifactId === artifactId && mockDepotLibraryArtifactIds.has(item.artifactId))
    if (!found) throw new Error('Artifact not found')
    const detail = mockGetArtifact(found.providerId, found.artifactId)
    return validate(detailSchema, { schemaVersion: COMPATIBILITY_SCHEMA, result: { artifact: mockControlArtifact(detail.artifact) } }, 'mock artifact detail response') as T
  }
  // Labby's dispatcher intentionally fails closed unless this actor has loaded a
  // current operation catalog. Establish one immediately before every real
  // operation; concurrent callers share only the in-flight preflight, never a
  // long-lived client cache that could survive a backend restart.
  signal?.throwIfAborted()
  const operationEpoch = getBrowserSessionEpoch()
  const preflight = async () => {
    await ensureDepotOperationCatalog(operationEpoch, signal)
    signal?.throwIfAborted()
    // The shared preflight may resolve before this caller resumes. Re-check at the
    // dispatch boundary so a session/project transition cannot reuse another
    // actor's catalog and recreate the cold-session 502.
    assertGatewayAuthorityCurrent(operationEpoch)
  }
  await preflight()
  try {
    return await dispatchDepotOperation<T>(operation, params, signal, destructiveIntent)
  } catch (error) {
    // InvalidCatalog is raised before Labby dispatches anything to Depot. A
    // restart or cache eviction between the GET preflight and POST is therefore
    // the one operation failure that is safe to re-prime and retry exactly once,
    // including for destructive operations whose intent key remains unchanged.
    if (!(error instanceof DepotClientError && error.status === 502 && error.kind === 'invalid_depot_catalog')) throw error
    await preflight()
    return dispatchDepotOperation<T>(operation, params, signal, destructiveIntent)
  }
}

const sourceArgsSchema = z.record(z.string(), z.unknown())
const sourceHistoryEventSchema = z.object({
  at: bounded(128),
  status: z.enum(['succeeded', 'failed']),
  jobId: optionalCatalogText,
  phase: optionalCatalogText,
  error: optionalCatalogText,
  resolvedRevision: optionalCatalogText,
  added: z.array(bounded(512)).max(10_000).optional(),
  changed: z.array(bounded(512)).max(10_000).optional(),
  removed: z.array(bounded(512)).max(10_000).optional(),
  unchanged: z.boolean().optional(),
}).passthrough()
const sourceDriftSchema = z.object({
  added: z.array(bounded(512)).max(10_000),
  changed: z.array(bounded(512)).max(10_000),
  removed: z.array(bounded(512)).max(10_000),
  complete: z.boolean(),
}).passthrough()
const depotSourceSchema = z.object({
  version: z.number().int().positive().optional(),
  id: bounded(512).min(1),
  kind: bounded(128).min(1),
  args: sourceArgsSchema,
  enabled: z.boolean(),
  intervalSeconds: z.number().int().positive(),
  insertedAt: optionalCatalogText,
  scheduleAnchorAt: optionalCatalogText,
  updatedAt: optionalCatalogText,
  lastAttemptAt: optionalCatalogText,
  lastSuccessAt: optionalCatalogText,
  lastError: optionalCatalogText,
  lastJobId: optionalCatalogText,
  resolvedRevision: optionalCatalogText,
  artifactRevision: optionalCatalogText,
  nextAttemptAt: optionalCatalogText,
  consecutiveFailures: z.number().int().nonnegative().optional(),
  snapshot: z.unknown().optional(),
  drift: sourceDriftSchema.optional(),
  history: z.array(sourceHistoryEventSchema).max(100).optional(),
}).passthrough()
const depotSourcesResultSchema = z.object({ sources: z.array(depotSourceSchema).max(10_000) }).passthrough()
const depotIngestJobSchema = z.object({
  id: bounded(512).min(1),
  status: bounded(128).min(1),
  kind: bounded(128).optional(),
  createdAt: optionalCatalogText,
  startedAt: optionalCatalogText,
  finishedAt: optionalCatalogText,
  error: z.unknown().optional(),
  result: z.unknown().optional(),
}).passthrough()
const depotIngestJobsResultSchema = z.object({ jobs: z.array(depotIngestJobSchema).max(100) }).passthrough()

export type DepotSource = z.infer<typeof depotSourceSchema>
export type DepotIngestJob = z.infer<typeof depotIngestJobSchema>
export type DepotRepoInput = { url: string; namespace?: string; ref?: string; subdir?: string; credential?: string; intervalSeconds?: number }

function operationResult<T>(value: unknown, schema: z.ZodType<T, unknown>, label: string): T {
  const envelope = validate(genericResultSchema, value, label)
  return validate(schema, envelope.result, label)
}

function mutationKey(prefix: string): string {
  return prefix + '-' + crypto.randomUUID()
}

const depotGitCredentialChoicesSchema = z.object({ credentials: z.array(z.object({
  id: z.string().regex(/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/),
  host: z.string().min(1).max(253),
}).strict()).max(4096) }).passthrough()

export type DepotGitCredentialChoice = z.infer<typeof depotGitCredentialChoicesSchema>['credentials'][number]

export async function depotGitCredentialChoices(signal?: AbortSignal): Promise<DepotGitCredentialChoice[]> {
  const value = await depotCall<unknown>('depot.credentials.list', {}, signal)
  return operationResult(value, depotGitCredentialChoicesSchema, 'repository credential choices').credentials
}

export async function depotSources(signal?: AbortSignal): Promise<DepotSource[]> {
  const value = await depotCall<unknown>('depot.sources.list', {}, signal)
  return operationResult(value, depotSourcesResultSchema, 'source list response').sources
}

export async function depotIngestJobs(limit = 25, signal?: AbortSignal): Promise<DepotIngestJob[]> {
  const value = await depotCall<unknown>('depot.ingest.list', { limit }, signal)
  return operationResult(value, depotIngestJobsResultSchema, 'ingest job list response').jobs
}

export async function addDepotRepoSource(input: DepotRepoInput, signal?: AbortSignal): Promise<unknown> {
  const params: Record<string, unknown> = { url: input.url.trim(), intervalSeconds: input.intervalSeconds ?? 86_400 }
  if (input.namespace?.trim()) params.namespace = input.namespace.trim()
  if (input.ref?.trim()) params.ref = input.ref.trim()
  if (input.subdir?.trim()) params.subdir = input.subdir.trim()
  if (input.credential?.trim()) params.credential = input.credential.trim()
  return depotCall('depot.sources.add_repo', params, signal)
}

export async function startDepotRepoIngest(input: DepotRepoInput, signal?: AbortSignal): Promise<unknown> {
  const arguments_: Record<string, string> = { url: input.url.trim() }
  if (input.namespace?.trim()) arguments_.namespace = input.namespace.trim()
  if (input.ref?.trim()) arguments_.ref = input.ref.trim()
  if (input.subdir?.trim()) arguments_.subdir = input.subdir.trim()
  if (input.credential?.trim()) arguments_.credential = input.credential.trim()
  return depotCall('depot.ingest.start', { kind: 'repo', arguments: arguments_, idempotencyKey: mutationKey('repo-ingest') }, signal)
}

export async function configureDepotSource(sourceId: string, changes: { enabled?: boolean; intervalSeconds?: number }, signal?: AbortSignal): Promise<unknown> {
  return depotCall('depot.sources.configure', { sourceId, ...changes }, signal, { confirmed: true, idempotencyKey: mutationKey('source-configure') })
}

export async function refreshDepotSource(sourceId: string, signal?: AbortSignal): Promise<unknown> {
  return depotCall('depot.sources.refresh', { sourceId }, signal, { confirmed: true, idempotencyKey: mutationKey('source-refresh') })
}

export async function deleteDepotSource(sourceId: string, signal?: AbortSignal): Promise<unknown> {
  return depotCall('depot.sources.delete', { sourceId }, signal, { confirmed: true, idempotencyKey: mutationKey('source-delete') })
}

export async function retryDepotIngestJob(jobId: string, signal?: AbortSignal): Promise<unknown> {
  return depotCall('depot.ingest.retry', { jobId }, signal, { confirmed: true, idempotencyKey: mutationKey('ingest-retry') })
}

export async function cancelDepotIngestJob(jobId: string, signal?: AbortSignal): Promise<unknown> {
  return depotCall('depot.ingest.cancel', { jobId }, signal, { confirmed: true, idempotencyKey: mutationKey('ingest-cancel') })
}

const readmeSchema = z.discriminatedUnion('state', [
  z.object({
    state: z.literal('available'), kind: z.enum(['readme', 'skill']),
    path: z.enum(['README.md', 'SKILL.md']), revisionId: bounded(512).min(1),
    content: z.string().refine(value => !value.includes('\0') && new TextEncoder().encode(value).length <= 65_536, 'document must be at most 65536 UTF-8 bytes without NUL'),
  }).strict(),
  z.object({ state: z.literal('unavailable'), reason: z.enum(['absent', 'not_distributable', 'too_large', 'storage_unavailable', 'invalid_text']) }).strict(),
]).superRefine((value, context) => {
  if (value.state === 'available' && value.path !== (value.kind === 'readme' ? 'README.md' : 'SKILL.md')) {
    context.addIssue({ code: 'custom', path: ['path'], message: 'document kind does not match its path' })
  }
})
const sourceFormatText = z.string().refine(value => !value.includes('\0') && new TextEncoder().encode(value).length <= 128, 'source format text exceeds its UTF-8 bound or contains NUL').nullish()
// Depot lineage references are slug-form ids, unlike raw artifact ids, which may be any bounded text.
const lineageId = z.string().max(160).regex(/^[a-z0-9][a-z0-9_-]*$/)
const lineageRevision = z.union([lineageId, z.string().regex(/^sha256:[a-f0-9]{64}$/)])
const lineageSchema = z.object({
  upstreamArtifactId: lineageId.nullable(), upstreamRevisionId: lineageRevision.nullable(),
  forkedFromArtifactId: lineageId.nullable(), forkedFromRevisionId: lineageRevision.nullable(),
  following: z.boolean(), lastObservedUpstreamRevisionId: lineageRevision.nullable(),
}).strict().superRefine((value, context) => {
  if (!value.upstreamArtifactId && (value.upstreamRevisionId || value.lastObservedUpstreamRevisionId)) context.addIssue({ code: 'custom', message: 'upstream revision requires an Artifact' })
  if (!value.forkedFromArtifactId && value.forkedFromRevisionId) context.addIssue({ code: 'custom', message: 'fork revision requires an Artifact' })
})

/** Origin classifications Depot may attach to a federated artifact; presentation tables must cover every value. */
export const ARTIFACT_SOURCE_ORIGINS = ['mcp-registry', 'acp-registry', 'ard', 'skills-sh', 'github', 'claude', 'gemini', 'agent-plugins', 'web-crawl'] as const
export type ArtifactSourceOrigin = (typeof ARTIFACT_SOURCE_ORIGINS)[number]

// The optional catalog fields below (sourceOrigin, publisherVerified, metrics, readme, provenance,
// lineage, descriptor.tags, currentRevision.fileCount) belong to the Depot v2 contract and render
// when present. The built-in discovery projection on this tree does not populate them yet.
export const mcpConnectionSchema = z.object({
  schemaVersion: z.literal('labby.mcp-connection/v1'),
  revisionId: bounded(512).min(1),
  transport: z.literal('http'),
  authentication: z.enum(['none', 'bearer']),
  url: bounded(2048).refine(value => {
    // Validate original bytes before URL parsing can normalize tabs/newlines.
    if (/[\s\\]/.test(value) || Array.from(value).some(character => character.charCodeAt(0) < 32 || character.charCodeAt(0) === 127)) return false
    try {
      const url = new URL(value)
      return url.protocol === 'https:' && !url.username && !url.password && !url.hash && !url.search
    } catch { return false }
  }, 'Use an HTTPS MCP endpoint without credentials, query, or fragment'),
}).strict()
export type CatalogMcpConnection = z.infer<typeof mcpConnectionSchema>

const federatedArtifactSchema = z.object({
  mcpConnection: mcpConnectionSchema.optional(),
  providerId: bounded(64), artifactId: rawId, id: rawId.optional(), kind: bounded(128).optional(),
  sourceOrigin: z.enum(ARTIFACT_SOURCE_ORIGINS).nullish(),
  namespace: bounded(512).optional(), name: bounded(512).optional(), title: bounded(4096).optional(),
  // Optional catalog display evidence, never an authorization or trust decision.
  publisherVerified: z.boolean().optional(),
  metrics: z.object({ stars: z.number().safe().int().nonnegative().optional(), installs: z.number().safe().int().nonnegative().optional(), forks: z.number().safe().int().nonnegative().optional() }).strict().optional(),
  upstreamBehind: z.number().safe().int().nonnegative().optional(), updatedLabel: bounded(32).optional(),
  description: bounded(16384).optional(), currentRevisionId: bounded(512).optional(),
  contentDigest: bounded(512).optional(),
  createdAt: bounded(128).nullish(), updatedAt: bounded(128).nullish(),
  license: z.object({ declared: bounded(1024).nullish(), redistribution: bounded(128).optional(), reviewState: bounded(128).optional(), takedownState: bounded(128).optional() }).strict().optional(),
  publication: z.object({ state: bounded(128).optional(), visibility: bounded(128).optional(), distribution: bounded(128).optional() }).strict().optional(),
  revisionCount: z.number().safe().int().nonnegative().optional(),
  readme: readmeSchema.optional(),
  provenance: z.object({ originalFormat: sourceFormatText, originalVersion: sourceFormatText }).strict().optional(),
  lineage: lineageSchema.optional(),
  descriptor: z.object({ id: rawId.optional(), kind: bounded(128).optional(), namespace: bounded(512).optional(), name: bounded(512).optional(), title: bounded(4096).optional(), description: bounded(16384).optional(), tags: descriptorTags.optional() }).strict().optional(),
  currentRevision: z.object({ id: bounded(512).optional(), contentDigest: bounded(512).optional(), authoredAt: bounded(128).nullish(), fileCount: z.number().int().min(0).max(2000).optional() }).strict().optional(),
}).strict()
const outcomeSchema = z.object({ providerId: bounded(64), state: z.enum(['pending', 'participating', 'exhausted', 'failed']) }).strict()
const failureSchema = z.object({ providerId: bounded(64), kind: bounded(128) }).strict()

const discoverySchema = z.object({
  schemaVersion: z.literal(FEDERATED_SCHEMA), scope: bounded(64), scopeEpoch: bounded(128),
  items: z.array(federatedArtifactSchema).max(200), providerOutcomes: z.array(outcomeSchema).max(16),
  failures: z.array(failureSchema).max(16), coverageComplete: z.boolean(),
  knownTotal: z.number().safe().int().nonnegative().nullable().optional(), totalIsExact: z.boolean(),
  state: z.enum(['complete', 'partial', 'deferred', 'empty', 'all_disabled', 'all_failed']),
  nextCursor: cursorSchema.nullable().optional(),
}).strict()
const detailArtifactSchema = federatedArtifactSchema.omit({ providerId: true, artifactId: true }).extend({ id: rawId }).strict()
const detailV2Schema = z.object({
  schemaVersion: z.literal(FEDERATED_SCHEMA), providerId: bounded(64), artifactId: rawId,
  artifact: detailArtifactSchema,
}).strict().superRefine((value, context) => {
  const readme = value.artifact.readme
  if (readme?.state !== 'available') return
  const revision = value.artifact.currentRevision?.id
  if (!revision || readme.revisionId !== revision || (value.artifact.currentRevisionId !== undefined && value.artifact.currentRevisionId !== revision)) {
    context.addIssue({ code: 'custom', path: ['artifact', 'readme'], message: 'document does not match the current revision' })
  }
})
const providerSchema = z.object({
  id: bounded(64).refine(value => value !== 'all'), name: bounded(256), endpoint: bounded(2048),
  enabled: z.boolean(), authMode: z.enum(['anonymous', 'bearer']), builtin: z.boolean(), hostManaged: z.boolean().optional(), configVersion: bounded(128), credentialConfigured: z.boolean(), health: z.object({
    state: z.enum(['unknown', 'healthy', 'unauthorized', 'incompatible', 'unavailable']),
    observedAt: z.number().safe().int().nonnegative().nullable(), provenance: bounded(64).nullable(),
    retryNotBefore: z.number().safe().int().nonnegative().nullable(),
  }).strict(),
}).strict()
const providerOptionSchema = z.object({ id: bounded(64).refine(value => value !== 'all'), name: bounded(256), enabled: z.boolean(), health: providerSchema.shape.health }).strict()

export type FederatedArtifact = z.infer<typeof federatedArtifactSchema>
export type DiscoveryPage = z.infer<typeof discoverySchema>
export type DepotProvider = z.infer<typeof providerSchema>
export type DepotProviderOption = z.infer<typeof providerOptionSchema>
export type CredentialOperation = { action: 'retain' } | { action: 'replace'; value: string } | { action: 'clear' }
const mutationSchema = z.object({ operationId: bounded(128), version: bounded(128), committed: z.boolean() }).strict()
const probeSchema = z.object({ providerId: bounded(64), state: z.enum(['healthy', 'unauthorized', 'incompatible', 'unavailable']), observedAt: z.number().safe().int().nonnegative() }).strict()

export type ProviderDraft = { id: string; name: string; endpoint: string; enabled: boolean; authMode: 'anonymous' | 'bearer'; credential: CredentialOperation; expectedVersion: string; operationId: string; proof?: string }

export class DepotClientError extends Error {
  constructor(public readonly status: number, public readonly kind: string, message: string, public readonly recovery?: unknown, public readonly requestId?: string) { super(message) }
}

class DepotSessionChangedError extends Error {}

async function requestV2<T>(path: string, init: RequestInit, schema: z.ZodType<T>, label: string, sessionCsrf: 'retry-once' | 'off' = 'off'): Promise<T> {
  const baseHeaders = new Headers(init.headers)
  const initialCsrfToken = getSessionCsrfToken()
  const request = async () => {
    const epoch = getBrowserSessionEpoch()
    const headers = new Headers(baseHeaders)
    const csrfToken = getSessionCsrfToken()
    if (sessionCsrf === 'retry-once' && csrfToken) headers.set('x-csrf-token', csrfToken)
    const response = await fetch(path, { credentials: 'same-origin', cache: 'no-store', ...init, headers })
    const requestId = response.headers.get('x-request-id') ?? undefined
    let body: unknown
    try { body = await response.json() } catch { throw new DepotClientError(response.status, 'invalid_response', response.ok ? `Labby catalog returned invalid JSON (${response.status})` : `Labby catalog request failed (${response.status}). Check the Depot connection and retry.`, undefined, requestId) }
    if (epoch !== getBrowserSessionEpoch()) throw new DepotSessionChangedError('Session changed')
    if (!response.ok) {
      const error = z.object({ kind: bounded(128), message: bounded(4096), recovery: z.unknown().optional() }).passthrough().safeParse(body)
      throw new DepotClientError(response.status, error.success ? error.data.kind : 'request_failed', error.success ? error.data.message : `Labby catalog request failed (${response.status})`, error.success ? error.data.recovery : undefined, requestId)
    }
    return validate(schema, body, label)
  }

  try {
    return await request()
  } catch (error) {
    const currentSession = getBrowserSessionState()
    if (sessionCsrf === 'retry-once' && error instanceof DepotSessionChangedError &&
      currentSession.status === 'authenticated' && currentSession.csrfToken !== initialCsrfToken) return request()
    const staleSession = sessionCsrf === 'retry-once' && error instanceof DepotClientError &&
      [401, 403, 422].includes(error.status) &&
      (error.kind === 'auth_failed' || error.message.toLowerCase().includes('csrf'))
    if (!staleSession) throw error
    if (currentSession.status === 'authenticated' && currentSession.csrfToken !== initialCsrfToken) return request()
    const session = await refreshBrowserSession()
    if (session.status !== 'authenticated') throw error
    return request()
  }
}

export async function listArtifacts(input: { provider?: string; query?: string; kind?: string; limit?: number; cursor?: string } = {}, signal?: AbortSignal): Promise<DiscoveryPage> {
  if (USE_MOCK_DATA) return structuredClone(mockListArtifacts(input))
  const query = input.query ?? ''
  if (query.length > 200 || (query.length > 0 && query.length < 3)) throw new Error('Query must be empty or contain 3 to 200 characters')
  const kind = input.kind === 'all' ? undefined : input.kind
  if (kind !== undefined && !DISCOVERY_KINDS.some(value => value === kind)) throw new Error('Unsupported Artifact kind')
  const provider = input.provider ?? 'all'
  if (provider !== 'all' && !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(provider)) throw new Error('Invalid provider')
  const page = await requestV2('/v1/depot/discover', { method: 'POST', signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ provider: provider === 'all' ? null : provider, query, kind, limit: input.limit ?? 50, cursor: input.cursor }) }, discoverySchema, 'discovery response', 'retry-once')
  if (page.scope !== provider) throw new Error('Labby catalog returned the wrong discovery scope')
  if (provider !== 'all' && page.items.some(item => item.providerId !== provider)) throw new Error('Labby catalog returned an artifact from the wrong provider')
  if (kind && page.items.some(item => (item.kind ?? item.descriptor?.kind) !== kind)) throw new Error('Labby catalog returned an artifact of the wrong kind')
  return page
}

export async function getArtifact(providerId: string, artifactId: string, signal?: AbortSignal) {
  if (USE_MOCK_DATA) return structuredClone(mockGetArtifact(providerId, artifactId))
  const value = await requestV2('/v1/depot/artifacts/detail', { method: 'POST', signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ providerId, artifactId }) }, detailV2Schema, 'artifact detail response', 'retry-once')
  if (value.providerId !== providerId || value.artifactId !== artifactId || value.artifact.id !== artifactId) throw new Error('Labby catalog returned the wrong artifact identity')
  return value
}

export async function listProviders(signal?: AbortSignal): Promise<DepotProvider[]> {
  return requestV2('/v1/depot/providers', { signal }, z.array(providerSchema).max(16), 'provider list response')
}

export async function listProviderOptions(signal?: AbortSignal): Promise<DepotProviderOption[]> {
  if (USE_MOCK_DATA) return structuredClone(mockDepotProviderOptions)
  const providers = await requestV2('/v1/depot/providers', { signal }, z.array(z.union([providerOptionSchema, providerSchema])).max(16), 'provider options response')
  return providers.map(({ id, name, enabled, health }) => ({ id, name, enabled, health }))
}

export async function upsertProvider(input: ProviderDraft, csrf: string, signal?: AbortSignal) {
  return requestV2('/v1/depot/providers', { method: 'POST', signal, headers: { 'content-type': 'application/json', 'x-csrf-token': csrf }, body: JSON.stringify(input) }, mutationSchema, 'provider mutation response')
}

export async function removeProvider(providerId: string, expectedVersion: string, operationId: string, proof: string, csrf: string, signal?: AbortSignal) {
  return requestV2(`/v1/depot/providers/${encodeURIComponent(providerId)}`, { method: 'DELETE', signal, headers: { 'content-type': 'application/json', 'x-csrf-token': csrf }, body: JSON.stringify({ expectedVersion, operationId, proof }) }, mutationSchema, 'provider removal response')
}

export async function probeProvider(input: Pick<ProviderDraft, 'id' | 'name' | 'endpoint' | 'enabled' | 'authMode' | 'credential'>, csrf: string, signal?: AbortSignal) {
  return requestV2('/v1/depot/providers/probe', { method: 'POST', signal, headers: { 'content-type': 'application/json', 'x-csrf-token': csrf }, body: JSON.stringify(input) }, probeSchema, 'provider probe response')
}

export async function providerOperation(operationId: string, signal?: AbortSignal) {
  return requestV2(`/v1/depot/provider-operations/${encodeURIComponent(operationId)}`, { signal }, mutationSchema, 'provider operation response')
}

/** Artifacts whose license review is open or disputed need an operator decision. */
export function artifactNeedsReview(artifact: Pick<DepotArtifact, 'license'>): boolean {
  const review = artifact.license?.reviewState
  return review === 'unreviewed' || review === 'disputed'
}
