# Brand Assets

Rendered brand assets for `labby`, plus the source needed to regenerate them.

| File | What | Consumed by |
|---|---|---|
| `icon.svg` | The mark on its tile, the source for every other size | Unraid plugin and packaging metadata, which reference this stable path |
| `icon-512.png` | The same at 512 pixels | the MCP registry entry, `server.json` |
| `labby-banner.svg` | 880x180 README header banner, letters as outlines | source of the PNG |
| `labby-banner.png` | The banner at 2x | root `README.md` and the npm package's README |
| `social-preview.png` (in `.github/`) | 1280x640 GitHub social preview card | uploaded by hand, see below |
| `social-preview.template.html` | Source for the card above | `render-social-preview.sh` |
| `render-social-preview.sh` | Renders the card to `.github/social-preview.png` | run by hand |

The mark also lives in `apps/web/public/` and `apps/web/app/favicon.ico` (browser
tabs and home screens), `apps/web/components/labby-icon.tsx` (the web UI) and
`crates/labby/src/mcp/assets/icons/` (the icon MCP clients show).

## The mark

The mark is called **Crossing**: a white line and a blue line that meet around a
pink dot. The lines carry things, and the dot is where you act.

It is drawn on a 64-unit box. The lines are 10 wide with round ends, the dot has
a radius of 7.5, and the tile's corners have a radius of 14.

| Part | Path or place | Color |
|---|---|---|
| Tile | full box | `#0f2a3d` |
| White line | `M14 25v14a11 11 0 0 0 11 11h14` | `#eaf6fc` |
| Blue line | `M25 14h14a11 11 0 0 1 11 11v14` | `#29b6f6` |
| Dot | center 32, 32 | `#f9a8c4` |

At 24px and below, use the heavier drawing of `apps/web/public/icon.svg`. Its
lines are 12 wide and its gaps fall on whole pixels at 16px.

- Keep a quarter of the mark's width free on every side.
- Don't turn, outline, recolor or shade it, and don't add a glow.
- The colors stay the same in every theme. On a busy or colored ground, use the tile.
- The wordmark is `labby` in Manrope 800 at `-0.042em`, in one ink. In text, write Labby.

Labby no longer uses the 4A Cell Matrix marks that Axon and Cortex share.

## Why the wordmark is outlined

Manrope is not installed everywhere, and an SVG with live text falls back to a
generic sans. The banner's letters are therefore outlines. The social preview
has more text, so it is a PNG rendered with the font embedded.

## Regenerating the social preview

```bash
docs/assets/brand/render-social-preview.sh
```

The script fetches the Manrope variable font, inlines it as a base64 data URI,
rasterises the template with headless Chrome at 2x, and downsamples to exactly
1280x640. It needs Chrome (or Chromium), `curl`, and `sha256sum`, plus either
Python with Pillow or `uv` on `PATH`. The script calls `sha256sum` directly;
`shasum` alone is not a substitute. The font is fetched to a temporary
directory and is never committed.

Set `OUT=` to render somewhere other than `.github/social-preview.png`, and
`CHROME=` to pick a specific browser binary.

Edit `social-preview.template.html` to change the card; the `__FONT__` token in
its `@font-face` block is the substitution point and must survive edits.

### What is pinned, and what "reproducible" means here

The font is pinned to a `google/fonts` **commit SHA** and its SHA-256 is
verified before use; a mismatch aborts without writing anything. This is not
ceremony. `curl -fL` only rejects 4xx/5xx, so any 200 response that is not a
font — an LFS pointer, a captive portal, a redirect to HTML — would otherwise
be embedded and rendered in a fallback sans, producing a card that looks
plausible, passes every check in the script, and gets committed and uploaded
unnoticed. That is precisely the failure this whole PNG-not-SVG approach exists
to prevent.

The `uv` fallback pins Pillow through `PILLOW_PIN`; a preinstalled Python
that can import Pillow is used without checking its version. **Chrome is not
pinned**: it is selected through `CHROME` or `PATH`. Rendering is therefore
not fully hermetic, and a matching Chrome version alone does not guarantee
identical bytes across environments. The recorded render used Chrome 151,
not a currently enforced browser version. Review the image as well as its
hash after browser, platform, or Pillow changes.

## Uploading the social preview — this part is manual

**Committing `.github/social-preview.png` does not change what GitHub serves.**
Nothing in CI reads that file. GitHub serves the social preview from an image
uploaded through the web UI, and there is no API or workflow that can set it.

After regenerating, upload it at **Settings → General → Social preview**, which
requires repository admin. Until then, link unfurls keep showing whatever was
uploaded last — potentially an image with long-outdated branding.

The file is kept in the repository anyway so the current card is versioned,
reviewable, and regenerable, rather than existing only inside GitHub's settings.
