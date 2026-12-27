import assert from "node:assert/strict"
import test from "node:test"
import React, { act, useState } from "react"
import { installTestDom } from "@/lib/testing/dom-install"

installTestDom()

test("each manage-mode row edits only its own draft, never saves directly", async () => {
  const { ToolExposureTable } = await import("./tool-exposure-table")
  const { renderClient } = await import("@/lib/testing/dom-test-utils")
  const changes: Array<[boolean, string[]]> = []
  let saves = 0
  let requests = 0
  const originalFetch = globalThis.fetch
  globalThis.fetch = async () => { requests += 1; throw Error("No requests in this fixture") }
  function Fixture({ manageMode, isSaving = false }: { manageMode: boolean; isSaving?: boolean }) {
    const [draft, setDraft] = useState(["example-read"])
    const names = ["example-read", "example-preview"]
    const change = (enabled: boolean, picked: string[]) => {
      changes.push([enabled, picked])
      setDraft(current => enabled ? [...new Set([...current, ...picked])] : current.filter(name => !picked.includes(name)))
    }
    return <ToolExposureTable tools={names.map(name => ({name, exposed: draft.includes(name), matched_by: draft.includes(name) ? name : null}))}
      exposureLabel="Example tools" exposeAll={draft.length === names.length} manageMode={manageMode}
      hasDraftChanges={draft.join() !== "example-read"} isSaving={isSaving} selectedRowToolNames={[]}
      currentExposedToolNames={["example-read"]} draftSelectedToolNames={draft}
      onExposeAllChange={() => assert.fail("bulk change not requested")} onManageModeChange={() => {}}
      onRowSelectionChange={() => assert.fail("selection not requested")}
      onBulkEnableSelected={names => change(true, names)} onBulkDisableSelected={names => change(false, names)}
      onSaveChanges={() => { saves += 1 }} onCancelChanges={() => {}} />
  }
  const view = await renderClient(<Fixture manageMode={false} />)
  const controls = (name: string) => [...view.container.querySelectorAll<HTMLButtonElement>(`[role="switch"][aria-label="Draft exposure for ${name}"]`)]
  try {
    assert.equal(controls("example-read").length, 0)
    await view.rerender(<Fixture manageMode />)
    assert.equal(controls("example-read").length, 2, "desktop and narrow variants")
    assert.equal(controls("example-preview").length, 2)
    assert.ok(controls("example-read").every(button => button.getAttribute("aria-checked") === "true"))
    await act(async () => { controls("example-read")[0].focus(); controls("example-read")[0].click() })
    assert.equal(document.activeElement, controls("example-read")[0])
    assert.deepEqual(changes, [[false, ["example-read"]]])
    assert.ok(controls("example-read").every(button => button.getAttribute("aria-checked") === "false"))
    await act(async () => { controls("example-preview")[1].focus(); controls("example-preview")[1].click() })
    assert.equal(document.activeElement, controls("example-preview")[1])
    assert.deepEqual(changes, [[false, ["example-read"]], [true, ["example-preview"]]])
    assert.ok(controls("example-preview").every(button => button.getAttribute("aria-checked") === "true"))
    assert.match(view.container.textContent ?? "", /Draft on/)
    assert.match(view.container.textContent ?? "", /Draft off/)
    await view.rerender(<Fixture manageMode isSaving />)
    assert.ok([...controls("example-read"), ...controls("example-preview")].every(button => button.disabled))
    await act(async () => controls("example-read")[0].click())
    assert.equal(changes.length, 2)
    assert.equal(saves, 0)
    assert.equal(requests, 0)
  } finally { await view.unmount(); globalThis.fetch = originalFetch }
})
