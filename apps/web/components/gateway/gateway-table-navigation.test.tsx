import assert from "node:assert/strict"
import test from "node:test"
import React from "react"
import { installTestDom } from "@/lib/testing/dom-install"
import type { Gateway } from "@/lib/types/gateway"
import type { AuthoritySnapshot } from "@/lib/auth/authority"

installTestDom()
Object.defineProperty(globalThis, "self", { configurable: true, value: window })

const gateway = { id: "example-server", name: "Example server", transport: "http", source: "custom", configured: true, enabled: true,
  config: { url: "https://example.invalid/example" }, status: { healthy: true, connected: true, discovered_tool_count: 2, exposed_tool_count: 1, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0 },
  discovery: { tools: [], resources: [], prompts: [] }, warnings: [] } as unknown as Gateway
const authority: AuthoritySnapshot = { schemaVersion: 1, compatibilityGeneration: 1, principalId: "example-principal", organizationId: "example-org", activeOwner: { kind: "team", id: "example-team" }, activeTeamId: "example-team", teams: [], projects: [], capabilities: ["scope.read"], generation: 1 }

test("server names remain readable while unavailable details and logs stop being links", async () => {
  const { GatewayTable } = await import("./gateway-table")
  const { renderClient } = await import("@/lib/testing/dom-test-utils")
  const { ShellRoute } = await import("@/components/console/orbit-shell.test-helpers")
  const { __setBrowserSessionStateForTests } = await import("@/lib/auth/session")
  const { mayOpenPage } = await import("@/components/auth/page-access")
  const { capabilityForPath } = await import("@/components/console/nav-model")
  const { gatewayDetailHref } = await import("@/lib/api/gateway-config")
  const href = gatewayDetailHref(gateway.id)
  const required = capabilityForPath(href.split("?")[0])
  assert.ok(required, "the detail page carries an existing capability")
  const onAction = () => assert.fail("No mutation or navigation in fixture")
  const props = { gateways: [gateway], density: "comfortable" as const, onEdit: onAction, onTest: onAction, onReload: onAction, onCleanup: onAction, onClearCleanupHistory: onAction, onToggleEnabled: onAction, onDelete: onAction }
  let requests = 0
  const originalFetch = globalThis.fetch
  globalThis.fetch = async () => { requests += 1; throw Error("No requests in fixture") }
  try {
    for (const capabilities of [authority.capabilities, [...new Set([...authority.capabilities, required])]]) {
      const session = { status: "authenticated" as const, user: { sub: "example-operator" }, expiresAt: 100, csrfToken: "example", authority: { ...authority, capabilities } }
      __setBrowserSessionStateForTests(session)
      for (const presentation of ["table", "cards", "list"] as const) {
        const view = await renderClient(<ShellRoute pathname="/gateways"><GatewayTable {...props} presentation={presentation}/></ShellRoute>)
        try {
          assert.match(view.container.textContent ?? "", /Example server/i)
          const links = [...view.container.querySelectorAll("a")].map(a => a.getAttribute("href")).filter(href => href?.includes("example-server"))
          if (mayOpenPage(session, href)) {
            assert.ok(links.some(link => link === href.replace('/?', '?')), 'allowed detail link remains')
            assert.equal(links.filter(link => link?.includes("tab=logs")).length, presentation === "table" ? 1 : 0, "only the desktop table mounts its logs shortcut")
          } else assert.deepEqual(links, [])
        } finally { await view.unmount() }
      }
    }
    assert.equal(requests, 0)
  } finally { globalThis.fetch = originalFetch }
})

test("the servers table links to no server the session may not open, and rows can still be selected", async () => {
  const { ServersOrbitTable } = await import("./servers-orbit-table")
  const { renderClient } = await import("@/lib/testing/dom-test-utils")
  const { ShellRoute } = await import("@/components/console/orbit-shell.test-helpers")
  const { ConsoleShellProvider } = await import("@/components/console/console-shell-context")
  const { __setBrowserSessionStateForTests } = await import("@/lib/auth/session")
  const { capabilityForPath } = await import("@/components/console/nav-model")
  const { gatewayDetailHref } = await import("@/lib/api/gateway-config")
  const required = capabilityForPath(gatewayDetailHref(gateway.id).split("?")[0])
  assert.ok(required)
  const onAction = () => assert.fail("No mutation in fixture")
  const props = { gateways: [gateway], onEdit: onAction, onTest: onAction, onReload: onAction, onCleanup: onAction, onClearCleanupHistory: onAction, onToggleEnabled: onAction, onDelete: onAction }
  const originalFetch = globalThis.fetch
  globalThis.fetch = async () => { throw Error("No usage in fixture") }
  try {
    for (const allowed of [false, true]) {
      const capabilities = allowed ? [...authority.capabilities, required] : authority.capabilities.filter((capability) => capability !== required)
      __setBrowserSessionStateForTests({ status: "authenticated", user: { sub: "example-operator" }, expiresAt: 100, csrfToken: "example", authority: { ...authority, capabilities } })
      const view = await renderClient(<ShellRoute pathname="/gateways"><ConsoleShellProvider><ServersOrbitTable {...props}/></ConsoleShellProvider></ShellRoute>)
      try {
        const row = view.container.querySelector("[data-orbit-row]")
        assert.ok(row)
        const links = [...row.querySelectorAll("a")].map((link) => link.getAttribute("href"))
        assert.deepEqual([links.length, links.filter((link) => link?.includes("tab=logs")).length], allowed ? [2, 1] : [0, 0])
        const name = allowed ? row.querySelector("a")?.getAttribute("aria-label") : row.getAttribute("aria-label")
        assert.match(name ?? "", allowed ? /^Open Example server, /i : /^Example server, /i)
        assert.equal(row.getAttribute("tabindex"), allowed ? "-1" : "0")
        assert.equal(row.getAttribute("aria-selected"), "false")
      } finally { await view.unmount() }
    }
  } finally { globalThis.fetch = originalFetch }
})
