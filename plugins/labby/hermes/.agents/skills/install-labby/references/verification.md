# Verification

Read `readiness.state` with an authenticated `POST /v1/setup` and `{"action": "readiness.state", "params": {}}`; neither the CLI nor MCP has it. Require current evidence for authenticated running Labby, real use by every selected external client, and an approved MCP server's exposed tool completing successfully. Configuration files, daemon health, tool listings, and successful artifact imports do not prove those steps.

Check persistence and use `labby doctor` to diagnose failures. Optional diagnostic MCP clients and Code Mode checks may help advanced deployments; they are not prerequisites for normal first use. Defer external applications only when the user chooses Labby-only use; skipping the required MCP check cannot produce full readiness. Keep failures visible and resumable.

Report exact evidence, deployment target, URLs, and authentication topology without secrets. Fixture tests and browser mocks do not establish released-artifact or production readiness. A five-minute result requires a timed cold-machine release run with real external services and all required evidence.
