/**
 * Functions injected into a page's main world by `chrome.scripting.executeScript`.
 *
 * IMPORTANT: every exported function here is passed as `func:` to
 * `executeScript`, which **serializes the function and loses its execution
 * context**. A helper defined at module scope is simply not defined in the
 * page, so calling one throws `ReferenceError` — and inside `probeWebMcp`'s
 * `try/catch` that surfaces as `supported: false` on every page, i.e. silent
 * total failure of discovery.
 *
 * So these functions must be self-contained: no imports, no module-scope
 * helpers, no closures. The duplication between `probeWebMcp` and
 * `invokeWebMcp` is forced by that boundary, not an oversight. It is pinned by
 * `test/probe.test.js`, which injects each function the way Chrome does and
 * asserts the two catalogs agree.
 */

/**
 * Reads a document's WebMCP catalog from the page's main world.
 *
 * Type-checked against the published `webmcp-types` definitions (see
 * `tsconfig.json`): if upstream renames a field this reads, the build fails
 * instead of the probe quietly reporting an empty catalog on every page.
 *
 * @returns {Promise<{supported: boolean, tools: Array<{name: string, title: string, description: string, input_schema: unknown, origin: string, annotations: {read_only_hint: boolean, untrusted_content_hint: boolean, consequential_hint: boolean}}>}>}
 */
export async function probeWebMcp() {
  const context = document.modelContext;
  if (!context || typeof context.getTools !== "function") return {supported: false, tools: []};
  try {
    /**
     * @param {unknown} root
     * @param {number} maxBytes
     * @param {string} kind
     * @returns {unknown}
     */
    const boundedJson = (root, maxBytes, kind) => {
      const encoder = new TextEncoder();
      const active = new WeakSet();
      let nodes = 0;
      /**
       * @param {unknown} value
       * @param {number} depth
       * @returns {unknown}
       */
      const visit = (value, depth) => {
        if (depth > 32 || ++nodes > 8192) throw new Error(kind);
        if (value === null || typeof value === "boolean") return value;
        if (typeof value === "string") {
          if (value.length > maxBytes) throw new Error(kind);
          return value;
        }
        if (typeof value === "number") {
          if (!Number.isFinite(value)) throw new Error(kind);
          return value;
        }
        if (!value || typeof value !== "object") throw new Error(kind);
        if (active.has(value)) throw new Error(kind);
        active.add(value);
        let cloned;
        if (Array.isArray(value)) {
          if (value.length > 8192) throw new Error(kind);
          cloned = value.map((entry) => visit(entry, depth + 1));
        } else {
          cloned = {};
          let scanned = 0;
          const record = /** @type {Record<string, unknown>} */ (value);
          for (const key in record) {
            if (++scanned > 8192) throw new Error(kind);
            if (!Object.prototype.hasOwnProperty.call(record, key)) continue;
            if (key.length > maxBytes) throw new Error(kind);
            Object.defineProperty(cloned, key, {
              value: visit(record[key], depth + 1),
              enumerable: true,
              configurable: true,
              writable: true
            });
          }
        }
        active.delete(value);
        return cloned;
      };
      const cloned = visit(root, 0);
      const encoded = JSON.stringify(cloned);
      if (encoded === undefined || encoded.length > maxBytes || encoder.encode(encoded).byteLength > maxBytes) throw new Error(kind);
      return cloned;
    };
    // One outstanding catalog call per document, including after our deadline.
    // A timed-out page promise must not accumulate on each rescan.
    const probeState = /** @type {Document & {__labbyCatalogPending?: boolean}} */ (document);
    if (probeState.__labbyCatalogPending) return {supported: false, tools: []};
    probeState.__labbyCatalogPending = true;
    let timer;
    const pending = Promise.resolve().then(() => context.getTools()).finally(() => {
      probeState.__labbyCatalogPending = false;
    });
    let tools;
    try {
      tools = await Promise.race([
        pending,
        new Promise((_, reject) => { timer = setTimeout(() => reject(new Error("catalog_timeout")), 2_000); })
      ]);
    } finally {
      clearTimeout(timer);
    }
    if (!Array.isArray(tools)) return {supported: false, tools: []};
    // Apply the catalog cap before copying/traversing page-controlled entries.
    // Array.from(tools).slice(...) still walks the entire source first.
    const summary = tools.slice(0, 64).flatMap((tool) => {
      if (!tool || typeof tool.name !== "string") return [];
      if (tool.name.length < 1 || tool.name.length > 128) return [];
      // `RegisteredTool.inputSchema` became an `object` on 2026-08-14
      // (webmachinelearning/webmcp#241); it was a stringified JSON Schema
      // before, and origin-trial browsers still ship that form. Both are
      // handled below. The snake_case read separately tolerates a browser
      // spelling the field differently. Rename `inputSchema` upstream and the
      // type check fails.
      /** @type {unknown} */
      let inputSchema = tool.inputSchema ?? /** @type {Record<string, unknown>} */ (/** @type {unknown} */ (tool)).input_schema ?? {};
      if (typeof inputSchema === "string") {
        if (inputSchema.length > 65_536) return [];
        try { inputSchema = JSON.parse(inputSchema); } catch { return []; }
      }
      try { inputSchema = boundedJson(inputSchema, 65_536, "catalog_too_large"); } catch { return []; }
      // Annotations are carried, not interpreted. `untrustedContentHint` in
      // particular is the page telling us its tool returns content from
      // sources it does not vouch for -- an MCP client cannot weigh that if
      // the bridge silently drops it. Both spellings are accepted so this
      // stays idempotent under scanning.js normalizeTools.
      const annotations = tool.annotations ?? {};
      // `origin` is the origin of the document that *registered* the tool,
      // which is only meaningful when it differs from the page's own. A
      // future explicitly selected origin must not reach an MCP client
      // attributed to the page rather than to whoever actually wrote it.
      // The current probe requests only the API's same-origin default catalog.
      return [{
        name: tool.name,
        title: typeof tool.title === "string" ? tool.title.slice(0, 200) : "",
        description: typeof tool.description === "string" ? tool.description.slice(0, 1000) : "",
        input_schema: inputSchema,
        origin: typeof tool.origin === "string" ? tool.origin.slice(0, 256) : "",
        annotations: {
          read_only_hint: (annotations.readOnlyHint ?? /** @type {Record<string, unknown>} */ (annotations).read_only_hint) === true,
          untrusted_content_hint: (annotations.untrustedContentHint ?? /** @type {Record<string, unknown>} */ (annotations).untrusted_content_hint) === true,
          consequential_hint: (/** @type {Record<string, unknown>} */ (annotations).consequentialHint ?? /** @type {Record<string, unknown>} */ (annotations).consequential_hint) === true
        }
      }];
    });
    const encodedSummary = JSON.stringify(summary);
    if (encodedSummary.length > 262_144 || new TextEncoder().encode(encodedSummary).byteLength > 262_144) {
      return {supported: false, tools: []};
    }
    return {supported: true, tools: summary};
  } catch {
    return {supported: false, tools: []};
  }
}

/**
 * Invokes one tool on the current document, if its catalog still matches the
 * one the caller observed.
 *
 * The comparison happens here, in the page, immediately before execution, so a
 * page that mutates its catalog between discovery and invocation is caught
 * atomically. That is why the normalization is repeated rather than delegated
 * to the service worker.
 *
 * It must produce exactly what `scanning.js` `normalizeTools` produces from
 * `probeWebMcp` output, since that composition is what the caller stringifies
 * into `expectedCatalog`: same 64-tool cap, same 1..128 name bounds, same
 * 1000-character description truncation, and the same sort by name.
 *
 * @param {string} toolName
 * @param {unknown} input
 * @param {string} callId
 * @param {string} expectedCatalog
 * @returns {Promise<unknown>}
 */
export async function invokeWebMcp(toolName, input, callId, expectedCatalog, transportEnvelope = false) {
  try {
  /**
   * @param {unknown} root
   * @param {number} maxBytes
   * @param {string} kind
   * @returns {unknown}
   */
  const boundedJson = (root, maxBytes, kind) => {
    const encoder = new TextEncoder();
    const active = new WeakSet();
    let nodes = 0;
    /**
     * @param {unknown} value
     * @param {number} depth
     * @returns {unknown}
     */
    const visit = (value, depth) => {
      if (depth > 32 || ++nodes > 8192) throw new Error(kind);
      if (value === null || typeof value === "boolean") return value;
      if (typeof value === "string") {
        if (value.length > maxBytes) throw new Error(kind);
        return value;
      }
      if (typeof value === "number") {
        if (!Number.isFinite(value)) throw new Error(kind);
        return value;
      }
      if (!value || typeof value !== "object") throw new Error(kind);
      if (active.has(value)) throw new Error(kind);
      active.add(value);
      let cloned;
      if (Array.isArray(value)) {
        if (value.length > 8192) throw new Error(kind);
        cloned = value.map((entry) => visit(entry, depth + 1));
      } else {
        cloned = {};
        let scanned = 0;
        const record = /** @type {Record<string, unknown>} */ (value);
        for (const key in record) {
          if (++scanned > 8192) throw new Error(kind);
          if (!Object.prototype.hasOwnProperty.call(record, key)) continue;
          if (key.length > maxBytes) throw new Error(kind);
          Object.defineProperty(cloned, key, {
            value: visit(record[key], depth + 1),
            enumerable: true,
            configurable: true,
            writable: true
          });
        }
      }
      active.delete(value);
      return cloned;
    };
    const cloned = visit(root, 0);
    const encoded = JSON.stringify(cloned);
    if (encoded === undefined || encoded.length > maxBytes || encoder.encode(encoded).byteLength > maxBytes) throw new Error(kind);
    return cloned;
  };
  const calls = globalThis.__webbyToolCalls ??= new Map();
  if (globalThis.__webbyToolCallsSaturated) throw new Error("browser_call_capacity_exhausted: reload this page before invoking another tool");
  const prior = calls.get(callId);
  if (prior?.cancelled) {
    calls.delete(callId);
    throw new Error("AbortError");
  }
  if (prior) throw new Error("duplicate_call_id");
  if (calls.size >= 1024) throw new Error("browser_call_capacity_exhausted: reload this page before invoking another tool");
  const state = {cancelled: false, controller: new AbortController()};
  calls.set(callId, state);
  try {
    const context = document.modelContext;
    if (!context || typeof context.getTools !== "function") throw new Error("webmcp_unavailable");

    // `executeTool()` was specified on 2026-08-14 (webmachinelearning/webmcp#226)
    // as:
    //
    //   Promise<DOMString> executeTool(RegisteredTool tool, DOMString inputArguments,
    //                                  optional ModelContextExecuteToolOptions options)
    //
    // which is exactly the call below. The published `webmcp-types` (0.1.3)
    // predates that and does not declare it yet, so the cast stays until the
    // definitions catch up -- the `webmcp-types` contract will report that
    // version bump. Feature detection stays regardless: an unavailable API is
    // reported as unsupported rather than simulated.
    const executeTool = /** @type {Record<string, unknown>} */ (/** @type {unknown} */ (context)).executeTool;
    if (typeof executeTool !== "function") throw new Error("webmcp_unavailable");

    // The default catalog contains same-origin tools. Cross-origin discovery
    // additionally requires explicit fromOrigins selection, which this bridge
    // does not authorize or infer from a page's exposedTo declarations.
    const tools = await context.getTools();
    if (!Array.isArray(tools)) throw new Error("webmcp_unavailable");
    if (state.cancelled) throw new Error("AbortError");

    // Do not materialize the whole page-controlled catalog just to enforce
    // the first-64 contract; bound traversal before normalization.
    const normalized = tools.slice(0, 64).flatMap((tool) => {
      if (!tool || typeof tool.name !== "string") return [];
      if (tool.name.length < 1 || tool.name.length > 128) return [];
      /** @type {unknown} */
      let schema = tool.inputSchema ?? /** @type {Record<string, unknown>} */ (/** @type {unknown} */ (tool)).input_schema ?? {};
      if (typeof schema === "string") {
        if (schema.length > 65_536) return [];
        try { schema = JSON.parse(schema); } catch { return []; }
      }
      try { schema = boundedJson(schema, 65_536, "catalog_too_large"); } catch { return []; }
      const annotations = tool.annotations ?? {};
      return [{
        name: tool.name,
        title: typeof tool.title === "string" ? tool.title.slice(0, 200) : "",
        description: typeof tool.description === "string" ? tool.description.slice(0, 1000) : "",
        input_schema: schema,
        origin: typeof tool.origin === "string" ? tool.origin.slice(0, 256) : "",
        annotations: {
          read_only_hint: (annotations.readOnlyHint ?? /** @type {Record<string, unknown>} */ (annotations).read_only_hint) === true,
          untrusted_content_hint: (annotations.untrustedContentHint ?? /** @type {Record<string, unknown>} */ (annotations).untrusted_content_hint) === true,
          consequential_hint: (/** @type {Record<string, unknown>} */ (annotations).consequentialHint ?? /** @type {Record<string, unknown>} */ (annotations).consequential_hint) === true
        }
      }];
    }).sort((left, right) => left.name.localeCompare(right.name));
    const encodedCatalog = JSON.stringify(normalized);
    if (encodedCatalog.length > 262_144 || new TextEncoder().encode(encodedCatalog).byteLength > 262_144) {
      throw new Error("catalog_too_large");
    }

    // Key order is not observable through the WebMCP surface, so canonicalize
    // before comparing as a string.
    /** @type {(value: unknown) => unknown} */
    const stable = (value) => {
      if (Array.isArray(value)) return value.map(stable);
      if (value && typeof value === "object") {
        const record = /** @type {Record<string, unknown>} */ (value);
        return Object.fromEntries(Object.keys(record).sort().map((key) => [key, stable(record[key])]));
      }
      return value;
    };

    if (JSON.stringify(stable(normalized)) !== expectedCatalog) throw new Error("stale_catalog");

    const tool = tools.find((candidate) => candidate?.name === toolName);
    if (!tool) throw new Error("tool_not_found");

    let returned = false;
    let value;
    try {
      value = await executeTool.call(
        context,
        tool,
        JSON.stringify(input ?? {}),
        {signal: state.controller.signal}
      );
      returned = true;
      if (typeof value === "string") {
        if (value.length > 131_072) throw new Error("result_too_large");
        try { value = JSON.parse(value); } catch { /* a plain string result */ }
      }
      // Reading the result can run page code too, such as a getter that throws.
      value = boundedJson(value, 131_072, "result_too_large");
    } catch (error) {
      if (!transportEnvelope || state.cancelled) throw error;
      if (returned && error instanceof Error && error.message === "result_too_large") throw error;
      // The tool ran, so its own wording must not select one of the kinds
      // that this bridge uses for a call that never reached the page tool.
      throw new Error("tool_failed");
    }
    return transportEnvelope ? {__webby_execution_v1__: true, ok: true, value} : value;
  } finally {
    if (calls.get(callId) === state) calls.delete(callId);
  }
  } catch (error) {
    if (!transportEnvelope) throw error;
    return {__webby_execution_v1__: true, ok: false, error: error instanceof Error ? error.message : "tool_failed"};
  }
}

/**
 * @param {string} callId
 * @returns {boolean}
 */
export function cancelWebMcp(callId) {
  const calls = globalThis.__webbyToolCalls ??= new Map();
  const state = calls.get(callId);
  if (!state) {
    // Do not evict cancellation evidence: a delayed invocation may still arrive.
    // Once full, reject every new invocation until this document is reloaded.
    if (calls.size >= 1024) {
      globalThis.__webbyToolCallsSaturated = true;
      return true;
    }
    calls.set(callId, {cancelled: true, controller: null});
    return true;
  }
  if (state instanceof AbortController) {
    state.abort();
    return true;
  }
  state.cancelled = true;
  state.controller?.abort();
  return true;
}
