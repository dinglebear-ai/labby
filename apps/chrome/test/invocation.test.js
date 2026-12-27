import test from "node:test";
import assert from "node:assert/strict";
import {cancelWebMcp, invokeWebMcp} from "../src/probe.js";
import {normalizeTools, stableStringify} from "../src/scanning.js";

test("cancellation evidence stays bounded and fails closed without evicting early cancellation", async () => {
  globalThis.__webbyToolCalls = new Map();
  try {
    for (let index = 0; index < 2048; index += 1) cancelWebMcp(`cancel-${index}`);
    assert.equal(globalThis.__webbyToolCalls.size, 1024);
    assert.equal(globalThis.__webbyToolCalls.get("cancel-0").cancelled, true);
    for (const callId of ["cancel-0", "cancel-2047", "new-call"]) {
      await assert.rejects(invokeWebMcp("mutate", {}, callId, "[]"), /capacity_exhausted: reload this page/);
    }
    assert.equal(globalThis.__webbyToolCalls.size, 1024);
  } finally {
    delete globalThis.__webbyToolCalls;
    delete globalThis.__webbyToolCallsSaturated;
  }
});

test("executes only the named tool from the expected catalog", async () => {
  const tool = {name: "find", description: "Find", inputSchema: {type: "object"}};
  globalThis.document = {modelContext: {
    getTools: async () => [tool],
    executeTool: async (selected, input) => {
      assert.equal(selected, tool);
      assert.deepEqual(JSON.parse(input), {query: "hello"});
      return '{"count":1}';
    }
  }};

  const catalog = stableStringify(normalizeTools([tool]));
  assert.deepEqual(await invokeWebMcp("find", {query: "hello"}, "call-1", catalog), {count: 1});
  delete globalThis.document;
});

test("aborts the exact pending page call", async () => {
  const tool = {name: "wait", description: "Wait", inputSchema: {}};
  globalThis.document = {modelContext: {
    getTools: async () => [tool],
    executeTool: (_tool, _input, {signal}) => new Promise((_resolve, reject) => {
      signal.addEventListener("abort", () => reject(new Error("aborted")));
    })
  }};

  const catalog = stableStringify(normalizeTools([tool]));
  const pending = invokeWebMcp("wait", {}, "call-2", catalog);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(cancelWebMcp("call-2"), true);
  await assert.rejects(pending, /aborted/);
  // Cancellation is idempotent and leaves a tombstone so a late execution
  // carrying the same call id cannot start after cancellation was acknowledged.
  assert.equal(cancelWebMcp("call-2"), true);
  delete globalThis.document;
});

test("cancellation while getTools is pending prevents executeTool", async () => {
  let release;
  const toolsReady = new Promise((resolve) => { release = resolve; });
  let executions = 0;
  const tool = {name: "mutate", inputSchema: {}};
  globalThis.document = {modelContext: {
    getTools: () => toolsReady,
    executeTool: async () => { executions += 1; }
  }};

  const pending = invokeWebMcp("mutate", {}, "call-before-tools", stableStringify(normalizeTools([tool])));
  assert.equal(cancelWebMcp("call-before-tools"), true);
  release([tool]);
  await assert.rejects(pending, /AbortError/);
  assert.equal(executions, 0);
  delete globalThis.document;
});

test("a cancellation tombstone prevents a later invocation from starting", async () => {
  let getToolsCalls = 0;
  globalThis.document = {modelContext: {
    getTools: async () => { getToolsCalls += 1; return []; },
    executeTool: async () => { throw new Error("must not execute"); }
  }};
  cancelWebMcp("late-call");
  await assert.rejects(invokeWebMcp("anything", {}, "late-call", "[]"), /AbortError/);
  assert.equal(getToolsCalls, 0);
  delete globalThis.document;
});

test("a throwing page tool is reported as failed whatever its error says", async () => {
  const tool = {name: "act", inputSchema: {}};
  const catalog = stableStringify(normalizeTools([tool]));
  let acted = 0;
  for (const thrown of [
    new Error("stale_catalog"), new Error("tool_not_found"), new Error("webmcp_unavailable"),
    new Error("result_too_large"), new Error("AbortError"),
    new Error("browser_call_capacity_exhausted: reload this page before invoking another tool"),
    new Error("No tab with id"), new Error("x".repeat(100_000)), "tool_not_found", undefined
  ]) {
    for (const executeTool of [
      async () => { acted += 1; throw thrown; },
      () => { acted += 1; throw thrown; }
    ]) {
      globalThis.document = {modelContext: {getTools: async () => [tool], executeTool}};
      assert.deepEqual(
        await invokeWebMcp("act", {}, `throwing-${acted}`, catalog, true),
        {__webby_execution_v1__: true, ok: false, error: "tool_failed"}
      );
    }
  }
  assert.equal(acted, 20);
  delete globalThis.document;
});

test("a result that throws while it is read is reported as failed", async () => {
  const tool = {name: "act", inputSchema: {}};
  const catalog = stableStringify(normalizeTools([tool]));
  const fails = () => { throw new Error("stale_catalog"); };
  const results = [
    {get value() { return fails(); }},
    [{nested: {get value() { return fails(); }}}],
    new Proxy({}, {ownKeys: fails})
  ];
  for (const [index, result] of results.entries()) {
    globalThis.document = {modelContext: {getTools: async () => [tool], executeTool: async () => result}};
    assert.deepEqual(
      await invokeWebMcp("act", {}, `unreadable-${index}`, catalog, true),
      {__webby_execution_v1__: true, ok: false, error: "tool_failed"}
    );
  }
  for (const [index, result] of ["x".repeat(131_073), {text: "x".repeat(131_073)}, undefined].entries()) {
    globalThis.document = {modelContext: {getTools: async () => [tool], executeTool: async () => result}};
    assert.deepEqual(
      await invokeWebMcp("act", {}, `oversized-${index}`, catalog, true),
      {__webby_execution_v1__: true, ok: false, error: "result_too_large"}
    );
  }
  delete globalThis.document;
});

test("a cancelled page tool keeps its abort as the reported failure", async () => {
  const tool = {name: "act", inputSchema: {}};
  const catalog = stableStringify(normalizeTools([tool]));
  globalThis.document = {modelContext: {getTools: async () => [tool], executeTool: async () => {
    cancelWebMcp("cancelled-call");
    throw new Error("AbortError");
  }}};
  assert.deepEqual(
    await invokeWebMcp("act", {}, "cancelled-call", catalog, true),
    {__webby_execution_v1__: true, ok: false, error: "AbortError"}
  );
  delete globalThis.document;
});
