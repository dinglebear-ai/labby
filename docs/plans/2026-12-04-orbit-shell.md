# Orbit Shell Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace Gateway Admin's sidebar and top bar with the Orbit shell, which has:
- a bottom glass dock with five spaces
- pages shown in a glass sheet
- an animated backdrop
- a live map on Home with two modes: Gateway (clients → core → servers) and Fleet (devices → agents → core → servers)

The backend gains what the fleet mode needs. Every existing page, route, capability gate and palette action keeps working.

**Architecture:**
- **Shell chrome:** `ConsoleShell` keeps its provider and children contract, and swaps `ConsoleSidebar` and the topbar for floating chrome, `OrbitDock` and `OrbitSheet`. The space model regroups the existing `nav-model.ts` entries, so there are no new routes.
- **Maps:** both are SVG drawn from pure layout functions.
- **Backend, a derived read-only view with no new tracker, service or action:**
  - the in-memory client registry behind `gateway.clients.list` records each client's network origin
  - `usage.db` records the origin and verified OAuth client per call
  - `gateway.usage.metrics` gains an opt-in, bounded client-to-upstream breakdown

**Tech Stack:** Next.js 16 static export, React 19, Tailwind 4, `components/ui` (shadcn, Aurora registry), `node:test` with happy-dom through `tsx`, Playwright browser tests against `out/`. Rust: `labby-runtime` client registry, `labby-gateway` usage store (rusqlite) and gateway actions, `labby` MCP server.

**Spec:**
- Orbit prototype, the source of layout, copy, motion and the fleet interaction: https://claude.ai/artifact/MYtNCFhX1RVxwU7v3yNn9M, page `orbit`, file `Prototype-Orbit.dc.html`. The fleet branch starts at "fleet" in the map code.
- Shell notes: Design System artifact https://claude.ai/artifact/51m873xQ6JJTkryTasXi78 (`01-shell.md`, `02-navigation-map.md`).
- Tokens: the [Aurora contract](../DESIGN.md).

## Global Constraints

### Tokens and styling
- Colours, fonts, radii, z-index and easing come from variables in `apps/web/app/globals.css`:
  - `--aurora-*`, `--font-*`
  - `--radius-1` (14px), `--radius-2` (18px), `--radius-3` (22px), `--radius-pill`
  - `--z-sidebar` (30), `--z-popover` (40), `--z-modal` (50), `--z-toast` (60)
  - `--motion-ease-out`
- The prototype's own alpha values stay inside one class each:
  - `.orbit-glass`: `background: rgba(16,35,48,.68); border: 1px solid rgba(103,203,250,.16); backdrop-filter: blur(22px) saturate(1.3); box-shadow: 0 30px 80px rgba(0,0,0,.5), inset 0 1px 0 rgba(255,255,255,.06)`
  - `.orbit-dock-btn` hover `rgba(41,182,246,.1)`; current `rgba(41,182,246,.16)` with `inset 0 0 0 1px rgba(41,182,246,.35)`

### Dependencies and tooling
- No new npm or Cargo dependencies. Draw with SVG and animate with CSS keyframes. No SMIL, because reduced motion cannot stop it. No framer-motion and no d3.
- Before writing Next.js code, run `pnpm install --frozen-lockfile` in `apps/web` (node_modules may be absent in a fresh worktree). Then read the relevant guide in `apps/web/node_modules/next/dist/docs/`, as `apps/web/AGENTS.md` requires, especially for `next/dynamic` and `useSearchParams`.
- Toolchain: Node 22.x (`engines`) and pnpm 9.15.9 (`.mise.toml`). Run frontend commands from `apps/web`. One unit test file: `pnpm exec tsx --test <file>`. Browser tests (`pnpm test:browser`) build their own mock-data export, so don't run `pnpm build` before them.

### Navigation
- No new routes or pages. The prototype-only pages are out of scope: Imports, Clients, Capabilities, Routes, Virtual servers, Code Mode, Artifacts, Bundles, Sources, Publishing, Jobs, Uploads, Definitions, Files and Host.
- Spaces, in dock order:

  | Space | Key | Items (existing routes) | Also resolves |
  | --- | --- | --- | --- |
  | Home | 1 | Overview `/` | |
  | Gateway | 2 | Gateway `/gateways`, Browsers `/browsers` | `/gateway`, `/tools` |
  | Catalog | 3 | Discover `/depot`, Create, Library, Administration | `/skills`, `/loadouts`, `/snippets` |
  | Workspace | 4 | Agents, Tasks, Dev Containers, Stash | `/projects` |
  | Observe | 5 | Activity `/usage`, Logs, Traces | |

  `/settings*`, `/docs` and `/design-system` belong to no space. The sheet titles them "Settings", "Docs" and "Design system" and shows no pills.
- Shortcuts:
  - **Spaces:** meta **or** ctrl + 1–5, as the sidebar binds today.
  - **Phoenix:** meta/ctrl + J.
  - **Logs:** ctrl + ` goes to `/logs`.
  - **Shortcuts dialog:** `?`.
  - **Palette:** ⌘K, unchanged.
  - **Esc:** closes the sheet.
  - **Settings:** no shortcut, because Chrome on macOS takes ⌘,. It stays reachable from the dock and the palette.
- `NEXT_PUBLIC_MOCK_DATA === 'true'` shows every space unfiltered, as `console-sidebar.tsx:628-633` does today. The browser tests depend on this.

### Geometry
- Breakpoint: `(max-width: 900px)` is mobile, the existing breakpoint. Desktop is > 900px.
- **Desktop:**
  - **Brand mark:** top-left, at left 24px, top 22px. It is the wordmark plus the realm badge and links to `/depot`, as today.
  - **Command pill:** centred, top 22px, 440×46, `--radius-1`.
  - **Top-right cluster:** right 24px, top 22px, holding `ConsoleStatusStrip`, `ConsoleNotifications`, `WorkspaceSwitcher` and `AccountMenu`.
  - **Sheet:** `orbit-glass`, `--radius-3`, top 84px, bottom 96px, left 24px, right 24px. While Phoenix is docked, right is `calc(min(420px, 36vw) + 24px)`. Phoenix docks on the right; that is existing behaviour and is kept. The sheet moves on `right` over 500ms with `--motion-ease-out`.
  - **Dock:** centred, bottom 24px, padding 6px, `--radius-2`. Buttons are 44px high with `--radius-1`.
  - **Inspector:** top 84px, width 344px, right 24px, or `calc(min(420px, 36vw) + 24px)` while Phoenix is docked.
- **Mobile:**
  - The dock is a full-width bottom bar showing icons only.
  - The sheet fills from 64px down to 72px above the bottom.
  - The command pill shrinks to an icon button.
  - No map is mounted.
- Z-order:
  - backdrop 0
  - map 1
  - sheet 10
  - inspector `--z-sidebar`
  - chrome and dock `--z-popover`
  - palette and dialogs `--z-modal`
  - toasts `--z-toast`

### Map encoding (shared by both modes)
- Core: at `(width*0.62, height*0.52)`.
- Orbit radius = `150 + 210 * clamp01(log10(ms/30) / log10(2000/30))`. A disconnected server sits at 372. A server with unknown latency uses 300 ms.
- Orb radius = `8 + 12 * sqrt(calls / maxCalls)`, or 8 when `maxCalls` is 0.
- Traffic-share donut: r = 58 around the core. Arcs are proportional to calls and the list is empty when total calls are 0.
- Latency rings: 30 ms, 100 ms, 300 ms, 1 s and 2 s, labelled at −118°.
- Servers: over −80° to 80°, sorted by name so positions stay stable between polls.

### Data rules
- The map must not trigger `gateway.status` (catalog warming), so use `useGateways(true, false, false)`. It must not call `useOverviewRuntime()`, which also starts `/health` and a 5 s host-metrics sample. Use the extracted `useConnectedClients()` (Task 7).
- The maps read admin-only actions (`gateway.clients.list`, `gateway.usage.metrics`). Mount a map only when `authority.capabilities` includes `platform.manage`, or in mock mode. Otherwise `/` opens with the sheet open. Mounting the map in the shell bypasses `CapabilityRouteBoundary`, so this check is required.
- **Network origin** is the peer IP as text, or `local` for stdio, in-process, Unix-socket and loopback peers. It is descriptive and never authority, like `client_name`:
  - shown only through admin-only actions
  - held in memory by the client registry
  - persisted in `usage.db` (mode 0600) under its existing 30-day retention
  - the first `X-Forwarded-For` hop is used only when `api.trust_forwarded_headers = true`, and that value is client-supplied
- Fleet vocabulary: do not add `fleet`, `device` or `node` actions or modules in Rust. Retired Fleet/device-runtime code must not return (`AGENTS.md`, `crates/labby/src/dispatch/AGENTS.md`). Rust fields are named `network_origin` and `client_edges`. "Device" and "Fleet" are UI labels only.

## Deliberate removals (state them in the PR description)

The sidebar's personalisation goes away with the sidebar:
- collapse rail
- section fold
- pinning
- item and section drag order
- the storage-unavailable toast
- the "N servers · N tools" context lines, which `ConsoleStatusStrip` still shows in the top-right cluster
- the mobile navigation drawer, which the bottom dock replaces

The orphaned localStorage keys are left in place, with no clean-up code: `labby-sidebar-collapsed-v2`, `labby-nav-pinned`, `labby-nav-folded`, `labby-nav-order-v2`, `labby-nav-sections-v4`.

## Out of scope

| Prototype feature | Reason |
| --- | --- |
| Device hostnames and names | MCP `clientInfo` carries no host. A device is identified by network origin. |
| Per-session agents on HTTP | HTTP MCP is stateless (`NeverSessionManager`, no `Mcp-Session-Id`). An agent is one client-registry row: actor, client, version, OAuth client and origin. |
| "Revoke this device" and "End session" actions in the inspectors | There is no per-device credential and no HTTP session to end. The inspectors link to existing pages instead. |
| Activity hour scrubbing, Discover galaxy | Follow-ups once the maps ship. |
| Palette schema forms via `/v1/palette/*` | The current palette already prompts for parameters and confirms destructive actions through `/v1/catalog`. |

## Review Focus

1. **Behind SWAG with `trust_forwarded_headers` off,** every remote client has SWAG's IP. The fleet map then shows one device for all remote clients, without crashing or merging rows across different origins. It is tested in Task 9. The PR notes the TOOTIE config change.
2. **A member without `platform.manage` or `audit.read`:**
   - empty spaces are hidden (Task 2)
   - their keys do nothing (Task 5)
   - `/` shows the sheet, not a map that would fail (Task 8)
3. **Zero traffic, all servers offline, or a usage row whose client is not in the registry** (the registry is lost on restart): the maps still draw, no `NaN` reaches SVG attributes, and the orphan row still becomes an agent node. Tested in Tasks 8 and 12.
4. **Typing in an input, a menu or the palette:** shortcuts and Esc do nothing, and Depot's Escape (`depot-page-content.tsx:370`, which calls `preventDefault`) wins. Tested in Task 5.
5. **Workspace switch:** `AuthBootstrap` remounts the shell under a new `SWRConfig` key (`auth-bootstrap.tsx:69`), so the maps never show the previous workspace's nodes. Tested in Task 12.

---

### Task 1: Per-upstream average latency in usage metrics

**Files:**
- Modify (Rust):
  - `crates/labby-gateway/src/usage/query.rs:109` (`UsageUpstreamCount`)
  - `crates/labby-gateway/src/usage/store.rs:748-749`
  - `crates/labby-gateway/src/gateway/types.rs:409` (`GatewayUsageUpstreamCount`)
  - `crates/labby-gateway/src/gateway/manager/usage.rs:131`
- Modify (web):
  - `apps/web/lib/types/metrics.ts:248` (`UpstreamUsage`)
  - `apps/web/lib/dashboard/gateway-usage-adapter.ts:103,202`
  - the mock path in `apps/web/lib/api/metrics-client.ts:392-402`
- Test:
  - `store.rs` `mod tests`
  - `apps/web/lib/dashboard/gateway-usage-adapter.test.ts`
  - `apps/web/lib/api/metrics-client.test.ts`

**Interfaces:**
- Produces:
  - Rust `avg_elapsed_ms: f64` on both structs, `#[serde(default)]` on the view. The structs derive `PartialEq` only, so `f64` is fine.
  - TS `UpstreamUsage.avgMs?: number`. The key is **omitted** when the backend value is absent, so the strict `deepEqual` at `gateway-usage-adapter.test.ts:65` keeps passing.

- [ ] **Step 1: Write the failing Rust test** `metrics_upstreams_report_average_elapsed_ms`:
  - record two `github` calls (`elapsed_ms` 100 and 300) and one `linear` call (50)
  - assert `github` has `calls == 2` and `avg_elapsed_ms == 200.0`
  - assert `linear` has `avg_elapsed_ms == 50.0`
- [ ] **Step 2:** Run `cargo nextest run -p labby-gateway --all-features metrics_upstreams_report_average_elapsed_ms`. It should FAIL to compile.
- [ ] **Step 3: Implement.**
  - Add `TOTAL(elapsed_ms) / COUNT(*)` as column 3 of the `GROUP BY upstream_name` statement.
  - Thread the field through to the view (only `store.rs:749` and `usage.rs:131` construct these).
- [ ] **Step 4:** Run the test, then `cargo nextest run -p labby-gateway --all-features usage::`. Both should PASS.
- [ ] **Step 5: Web tests.**
  - Adapter: `maps upstream avg_elapsed_ms to avgMs` (`{avg_elapsed_ms: 200}` gives `avgMs: 200`, and a missing value gives no `avgMs` key).
  - Mock: `mock upstreams carry avgMs`, the mean of each upstream's mock call latencies.
  - Implement both, then run both test files. They should PASS.
- [ ] **Step 6:** Run `just docs-generate`. Expect **no diff**: returns are emitted by name only (`action-catalog.json` `"returns": "GatewayUsageMetricsView"`). Then run `just docs-check`, which should PASS.
- [ ] **Step 7: Commit** `feat(usage): report average latency per upstream`.

### Task 2: Space model

**Files:** `apps/web/components/console/nav-model.ts` and `nav-model.test.ts`.

**Interfaces:**
- Produces:
  - `type SpaceId = 'home' | 'gateway' | 'catalog' | 'workspace' | 'observe'`
  - `interface ConsoleSpace { id: SpaceId; label: string; icon: LucideIcon; key: '1'|'2'|'3'|'4'|'5'; items: ConsoleNavItem[] }`
  - `consoleSpaces: ConsoleSpace[]`
  - `visibleSpaces(capabilities: readonly string[], stashSupported: boolean, mock: boolean): ConsoleSpace[]`. When `mock` is true it returns `consoleSpaces` unfiltered. Otherwise it drops denied items, then empty spaces, and each space keeps its own `key`.
  - `spaceForPath(pathname: string): SpaceId | null`. It checks `isNavItemActive` over space items first, then the "Also resolves" prefixes in Global Constraints.
- Icons: Home `LayoutDashboard`, Gateway `Cable`, Catalog `LibraryBig`, Workspace `Bot`, Observe `Activity`.
- `ConsoleNavItem.kbd` is removed. `tooltip` becomes `` item.tooltipDetail ? `${label} · ${tooltipDetail}` : label ``.
- Removed: `sectionOf`, which has no external consumers. `consoleNavSections` and `capabilityAwareNavSections` are removed in Task 4.
- `consoleNavItems` stays, derived from the spaces, because `app-header.tsx:34` looks up crumb icons by label.
- `capabilityForPath`, `allowsProjectBoundSessionFallback`, `isNavItemActive` and `DIRECT_ROUTE_MANIFEST` stay unchanged.

- [ ] **Step 1: Rewrite the tests at `nav-model.test.ts:35-61, 82-90, 133-140`** (accelerators, section ids, filtering) as:
  - `spaces carry keys 1-5 in dock order`
  - `every nav item belongs to exactly one space`, asserting the table
  - `visibleSpaces hides Observe for scope.read only`
  - `visibleSpaces returns every space in mock mode`
  - `visibleSpaces omits Stash when unsupported`
  - `spaceForPath maps /gateway to gateway, /skills to catalog, /projects to workspace, /settings/core to null`

  Keep the route-manifest walk (l.10-21, 111) and the member/admin reachability tests.
- [ ] **Step 2:** Run `pnpm exec tsx --test components/console/nav-model.test.ts`. It should FAIL.
- [ ] **Step 3:** Implement. Section label "Labby" becomes "Catalog". Remove the comment that references sidebar accelerators (`nav-model.ts:165`).
- [ ] **Step 4:** Run the test. It should PASS. `consoleNavSections` and `capabilityAwareNavSections` stay exported, derived from the spaces, until Task 4 deletes them together with their only consumer, `console-sidebar.tsx`. Run `pnpm lint`. It should PASS.
- [ ] **Step 5: Commit** `refactor(web): group console navigation into spaces`.

### Task 3: Brand mark, workspace switcher, account menu and Stash probe leave the sidebar

**Files:**
- Create:
  - `apps/web/components/console/account-menu.tsx`: `AccountMenu` (from `console-sidebar.tsx:286`, with its `SIDEBAR_BG` and `LabbyAvatarImage` dependencies) and a new `WorkspaceSwitcher` (behaviour from l.1087-1118)
  - `apps/web/components/console/brand-mark.tsx`: wordmark plus realm badge (from l.941-958 and colours l.643-652)
  - `apps/web/components/console/use-stash-supported.ts`: the 404 probe from l.616-626
  - `account-menu.test.tsx`, `brand-mark.test.tsx`, `use-stash-supported.test.tsx`
- Modify: `console-topbar.tsx` (imports), `console-sidebar.tsx` (re-imports the moved pieces until Task 4).

**Interfaces:**
- Produces:
  - `AccountMenu({ placement: 'topbar' })`
  - `WorkspaceSwitcher()`: a button whose accessible name is "Switch workspace", with its menu under `[data-scopemenu]` opening **downward** (`top: calc(100% + 4px)`). It keeps `switchWorkspace` and the enable/disable rules. `live-backend.browser.test.ts:153-156` depends on the name and attribute.
  - `BrandMark()`: `<a href="/depot" data-brand>` containing `[data-realm-badge]`.
  - `useStashSupported(): boolean`

- [ ] **Step 1:** Port the switcher tests (`console-sidebar.workspace.test.tsx:85,97`) and the realm-badge test (l.155) to the new files. Use the same setup: `installTestDom()`, dynamic import, `renderClient`, and `AppRouterContext`/`PathnameContext`. Add `menu opens downward` and `stash probe returns false on StashError 404`. Run them. They should FAIL.
- [ ] **Step 2:** Move the code. The switcher drops its sidebar-only dependencies (`visuallyCollapsed`, `toggleCollapsed`) and owns its `open` state.
- [ ] **Step 3:** Run the new tests and the remaining sidebar tests. They should PASS.
- [ ] **Step 4: Commit** `refactor(web): move brand, workspace switcher and account menu out of the sidebar`.

### Task 4: Dock and sheet replace the sidebar and topbar

**Files:**
- Create:
  - `apps/web/components/console/orbit-dock.tsx` and `orbit-dock.test.tsx`
  - `apps/web/components/console/orbit-sheet.tsx` and `orbit-sheet.test.tsx`
- Modify:
  - `console-shell.tsx`
  - `console-shell-context.tsx`
  - `console-topbar.tsx`, which becomes the floating chrome: `BrandMark` on the left, the command pill in the centre, and the cluster on the right. Remove the "Open navigation" button.
  - `apps/web/app/globals.css`:
    - add `.orbit-glass`, `.orbit-dock-btn` and the sheet transition
    - replace the sidebar and topbar rules inside `@media (max-width: 900px)` (from about l.1030: `aside[data-console-sidebar]` l.1079-1112, `[data-sidebar-toggle]` l.1113, `[data-mobile-menu]` l.1116-1126, topbar l.1054/1074/1166-1191) and the base rules at l.945/970 with `[data-orbit-dock]`/`[data-orbit-sheet]` rules
    - keep the `[data-crumb-parent]` ≤ 520px rule and the action-cluster overflow rule, now scoped to `[data-orbit-sheet]`
  - `apps/web/docs/gateway-console-mock-alignment.md:35`: the `ConsoleSidebar` mention
- Delete: `console-sidebar.tsx`, `console-sidebar.workspace.test.tsx`, and the `consoleNavSections`/`capabilityAwareNavSections` exports in `nav-model.ts`
- Update tests:
  - `console-geometry.test.ts`: replace the 224/58 widths, `useState(true)` and the topbar-rail assertions with the new geometry
  - `components/app-header.mobile.test.tsx`: selectors move from `header[data-topbar]` to `[data-orbit-sheet] [data-sheet-head]`
  - `scripts/retired-setup.test.mjs:19-21`: file list
  - `lib/browser/gateway-detail.browser.test.ts:763-797`: the drawer test becomes a dock test
  - `lib/browser/live-backend.browser.test.ts:701-706`: "Open navigation" becomes the dock

**Interfaces:**
- Consumes: `visibleSpaces` and `spaceForPath` (Task 2), and `BrandMark`, `WorkspaceSwitcher`, `AccountMenu` and `useStashSupported` (Task 3).
- Produces:
  - **`ConsoleShellContext`:**
    - **drops** `collapsed`, `setSidebarCollapsed`, `toggleCollapsed`, `mobileNavOpen`, `setMobileNavOpen`, `toggleMobileNav`, and the `labby-sidebar-collapsed-v2` read/write
    - **adds** `sheetOpen: boolean`, `setSheetOpen(open: boolean): void`, `inspector: React.ReactNode | null`, `setInspector(node: React.ReactNode | null): void`
    - **keeps** `phoenixDocked`/`setPhoenixDocked`, `crumbSlot`/`setCrumbSlot` and `actionSlot`/`setActionSlot`
  - `sheetOpen` resets on every pathname change. The value is `false` only when `pathname === '/'` **and** a map can mount (the map rule in Global Constraints); otherwise it is `true`. The inspector clears on a pathname change.
  - **`OrbitDock({ spaces, activeSpace })`:**
    - renders `<nav aria-label="Spaces" data-orbit-dock>`
    - each space button has `aria-current="page"` when active, a `title` such as "Gateway — ⌘2", and shows its label only when active
    - after a separator come the Logs (`/logs`), Settings (`/settings`) and Shortcuts buttons
    - every button is at least 44×44 (mobile too)
  - **`OrbitSheet({ space, title, children })`** renders `<section data-orbit-sheet aria-label={space?.label ?? title}>`:
    - **header** `[data-sheet-head]`: icon and label (or `title`), the item pills (`aria-current` from `isNavItemActive`, scrolling horizontally on mobile), the `crumbSlot`/`actionSlot` targets, and "Back to the map — Esc", which shows only when a map can mount
    - **body:** `<main data-main-scroll>` holding `CapabilityHealthBanner` and children (keep the `main` landmark)
  - **Dock click on the active space:** reopens the sheet if it is closed; otherwise it navigates to the space's first visible item.
  - **Phoenix:** keeps its existing floating trigger (`console-global-tools.tsx:498`) and right dock, so the dock has **no** Phoenix button. The existing right spacer (`console-shell.tsx:87-93`) is replaced by the sheet's `right` rule.

- [ ] **Step 1: Write failing tests.**
  - `orbit-dock.test.tsx`:
    - five spaces in order
    - the active space has `aria-current="page"`
    - a hidden space is absent
    - clicking the active space with `sheetOpen=false` sets it true
    - Logs and Settings link to `/logs` and `/settings`
  - `orbit-sheet.test.tsx`:
    - pills for the space items, with the current one marked
    - `space=null` shows `title` and no pills
    - close sets `sheetOpen` false
    - `AppHeader` breadcrumbs and actions portal into the header
    - the body is a `main` landmark
  - `console-geometry.test.ts`: the sheet uses top 84, bottom 96, left 24, and right 24 or the Phoenix-docked `calc`; the dock uses bottom 24; there are no `SIDEBAR_WIDTH` constants.
- [ ] **Step 2:** Run the three files. They should FAIL.
- [ ] **Step 3:** Implement the dock, sheet, context, chrome and CSS. Keep `ConsoleGlobalTools` dynamic-loaded.
- [ ] **Step 4: Delete the sidebar files and update the shell-coupled tests.**
  - Browser dock test at 390px:
    - the dock is visible and every button is at least 44px
    - the sheet sits above the dock
    - the pill row scrolls
    - Esc never traps focus
  - Browser desktop test at 1360px: with Phoenix docked (click "Ask Phoenix", then the dock-right control), the sheet's right edge is ≤ the Phoenix panel's left edge.
  - Run `rg -n "console-sidebar|data-console-sidebar|toggleCollapsed|mobileNavOpen|setSidebarCollapsed|data-mobile-menu|Open navigation" apps/web --glob '!node_modules'`. It should print nothing.
- [ ] **Step 5:** Run `pnpm lint`, `pnpm test` and `pnpm test:browser`. All should PASS. Run `pnpm build && pnpm test:bundle`. It should PASS: `/`, `/gateway` and `/gateways` stay ≤ 450 KiB gzip.
- [ ] **Step 6:** Run `LABBY_UI_SCREENSHOT_DIR=<scratch dir> pnpm test:browser` and view the `/gateways` screenshots at 1360 and 390 and `/` in dark and light (`gateway-detail.browser.test.ts:322-349`).
- [ ] **Step 7: Commit** `feat(web): Orbit dock and sheet replace the console sidebar`.

### Task 5: Keyboard shortcuts and the shortcuts dialog

**Files:**
- Create:
  - `apps/web/components/console/orbit-shortcuts.ts` and `orbit-shortcuts.test.ts`
  - `orbit-shortcuts-dialog.tsx`, which uses `components/ui/dialog`
- Modify:
  - `lib/command-palette-events.ts`: add `OPEN_PHOENIX_EVENT = 'labby:toggle-phoenix'`
  - `console-global-tools.tsx`: listen for the event and toggle `open`; events sent before its chunk loads are dropped
  - `console-shell.tsx`: one `keydown` listener

**Interfaces:**
- Produces:
  - `type ShortcutAction = { kind: 'space'; id: SpaceId } | { kind: 'href'; href: string } | { kind: 'phoenix' } | { kind: 'shortcuts' } | { kind: 'closeSheet' }`
  - `isEditableTarget(target: EventTarget | null): boolean`: true for `input`, `textarea`, `select` and `[contenteditable]`
  - `isInsideOverlay(target: EventTarget | null): boolean`: true inside `[role=dialog]`, `[role=menu]`, `[role=listbox]` and `[data-radix-popper-content-wrapper]`
  - `resolveShortcut(event: Pick<KeyboardEvent,'key'|'metaKey'|'ctrlKey'|'shiftKey'|'altKey'|'defaultPrevented'>, ctx: { spaces: ConsoleSpace[]; editable: boolean; overlay: boolean; sheetOpen: boolean; mapAvailable: boolean }): ShortcutAction | null`
  - `ORBIT_SHORTCUTS: ReadonlyArray<{ keys: string; label: string }>`, which the dialog renders
- Rules:
  - Everything returns `null` when `editable`, `overlay` or `defaultPrevented` is true.
  - Esc returns `closeSheet` only when `sheetOpen && mapAvailable`.

- [ ] **Step 1: Write failing tests:**
  - `meta+2 and ctrl+2 resolve to gateway`
  - `meta+5 is null when observe is hidden`
  - `ctrl+backquote resolves to /logs`
  - `? resolves to shortcuts`
  - `meta+j resolves to phoenix`
  - `nothing resolves while editable, inside an overlay, or defaultPrevented`
  - `Escape closes the sheet only when a map is available`
  - `meta+comma resolves to null`
- [ ] **Step 2:** Run the test. It should FAIL. Implement and wire it up. Run it again, then `pnpm test`. Both should PASS.
- [ ] **Step 3: Commit** `feat(web): Orbit keyboard shortcuts`.

### Task 6: Animated backdrop

**Files:**
- Create: `apps/web/components/orbit/orbit-backdrop.tsx` and `orbit-backdrop.test.tsx`
- Modify:
  - `apps/web/app/globals.css`: add the layer CSS, and extend the reduced-motion block at l.1348
  - `console-shell.tsx`: render the backdrop first

**Interfaces:**
- Produces: `OrbitBackdrop()` renders `<div className="orbit-backdrop" aria-hidden="true">` with these layers, in order:
  - `.orbit-curtain` ×2: blur 48px, `mix-blend-mode: screen`, gradients of `--aurora-accent-*`
  - `.orbit-stars` with s1/s2/s3 layers drifting at different speeds
  - `.orbit-heartbeat`: one SVG circle, r 60, animated with CSS `transform: scale(1 → 10.7)` and `transform-box: fill-box; transform-origin: center`, fading out
  - `.orbit-meteor` ×2
  - `.orbit-grain`
  - `.orbit-vignette`
- Values come from the prototype's `bg-*` and `sx-*` rules, renamed with the `orbit-` prefix.

- [ ] **Step 1: Write failing tests:**
  - `backdrop is aria-hidden with no focusable children`
  - a source-text check that `globals.css` sets `animation: none` for `.orbit-backdrop *` under `prefers-reduced-motion: reduce`, contains `.light .orbit-backdrop { display: none`, and that `orbit-backdrop.tsx` contains no `<animate`
- [ ] **Step 2:** Run the test. It should FAIL. Implement. Run it again. It should PASS.
- [ ] **Step 3:** Run `pnpm build && pnpm test:bundle`, which should PASS. In the Task 4 screenshots, the vignette must not dim the sheet.
- [ ] **Step 4: Commit** `feat(web): Orbit animated backdrop`.

### Task 7: Shared connected-clients hook

**Files:**
- Modify: `apps/web/components/dashboard/runtime-panels.tsx:13,48-64`
- Create: `apps/web/lib/hooks/use-connected-clients.ts` and its test
- Modify: `apps/web/lib/api/metrics-client.ts`, adding the mock

**Interfaces:**
- Produces:
  - `useConnectedClients(): SWRResponse<ConnectedClient[]>`, with the same key, `gateway.clients.list` call and 10 s refresh as today. `useOverviewRuntime().clients` now calls it.
  - `ConnectedClient` moves to `lib/types/gateway.ts` and adds `network_origin?: string | null` and `user_agent?: string | null` (Task 9).
  - In mock mode, `fetchConnectedClients()` returns rows derived from `MOCK_AGENTS` (`metrics-client.ts:100-112`), using their `ips` as `network_origin`.
- `console-status-strip.tsx:53` keeps its own narrow type; this task does not change it.

- [ ] **Step 1:** Write the failing tests `useOverviewRuntime and useConnectedClients share one request` and `mock clients carry network origins from MOCK_AGENTS`.
- [ ] **Step 2:** Implement. Run the tests and the runtime-panels tests. They should PASS.
- [ ] **Step 3: Commit** `refactor(web): share the connected-clients hook`.

### Task 8: Home gateway map

**Files:**
- Create:
  - `apps/web/components/orbit/map-geometry.ts` and `map-geometry.test.ts`: the shared encoding (orbit, orb, rings, donut, server angles)
  - `apps/web/components/orbit/gateway-map-layout.ts` and `gateway-map-layout.test.ts`
  - `apps/web/components/orbit/use-gateway-map-data.ts`
  - `apps/web/components/orbit/gateway-map.tsx` and `gateway-map.test.tsx`
  - `apps/web/components/orbit/map-inspector.tsx`
  - `apps/web/components/orbit/home-map.tsx`: the mode switch, used again in Task 12
- Modify:
  - `console-shell.tsx`: mount `dynamic(() => import('../orbit/home-map'), { ssr: false })` when `pathname === '/'`, the viewport is > 900px and the map rule holds
  - `lib/hooks/use-dashboard-metrics.ts:24`: the comment now names two consumers

**Interfaces:**
- Consumes:
  - `useGateways(true, false, false).data: Gateway[]`
  - `useDashboardMetrics('1h').data`: `upstreams` with `avgMs` (Task 1), and `latency.slowest: {name: 'upstream::tool…', avg_ms}[]`
  - `useConnectedClients()` (Task 7)
  - `setInspector` (Task 4)
- Produces:
  - `map-geometry.ts`:
    - `orbitRadius(ms: number | undefined, connected: boolean): number`
    - `orbRadius(calls: number, maxCalls: number): number`
    - `latencyRings(): Array<{ ms: number; r: number; label: string }>`
    - `donutArcs(items: Array<{ id: string; calls: number }>): Array<{ id: string; start: number; end: number }>`
    - `serverAngles(names: string[]): Map<string, number>`
    - `CORE(width, height)`
  - `type MapServer = { id: string; name: string; connected: boolean; healthy: boolean; calls: number; failed: number; avgMs?: number }`
  - `type MapClient = { key: string; name: string; lastSeenAt?: string }`
  - `layoutGatewayMap({ servers, clients, width, height })`:
    - returns `{ core, servers: Array<MapServer & {x, y, orbit, r, angle}>, clients: Array<MapClient & {x, y}>, overflow: number, rings, donut }`
    - clients form a column at `x = width*0.14`, at most 8, with the rest counted in `overflow`
  - `useGatewayMapData(): { servers: MapServer[]; clients: MapClient[]; slowest: Array<{upstream: string; tool: string; avgMs: number}>; loading: boolean; error?: Error }`:
    - joins gateways to usage by `name`
    - the client key is `subject|client_name|client_version|authorized_client_id`
  - `GatewayMap({ data })`, taking the data as a prop so tests need no network.
  - `HomeMap()`, which renders `GatewayMap` for now.

- [ ] **Step 1: Write failing geometry and layout tests:**
  - `orbit radius is 150 at 30ms and 360 at 2000ms`
  - `orbit clamps outside 30-2000ms`
  - `disconnected sits at 372`
  - `unknown latency uses 300ms`
  - `orb radius is 8 at zero traffic and 20 for the busiest`
  - `no NaN for empty input or zero traffic`
  - `positions are stable when input order changes`
  - `more than 8 clients report overflow`
  - `donut arcs sum to 2π with traffic and are empty without`
- [ ] **Step 2:** Run them. They should FAIL. Implement. Run them again. They should PASS.
- [ ] **Step 3: Write failing render tests:**
  - one `<g data-server>` per server, with `aria-label` "github, 41 calls, 120 ms"
  - edges from client to core and from core to each connected server
  - a ripple element appears when a server's `calls` rises between two renders
  - clicking a server calls `setInspector`
  - the "No servers configured" empty state links to `/gateways`
  - no `NaN` in any attribute when every server is offline
- [ ] **Step 4: Implement `GatewayMap` and the server inspector.**
  - **Inspector fields:**
    - connected and healthy
    - tools exposed and discovered
    - `last_error`
    - protocol version
    - calls and failures over 1h
    - average latency
  - **Moons:** up to three of the upstream's `latency.slowest` entries (a global top 10, so it may be none), with a callout on hover.
  - **Link:** "Open server" goes to `/gateway?id=<id>`.
  - **Hero:** total calls over 1h, bottom left.
  - Run the tests. They should PASS.
- [ ] **Step 5:** Run `pnpm lint`, `pnpm test`, `pnpm test:browser` (add a check that `/` in mock mode renders `[data-server]` nodes) and `pnpm build && pnpm test:bundle`. All should PASS.
- [ ] **Step 6: Commit** `feat(web): live gateway map on Home`.

### Task 9: Network origin on connected clients

**Files:**
- Create: `crates/labby/src/api/client_ip.rs`, moving `admission_client_ip` from `api/services/browser.rs:168-185`, with its tests
- Modify:
  - `crates/labby/src/api/services/browser.rs:281`: call the moved function
  - `crates/labby/src/mcp/runtime.rs:205`: `McpRouteRuntime` gains `trust_forwarded_headers: bool`, set from `config.api.trust_forwarded_headers` in every constructor under `impl McpRouteRuntime` (l.234); tests default to `false`
  - `crates/labby/src/mcp/context.rs`: add `network_origin_from_extensions`
  - `crates/labby/src/mcp/server.rs:519-534` (`connected_client_from_discovery`) and `:578` (`observe_client`)
  - `crates/labby-runtime/src/client_registry.rs:58` (`ConnectedClient`) and `:85` (`ObservationKey`)
  - `crates/labby-gateway/src/gateway/types.rs:655` (`GatewayClientView`)
  - `crates/labby-gateway/src/gateway/manager/views.rs:86-100`
  - `docs/services/GATEWAY.md:1417-1455` (Inbound Clients) and `docs/dev/OBSERVABILITY.md:919-935`
- Test: `client_registry.rs` tests, `client_ip.rs` tests, `context.rs` tests, `gateway/manager/tests/views.rs:28`, `gateway/dispatch_tests.rs:5488-5530`

**Interfaces:**
- Produces:
  - `pub(crate) fn forwarded_client_ip(headers: &HeaderMap, trust_forwarded_headers: bool, peer: Option<SocketAddr>) -> Option<IpAddr>`. Behaviour is unchanged: the first XFF hop when trusted, otherwise the peer.
  - `pub(crate) fn network_origin_from_extensions(extensions: &rmcp::model::Extensions, transport_label: &str, trust_forwarded_headers: bool) -> Option<String>`:
    - `"local"` for a transport other than `http`, for a `Parts` without `ConnectInfo<SocketAddr>` (Unix socket), and for a loopback IP
    - otherwise the IP as text
    - `None` only when `Parts` is missing on HTTP
  - `ConnectedClient` and `GatewayClientView` gain `network_origin: Option<String>` and `user_agent: Option<String>`. Both are truncated by the existing 256-byte rule and are `#[serde(default)]`.
  - `ObservationKey::Authenticated` adds `network_origin`, so the same actor and client on two origins are two rows.

- [ ] **Step 1: Write failing tests:**
  - `client_registry`: `same actor and client from two origins are two rows`
  - `client_ip`: the moved tests, plus `first forwarded hop only when trusted`
  - `context`: `stdio is local`, `loopback peer is local`, `missing socket addr on http is local`, `remote peer without trust is the peer ip`, `remote peer with trust is the first forwarded hop`
  - `server`: `connected_client_from_discovery records origin and user agent`
  - `views`: the mapping carries both fields
- [ ] **Step 2:** Run `cargo nextest run -p labby-runtime --all-features client_registry` and `cargo nextest run -p labby --all-features client_ip context connected_client`. They should FAIL.
- [ ] **Step 3:** Implement. `observe_client` reads `User-Agent` from `Parts.headers`.
- [ ] **Step 4:** Run the same commands plus `cargo nextest run -p labby-gateway --all-features views dispatch_tests`. All should PASS.
- [ ] **Step 5:** Update the two docs with the network-origin rules from Global Constraints, including the note about SWAG and `trust_forwarded_headers`. Run `just docs-generate` (expect no diff) and `just docs-check` (PASS).
- [ ] **Step 6:** Run `bash scripts/check-feature-slices.sh`, because `connected_client_from_discovery` is `#[cfg(feature = "gateway")]`. It should PASS.
- [ ] **Step 7: Commit** `feat(gateway): record each connected client's network origin`.

### Task 10: Usage store v4 records origin and OAuth client per call

**Files:**
- Modify:
  - `crates/labby-gateway/src/usage/store.rs`: `SCHEMA_VERSION` from 3 to 4 at l.27; add `migrate_v4` after `migrate_v3` (l.386), same pattern; the migration chain at about l.350; `record_call` inserts the two columns
  - `crates/labby-runtime/src/usage_actor.rs:15` (`UsageAttribution`)
  - `crates/labby/src/mcp/context.rs:69` (`request_usage_attribution`)
  - `crates/labby/src/dispatch/tasks.rs:775`: Agent Tasks set `network_origin = "local"`
  - tests pinning `user_version` 3: `crates/labby/src/durable_state.rs:1287,1337`
  - `docs/dev/OBSERVABILITY.md`: usage columns

**Interfaces:**
- Produces:
  - `upstream_calls.network_origin TEXT CHECK(network_origin IS NULL OR length(network_origin) <= 64)`
  - `upstream_calls.authorized_client_id TEXT CHECK(authorized_client_id IS NULL OR length(authorized_client_id) <= 512)`
  - `UsageAttribution.network_origin: Option<String>` and `UsageAttribution.authorized_client_id: Option<String>`, both `#[serde(default)]`
  - MCP attribution fills them with `network_origin_from_extensions` (Task 9) and `authorized_client_id_from_extensions`.
- Downgrade: a binary built before this change refuses a v4 `usage.db` (`store.rs:301`). The PR states this, and deploys back up `usage.db` first.

- [ ] **Step 1: Write failing tests:**
  - `migrate_v4_adds_origin_columns_to_a_v3_database`: create the v3 schema, open the store, and assert both columns exist and `user_version == 4`
  - `record_call_persists_network_origin_and_authorized_client`
  - `oversized origin is rejected by the check constraint`
  - `request_usage_attribution carries origin and azp`, in `context.rs`
- [ ] **Step 2:** Run `cargo nextest run -p labby-gateway --all-features usage::` and `cargo nextest run -p labby --all-features usage_attribution durable_state`. They should FAIL.
- [ ] **Step 3:** Implement, and update the two `durable_state.rs` assertions to 4.
- [ ] **Step 4:** Run the same commands. They should PASS.
- [ ] **Step 5: Commit** `feat(usage): record network origin and OAuth client per call`.

### Task 11: Client-to-upstream breakdown in `gateway.usage.metrics`

**Files:**
- Modify:
  - `crates/labby-gateway/src/usage/query.rs:42`: `include_client_edges: bool` next to `include_upstream_timeseries`, plus the result struct
  - `crates/labby-gateway/src/usage/store.rs`: the query, next to the timeseries block at about l.751
  - `crates/labby-gateway/src/gateway/params.rs:261`
  - `crates/labby-gateway/src/gateway/catalog.rs:663`: param description
  - `crates/labby-gateway/src/gateway/manager/usage.rs:71`
  - `crates/labby-gateway/src/gateway/types.rs:457`
- Regenerate: `docs/generated/`, where the params schema changes

**Interfaces:**
- Produces:
  - `GatewayUsageClientEdge { inbound_actor: Option<String>, client_name: Option<String>, client_version: Option<String>, authorized_client_id: Option<String>, network_origin: Option<String>, agent_id: Option<String>, upstream: String, calls: i64, failed: i64, avg_elapsed_ms: f64 }`
  - `GatewayUsageMetricsView.client_edges: Option<Vec<GatewayUsageClientEdge>>` and `client_edges_truncated: Option<bool>`, both `skip_serializing_if = "Option::is_none"` and present only when `include_client_edges` is set
- Query:
  - one `GROUP BY` over the six identity columns plus `upstream_name`, under the existing `usage_where_clause` (window, filters, `allowed_upstreams` scope)
  - `ORDER BY calls DESC LIMIT 501`; keep 500 and set `truncated` when 501 come back
  - the same read snapshot as the totals

- [ ] **Step 1: Write failing tests:**
  - `client_edges_are_opt_in`
  - `client_edges_group_by_client_origin_and_upstream`: two origins and one client give two edges with correct calls, failures and average
  - `client_edges_respect_allowed_upstreams_scope`
  - `client_edges_truncate_at_500`
  - a dispatch test that `gateway.usage.metrics` with `include_client_edges: true` returns `client_edges` and still `requires_admin`
- [ ] **Step 2:** Run `cargo nextest run -p labby-gateway --all-features client_edges`. It should FAIL. Implement. Run it again. It should PASS.
- [ ] **Step 3:** Run `just docs-generate`, review the params diff (the new boolean only), then `just docs-check`. It should PASS.
- [ ] **Step 4: Commit** `feat(usage): optional client-to-upstream breakdown in usage metrics`.

### Task 12: Fleet map

**Files:**
- Create:
  - `apps/web/lib/fleet/fleet-model.ts` and `fleet-model.test.ts`
  - `apps/web/components/orbit/fleet-map-layout.ts` and `fleet-map-layout.test.ts`
  - `apps/web/components/orbit/use-fleet-map-data.ts`
  - `apps/web/components/orbit/fleet-map.tsx` and `fleet-map.test.tsx`
- Modify:
  - `apps/web/lib/api/metrics-client.ts`: `fetchClientEdges` and its mock
  - `apps/web/lib/types/metrics.ts`: `ClientEdge`
  - `components/orbit/home-map.tsx`: the mode toggle
  - `components/orbit/map-inspector.tsx`: device and agent views
  - `apps/web/lib/app-command-palette.ts:49-134`: a "Fleet map" item linking to `/?map=fleet`

**Interfaces:**
- Consumes: `useConnectedClients()` (Task 7), `useGateways(true, false, false)`, the `map-geometry.ts` functions (Task 8), and the Task 11 response.
- Produces:
  - **Data:**
    - `type ClientEdge = { inboundActor?: string; clientName?: string; clientVersion?: string; authorizedClientId?: string; networkOrigin?: string; agentId?: string; upstream: string; calls: number; failed: number; avgMs: number }`
    - `fetchClientEdges(window: MetricsWindow, signal?: AbortSignal): Promise<{ edges: ClientEdge[]; truncated: boolean }>` calls `gateway.usage.metrics` with `include_client_edges: true`. In mock mode it derives edges from `MOCK_AGENTS` and the mock stream.
  - **Model:**
    - `agentKey(row) = [subject|inboundActor, clientName, clientVersion, authorizedClientId, networkOrigin ?? 'unknown'].join('|')`. The registry `subject` and usage `inbound_actor` are the same redacted actor tag.
    - `type FleetDevice = { id: string; label: string; origin: string; userAgents: string[]; calls: number; agentIds: string[] }`. The label is `Gateway host` for `local`, `Unknown origin` for `unknown`, and the IP otherwise.
    - `type FleetAgent = { id: string; deviceId: string; label: string; version?: string; subjectTag?: string; authorizedClientId?: string; lastSeenAt?: string; calls: number; servers: Array<{ upstream: string; calls: number }> }`. The label is `clientName ?? agentId ?? 'Unknown client'`.
    - `buildFleetModel({ clients: ConnectedClient[]; edges: ClientEdge[]; servers: MapServer[] }): { devices: FleetDevice[]; agents: FleetAgent[]; servers: MapServer[]; links: Array<{ agentId: string; upstream: string; calls: number }> }`. Agents are the union of registry rows and edge rows. An edge whose client is not in the registry still makes an agent. A link to an unknown upstream is dropped.
    - `fleetHighlight(model, selection: { kind: 'device'|'agent'|'server'; id: string } | null): { devices: Set<string>; agents: Set<string>; servers: Set<string> } | null`. It traces in both directions: device → its agents → their servers, and server → agents calling it → their devices.
  - **Layout:** `layoutFleetMap(model, { width, height, layers: { devices: boolean; agents: boolean; servers: boolean } })` places:
    - devices in a column at `x = width*0.08`
    - agents in a column at `x = width*0.26`
    - the core and server orbits from `map-geometry.ts`
    - device glow scaled by calls, and agent and server orbs by the orb rule
    - the donut showing each agent's share
  - **Component:** `FleetMap({ data })` provides:
    - **Layer chips:** "Devices", "Agents" and "Servers" with counts and `aria-pressed`.
    - **Callouts:**
      - Clicking a device shows "AGENTS ON THIS DEVICE" below it.
      - Clicking an agent shows "<NAME> IS CALLING" with calls per upstream at `left: 66px; top: 112px`.
    - **Inspectors:**
      - Device: origin, user agents, OAuth clients, the servers it reaches, its agents with calls, and calls this hour.
      - Agent: device, version, subject tag, OAuth client, last seen, and its servers with calls.
      - Links: "Open activity" goes to `/usage`, and a server links to `/gateway?id=`.
      - There are no revoke or end-session buttons.
  - **Mode switch:** `HomeMap()` reads `useSearchParams().get('map') === 'fleet'` and shows a "Gateway | Fleet" segmented control that calls `router.replace('/?map=…')`.

- [ ] **Step 1: Write failing model tests:**
  - `groups agents by origin into devices`
  - `local origin is labelled Gateway host`
  - `edge without a registry row still becomes an agent`
  - `same client on two origins is two agents on two devices`
  - `links to unknown upstreams are dropped`
  - `fleetHighlight from a server reaches its agents and their devices`
  - `fleetHighlight from a device reaches its agents and their servers`
  - `null selection highlights nothing`
- [ ] **Step 2: Write failing layout tests:**
  - `device and agent columns sit at 8% and 26% of width`
  - `hidden layers produce no nodes or edges for that layer`
  - `no NaN with zero calls`
  - `positions are stable across input order`
- [ ] **Step 3:** Run both. They should FAIL. Implement the model and layout. Run them. They should PASS.
- [ ] **Step 4: Write failing render tests:**
  - one `[data-device]`, `[data-agent]` and `[data-server]` per node
  - clicking a device dims the others (`data-dim`) and shows the callout
  - layer chips toggle `aria-pressed` and remove a column
  - "Gateway | Fleet" updates the URL
  - **Review Focus 5:** when the data prop changes to a new workspace's rows, no old node ids remain
- [ ] **Step 5:** Implement. Run the tests. They should PASS. Run `pnpm lint`, `pnpm test` and `pnpm test:browser` (add a check that `/?map=fleet` in mock mode renders `[data-device]` and `[data-agent]`). Run `pnpm build && pnpm test:bundle`. All should PASS.
- [ ] **Step 6: Commit** `feat(web): fleet map of devices, agents and servers`.

### Task 13: Documentation and final verification

**Files:**
- Modify `docs/DESIGN.md`:
  - l.242: the `nav-bg` tone now describes the dock
  - "Layout" (l.316): describe the floating chrome, dock, sheet, inspector and maps, with geometry and z-order from Global Constraints
  - l.384: the layering order now reads backdrop, map, sheet, inspector, chrome and dock, modal, toast

- [ ] **Step 1:** Update the three sections to describe the shipped behaviour.
- [ ] **Step 2:** In `apps/web`, run `pnpm install --frozen-lockfile`, `pnpm lint`, `pnpm test`, `pnpm test:browser`, and `pnpm build && pnpm test:bundle`. At the root, run `just check`, `just lint`, `just test` and `just docs-check`. All should PASS.
- [ ] **Step 3:** Run `rg -n "rgba\(" apps/web/components/console apps/web/components/orbit`. Every hit must sit inside the Global Constraints classes or be a token.
- [ ] **Step 4: Commit** `docs: describe the Orbit shell`.
- [ ] **Step 5: PR description.**
  - List the deliberate removals and the `usage.db` v4 downgrade note.
  - Note the TOOTIE operator step: set `api.trust_forwarded_headers = true`, behind SWAG, so origins are real client IPs.
  - Give line counts by area (Rust, web production, tests, CSS, docs), as the repo's PR rules require past 1,000 lines.
