import assert from "node:assert/strict"
import test from "node:test"
import React, { act } from "react"
import { installTestDom } from "@/lib/testing/dom-install"
import type { AuthoritySnapshot } from "@/lib/auth/authority"

installTestDom()
Object.defineProperty(globalThis, "self", { configurable: true, value: window })

const authority: AuthoritySnapshot = { schemaVersion: 1, compatibilityGeneration: 1, principalId: "example-principal", organizationId: "example-org", activeOwner: { kind: "team", id: "example-team" }, activeTeamId: "example-team", teams: [], projects: [], capabilities: ["scope.read"], generation: 1 }

test("account menu only offers links the current page boundary can open", async () => {
  const { AccountMenu } = await import("./account-menu")
  const { ShellRoute } = await import("./orbit-shell.test-helpers")
  const { renderClient } = await import("@/lib/testing/dom-test-utils")
  const { __setBrowserSessionStateForTests } = await import("@/lib/auth/session")
  const { mayOpenPage } = await import("@/components/auth/page-access")
  const { capabilityForPath } = await import("./nav-model")
  const paths = ["/settings", "/settings/credentials", "/docs"]
  let requests = 0
  const originalFetch = globalThis.fetch
  globalThis.fetch = async () => { requests += 1; throw Error("No requests in fixture") }
  try {
    const extra = paths.map(path => capabilityForPath(path)).filter((value): value is NonNullable<typeof value> => value != null)
    for (const capabilities of [authority.capabilities, [...new Set([...authority.capabilities, ...extra])]]) {
      const session = { status: "authenticated" as const, user: { sub: "example-operator" }, expiresAt: 100, csrfToken: "example", authority: { ...authority, capabilities } }
      __setBrowserSessionStateForTests(session)
      const view = await renderClient(<ShellRoute pathname="/"><AccountMenu /></ShellRoute>)
      try {
        const trigger = view.container.querySelector<HTMLButtonElement>("button[aria-label=\"Account menu\"]")!
        await act(async () => trigger.click())
        const menu = view.container.querySelector("[role=menu]")!
        const links = [...menu.querySelectorAll("a")].map(a => a.getAttribute("href"))
        assert.deepEqual(links, paths.filter(path => mayOpenPage(session, path)))
        assert.match(menu.textContent ?? "", /Sign Out/)
      } finally { await view.unmount() }
    }
    assert.equal(requests, 0)
  } finally { globalThis.fetch = originalFetch }
})

test("Phoenix can’t be reached notice retains the reason and hides inaccessible destinations", async () => {
  const { PhoenixUnavailableNotice } = await import("./phoenix-unavailable-notice")
  const { ShellRoute } = await import("./orbit-shell.test-helpers")
  const { renderClient } = await import("@/lib/testing/dom-test-utils")
  const { __setBrowserSessionStateForTests } = await import("@/lib/auth/session")
  const { mayOpenPage } = await import("@/components/auth/page-access")
  const { capabilityForPath } = await import("./nav-model")
  const ways = [{ href: "/settings/accounts/", label: "Open Agent accounts" }, { href: "/agents", label: "View agents" }]
  let requests = 0
  const originalFetch = globalThis.fetch
  globalThis.fetch = async () => { requests += 1; throw Error("No requests in fixture") }
  try {
    const extra = ways.map(way => capabilityForPath(way.href)).filter((value): value is NonNullable<typeof value> => value != null)
    for (const capabilities of [authority.capabilities, [...new Set([...authority.capabilities, ...extra])]]) {
      const session = { status: "authenticated" as const, user: { sub: "example-operator" }, expiresAt: 100, csrfToken: "example", authority: { ...authority, capabilities } }
      for (const way of ways) {
        __setBrowserSessionStateForTests(session)
        const view = await renderClient(<ShellRoute pathname="/"><PhoenixUnavailableNotice reason="Example missing account" wayOut={way} onClose={() => assert.fail("No navigation")} /></ShellRoute>)
        try {
          assert.match(view.container.textContent ?? "", /Example missing account/)
          assert.equal(Boolean(view.container.querySelector("a")), mayOpenPage(session, way.href))
        } finally { await view.unmount() }
      }
    }
    assert.equal(requests, 0)
  } finally { globalThis.fetch = originalFetch }
})
