# isolation

Keeps an agent's run apart from the rest of its node (feature
`isolation`). Start in `mod.rs`: `offers` (what this node can enforce, for
`offer_node`), `choose` (the backend for a run, or why it's refused),
`Wrapper` (one run set up: wraps every command, cleans up after) and
`ready` then `Ready::start` (all of it for the worker, and the signed
`enforced` report; the run's working copy is made in between, `../worktree/`).

| File | What |
| --- | --- |
| `mod.rs` | The `Backend` trait, choosing, the run's environment, `Wrapper` |
| `macos.rs` | `sandbox-exec` profiles (`process`); a dedicated account (`account`, found, never made) |
| `linux.rs` | bubblewrap arguments and the seccomp filter (`container`); not yet tried on a real machine |
| `windows.rs` | Windows Sandbox `.wsb` (`vm`); configuration only, never ready |
| `proxy.rs` | The host filter for `ai_only` and named hosts |
| `actions.rs` | `isolation_settings`, `isolation_set`, `agent_policy`, `agent_policy_set` |

Policies, levels and `enforced` are in `blastfurnace-proto/src/policy.rs`;
who may set a policy in `blastfurnace-engine/src/apply.rs`; the server's
setting and floors in `blastfurnace-server/src/isolation.rs`. Containers,
VMs and cloud machines with a lifecycle of their own are sandboxes
(`../sandbox/`).

Tests: `tests.rs` (`cargo test -p blastfurnace-client --lib isolation::`);
on macOS, `sandbox_exec_really_blocks` runs `sandbox-exec` for real.
