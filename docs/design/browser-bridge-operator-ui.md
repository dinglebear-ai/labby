---
title: "Browser Bridge Operator UI"
created: "2026-08-29"
updated: "2027-01-02"
---

# Browser Bridge Operator UI

This page describes the **Browsers** page of the web console, where you approve a browser and choose which of its pages agents may use.

## Problem

The Rust browser bridge needs an operator-facing lifecycle in Labby's existing Next.js console. CLI, MCP, and raw API actions are insufficient for reviewing extension identities, granting execution consent, and understanding which live page catalog will receive a call.

## Structure and data

The `/browsers` route is a Control Plane destination. It uses only the shared authenticated `/v1/browser` service-action adapter and renders server truth:

- a compact health strip for paired, pending, observed, and enabled counts;
- pending pairing cards with extension identity and expiry;
- paired browser cards with live/offline/revoked state and revocation;
- active document cards with sanitized page identity, observed tools, catalog revision, and an explicit execution switch.

The page polls every five seconds because browser connections and page navigations change independently of operator interaction. Mutations refresh all three datasets after success.

## Interaction and safety

Pairing approval is explicit and requires the operator to enter the extension's twelve-hex-digit pairing fingerprint; approval stays disabled until the normalized input is valid. Session execution begins disabled and uses the exact backend session identity. Turning it off also cancels that page's running calls. Revocation requires confirmation and tells the operator that reconnecting requires a new pairing. Backend authorization, tuple validation, catalog membership, and stale-document rejection remain authoritative.

The UI never accepts arbitrary tool arguments or runs page tools directly. It does not display persisted page content because the bridge stores only sanitized identity and catalog metadata.

## States and accessibility

Loading, empty, populated, mutation-busy, and backend-error states are represented. Switches have page-specific accessible labels, headings label each region, and all mutations use standard Aurora focusable controls. Cards collapse to one column on narrow screens, while long extension IDs and URLs truncate or wrap without widening the viewport.

The three datasets load independently through `Promise.allSettled`; a partial
failure leaves available panels usable and displays bounded warnings. Observed
sessions use cursor-based page controls, so an empty current page does not imply
there are no sessions. A successful mutation followed by failed refresh is
reported as stale display state rather than as a failed mutation. These behaviors
live in `components/browser/browser-bridge-page.tsx` and its adjacent tests.

No new design token or primitive is introduced. The page reuses the console hero, Aurora cards, alerts, badges, buttons, switches, empty states, and confirmation dialog.
