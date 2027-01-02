---
title: "Lab admin"
created: "2026-08-18"
updated: "2027-01-02"
---

# Lab admin

`lab_admin` is a small tool for people who add a service to Labby's code. It checks whether a service is set up completely in the repository. It doesn't manage Labby.

It is there only when it is turned on, and only over MCP: no command, web API or page offers it.

| Action | What it does |
| --- | --- |
| `onboarding.audit` | Checks the services you name against the files in the repository |
| `help` | Lists what it can do |
| `schema` | Shows what one action takes |

The lists made from the code say whether your version has it, and exactly what each action takes: [services](../generated/service-catalog.md) and [actions](../generated/action-catalog.md).

## Read more

- [Add a service](../dev/SERVICE_ONBOARDING.md)
- [How services work](../dev/SERVICES.md)
- [Where the work of an action is done](../dev/DISPATCH.md)
