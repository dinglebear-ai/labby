---
title: "Team authority architecture"
created: "2026-09-05"
updated: "2027-01-02"
status: "design"
---

# Team authority architecture

This page shows which parts of the code enforce the rules for Teams.

The normative domain and protocol rules are in
[`../access-control/MULTI_USER_AUTHORITY.md`](../access-control/MULTI_USER_AUTHORITY.md).
This document records the implementation boundaries that keep those rules
consistent across every Labby surface.

## Command and enforcement boundaries

Labby AccessStore owns identity, PlatformAdministrator, Team, membership,
Project assignment, and role-template commands. Shared dispatch receives a
typed authority context and performs policy evaluation. CLI, MCP, HTTP, Code
Mode, and web UI are adapters; none may infer a Team, translate `lab:admin`
into a role, or bypass final-boundary authorization.

## Data flow

```text
VerifiedIdentity
      |
      v
Labby AccessStore
      |
      v
AuthoritySnapshot
      |
      +--> shared dispatch --> final resource check
```

An AccessStore transaction ends before network calls, filesystem work, process
launch, or any other external effect begins.

## Change protocol

Schema and capability releases use compatibility-ordered changes:

1. consumers accept the next optional schema and advertise support;
2. producers populate it without relying on it;
3. migration/backfill completes and is verified;
4. enforcement switches to the new required semantics; and
5. obsolete fields and addresses are removed in a later release.

A mismatch is a typed incompatible/blocked state, never permissive fallback.

## Runtime objects

`AuthoritySnapshot` is immutable evidence for discovery and response shaping.
`AuthorityLease` is the short-lived execution guard. A snapshot is not a run credential. Retained runtime objects store identifiers and epochs,
not cloned membership rows.

Caches are keyed by typed owner context, Principal, relevant epoch vector, and
catalog generation. Browser cache keys use the same typed authority identity.
Changing Team/context advances a client generation; late responses from an old
generation are discarded. Global request abort registries are unnecessary:
each request owns its cancellation handle and generation check.

## Resource lifecycle integration

Library, Project, Gateway, and Stash implementations all implement the same
sequence: create with one typed owner; check owner and capability on list/get/use/mutate; increment the correct epoch on policy or
ownership changes; audit; and revalidate retained work at safe boundaries.

Each family additionally defines its own lifecycle.

## Operations

Health shows schema generation and break-glass expiry without revealing
principals or resource names. Backup/restore treats policy stores, keys, and
bootstrap generation as one restore set.

Load tests cover high-cardinality memberships, mixed Team/Personal catalogs,
revocation during long work, per-owner admission, and fair queueing. Release
evidence records the repository commit, schema/capability generations, and
enforcement mode.
