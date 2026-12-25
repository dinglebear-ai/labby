import test from "node:test";
import assert from "node:assert/strict";
import {LabbyBrowserChannel} from "../src/channel.js";

function channel(options = {}) {
  const instance = new LabbyBrowserChannel({baseUrl: "http://127.0.0.1:8765", extensionId: "a".repeat(32), ...options});
  const frames = [];
  instance.socket = {readyState: 1, send(value) { frames.push(JSON.parse(value)); }};
  instance.connection = {isCurrent: () => true, messageNow: (...args) => instance.messageNow(...args)};
  globalThis.WebSocket = {OPEN: 1};
  return {instance, frames};
}

test("sends versioned plain JSON and correlates replies", async () => {
  const {instance, frames} = channel();
  const pending = instance.messageNow("pairing.request", {display_name: "Chrome", public_key: "key"});
  assert.equal(frames[0].version, 1);
  assert.equal(frames[0].type, "pairing_request");
  assert.equal(frames[0].extension_id, "a".repeat(32));
  instance.receive({version: 1, request_id: frames[0].request_id, type: "pairing_pending", pairing_id: "pair", expires_at: 1, pairing_fingerprint: "A1B2C3D4E5F6"});
  const reply = await pending;
  assert.equal(reply.payload.pairing_id, "pair");
  assert.equal(reply.payload.pairing_fingerprint, "A1B2C3D4E5F6");
});

test("rejects unknown protocol versions", () => {
  const {instance} = channel();
  assert.throws(() => instance.receive({version: 2, type: "heartbeat"}), /invalid_protocol_envelope/);
});

test("maps Rust tool calls to extension events", async () => {
  let event;
  const {instance} = channel({onEvent(value) { event = value; }});
  instance.receive({version: 1, type: "tool_call", call_id: "call", tab_id: 1, document_id: "doc", catalog_revision: 2, tool_name: "search", arguments: {}});
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(event.type, "tool.call");
  assert.equal(event.payload.call_id, "call");
});

test("keeps the MV3 service worker alive with acknowledged protocol heartbeats", async () => {
  const sockets = installSocket();
  const instance = new LabbyBrowserChannel({baseUrl: "http://localhost:8765", extensionId: "id", onChallenge() {}, onError() {}, heartbeatIntervalMs: 5});
  instance.connect();
  await sockets[0].onopen();
  await new Promise((resolve) => setTimeout(resolve, 16));
  const heartbeats = () => sockets[0].frames.filter((frame) => frame.type === "heartbeat");
  const sentBeforeClose = heartbeats().length;
  assert.ok(sentBeforeClose >= 2);
  assert.ok(heartbeats().every((frame) => frame.version === 1 && typeof frame.request_id === "string"));
  for (const heartbeat of heartbeats()) {
    instance.receive({version: 1, request_id: heartbeat.request_id, type: "acknowledged", received: "heartbeat"});
  }
  assert.equal(instance.pending.size, 0);
  instance.close();
  await new Promise((resolve) => setTimeout(resolve, 12));
  assert.equal(heartbeats().length, sentBeforeClose);
});

test("reconnects when heartbeat acknowledgements stop", async () => {
  const sockets = installSocket();
  const failures = [];
  const instance = new LabbyBrowserChannel({
    baseUrl: "http://localhost:8765", extensionId: "id", onChallenge() {},
    onError(_error, context) { failures.push(context?.kind); },
    heartbeatIntervalMs: 5, replyTimeoutMs: 10
  });
  instance.connect();
  await sockets[0].onopen();
  await new Promise((resolve) => setTimeout(resolve, 40));
  assert.equal(sockets[0].closed, true);
  assert.ok(failures.includes("heartbeat_failed"));
  instance.close();
});

test("disconnect cancellation is once-only and bound to the closing socket", () => {
  const sockets = installSocket();
  const disconnected = [];
  const instance = new LabbyBrowserChannel({baseUrl: "http://localhost:8765", extensionId: "id", onChallenge() {}, onError() {}, onDisconnect(connection) { disconnected.push(connection); }});
  instance.connect();
  const first = instance.connection;
  const staleClose = sockets[0].onclose;
  instance.connect();
  assert.deepEqual(disconnected, [first]);
  assert.equal(first.isCurrent(), false);
  const second = instance.connection;
  staleClose();
  assert.equal(second.isCurrent(), true);
  assert.equal(disconnected.length, 1);
  sockets[1].onclose();
  assert.deepEqual(disconnected, [first, second]);
  assert.equal(second.isCurrent(), false);
  instance.close();
  assert.equal(disconnected.length, 2);
});

/** The next frame sent after `index`; hashing a catalog makes sending asynchronous. */
async function frame(frames, index) {
  for (let attempt = 0; attempt < 200 && frames.length <= index; attempt += 1) await new Promise((resolve) => setTimeout(resolve, 1));
  assert.ok(frames[index], `frame ${index} was sent`);
  return frames[index];
}

const acknowledge = (instance, {request_id}) => instance.receive({version: 1, request_id, type: "acknowledged", received: "observe"});
const page = (overrides = {}) => ({url: "https://example.com/path?secret=yes", title: "Example", tab_id: 7, document_id: "doc", tools: [{name: "search"}], ...overrides});

test("publishes sanitized observations with a stable positive catalog revision", async () => {
  const {instance, frames} = channel();
  const pending = instance.messageNow("discovery.observed", {observations: [page()]});
  const sent = await frame(frames, 0);
  assert.equal(sent.origin, "https://example.com");
  assert.equal(sent.sanitized_path, "/path");
  assert.ok(sent.catalog_revision > 0);
  acknowledge(instance, sent);
  assert.deepEqual((await pending).payload.rejected, []);
});

test("the catalog fingerprint is a fixed-size digest, not the catalog", async () => {
  const {instance, frames} = channel();
  const tools = [{name: "search", description: "page-authored text ".repeat(2_000), input_schema: {b: 1, a: 2}}];
  const pending = instance.messageNow("discovery.observed", {observations: [page({tools}), page({tools: [{input_schema: {a: 2, b: 1}, description: tools[0].description, name: "search"}]}), page({tools: [{name: "other"}]})]});
  const fingerprints = [];
  for (const index of [0, 1, 2]) {
    const sent = await frame(frames, index);
    fingerprints.push(sent.catalog_fingerprint);
    acknowledge(instance, sent);
  }
  await pending;
  assert.match(fingerprints[0], /^[0-9a-f]{64}$/);
  assert.equal(fingerprints[1], fingerprints[0], "key order does not matter");
  assert.notEqual(fingerprints[2], fingerprints[0]);
});

test("a refused observation is reported and the rest are still published", async () => {
  const {instance, frames} = channel();
  const pending = instance.messageNow("browser.resync", {observations: [page({tab_id: 1, document_id: "refused"}), page({tab_id: 2})]});
  const refused = await frame(frames, 0);
  instance.receive({version: 1, request_id: refused.request_id, type: "error", kind: "invalid_request", message: "catalog metadata exceeds protocol bounds"});
  const next = await frame(frames, 1);
  assert.equal(next.tab_id, 2);
  acknowledge(instance, next);
  assert.deepEqual((await pending).payload.rejected, [{tab_id: 1, document_id: "refused"}]);
});

test("a connection failure while publishing is not treated as a refused page", async () => {
  const {instance, frames} = channel();
  const pending = instance.messageNow("browser.resync", {observations: [page(), page({tab_id: 2})]});
  const sent = await frame(frames, 0);
  instance.receive({version: 1, request_id: sent.request_id, type: "error", kind: "not_authenticated", message: "authenticate first"});
  await assert.rejects(pending, /not_authenticated/);
  assert.equal(frames.length, 1);
});

test("every frame is valid Unicode, whatever the page put in it", async () => {
  const sentText = [];
  const {instance, frames} = channel();
  instance.socket.send = (value) => { sentText.push(value); frames.push(JSON.parse(value)); };
  const lone = "\ud83d";
  const observed = instance.messageNow("discovery.observed", {observations: [page({title: `cut ${lone}`, tools: [{name: "search", description: `cut ${lone}`, input_schema: {[`key${lone}`]: [lone]}}]})]});
  acknowledge(instance, await frame(frames, 0));
  await observed;
  const result = instance.messageNow("tool.result", {call_id: "call", result: {text: `ok ${lone}`, whole: "\ud83d\ude00"}});
  const sent = await frame(frames, 1);
  instance.receive({version: 1, request_id: sent.request_id, type: "acknowledged", received: "tool_completion"});
  await result;
  for (const text of sentText) assert.doesNotMatch(text, /\\ud[89a-f]/i);
  assert.equal(frames[0].page_title, "cut \ufffd");
  assert.equal(frames[1].result.whole, "\ud83d\ude00");
});

test("long page paths stay within the protocol bound", async () => {
  const {instance, frames} = channel();
  const pending = instance.messageNow("discovery.observed", {observations: [page({url: `https://example.com/${"\u4f60".repeat(400)}`})]});
  const sent = await frame(frames, 0);
  assert.equal(sent.sanitized_path.length, 2_048);
  acknowledge(instance, sent);
  await pending;
});

test("reply deadlines remove pending requests", async () => {
  const {instance} = channel({replyTimeoutMs: 5});
  await assert.rejects(instance.messageNow("pairing.status", {pairing_id: "missing"}), /channel_reply_timeout/);
  assert.equal(instance.pending.size, 0);
});

function installSocket({asyncClose = false} = {}) {
  const sockets = [];
  globalThis.WebSocket = class {
    static OPEN = 1;
    readyState = 1;
    frames = [];
    send(value) { this.frames.push(JSON.parse(value)); }
    constructor() { sockets.push(this); }
    close() {
      this.closed = true;
      if (asyncClose) queueMicrotask(() => this.onclose?.());
      else this.onclose?.();
    }
  };
  return sockets;
}

test("closing before open rejects callers waiting for readiness", async () => {
  installSocket();
  const instance = new LabbyBrowserChannel({baseUrl: "http://127.0.0.1:8765", extensionId: "a".repeat(32), onChallenge() {}, onError() {}});
  instance.connect();
  const pending = instance.message("pairing.status", {pairing_id: "pending"});
  instance.close();
  await assert.rejects(pending, /channel_closed/);
});

test("explicit auth failure reaches stale-association recovery exactly once", async () => {
  const sockets = installSocket({asyncClose: true});
  const failures = [];
  const instance = new LabbyBrowserChannel({
    baseUrl: "https://labby.example.com", extensionId: "a".repeat(32), browserId: "stale-browser",
    onChallenge() {}, onError(error) { failures.push(error instanceof Error ? error.message : String(error)); }
  });
  instance.connect();
  const opening = sockets[0].onopen();
  const challenge = sockets[0].frames[0];
  assert.equal(challenge.type, "auth_challenge");
  instance.receive({version: 1, request_id: challenge.request_id, type: "error", kind: "auth_failed", message: "browser authentication failed"});
  await opening;
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(sockets[0].closed, true);
  assert.deepEqual(failures, ["auth_failed"]);
  instance.close();
});

test("an authentication capability cannot send an old challenge after reconnect", async () => {
  const sockets = installSocket();
  let resumeSigning;
  const signing = new Promise((resolve) => { resumeSigning = resolve; });
  let signingStarted;
  const started = new Promise((resolve) => { signingStarted = resolve; });
  const instance = new LabbyBrowserChannel({baseUrl: "http://127.0.0.1:8765", extensionId: "a".repeat(32), browserId: "browser", onError() {}, async onChallenge(challenge, capability) {
    signingStarted();
    await signing;
    await assert.rejects(capability.messageNow("auth.respond", {challenge_id: challenge.challenge_id, signature: "old-signature"}), /channel_disconnected/);
  }});
  instance.connect();
  const oldOpen = sockets[0].onopen();
  instance.receive({version: 1, type: "auth_challenge", request_id: sockets[0].frames[0].request_id, challenge_id: "old-challenge", nonce: "old-nonce"});
  await started;
  instance.connect();
  resumeSigning();
  await oldOpen;
  assert.deepEqual(sockets[1].frames, []);
  assert.equal(sockets[1].closed, undefined);
  instance.close();
});

test("a replaced socket's late failure cannot close or reject its replacement", async () => {
  const sockets = installSocket();
  let rejectOld;
  const oldResync = new Promise((_resolve, reject) => { rejectOld = reject; });
  let readyCalls = 0;
  const instance = new LabbyBrowserChannel({baseUrl: "http://127.0.0.1:8765", extensionId: "a".repeat(32), onChallenge() {}, onReady() { return ++readyCalls === 1 ? oldResync : undefined; }, onError() {}});
  instance.connect();
  const oldOpen = sockets[0].onopen();
  await instance.ready;
  instance.connect();
  const newReady = instance.ready;
  rejectOld(new Error("stale resync"));
  await oldOpen;
  await sockets[1].onopen();
  await newReady;
  assert.equal(sockets[1].closed, undefined);
  instance.close();
});
