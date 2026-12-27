import assert from "node:assert/strict"
import test from "node:test"
import React, { act } from "react"
import { installTestDom } from "@/lib/testing/dom-install.ts"

installTestDom()

test("a deferred failure stays visible after the console is replaced", async () => {
  const { default: AdminLayout } = await import("./(admin)/layout.tsx")
  const { AuthBootstrap } = await import("@/components/auth/auth-bootstrap")
  const { Toaster } = await import("@/components/ui/sonner")
  const { renderClient } = await import("@/lib/testing/dom-test-utils.tsx")
  const { toast } = await import("sonner")
  // Read the production element placement, without mounting the real auth
  // boundary or shell. This test may never make a logout request.
  const elements = React.Children.toArray(AdminLayout({ children: <div /> }).props.children)
  const boundary = elements.find(element => React.isValidElement<{ children?: React.ReactNode }>(element) && element.type === AuthBootstrap)
  assert.ok(React.isValidElement<{ children?: React.ReactNode }>(boundary))
  const isToaster = (element: React.ReactNode) => React.isValidElement(element) && element.type === Toaster
  const inside = React.Children.toArray(boundary.props.children).filter(isToaster)
  const outside = elements.filter(isToaster)
  const tree = (consoleVisible: boolean) => <>{consoleVisible ? <div>Console{inside}</div> : <div>Signed-out view</div>}{outside}</>
  const originalFetch = globalThis.fetch
  let requests = 0
  globalThis.fetch = async () => { requests++; throw new Error("No requests in this fixture") }
  const view = await renderClient(tree(true))
  try {
    await view.rerender(tree(false))
    assert.match(view.container.textContent ?? "", /Signed-out view/)
    const refusal = Promise.reject(new Error("Example sign-out could not be confirmed"))
    await act(async () => { await refusal.catch(error => toast.error(error.message)) })
    for (let turn = 0; turn < 20 && !document.body.textContent?.includes("Example sign-out could not be confirmed"); turn += 1) {
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)) })
    }
    assert.match(document.body.textContent ?? "", /Example sign-out could not be confirmed/)
    assert.equal(outside.length, 1)
    assert.equal(inside.length, 0)
    assert.equal(requests, 0)
  } finally {
    await act(async () => { toast.dismiss() })
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})
