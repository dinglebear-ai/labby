import {probeWebMcp} from "./probe.js";

/**
 * @param {unknown} value
 * @returns {boolean}
 */
export function eligibleUrl(value) {
  try {
    const url = new URL(/** @type {string} */ (value));
    return url.protocol === "http:" || url.protocol === "https:";
  } catch {
    return false;
  }
}

/**
 * @param {string} urlValue
 * @param {unknown} [title]
 * @returns {{url: string, title: string}}
 */
export function sanitizePage(urlValue, title = "") {
  const url = new URL(urlValue);
  if (!eligibleUrl(url.href)) throw new Error("ineligible_url");
  return {
    url: `${url.origin}${url.pathname || "/"}`,
    title: String(title).replace(/[\u0000-\u001f\u007f]/g, "").slice(0, 200).replace(/[\ud800-\udbff]$/, "")
  };
}

/**
 * @param {chrome.tabs.Tab | undefined} tab
 * @param {typeof chrome.permissions} permissionsApi
 * @returns {Promise<boolean>}
 */
export async function canScanTab(tab, permissionsApi) {
  if (!tab?.id || tab.incognito || !eligibleUrl(tab.url)) return false;
  const origin = new URL(/** @type {string} */ (tab.url)).origin + "/*";
  return permissionsApi.contains({origins: [origin]});
}

/**
 * @param {unknown} tools
 * @returns {Array<{name: string, title: string, description: string, input_schema: unknown, origin: string, annotations: {read_only_hint: boolean, untrusted_content_hint: boolean, consequential_hint: boolean}}>}
 */
export function normalizeTools(tools) {
  if (!Array.isArray(tools) || tools.length === 0 || tools.length > 64) return [];
  return tools.flatMap((tool) => {
    if (!tool || typeof tool.name !== "string" || tool.name.length < 1 || tool.name.length > 128) return [];
    let inputSchema = tool.inputSchema ?? tool.input_schema ?? {};
    if (typeof inputSchema === "string") {
      try { inputSchema = JSON.parse(inputSchema); } catch { return []; }
    }
    const annotations = tool.annotations ?? {};
    return [{
      name: tool.name,
      title: typeof tool.title === "string" ? tool.title.slice(0, 200) : "",
      description: typeof tool.description === "string" ? tool.description.slice(0, 1000) : "",
      input_schema: inputSchema,
      origin: typeof tool.origin === "string" ? tool.origin.slice(0, 256) : "",
      annotations: {
        read_only_hint: (annotations.readOnlyHint ?? annotations.read_only_hint) === true,
        untrusted_content_hint: (annotations.untrustedContentHint ?? annotations.untrusted_content_hint) === true,
        consequential_hint: (annotations.consequentialHint ?? annotations.consequential_hint) === true
      }
    }];
  }).sort((left, right) => left.name.localeCompare(right.name));
}

/**
 * @param {chrome.tabs.Tab} tab
 * @param {{result?: {supported?: boolean, tools?: unknown}, documentId?: string} | undefined} injectionResult
 */
export function buildObservation(tab, injectionResult) {
  const tools = normalizeTools(injectionResult?.result?.tools);
  // A tab with no id cannot be addressed for a later invocation, so it is not
  // a usable observation even if the page did expose tools.
  if (tab?.id === undefined) return null;
  if (!injectionResult?.result?.supported || tools.length === 0 || !injectionResult?.documentId) return null;
  return {
    ...sanitizePage(/** @type {string} */ (tab.url), tab.title),
    tools,
    tab_id: tab.id,
    document_id: injectionResult.documentId
  };
}

/**
 * Canonical JSON for a catalog: object keys are sorted so that a comparison is
 * about content, not key order. Shared with the injected `invokeWebMcp`, which
 * must reproduce it inline -- see src/probe.js.
 *
 * @param {unknown} value
 * @returns {string}
 */
export function stableStringify(value) {
  /** @type {(item: unknown) => unknown} */
  const stable = (item) => Array.isArray(item) ? item.map(stable) :
    item && typeof item === "object" ? Object.fromEntries(Object.keys(item).sort().map((key) => [key, stable(/** @type {Record<string, unknown>} */ (item)[key])])) : item;
  return JSON.stringify(stable(value));
}

/**
 * SHA-256 of the canonical catalog, in hex. Labby hands it back with each tool
 * call, so it stays small however large the page's schemas are.
 *
 * @param {unknown} tools
 * @returns {Promise<string>}
 */
export async function catalogFingerprint(tools) {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(stableStringify(tools)));
  return [...new Uint8Array(digest)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

/**
 * Copy a JSON value with every lone surrogate replaced. JSON.stringify writes
 * one as an escape that strict decoders refuse, and page text may hold any.
 *
 * @param {any} value
 * @returns {any}
 */
export function wellFormed(value) {
  if (typeof value === "string") return value.isWellFormed() ? value : value.toWellFormed();
  if (Array.isArray(value)) return value.map(wellFormed);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [wellFormed(key), wellFormed(item)]));
  return value;
}

/**
 * Return the tab ids whose active observations belong to a newly ignored
 * origin. Keeping this selection pure makes the consent-reconciliation rule
 * independently testable from the service worker's Chrome event wiring.
 *
 * @param {Iterable<{tab_id: number, url: string}>} observations
 * @param {unknown} ignoredOrigins
 * @returns {number[]}
 */
export function ignoredObservationTabIds(observations, ignoredOrigins) {
  if (!Array.isArray(ignoredOrigins)) return [];
  const ignored = new Set(ignoredOrigins.filter((origin) => typeof origin === "string"));
  return [...observations].flatMap((observation) => {
    try { return ignored.has(new URL(observation.url).origin) ? [observation.tab_id] : []; }
    catch { return []; }
  });
}

/**
 * Read provenance in the isolated world and pin discovery to that document.
 * @param {chrome.tabs.Tab} tab
 * @param {typeof chrome.scripting} scripting
 * @param {typeof chrome.permissions} permissions
 * @param {string[]} ignoredOrigins
 * @param {boolean} allowActiveTab
 * @param {number} [timeoutMs]
 */
export async function discoverCurrentDocument(tab, scripting, permissions, ignoredOrigins, allowActiveTab, timeoutMs = 3_000) {
  if (tab.id === undefined) return null;
  const tabId = tab.id;
  const outstanding = pendingDiscoveries.get(tabId) ?? new Set();
  if (activeDiscoveries.has(tabId) || outstanding.size >= 2) throw new Error("discovery_inconclusive");
  const generation = Symbol();
  const pending = discoverDocument(tab, scripting, permissions, ignoredOrigins, allowActiveTab);
  outstanding.add(generation);
  pendingDiscoveries.set(tabId, outstanding);
  activeDiscoveries.set(tabId, generation);
  // Keep timed-out work accounted for until Chrome settles. One replacement is
  // allowed so a tab can recover, while the outstanding cap prevents an
  // unresponsive tab from accumulating injections indefinitely.
  void pending.finally(() => {
    outstanding.delete(generation);
    if (outstanding.size === 0) pendingDiscoveries.delete(tabId);
    if (activeDiscoveries.get(tabId) === generation) activeDiscoveries.delete(tabId);
  }).catch(() => {});
  let timer;
  try {
    return await Promise.race([
      pending,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error("discovery_inconclusive")), timeoutMs);
      })
    ]);
  } finally {
    clearTimeout(timer);
    if (activeDiscoveries.get(tabId) === generation) activeDiscoveries.delete(tabId);
  }
}

/** @type {Map<number, symbol>} */
const activeDiscoveries = new Map();
/** @type {Map<number, Set<symbol>>} */
const pendingDiscoveries = new Map();

/**
 * @param {chrome.tabs.Tab} tab
 * @param {typeof chrome.scripting} scripting
 * @param {typeof chrome.permissions} permissions
 * @param {string[]} ignoredOrigins
 * @param {boolean} allowActiveTab
 */
async function discoverDocument(tab, scripting, permissions, ignoredOrigins, allowActiveTab) {
  if (tab.id === undefined) return null;
  const tabId = tab.id;
  const [page] = await scripting.executeScript({
    target: {tabId}, world: "ISOLATED",
    func: () => ({url: location.href, title: document.title})
  });
  if (!page?.documentId || !page.result) return null;
  const currentTab = {...tab, url: page.result.url, title: page.result.title};
  if (!eligibleUrl(currentTab.url) || currentTab.incognito ||
      (!allowActiveTab && !(await canScanTab(currentTab, permissions))) ||
      ignoredOrigins.includes(new URL(currentTab.url).origin)) return null;
  const [result] = await scripting.executeScript({
    target: {tabId, documentIds: [page.documentId]}, world: "MAIN", func: probeWebMcp
  });
  if (result?.documentId !== page.documentId) return null;
  return buildObservation(currentTab, result);
}
