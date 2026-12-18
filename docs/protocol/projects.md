# Projects: sprints, fields, statuses, epics, repeats and budgets

What an app needs to run a project the way Jira or Linear do: cycles,
custom fields and statuses per space, epics, recurring tasks and a budget.
Everything but the budget is signed team data, applied by every replica
with the same rules (the engine's `projects.rs`); the budget is kept by the
server, beside [spend](../FEATURES.md#money).

The task members below go on `task_set` itself (see
[Plans](basics.md#plans-dependencies-goals-and-portfolios)). Like `start`,
each one left out **keeps** the task's value, so an app from before them
that re-saves a task (to change its status, say) doesn't wipe them, and
events signed before them keep their bytes; `clear` empties one. A signer
uses a member only when the server advertises its feature.

Who may do what: space admins (`manage.space`) and agents (integrations
such as [Tongs](integrations.md#project-tools-tongs) bringing a tool's
sprints, fields and statuses, as with system comments) manage sprints,
field and status definitions; members who may write in the space set a
task's sprint, fields, status, parent and repeat. Budgets are set by space
admins. None of this is available in end-to-end encrypted spaces yet (the
names would travel in the clear), and replicas refuse it there.

## Sprints (`sprints`)

A sprint (a cycle) is a time box in a space that tasks are planned in.

```json
{ "kind": "sprint_set", "sprint": "sp_…", "name": "Sprint 12", "start": 1797540000000,
  "end": 1798750000000, "goal": "Ship the beta", "closed": true, "move_open_to": "sp_…" }
```

- `start` < `end`, at most a year apart; `name` 1 to 120 bytes, `goal` up
  to 2000 (omit when empty). `closed` and `archived` are omitted when false.
- Closing an open sprint hands its open tasks (`todo`, `doing`) to
  `move_open_to` (an open sprint in the same space) or, without it, to the
  backlog (no sprint), and counts them as **carried**. Sending it again with
  `closed` false reopens it. An archived sprint takes no more tasks.
- `task_set` carries `sprint` (an id in the same space, not archived);
  `clear: ["sprint"]` puts the task back in the backlog.

Velocity counts the sprint's tasks (cancelled ones left out) plus those
it carried on when it closed as **planned**, and its done tasks as
**done**; `planned_minutes` and `done_minutes` sum their estimates
(`estimate_minutes`, feature `workload`; 0 without it).

| Action | Answer |
| --- | --- |
| `sprint_save {id?, space, name, start, end, goal?, archived?}` | `{sprint}`. A new one needs space, name, start and end; changing one, fields left out keep |
| `sprints {space, archived?}` | `[{id, space, name, start, end, goal, state, closed_at, archived, velocity: {planned, done, planned_minutes, done_minutes, carried}, created_by, updated_at}]`, earliest first. `state` is `planned` (not started), `active` or `closed` |
| `sprint_close {id, move_open_to?, reopen?}` | `{sprint}` |
| `task {…, sprint?}`, `task_update {task, sprint}` | null clears |
| `tasks`, `tree` | Each task also has `sprint` |
