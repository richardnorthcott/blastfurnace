# worktree

A working copy for every run on a node (feature `worktrees`): its own
folder on its own branch. Start in `mod.rs`: `prepare` (make a run's copy,
or find it again), `Copy::finish` (count what the agent left; bring an
isolated run's branch back), `remove_action` (`worktree_remove`), `tidy`
(old copies with nothing to lose) and `enter` (a run's folder and its
isolation, for something that works there beside the agent, like a
terminal).

| File | What |
| --- | --- |
| `mod.rs` | The copy's life, its record in the node's library (`worktree:<run>` in `meta`), what a removal would lose |
| `git.rs` | Git with nothing of anyone's settings; reading a copy an agent had as data (`Eye`) |
| `config.rs` | `worktrees.json`, the node's own settings |
| `include.rs` | `.worktreeinclude` |

Two rules to keep: never run Git inside a copy once an agent had it
(`git -C <copy>` obeys the agent's settings), and never remove what
`ours` doesn't recognise. Copies are in `<library>/work/trees/`, with a
lock file for each run: shared while something works in the copy,
exclusive to make or remove it.

What the run row shows is `RunWorktree` in `blastfurnace-proto`, sent with
`run_sandbox` by `../isolation/`. The callers are `../acp/run.rs` and the
CLI's `worker.rs`.

Tests: `tests.rs` (`cargo test -p blastfurnace-client --lib worktree::`)
on real repositories, hostile ones included; whole runs, who sees `path`
and encrypted spaces in `../tests_acp.rs` (`tests_acp::a`).
