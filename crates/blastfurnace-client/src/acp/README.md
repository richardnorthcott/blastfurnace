# ACP Apprentices (`acp/`)

**One job:** run coding agents that speak the Agent Client Protocol
(feature `acp`) on a node: start the agent, drive one run over JSON-RPC,
and serve its file and terminal requests inside the run's folder only.

| File | What it holds |
| --- | --- |
| `mod.rs` | Known agents, settings, starting runs, permission cards (start here) |
| `docker.rs` | Docker Agent teams: finding the program, who in the team is at work |
| `rpc.rs` | JSON-RPC 2.0 over stdio, one message per line |
| `run.rs` | One run: `initialize`, `session/new`, `session/prompt`, updates to the post |
| `scion.rs` | A Scion project in an agent's place: the same messages, answered from Scion's HTTP API |
| `sandbox.rs` | `fs/*` and `terminal/*` served to the agent, fenced to the run's folder |

Permission requests become `run_permission` card buttons (spec §5.13);
lent AI limits (`ai.lend`) apply through `../ai_lend.rs`.

**Read first:** [protocol reference: ACP Apprentices](../../../../docs/protocol/agents.md#acp-apprentices-acp)
and [SECURITY.md: ACP agents on nodes](../../../../docs/SECURITY.md#acp-agents-on-nodes).

**Tests:** `../tests_acp.rs` (a stand-in ACP agent: the test binary
started again in agent mode), `../tests_scion.rs` (a stand-in Scion hub)
and `../tests_ai_lend.rs`.
