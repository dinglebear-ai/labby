import test from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import vm from "node:vm";
import {publishCurrentObservation, TabScanScheduler} from "../src/orchestration.js";
import {discoverCurrentDocument} from "../src/scanning.js";
import {cancelWebMcp, invokeWebMcp} from "../src/probe.js";

// Run the actual worker handlers with Chrome boundary fakes; do not start its
// unrelated identity/scan bootstrap or maintain a second handler implementation.
function worker({
  Channel = class {},
  getSettings = async () => ({}),
  setSettings = async () => {},
  removeSettings = async () => {},
  execute = async () => [],
  discover = discoverCurrentDocument,
  fingerprint = async (tools) => JSON.stringify(tools),
  identityManager = {ensure: async () => ({publicKey: "fixture-key"}), revoke: async () => {}}
} = {}) {
  const listener = {addListener() {}};
  const storageWrites = [];
  const context = vm.createContext({
    LabbyBrowserChannel: Channel, parseBaseUrl: (url) => url,
    console, URL, TextEncoder, setTimeout, clearTimeout, cancelWebMcp, invokeWebMcp, TabScanScheduler, discoverCurrentDocument: discover, publishCurrentObservation,
    verifiedPairingFingerprint: async (payload) => payload?.pairing_fingerprint,
    createIdentityManager: () => identityManager, IndexedDbIdentityStore: class {},
    indexedDB: {}, crypto: {subtle: {}}, bridgeFailureKind: (error) => error instanceof Error ? error.message : String(error),
    stableStringify: JSON.stringify, catalogFingerprint: fingerprint, canScanTab: async () => true,
    executionAllowed: () => true,
    chrome: {
      runtime: {onInstalled: listener, onStartup: listener, onMessage: listener},
      tabs: {onUpdated: listener, onActivated: listener, onRemoved: {addListener(fn) { context.removeTab = fn; }}, get: async () => ({id: 7})},
      alarms: {onAlarm: listener, create: async () => {}}, permissions: {onAdded: listener, onRemoved: listener, contains: async () => true},
      storage: {onChanged: listener, local: {
        get: getSettings,
        set: async (value) => { storageWrites.push({type: "set", value}); await setSettings(value); },
        remove: async (value) => { storageWrites.push({type: "remove", value}); await removeSettings(value); }
      }},
      scripting: {executeScript: execute},
    },
    ScanScheduler: class { run() { return Promise.resolve(); } },
  });
  const source = readFileSync(new URL("../src/service_worker.js", import.meta.url), "utf8")
    .replace(/^import .*;\n/gm, "").replace(/\ninitialize\(\);\s*$/, "");
  vm.runInContext(`${source}\n globalThis.handlers = {initialize, scanTab, scanGenerations, pendingClosures, removeTab, executeToolCall, cancelDisconnectedCalls, resumeAndScan, reportBridgeFailure, handleUiMessage, handleServerEvent, schedulePairingPoll, pendingCalls, observations, setChannel(value) { channel = value; }, pairingGeneration() { return pairingGeneration; }, advancePairingGeneration() { pairingGeneration += 1; }, pairingPollActive() { return pairingPollTimer !== undefined; }, pairingPollHandle() { return pairingPollTimer; }, clearPairingPoll() { clearTimeout(pairingPollTimer); pairingPollTimer = undefined; }};`, context);
  context.handlers.observations.set(7, {tab_id: 7, document_id: "doc", tools: []});
  context.handlers.storageWrites = storageWrites;
  return context.handlers;
}

test("an idle extension stays offline until Pair and disconnects after rejection", async () => {
  const settings = {};
  const events = [];
  const handlers = worker({
    getSettings: async () => settings,
    setSettings: async (values) => Object.assign(settings, values),
    removeSettings: async (keys) => [].concat(keys).forEach((key) => delete settings[key]),
    Channel: class {
      connect() { events.push("open"); }
      close() { events.push("close"); }
      async message(type) {
        events.push(type);
        if (type === "pairing.status") throw new Error("pairing_not_pending");
        return {payload: {pairing_id: "request"}};
      }
    }
  });
  await handlers.initialize();
  assert.deepEqual(events, []);
  await handlers.handleUiMessage({type: "pair"});
  await new Promise((resolve) => setTimeout(resolve, 0));
  try {
    assert.equal(handlers.pairingPollActive(), false);
  } finally {
    handlers.clearPairingPoll();
  }
  assert.deepEqual(events, ["open", "pairing.request", "pairing.status", "close"]);
  assert.equal(settings.pairingId, undefined);
  await handlers.initialize();
  assert.equal(events.length, 4);
});

test("a failed pairing save closes the new socket and scan-now requires pairing", async () => {
  let closed = false;
  const handlers = worker({
    setSettings: async () => { throw new Error("write failed"); },
    Channel: class {
      connect() {}
      close() { closed = true; }
      async message() { return {payload: {pairing_id: "unsaved"}}; }
    }
  });
  await assert.rejects(handlers.handleUiMessage({type: "pair"}), /write failed/);
  assert.equal(closed, true);
  assert.equal(handlers.pairingPollActive(), false);
  const reply = await handlers.handleUiMessage({type: "scan-now"});
  assert.equal(reply.ok, false);
  assert.match(reply.error, /Pair/);
});

test("startup resumes both approved and pending associations", async () => {
  for (const settings of [{browserId: "approved"}, {pairingId: "pending"}]) {
    const connections = [];
    const handlers = worker({
      getSettings: async () => settings,
      Channel: class {
        constructor(options) { this.browserId = options.browserId; }
        connect() { connections.push(this.browserId); }
      }
    });
    await handlers.initialize();
    assert.deepEqual(connections, [settings.browserId]);
  }
});

test("stale persisted browser id cannot promote an unauthenticated reconnect", async () => {
  const handlers = worker({getSettings: async () => ({browserId: "stale-browser"})});
  const messages = [];
  handlers.setChannel({
    browserId: undefined,
    message: async (...args) => { messages.push(args); return {payload: {}}; }
  });

  await handlers.resumeAndScan();

  assert.deepEqual(messages, []);
  assert.deepEqual(handlers.storageWrites, []);
});

test("stale pairing failure cannot delete a newer pairing association", async () => {
  const handlers = worker({getSettings: async () => ({pairingId: "new-pair"})});
  await handlers.reportBridgeFailure(new Error("pairing_not_pending"), {
    pairingId: "old-pair", pairingGeneration: handlers.pairingGeneration()
  });
  assert.deepEqual(handlers.storageWrites, []);

  handlers.advancePairingGeneration();
  await handlers.reportBridgeFailure(new Error("pairing_not_pending"), {
    pairingId: "new-pair", pairingGeneration: 0
  });
  assert.deepEqual(handlers.storageWrites, []);
});

test("connected resync cannot erase a pairing started by a newer generation", async () => {
  const settings = deferred();
  const handlers = worker({getSettings: () => settings.promise});
  handlers.setChannel({browserId: "paired-browser", message: async () => ({payload: {}})});
  const resuming = handlers.resumeAndScan();
  handlers.advancePairingGeneration();
  settings.resolve({pairingId: "new-pair"});
  await resuming;
  assert.deepEqual(handlers.storageWrites, []);
});

test("stale scheduling cannot replace the current pairing poll", () => {
  const handlers = worker();
  handlers.advancePairingGeneration();
  const expiresAt = Math.floor(Date.now() / 1000) + 60;
  handlers.schedulePairingPoll(expiresAt, handlers.pairingGeneration());
  const current = handlers.pairingPollHandle();
  assert.ok(current);
  handlers.schedulePairingPoll(expiresAt, 0);
  assert.equal(handlers.pairingPollHandle(), current);
  handlers.clearPairingPoll();
});

test("failed replacement pairing restores polling for the prior association", async () => {
  const handlers = worker({getSettings: async () => ({pairingId: "prior-pair"})});
  handlers.setChannel({browserId: undefined, message: async (type) => {
    if (type === "pairing.request") throw new Error("transient_pairing_failure");
    if (type === "pairing.status") return {payload: {status: "pending", pairing_id: "prior-pair", expires_at: Math.floor(Date.now() / 1000) + 60}};
    return {payload: {}};
  }});
  await assert.rejects(handlers.handleUiMessage({type: "pair"}), /transient_pairing_failure/);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(handlers.pairingGeneration(), 2);
  assert.equal(handlers.pairingPollActive(), true);
  handlers.clearPairingPoll();
});

test("approval from an older pairing generation cannot install browser state", async () => {
  const handlers = worker({getSettings: async () => ({pairingId: "new-pair"})});
  let closed = false;
  handlers.setChannel({browserId: undefined, close() { closed = true; }});
  handlers.advancePairingGeneration();
  await handlers.handleServerEvent(
    {type: "pairing.approved", payload: {browser_id: "stale-browser", pairing_id: "old-pair"}},
    undefined,
    0
  );
  assert.equal(closed, false);
  assert.deepEqual(handlers.storageWrites, []);
});

test("auth failure closes the stale channel before asynchronous identity revocation", async () => {
  const gate = deferred();
  let revoked = false;
  const handlers = worker({identityManager: {revoke: async () => { revoked = true; await gate.promise; }}});
  let closed = false;
  const staleChannel = {browserId: "stale", close() { closed = true; }};
  handlers.setChannel(staleChannel);
  const reporting = handlers.reportBridgeFailure(new Error("auth_failed"), {});
  assert.equal(closed, true);
  assert.equal(staleChannel.browserId, undefined);
  assert.equal(revoked, true);
  gate.resolve();
  await reporting;
});

const payload = {call_id: "call", tab_id: 7, document_id: "doc", catalog_fingerprint: "[]", tool_name: "tool"};
const deferred = () => { let resolve; const promise = new Promise((r) => { resolve = r; }); return {promise, resolve}; };

test("disconnect during permission wait cancels exact document and prevents page execution", async () => {
  const settings = deferred();
  const injections = [];
  const handlers = worker({getSettings: () => settings.promise, execute: async (request) => { injections.push(request); return []; }});
  let current = true;
  const replies = [];
  const connection = {isCurrent: () => current, messageNow: async (...args) => replies.push(args)};
  const running = handlers.executeToolCall(payload, connection);
  current = false;
  await handlers.cancelDisconnectedCalls(connection);
  settings.resolve({});
  await running;
  assert.equal(injections.length, 1);
  assert.equal(injections[0].func, cancelWebMcp);
  assert.equal(injections[0].target.tabId, 7);
  assert.deepEqual(Array.from(injections[0].target.documentIds), ["doc"]);
  assert.deepEqual(Array.from(injections[0].args), ["call"]);
  assert.equal(replies.length, 0);
});

test("a server cancellation aborts the running page tool and sends no late reply", async () => {
  const page = deferred();
  const entered = deferred();
  const catalog = '[{"annotations":{"consequential_hint":false,"read_only_hint":false,"untrusted_content_hint":false},"description":"","input_schema":{},"name":"tool","origin":"","title":""}]';
  /** @type {AbortSignal | undefined} */
  let signal;
  const originalDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", {configurable: true, value: {modelContext: {
    async getTools() { return [{name: "tool", description: "", inputSchema: {}}]; },
    async executeTool(_tool, _input, options) {
      signal = options.signal;
      entered.resolve();
      return page.promise;
    }
  }}});
  try {
    const handlers = worker({execute: async (request) => {
      const args = Array.from(request.args);
      if (request.func === invokeWebMcp) args[3] = catalog;
      return [{result: await request.func(...args)}];
    }});
    const replies = [];
    const connection = {isCurrent: () => true, messageNow: async (...args) => replies.push(args)};
    const running = handlers.handleServerEvent({type: "tool.call", payload}, connection);
    await entered.promise;
    await handlers.handleServerEvent({type: "tool.cancel", payload: {call_id: "call"}}, connection);
    assert.equal(signal?.aborted, true);
    page.resolve("late");
    await running;
    assert.equal(replies.length, 0);
  } finally {
    if (originalDocument) Object.defineProperty(globalThis, "document", originalDocument);
    else delete globalThis.document;
    delete globalThis.__webbyToolCalls;
  }
});

test("late old execution cannot deliver to or delete a replacement generation call", async () => {
  const execution = deferred();
  const entered = deferred();
  const handlers = worker({execute: async (request) => {
    if (request.func === invokeWebMcp) { entered.resolve(); return execution.promise; }
    return [];
  }});
  let current = true;
  const replies = [];
  const connection = {isCurrent: () => current, messageNow: async (...args) => replies.push(args)};
  const running = handlers.executeToolCall(payload, connection);
  await entered.promise;
  current = false;
  await handlers.cancelDisconnectedCalls(connection);
  const replacement = {connection: {}, tab_id: 8, document_id: "new", cancelled: false};
  handlers.pendingCalls.set("call", replacement);
  await handlers.cancelDisconnectedCalls(connection);
  assert.equal(replacement.cancelled, false);
  execution.resolve([{result: {__webby_execution_v1__: true, ok: true, value: "old"}}]);
  await running;
  assert.equal(handlers.pendingCalls.get("call"), replacement);
  assert.equal(replies.length, 0);
});

test("disconnect attempts every cancellation and exposes injection failures", async () => {
  const attempted = [];
  const handlers = worker({execute: async (request) => {
    attempted.push(request.args[0]);
    if (request.args[0] === "first") throw new Error("injection_failed");
    return [];
  }});
  const connection = {isCurrent: () => false, messageNow: async () => {}};
  const first = {connection, tab_id: 7, document_id: "doc", cancelled: false};
  const second = {...first};
  handlers.pendingCalls.set("first", first);
  handlers.pendingCalls.set("second", second);
  await assert.rejects(handlers.cancelDisconnectedCalls(connection), /disconnect_cancellation_failed/);
  assert.deepEqual(attempted, ["first", "second"]);
  assert.equal(first.cancelled, true);
  assert.equal(second.cancelled, true);
  assert.equal(handlers.pendingCalls.size, 0);
});


test("worker overlap publishes only the latest document without closing a healthy observation", async () => {
  let release;
  let signalStarted;
  const started = new Promise(resolve => { signalStarted = resolve; });
  let document = "initial-doc";
  let injections = 0;
  const handlers = worker({execute: async request => {
    injections++;
    if (request.world === "ISOLATED") {
      const captured = document;
      if (injections === 1) {
        signalStarted();
        await new Promise(resolve => { release = resolve; });
      }
      return [{documentId: captured, result: {url: "https://page.example/", title: captured}}];
    }
    return [{documentId: request.target.documentIds[0], result: {supported: true, tools: [{name: "search"}]}}];
  }});
  const messages = [];
  handlers.setChannel({browserId: "approved", message: async (type, payload) => { messages.push({type, payload}); return {}; }});
  const first = handlers.scanTab({id: 7, url: "https://page.example/"});
  await started;
  document = "latest-doc";
  const second = handlers.scanTab({id: 7, url: "https://page.example/"});
  assert.equal(injections, 1);
  release();
  await Promise.all([first, second]);
  assert.deepEqual(messages.map(message => message.type), ["discovery.observed"]);
  assert.equal(messages[0].payload.observations[0].document_id, "latest-doc");
  assert.equal(handlers.observations.get(7).document_id, "latest-doc");
  assert.equal(injections, 4);
});

test("an inconclusive discovery keeps the current observation open", async () => {
  const handlers = worker({discover: async () => { throw new Error("discovery_inconclusive"); }});
  const messages = [];
  handlers.setChannel({browserId: "approved", message: async (type, payload) => { messages.push({type, payload}); return {}; }});

  await handlers.scanTab({id: 7, url: "https://page.example/"});

  assert.deepEqual(messages, []);
  assert.equal(handlers.observations.get(7).document_id, "doc");
});

test("a refused page is forgotten locally and leaves the bridge connected", async () => {
  const handlers = worker({
    getSettings: async () => ({}),
    discover: async (tab) => ({url: tab.url, title: "", tools: [{name: "search"}], tab_id: tab.id, document_id: "refused-doc"})
  });
  handlers.setChannel({browserId: "browser", message: async (type, payload) => ({payload: {rejected: (payload.observations ?? []).map(({tab_id, document_id}) => ({tab_id, document_id}))}})});
  await handlers.scanTab({id: 9, url: "https://page.example/"});
  assert.equal(handlers.observations.has(9), false);

  assert.equal(handlers.observations.has(7), true);
  await handlers.resumeAndScan();
  assert.equal(handlers.observations.has(7), false);
  const statuses = handlers.storageWrites.flatMap(({value}) => value?.bridgeStatus?.state ?? []);
  assert.deepEqual(statuses, ["connected"]);
});

test("a cancel that arrives while the catalog is hashed stops the call", async () => {
  const hashing = deferred();
  let executed = 0;
  const handlers = worker({fingerprint: () => hashing.promise, execute: async () => { executed += 1; return []; }});
  const connection = {isCurrent: () => true, messageNow: async () => {}};
  const running = handlers.executeToolCall(payload, connection);
  assert.equal(handlers.pendingCalls.size, 1);
  handlers.pendingCalls.get("call").cancelled = true;
  hashing.resolve("[]");
  await running;
  assert.equal(executed, 0);
  assert.equal(handlers.pendingCalls.size, 0);
});

test("a call for a different catalog is refused as stale", async () => {
  const sent = [];
  const handlers = worker();
  await handlers.executeToolCall({...payload, catalog_fingerprint: "other"}, {isCurrent: () => true, messageNow: async (...args) => { sent.push(args); }});
  assert.equal(sent[0][0], "tool.error");
  assert.equal(sent[0][1].error.kind, "stale_document");
  assert.equal(handlers.pendingCalls.size, 0);
});

test("tab removal releases scan generations and fences outstanding publication even if closure fails", async () => {
  const handlers = worker({discover: async () => ({document_id: "late"})});
  let release;
  const pending = new Promise(resolve => { release = resolve; });
  let started;
  const publishing = new Promise(resolve => { started = resolve; });
  handlers.setChannel({browserId: "paired", message: async type => {
    if (type === "session.closed") throw new Error("offline");
    started();
    return pending;
  }});
  const scan = handlers.scanTab({id: 7, url: "https://page.example/"});
  await publishing;
  await assert.rejects(handlers.removeTab(7), /offline/);
  for (let id = 8; id < 100; id++) await handlers.removeTab(id);
  assert.equal(handlers.scanGenerations.size, 0);
  const reused = handlers.scanTab({id: 7, url: "https://other.example/"});
  // Refuse the new observation so a stale commit from the old tab stays visible.
  handlers.setChannel({browserId: "paired", message: async () => ({payload: {rejected: [{tab_id: 7, document_id: "new"}]}})});
  release({});
  await Promise.all([scan, reused]);
  assert.equal(handlers.observations.get(7).document_id, "doc");
  assert.equal(handlers.pendingClosures.get(7), "doc");
});
