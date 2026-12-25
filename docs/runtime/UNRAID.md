---
title: "Unraid Plugin"
created: "2026-07-30"
updated: "2026-12-25"
---

# Unraid Plugin

`unraid/` packaged labby as a classic Unraid webGUI plugin (`.plg`): a native,
rc.d-managed process with no Docker and no systemd on the host (Unraid does not
run one). The plugin sources left this repository in #845, so this page is the
record of how the published plugin works. It is a separate deployment target
from the [gateway host](./HOST_GATEWAY.md).

Published plugin versions also offer an optional Incus-backed mode that pins the
image from Labby release `v1.8.5`. That release is no longer on GitHub, and Labby
no longer supports the mode.

## Why a native plugin

The `.plg` path exists because "installable as an Unraid plugin" specifically means the classic
`.plg`/Plugins-tab mechanism, and because labby is a single, dynamically
linked (glibc) binary with no bundled shared libraries and its own embedded
admin web UI — it does not need container isolation or a companion frontend
service.

Empirically verified on real hardware (Unraid 7.3.1, glibc 2.43): the
`lab-x86_64-unknown-linux-gnu.tar.gz` release binary runs unmodified —
`ldd` resolves cleanly (libc, libgcc_s, libm only) and `labby serve` fully
bootstraps. The binary's max required symbol version is `GLIBC_2.39`, well
under Unraid's `2.43`. No musl/static build is needed for this to work.
(This was a one-off binary-compatibility check on a production NAS, done
before plugin development started. All later end-to-end plugin testing —
install/start/stop/settings-form/OAuth-login flows — moved to a dedicated
test box, `tower` (Unraid 7.3.2); see "Validated end-to-end" below.)

## Runtime

The gateway runs as the bare rc.d process described above. It **cannot run most
stdio MCP servers**: Unraid's bare host ships neither `npx`/Node nor
`uv`/Python, which is what most community MCP servers are distributed as. Use it
for the core gateway API, catalog, and Code Mode surfaces that do not need a
host toolchain.

## Layout

```text
docs/assets/brand/icon.svg                    brand mark (dinglebear-ai mark system) — the CA repository icon
                                               ca_profile.xml points at, and the vector source for both PNGs below
ca_profile.xml                                 repo-root Community Applications repository profile
unraid/
  labby.plg                                    plugin manifest (installed via Unraid's Plugins tab)
  ca/labby.xml                                 Community Applications plugin template (see "Community Applications" below)
  source/usr/local/emhttp/plugins/labby/
    labby.cfg                                  default config template (flash-persisted copy is the source of truth once installed)
    images/labby.png                            460px brand avatar — Plugins page (PLUGIN icon attr), Settings panel grid (Icon=), and the CA <Icon> URL
    icons/labby.png                             64px favicon cut — webGUI tab_title() renders Tag=".png" from icons/ at 18px
    Labby.page                                  status + settings form (SERVICE/LABBY_DIR/HTTP_HOST/HTTP_PORT/...) plus native gateway reload/upstream controls
    LabbyDashboard.page                         dependency-free Main/Dashboard tile for live aggregate gateway health
    include/dashboard-status.php                authenticated status endpoint used only by the dashboard tile
    scripts/rc.labby                            start/stop/restart/status
    scripts/labby-preflight.sh                   read-only glibc/binary sanity check; rc.labby refuses to start if this fails
    event/disks_mounted                          array-start hook — calls rc.labby start
    event/unmounting_disks                       array-stop hook — calls rc.labby stop
```

`labby.plg` does not bundle a `.txz`/Slackware package. labby is one binary
with no extra libs, so the `.plg` downloads the existing GitHub Release
tarball directly (the same asset `scripts/install.sh` consumes) plus each
small companion file under `source/`, each pinned by its own `<MD5>` entity.

## Persistence model (Unraid boots into RAM from a flash drive)

- **Persistent config**: `/boot/config/plugins/labby/labby.cfg` (flash).
  Seeded once at install, never overwritten if already present. Edit
  `SERVICE=enabled` here to autostart on array start.
- **Runtime OS files**: `/usr/local/emhttp/plugins/labby/*` (RAM). Rebuilt
  fresh from the flash-cached tarball + `source/` files on every boot.
- **Native gateway state** (`auth.db`, `access.db`, `config.toml`, and the MCP
  bearer token): `rc.labby` sets `HOME=$LABBY_DIR`, so the normal state root
  is `$LABBY_DIR/.labby`, not `LABBY_DIR` itself. `LABBY_DIR` defaults to
  `/mnt/user/appdata/labby` (array,
  survives reboots — the same convention every Unraid Docker app's appdata
  mount already uses). `rc.labby` exports `HOME`/`XDG_*` to point there
  instead of root's RAM-only `/root`.
  Labby creates `.labby` owner-only. If it already exists it must belong to the
  user that runs Labby (root under `rc.labby`) and must not be writable by group
  or others, or `labby serve` refuses it. `/boot` holds only the plugin's own
  settings: Labby refuses it as a state root.

## Settings page conventions

`Labby.page` is the complete Labby-for-Unraid control plane, rendered
directly inside Settings > Labby. Its Overview, Gateway, and Settings tabs
match the original Labby-for-Unraid design mock while remaining a native
`.page`; there is no iframe, separate route, mock dataset, or standalone
settings application. (That mock — `Labby for Unraid.html` — and its
fidelity-QA record `design-qa.md` were removed from the repo root once the
implementation matched them. Both are still retrievable from git history —
`git show 59699f459:"Labby for Unraid.html"` — if the visual source is ever
needed again.) Status cards and counts come from `rc.labby` plus the live
gateway catalog. Gateway controls expose reload, filter,
add-HTTP/add-stdio, enable/disable, remove, and stale-process cleanup
actions. Settings owns SERVICE, LABBY_DIR, HTTP_HOST, and HTTP_PORT from
`labby.cfg`, with backup-first atomic persistence.

`LabbyDashboard.page` adds a native Main > Dashboard tile. It polls
`include/dashboard-status.php` every 15 seconds for service/runtime state,
connected versus enabled upstream counts, exposed tool totals, and connection
errors. The endpoint is served behind the normal webGUI session and returns
aggregates only: upstream names, URLs, commands, environment keys, credentials,
logs, and tool arguments are never included. Set
`DASHBOARD_WIDGET_ENABLE="false"` in Settings to hide the tile without
disabling the gateway.

Gateway actions run the host plugin binary against `LABBY_DIR`. The visual shell
uses the same role patterns and theme contract as the components under
`~/workspace/upstream/unraid-api/unraid-ui`, adapted to the classic Unraid
PHP/Markdown runtime that actually hosts third-party plugin pages.
The markup conventions were reverse-engineered from a live Unraid 7.3.x
install's own pages (`/usr/local/emhttp/webGui/DateTime.page`,
`dynamix.my.servers/Connect.page`) and cross-checked against
`~/workspace/upstream/unraid-api` (which shares the same theme-token
contract with the classic webGUI via `Theme--white/black/gray/azure`, even
though its Tailwind/Vue tokens aren't directly usable from a classic
`.page`):

- **Fields**: the `_(Label)_:` / `: <input>` markdown definition-list idiom
  on a `<form markdown="1">` — Unraid's own page renderer
  (`PageBuilder.php`/`MainContent.php`) runs the whole page body through
  `Markdown()`, which turns this into a real `<dl>`. No custom wrapper divs.
- **Selects**: `mk_option($current, $value, $label)` (a core webGUI global,
  loaded unconditionally via `webGui/template.php`) — used for every
  enum-valued field (SERVICE, HTTP_HOST), matching how every real
  first-party page handles booleans/enums (no switchbutton widget; that's
  a real but unconfirmed-markup asset pulled from a separate `unraid/webgui`
  repo at dev time, not worth the risk of hand-rolling incorrectly).
- **Help text**: `<blockquote class="inline_help">` immediately after a
  field's `dt`/`dd` — wired automatically to the toolbar's "?" help toggle
  by core JS (`DefaultPageLayout.php`) that scans for this class, no extra
  markup needed on the label side.
- **Status color**: `.green-text`/`.red-text` (core classes backed by
  `--green-800`/`--red-600`), not hand-rolled hex values.
- **Buttons**: bare `<input type="submit">` — no `.btn`-style class exists
  in any genuine first-party `.page`; the core stylesheet styles submit/
  button inputs automatically.
- **Icon**: `Icon="labby.png"` + `Tag="labby.png"` — the real Labby brand
  mark (dinglebear-ai mark system, generated from the `docs/assets/brand/icon.svg`).
  Verified against a live 7.3.x install's core code: these are **two
  different resolution paths**. `Icon=".png"` (Settings panel grid, via
  `MainContent.php`'s `process_icon()`) and the plugin manager's `icon`
  attribute (`ShowPlugins.php`) both resolve from `plugins/labby/images/`,
  while `Tag=".png"` (the 18px tab-title icon, via `PageBuilder.php`'s
  `tab_title()`) resolves from `plugins/labby/icons/`. Hence two shipped
  assets: `images/labby.png` (460px avatar, dark background) and
  `icons/labby.png` (64px transparent favicon cut — the brand system's
  designated below-20px variant). A bare FontAwesome name (the pre-1.4.0
  `Icon="server"` interim) remains the fallback pattern if the PNGs are
  ever missing.

**Persistence stays custom, deliberately**: settings do *not* go through
Unraid's generic `Dispatcher.php` (`POST /update.htm` with a `#cfg` field),
even though that's the more "native" save mechanism for classic pages.
`Dispatcher.php` requires an INI `[section]`-headed config file
(`parse_ini_file($file, true)`), but `labby.cfg` is a flat, `[section]`-free
`KEY="value"` file so `rc.labby`/the event hooks can keep bash-`source`-ing
it unmodified. `Labby.page` POSTs back to itself instead and regenerates
the whole file from a template, preserving the explanatory comments.

Because `rc.labby` bash-sources `labby.cfg` verbatim, **every field is
validated server-side against a strict allowlist before being written** —
an unvalidated value containing a `"`, `$`, backtick, or newline would be
interpreted as shell syntax the next time the file is sourced, not just a
bad config value. SERVICE/HTTP_HOST are checked against an exact-match
enum (not just constrained by the `<select>`, which a crafted raw POST can
bypass), HTTP_PORT
against a numeric 1–65535 range, and LABBY_DIR against a path-character
allowlist (`^/[A-Za-z0-9_./-]+$`) with no shell metacharacters permitted at
all.

## Two version numbers, on purpose

`labby.plg` tracks two independent versions:

- `version` — the **plugin package's own version**, shown in Unraid's
  Plugins page and used for its install/update comparison. Bumped whenever
  `unraid/` packaging itself changes, even if labby's binary hasn't (e.g.
  the `1.3.0a` bump that shipped the `HTTP_HOST` default fix below).
- `labbyVersion` — the **labby release tag this plugin currently bundles**.
  Only this entity drives `tarballURL`/`tarballMD5`. Keeping it separate
  from `version` means a packaging-only fix never has to point at a labby
  release tag whose binary asset doesn't exist (or force a new labby
  release just to ship a plugin bugfix).

## Keeping the `.plg` in sync with releases

Every `<MD5>` in `labby.plg`, plus `labbyVersion`, must match what's
actually published, or Unraid's install/update either 404s or fails
checksum verification. `scripts/ci/unraid-plugin-checksums.sh` is the single
source of truth for this — it checks (default) or rewrites (`--fix`) every
entity:

```
scripts/ci/unraid-plugin-checksums.sh                                   # check only
scripts/ci/unraid-plugin-checksums.sh --fix                             # repair after editing unraid/source/
scripts/ci/unraid-plugin-checksums.sh --tag vX.Y.Z --tarball PATH       # also check labbyVersion + release tarball MD5
```

- `ci.yml`'s `unraid-plugin-check` job runs the no-args form when the
  `unraid` changed-path category is enabled, so editing `unraid/source/` without running `--fix`
  afterward fails CI immediately (this is exactly the failure mode that
  motivated the script — see git history for the `Labby.page` checksum
  drift caught and fixed during initial scaffolding).
  It checks files only when `unraid/labby.plg` is in the checkout. The plugin
  sources left this repository, so here the job reports that they are absent
  and passes.
- The `--tag`/`--tarball` form is a **manual tool, not wired into any CI
  job**. An earlier version of this PR ran it automatically from
  `release.yml` against `${{ github.ref_name }}` (the tag currently being
  released) — that was wrong on two counts, caught in review: `labbyVersion`
  intentionally pins to a specific, already-published, manually-vetted
  labby release (see "Two version numbers" above), not whatever tag is
  currently being built, so comparing it to `github.ref_name` would fail on
  every release where they legitimately differ (which is the normal case);
  and even if they matched, a freshly-built release tarball's MD5 is not
  reproducible build-to-build — GNU tar embeds each packaged file's mtime,
  so byte-identical binary content still produces a different archive hash
  on every CI run, making an automatic same-run comparison impossible to
  ever pass. Run this form by hand instead, against a tarball downloaded
  from the already-published release you're pointing `labbyVersion` at,
  whenever you deliberately bump it:
  ```
  gh release download vX.Y.Z --repo dinglebear-ai/labby -p "lab-x86_64-unknown-linux-gnu.tar.gz"
  scripts/ci/unraid-plugin-checksums.sh --tag vX.Y.Z --tarball lab-x86_64-unknown-linux-gnu.tar.gz --fix
  ```
- The `unraid-plugin-check` CI job does not auto-commit a fix; a mismatch
  fails the run and the fix must be applied locally (`--fix`) and committed
  like any other change.
- The `version` entity itself has no automated check — it's a plugin-package
  concern bumped by hand.

### Required step: tag every commit that touches `labby.plg` or `unraid/source/`

`srcURL` (every companion-file download: `labby.cfg`, `Labby.page`,
`LabbyDashboard.page`, its aggregate status endpoint, `rc.labby`,
`labby-preflight.sh`, both event hooks, and both brand PNGs) is pinned to
an immutable tag —
`unraid-v&version;` — not to `main`. This is deliberate: every file under
`srcURL` is MD5-verified against a value baked into whatever `version` is
cached on flash, and Unraid's classic `.plg` model re-downloads and
re-verifies every `<FILE>` on **every boot**, since `/usr/local/emhttp` is
tmpfs and gets wiped on reboot. If `srcURL` pointed at `main` (as it did
before `1.3.0e`), any later commit touching these files — even for a
totally unrelated packaging round — would break every already-installed
copy's next boot with an MD5 mismatch, without `version` ever having
changed for that install. `pluginURL` (the manifest URL Unraid's plugin
manager polls to detect updates) deliberately stays on `main` — that one
must always resolve to the latest content, or update detection would freeze.

After committing any change to `labby.plg` or `unraid/source/`:

```
git tag unraid-v<version>   # e.g. unraid-v1.3.0e, matching the version entity
git push origin unraid-v<version>
```

The checksum checker does not prove the remote tag exists. Publish the exact
matching tag as part of each packaging release before treating its manifest
as installable. A manifest naming a missing `unraid-v<version>` tag already
has broken companion-file URLs; fresh installs and reboot downloads can fail
immediately. Never move an existing release tag to repair changed bytes.

## Community Applications

Two files describe this repo to Community Applications, and CA reads both
from `main` — neither is covered by the `srcRef` tag pinning above, because
CA is not the plugin's own boot-time download path:

- **`ca_profile.xml`** (repo root, required there — CA looks for it at the
  root of a submitted repository, not in a subdirectory) — the *repository*
  profile: one-line overview, project page, and the repo icon. Its `<Icon>`
  points at the `docs/assets/brand/icon.svg`.
- **`unraid/ca/labby.xml`** — the *plugin* entry. Its `<PluginURL>` must
  match `labby.plg`'s `pluginURL` entity **byte-for-byte**, or the Apps-page
  install button breaks silently. Both are
  `https://github.com/dinglebear-ai/labby/raw/main/unraid/labby.plg`.

  "Byte-for-byte" is not pedantry. GitHub serves the identical `.plg` from
  both `github.com/OWNER/REPO/raw/REF/PATH` and
  `raw.githubusercontent.com/OWNER/REPO/REF/PATH`, so a mismatch here is
  invisible to every check that merely fetches the URL — but CA compares
  the two as strings. `labby.xml` used the `raw.githubusercontent.com` form
  against the `.plg`'s `github.com/.../raw/` form right up until `1.4.0`.
  `scripts/ci/unraid-plugin-checksums.sh` now expands the `.plg`'s entity
  chain (`pluginURL` → `rawURL` → `repoURL`) and string-compares the
  result, failing the `unraid-plugin-check` CI job on any drift. It
  deliberately has no `--fix` for this one: which side is wrong depends on
  whether the repo moved or the CA entry went stale, and that is a call a
  human has to make.

The Unraid version floor lives on `labby.plg`'s `PLUGIN` tag as
`min="7.0.0"`, **not** as `<MinVer>` in `labby.xml` — CA gives the `.plg`
attribute precedence and ignores the XML element when both exist, and the
attribute additionally covers direct Install-Plugin-URL installs, which CA
metadata never sees. `dynamix.plugin.manager/scripts/plugin` checks it with
`version_compare` and aborts with "installed Unraid version is too low,
require at least version 7.0.0".

The number is not arbitrary: the release binary's highest required symbol
version is `GLIBC_2.39` (confirmed with `objdump -T`), and Unraid 7.0.0 is
the first release shipping a new enough glibc — 7.0.0 has 2.40, 7.2.0 has
2.42, 7.3.x has 2.43. Unraid 6.x is below the floor and would otherwise
fail `labby-preflight.sh` at *start* time rather than install time.
Revisit this if the release build's glibc floor ever moves.

`<Support>` in `labby.xml` is redundant with the `support` attribute now
set on `labby.plg`'s `PLUGIN` tag — per the CA starter template, the `.plg`
attribute wins and the XML element is ignored when both exist. Both are set
to the same issues URL, so they cannot disagree.

Submission itself is a manual, one-time step and has **not** been done yet:
push the repo, then run **Validate** and **Scan** in the Community Apps
submit flow (`/submit`) per the
[starter template](https://github.com/unraid/unraid-community-apps-starter).
CA requires an OSI-approved license in the repo. `LICENSE` (AGPL-3.0-only,
adopted in #346 alongside separate commercial terms) satisfies this, and
`labby.xml` declares `<License>AGPL-3.0-only</License>` to match. Keep that
element in sync with `Cargo.toml`'s `license` field and the project notice in
`LICENSE` — it
is a public claim about how the listing is distributed, and nothing checks
it automatically. Do not advertise the commercial option in that element;
CA's field describes the open-source license only.

## Known gaps

- Community Applications submission has not been run — the templates are
  in place and valid, but until the `/submit` Validate+Scan flow is
  completed, install via the Plugins tab's "Install Plugin" URL field
  pointed at the raw `labby.plg` URL.
- Historical validation recorded on real hardware (tower, Unraid 7.3.2) via Unraid's
  actual `plugin` command: fresh install (checksum-verified download of
  every file), `rc.labby` start/status/ready/stop, `plugin remove
  labby.plg` uninstall (state correctly preserved), a real version-bump
  update cycle (`plugin check`/`plugin update`), the settings form's
  save-and-regenerate path (including injection-resistance testing), and a
  real Google OAuth login through the web UI (via a Tailscale Serve HTTPS
  front). **Not yet tested**: the `event/disks_mounted` and
  `event/unmounting_disks` hooks via a real array stop/start (only
  `rc.labby start`/`stop` have been invoked directly), and reboot
  persistence (the RAM-boot rebuild-from-flash-cache behavior has never
  actually been observed across a real reboot).
