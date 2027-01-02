---
title: "GitHub Actions Hosted Runner Guide"
created: "2026-07-30"
updated: "2027-01-02"
---

# GitHub Actions Hosted Runner Guide

This page says which GitHub machines run Labby's checks and releases, and how they cache builds.

## Runner selection

Product Linux jobs use GitHub-hosted `ubuntu-24.04` runners, with
`ubuntu-24.04-arm` for native Linux ARM64 release builds, Unix N-1
qualification, and the separate pull-request package smoke.
CI uses Linux and macOS runners only. Release jobs use the native hosted
runner for each supported target.

No product CI, release, or gate job uses a self-hosted runner or a custom runner
label. The one exception is `farm-runner-smoke.yml`, a manual infrastructure
probe that runs on a single self-hosted Linux X64 runner named at dispatch. See
[Manual Farm acceptance exception](CICD.md#manual-farm-acceptance-exception).
`scripts/ci/check_workflow_policy.py` rejects the `self-hosted` label and `ci-pool-`
labels in any other workflow.

The shared policy and the repository contract run in local hosted jobs;
the latter checks out an immutable organization-owned checker implementation.

## Rust cache behavior

Rust jobs use `.github/actions/setup-rust-kache/action.yml`. The action installs
the pinned Rust toolchain and Linux build dependencies, then selects the cache
path for the current hosted runner:

- Repository workflows deliberately clear shared MinIO credentials and use
  the GitHub Actions Cargo cache on Linux. The five Linux test archive builds
  and the macOS updater and recovery jobs on same-repository PRs also use
  [anonymous Kache reads](CICD.md) from the dedicated Labby MinIO bucket.
  Fork PRs use GitHub storage only.
- The composite retains a conditional Kache path requiring credentials,
  writable tool cache, and `KACHE_S3_PREFIX_ENFORCED=true`; repository secrets
  must not enable that path for branch-controlled PR jobs.
- Disabled caching and non-Linux callers clear the compiler wrapper; individual
  jobs may configure their own Cargo cache.
- Release jobs pass `enable-cache: "false"` and build without any cache.

The action does not depend on persistent host services or runner-local state.
Each hosted runner receives a fresh job workspace.

## Browser tests

The Gateway Admin browser job installs Chromium during the job. It installs the
required Ubuntu runtime libraries first, then verifies a real headless launch.
The browser path is `/home/runner/.cache/ms-playwright` so installation and test
execution use the same location.

## Validation

Run the same checks that CI runs before changing runner configuration:

```bash
go run github.com/rhysd/actionlint/cmd/actionlint@v1.7.12
python3 -m unittest scripts/ci/test_ci_platform_policy.py scripts/ci/test_workflow_policy.py
cargo test -p labby --test ci_changed_paths --locked
git diff --check
```

Do not add a custom runner label to a product workflow. Use a GitHub-hosted
runner label that matches the target operating system and architecture.
