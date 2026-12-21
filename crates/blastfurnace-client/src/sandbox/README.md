# Sandboxes (`sandbox/`)

**One job:** what runs an agent in a machine of its own (feature
`sandboxes`), shared by the server (cloud providers) and nodes
(containers).

| File | What it holds |
| --- | --- |
| `mod.rs` | The `Provider` trait (create, find, run, files, extend, stop, delete, charge); another cloud provider implements it beside `server/src/sandboxes/boat.rs` |
| `job.rs` | The job inside: skills, code, prompt and agent in; output, changed files and patch out, every path and size checked |
| `container.rs` | Docker and Apple's `container` tool on a node: non-root, no capabilities, limits, no mounts or ports |
| `local.rs` | The worker's side: claiming a sandbox run, doing it, saying how it went |
| `actions.rs` | The client actions (`sandbox_providers`, `agent_start` with `sandbox`…) |

**Read first:** [protocol/agents.md: Sandboxes](../../../../docs/protocol/agents.md#sandboxes-sandboxes).

**Tests:** unit tests in `job.rs`; end to end in `../tests_sandboxes.rs`;
`scripts/fake-container.sh` plays `docker` for trying a worker.
