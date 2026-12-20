# Agent sandboxes (`sandboxes/`)

**One job:** machines of their own for agent runs, deleted at the end
(feature `sandboxes`): providers and their limits, reserving the money,
running cloud sandboxes, and the code in and out.

| File | What it holds |
| --- | --- |
| `mod.rs` | Tables, providers (`sandbox_connect`…), what a start sends and costs, reserving, listing, stop and extend, routes for apps and nodes |
| `manager.rs` | Each sandbox's life, kept in the database: create, prepare, watch, collect, delete, charge; reconciling with the provider; spend lines |
| `boat.rs` | Boat's HTTP API |
| `code.rs` | The run's repository: an archive in, a new branch out, through the forge's API |
| `standin.rs` | A stand-in for Boat and a Gitea repository (debug builds only; isolates nothing) |

Containers on nodes are run by the node: `crates/blastfurnace-client/src/sandbox/`
(the `Provider` trait, `container.rs`, the job inside a sandbox in `job.rs`).

**Read first:** [protocol/agents.md: Sandboxes](../../../../docs/protocol/agents.md#sandboxes-sandboxes) and
[SECURITY.md: Agent sandboxes](../../../../docs/SECURITY.md#agent-sandboxes).

**Tests:** `job.rs` and `code.rs` unit tests; end to end against the
stand-in, `crates/blastfurnace-client/src/tests_sandboxes.rs`.
