# Projects: sprints, versions, fields, statuses, epics, repeats and budgets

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
sprints, versions, fields and statuses, as with system comments) manage
sprints, versions, field and status definitions; members who may write in the space set a
task's sprint, version, fields, status, parent and repeat. Budgets are set by space
admins. None of this is available in end-to-end encrypted spaces yet (the
names would travel in the clear), and replicas refuse it there.

## Task numbers and links (`tasks.numbers`)

Every task has a number in its space: 1 for the first task made there,
2 for the next, and so on, in the order the host's log took their first
`task_set`. Each copy of the space works it out as it applies the log, so
all agree, and a number is never used again. A database from before this
feature numbers the tasks it has from its stored log, by the same rule.

The **key** is the space's prefix, a hyphen and the number: `WEB-12`.
A space admin sets the prefix with `space_update {task_prefix}`: 1 to 8
capital letters or digits starting with a letter; `""` clears it. Until
one is set it is made from the space's name: the first letters of up to
three words (`Web Team` → `WT`), or the first three letters of one word
(`Kiln` → `KIL`), or `T` when the name has no latin letters. A key is
found case-blind (`web-12`), and `#12` or `12` finds the task numbered
12 in a space given with it, or in the only one of the viewer's spaces
that has one.

**Links**: `task_link {task, other, link: related|duplicate, remove?}`
(anyone who can make tasks there; both tasks in the space; not a task
with itself). There is one link between two tasks, whichever way round:
a new one replaces it. `related` shows on both. `duplicate` says `task`
repeats `other`, and closes `task` (`cancelled`) if it was open; the
other shows it as `duplicated_by`. `remove: true` takes the link off; a
closed duplicate stays closed.

Task rows (client `tasks`, `task_find`) carry `number`, `key` and
`links: [{task, key, title, status, link: related|duplicate|duplicated_by}]`.

Client actions: `task_find {key, space?}`, `task_link {task, other, link,
remove?}` (tasks by id or key), and `update_space {task_prefix}`.

A partner linked to a shared space "from now" (federation) has only the
tasks on posts made since, so its numbers can be lower than the host's.

## Task history and shared views (`tasks.views`)

**History** is read from a task's signed events, so every copy of the
space gives the same one and nothing extra is stored. Client
`task_history {task}` (id or key) answers `{task, entries, time_in_status}`:
one entry per `task_set` that changed something (`created`, then
`changed` with `changes: [{field, from, to}]` for title, owner, due,
status, priority, labels, start, estimate, sprint, version and parent) and per
`task_link` (`link`, `other`, `remove`; a link made on the other task
shows as `duplicated_by`). `time_in_status` adds up how long the task
spent in each status by the events' times, the last one up to now.
Redacted events are left out.

**Shared views** are signed, so every member's apps see the same ones:

- `view_set {view, name, filter, group_by?, sort?, removed?}` (op).
  Anyone who can change tasks makes one; its maker or a space admin
  changes or removes it. Not in end-to-end encrypted spaces yet.
- `filter`: `{status?, owners?, labels?, priority?, sprint?,
  version?, due_within_days?, text?, include_closed?}`. An empty member matches
  everything; within one, any value matches. `owners` are account ids,
  or `me` for whoever looks, so one view shows each person their own.
  `status` takes built-in statuses or custom status ids; without it,
  done and cancelled tasks show only with `include_closed`.
  `due_within_days` includes overdue tasks. `text` is words the title
  has, case-blind. Tasks put off until a later version show only in a
  view with that `version` ([below](#versions-and-putting-tasks-off-tasksversions)).
- `group_by`: `status`, `owner`, `priority` (`P0` for 3, urgent; `P1`
  high; `P2` low; `no priority`), `label` (a task shows under
  each of its labels), `sprint` or `version`; `sort`: `number` (default),
  `priority` (urgent first, none last), `due`, `updated` or `title`.
- `view_follow {view, off?}` (op): the author follows a view, or stops.

Client actions: `views {space?}`, `view_set` (owners as handles),
`view_remove`, `view_follow`, and `view_tasks {view}` →
`{view, tasks, groups: [{key, tasks: [ids]}]}`.

## Triage (`tasks.triage`)

A space admin turns triage on with `triage_set {on, rota, rota_days,
rules}` (op). While it is on, a task that an agent, a guest or someone
outside the space makes (forms, mail, bridges and integrations write as
agents) waits in triage: it has `triage: true` and is left out of the
space's task list (`tasks`, shared views) until someone decides. Tasks
people in the space make themselves never wait.

- **Rules** decide as a task arrives, the first that matches: any of
  `labels`, and every word of `text` in the title (case-blind; a rule
  needs one or both). It gives the task `owner` and `priority`, then
  `decision`: `accept`, `decline` (cancelled), or empty to leave it
  waiting. Every copy applies them in the host's order, so all agree.
- **Rota**: the people in `rota` take turns being on duty, `rota_days`
  each (7 unless set), counted from 1970-01-01 UTC; `triage_settings`
  says who it is now (`on_duty`).
- **Deciding**: `task_triage {task, decision: accept|decline|snooze,
  until?}` (op; anyone who can change tasks). A snoozed task stays in
  triage but out of the queue until `until`. Marking it a duplicate
  (`task_link` `duplicate`) closes it and takes it out of triage too.

Client actions: `triage {space?, snoozed?}` (the queue, with the space's
settings), `triage_settings {space}`, `triage_set` (rota and rule owners
as handles; each member left out keeps), `task_triage` (also `decision:
duplicate, of`), and `tasks {include_triage: true}`.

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
(`estimate_minutes`, feature `workload`; a task without one counts 0).

| Action | Answer |
| --- | --- |
| `sprint_save {id?, space, name, start, end, goal?, archived?}` | `{sprint}`. A new one needs space, name, start and end; changing one, fields left out keep |
| `sprints {space, archived?}` | `[{id, space, name, start, end, goal, state, closed_at, archived, velocity: {planned, done, planned_minutes, done_minutes, carried}, created_by, updated_at}]`, earliest first. `state` is `planned` (not started), `active` or `closed` |
| `sprint_close {id, move_open_to?, reopen?}` | `{sprint}` |
| `task {…, sprint?}`, `task_update {task, sprint}` | null clears |
| `tasks`, `tree` | Each task also has `sprint` |

### Sprint schedules (`sprints.schedule`)

A space admin sets one schedule: `sprint_schedule_set {on, length_days,
cooldown_days?, anchor, time_zone, ahead?}` (op). Sprint *k* (from 0)
starts at midnight in `time_zone` (an IANA name; an unknown one counts as
UTC) on `anchor` + *k* × (`length_days` + `cooldown_days`) days, and
ends `length_days` later, so a cooldown is the gap between two sprints
and the anchor's weekday is the start day. Days are calendar days in the
zone, so a sprint across a clock change is an hour shorter or longer.

While `on`, the server, as `@furnace` (the client adds it to the space
as an agent), checks each minute: it makes the current sprint and the
`ahead` next ones (1 to 4; 1 unless set) with `sprint_set`, named
"Sprint *k*+1", and closes each one it made once it has ended, moving
its open tasks to the next (rollover). Sprints people make, or archive
or close early, are left alone. `plan_settings {space}` shows the
schedule with the current *k* and the next windows' times.

### Subtask rules (`tasks.subtask_rules`)

`task_rules_set {close_parent, close_subtasks}` (op, space admins):

- `close_parent`: when a subtask is done and none of its parent's other
  subtasks is still open (at least one done, the rest done or
  cancelled), the parent is done; up the tree, five levels at most.
- `close_subtasks`: when a parent is done or cancelled, its open
  subtasks become the same; down the tree, five levels at most.

Every copy applies the rules as it applies the `task_set`, so all agree;
there are no separate events for the tasks they close.

## Versions and putting tasks off (`tasks.versions`)

A version is a milestone of a project: `1.0`, `1.0.1`, `2.0`, or any other
name ("Trade show"). Tasks are meant for one, and a task meant for a later
one is **put off**: it leaves the daily lists and comes back by itself when
that version's turn comes. (The older `milestone` of a `task_set` is
something else: one task shown as a point on a chart.)

```json
{ "kind": "version_set", "version": "pv_…", "name": "1.1", "note": "Dark mode",
  "epic": "t_…", "target": 1798750000000, "started": true,
  "released": true, "move_open_to": "pv_…" }
```

- `name` is 1 to 120 bytes and `note` up to 2000. `target` is a time in ms.
  Members other than `version` and `name` are omitted when empty or false.
  The op replaces the version: an app sends every member it wants kept.
- `epic` makes it a version of that epic (an epic in the same space) rather
  than of the whole space. A project's versions are those of one space with
  the same `epic`, or with none; each project counts on its own.
- `task_set` carries `version` (an id in the same space, not archived);
  `clear: ["version"]` takes it out. A task has at most one.
- Space admins and agents manage versions, as with sprints; whoever may
  write in the space sets a task's version. Not in end-to-end encrypted
  spaces yet.

**Order.** Within a project, versions whose name starts with a number (a
leading `v` or `version` is skipped) come first, compared number by number:
`1.9`, `1.10`, `2`. Trailing zeros don't count, so `1` and `1.0` are equal.
After the numbers, a name going on with `a`, `alpha`, `b`, `beta`, `dev`,
`pre`, `preview`, `rc` or `tp` comes before the plain version (`1.0 beta 2`
before `1.0`). The other names follow by `target`, those without one last.
What is still equal is ordered by the rest of the name, digits as numbers,
then by id.

**Whose turn it is.** The first version of a project that is neither
released nor archived is `current`, and so is any other with `started`
true. The rest are `waiting`. Nothing is sent when a version's turn comes:
every copy works it out from the same events.

**Put off.** A task's version is its own, or without one its parent's, and
so on up. The task is `later` when that version is waiting, its status is
`todo`, and it is in no open sprint. Work under way or planned in a sprint
is never hidden. A later task

- is left out of `tasks` and of shared views, unless asked for;
- isn't late in `gantt`, a portfolio or the Bellows, whatever its due date;
- is still found by search, by its key, on its post and in its version.

**Releasing.** `released` true on a version that wasn't hands its open
tasks (`todo`, `doing`) that name it to `move_open_to`, a version of the
same space not released or archived, or takes them out of any version with
`unset_open` true. With neither they stay in it, and show, as a released
version isn't waiting. How many went on is kept as `moved_on`. Sending it
again with `released` false takes the release back, but not the moves.

A `goal_link` may name a version of the goal's space: its tasks, those that
get it from their parent too, count toward the goal, each once.

| Action | Answer |
| --- | --- |
| `project_versions {space, epic?, archived?}` | `[{id, space, epic, name, note, target, state, started, released_at, late, archived, progress, tasks: {total, done, doing, open, estimate_minutes, done_minutes}, moved_on, goals, created_by, updated_at}]`, the space's own first, then each epic's, each in order. `state` is `current`, `waiting` or `released`; cancelled tasks aren't counted. `epic` null gives only the space's own |
| `version_save {id?, space, name, note?, target?, epic?, started?, archived?}` | `{version}`. A new one needs space and name; changing one, fields left out keep. Two versions of one project can't share a name |
| `version_release {id, open_tasks?, reopen?}` | `{version, moved_on, moved_to}`. `open_tasks` is `next` (the default: the next one not released, and with none they stay), `none`, `keep`, or another version's id or name |
| `task_put_off {task, version}` | `{task, version, later}`. `version` is an id or a name, looked for in the task's epic first. When it is waiting, the task also leaves its sprint and goes back to `todo` |
| `task {…, version?}`, `task_update {task, version}` | An id; null clears |
| `tasks {…, version?, include_later?}` | Each task has `version`, `version_name` and, when put off, `later` true. `version` asks for one version's tasks, put off or not |
| `gantt` | Each task also has `version` and `later`; `versions` as above |

## Custom fields and statuses (`fields`)

Each space defines its own task fields and statuses.

```json
{ "kind": "field_def_set", "field": "fd_…", "name": "Points", "type": "number" }
{ "kind": "field_def_set", "field": "fd_…", "name": "Area", "type": "select", "options": ["Web", "iOS"] }
{ "kind": "status_def_set", "status": "st_…", "name": "In review", "category": "doing", "color": "#FF9F0A" }
{ "kind": "task_set", "task": "t_…", "…": "…", "status": "doing", "status_id": "st_…",
  "fields": { "fd_…": 5, "fd_…": "Web" } }
```

**Fields.** `type` is `text`, `number`, `date` (`YYYY-MM-DD`), `select`
(one of `options`), `multi` (a list of distinct `options`), `person` (the
account id of a member of the space) or `url` (a link: a scheme, and not
one cards refuse, such as `javascript:`). Names are 1 to 60 bytes; only
select and multi have options (up to 100, 1 to 120 bytes each, no
repeats). A field's type never changes. `archived` hides it from pickers
and keeps its values; `removed` deletes it and drops its values from
every task. `options`, `archived` and `removed` are omitted when empty or
false.

A task's `fields` holds **all** its values (at most 50), by field id:
absent keeps them, `{}` clears them. Every replica checks each value
against its field, which must be in the task's space; a value doesn't
fit, or the field doesn't exist, and the event is refused.

**Statuses.** A custom status has a `category`, one of the built-in
statuses `todo`, `doing`, `done` and `cancelled`, and that is what
done-ness goes by. A `task_set` with `status_id` names a custom status of
its space; every replica then stores the task's `status` as the status's
category (whatever the op's `status` says), and when a status's category
changes every task in it moves too. So Gantt charts, goals, portfolios,
workload, digests and everything else that asks whether a task is done
need nothing new, and an app that knows only the built-in statuses still
reads them right. When such an app re-saves the task with another status,
the custom status is dropped (it's kept only while it agrees with the
task's status); `clear: ["status_id"]` drops it too. Ids of custom
statuses may not be `todo`, `doing`, `done` or `cancelled`; names are 1 to
40 bytes, `color` is `#rrggbb` (omitted when empty), `position` orders
them within their category (omitted when 0).

| Action | Answer |
| --- | --- |
| `field_defs {space, archived?}` | `[{id, name, type, options, archived, updated_at}]` |
| `field_def_save {space, id?, name, type, options?, archived?}` | `{field}`. Changing one, fields left out keep |
| `field_def_delete {id}` | Removes it and its values |
| `task_fields_set {task, values}` | Sets some values (`{field id: value}`, null removes one); the others keep |
| `task {…, fields?}`, `task_update {task, fields?, status?}` | `fields` replaces all the values |
| `status_defs {space, archived?}` | `[{id, name, category, color, position, archived, builtin}]`: for each category in order, its custom statuses, or the built-in one (`builtin: true`, id = category: To do, In progress, Done, Cancelled) when it has none |
| `status_def_save {space, id?, name, category, color?, position?, archived?}` | `{status}` |
| `task_status {task, status}`, `task {…, status}` | A built-in status, or a custom status's id |
| `tasks`, `tree` | Each task also has `status_id`, `status_name` and `fields` |

## Epics (`epics`)

A task of kind `epic` gathers others: any task may name a `parent` in the
same space (usually an epic, though a task may have subtasks too).

```json
{ "kind": "task_set", "task": "t_…", "…": "…", "task_kind": "epic" }
{ "kind": "task_set", "task": "t_…", "…": "…", "parent": "t_…" }
```

- `task_kind` is `task` or `epic` (the op's own `kind` is `task_set`).
  Absent keeps it; a task is a `task` until one says otherwise.
- `parent` is a task in the same space, not the task itself, and may not
  make a loop (every replica walks up from the parent);
  `clear: ["parent"]` takes the task out.

An epic's row carries `rollup: {total, done, estimate_minutes,
done_minutes, progress}` over every task under it (children, their
children and so on; cancelled ones left out). `progress` is done over
total, 0 to 100, rounded down; estimates are `estimate_minutes`
(feature `workload`; a task without one counts 0).

| Action | Answer |
| --- | --- |
| `task {…, kind?, parent?}`, `task_update {task, kind?, parent?}` | `kind` is `task` or `epic`; `parent: null` takes it out |
| `tasks`, `tree` | Each task also has `kind` and `parent`; epics `rollup` |

## Repeating tasks (`recurring`)

```json
{ "kind": "task_set", "task": "t_…", "…": "…",
  "repeat": { "every": "weekday", "interval": 1, "until": 1800000000000 } }
{ "kind": "task_set", "task": "t_<occurrence_id>", "…": "…", "repeat": { "…": "…" },
  "repeat_of": "t_first", "occurrence": 1 }
```

`repeat.every` is `day`, `week`, `month` or `weekday` (Monday to Friday),
`interval` 1 to 365 (always written), `until` the last moment an
occurrence may be due (omitted when absent). `clear: ["repeat"]` stops it.

When a repeating task is done, the next occurrence is due `interval`
units after its due date (or after the moment it was done, if it had
none), in UTC, at the same time of day; a month on from the 31st lands on
the month's last day. It copies the post, title, owner, priority, labels,
fields, kind, parent and repeat, moves `start` by as much as the due date,
and starts in `todo` with no sprint. None is made past `until`.

**Who makes it.** The device that marks the task done signs the next
occurrence, right after the `task_set` that marks it done. Its id is
fixed by the series, not random:

```text
occurrence_id(first, n) = "t_" + hex(SHA-256("blastfurnace-occurrence:" + first + ":" + n)[0..12])
```

where `first` is the series' first task (`repeat_of` of the task done, or
the task itself) and `n` is one more than its `occurrence` (0 on the first
task). Every replica checks that a `task_set` with `repeat_of` and
`occurrence` has that id, that `repeat_of` is a task in the same space,
and **applies it only when the task doesn't exist yet**; otherwise it
changes nothing. So two devices that mark the same task done, even
offline, make one occurrence between them, and an occurrence someone has
already edited isn't overwritten. Marking it done again after reopening
makes nothing new (its occurrence exists). Integrations that set statuses
on the server (workflows, mail, Tongs) don't make occurrences; an app
does when it next marks one done.

| Action | Answer |
| --- | --- |
| `task {…, repeat?}`, `task_update {task, repeat?}` | `repeat: {every, interval?, until?}`; null stops it |
| `task_status {task, status}` (and `task`, `task_update` with a status) | Marking a repeating task done also answers `next`, the occurrence's id |
| `tasks`, `tree` | Each task also has `repeat`, `repeat_of` and `occurrence` |

## Budgets (`budgets`)

A space's budget is kept by the server, not signed: spend lives there
too. Space admins (`manage.space`) set it; its members read it.

| Route | |
| --- | --- |
| `PUT /v1/budget {space, amount, currency?, period?}` | Space admins. `amount` above 0 (null removes the budget), `currency` a three-letter code (USD unless given), `period` `month` (the default), `quarter`, `year` or `total`. Answers as `GET` |
| `GET /v1/budget?space` | Members. `{space, amount, currency, period, period_start, period_end, spent, forecast, remaining, over, forecast_over, other_currencies, set_by, set_at}`, or `{space, amount: null}` with no budget |

Periods are calendar months, quarters and years in UTC, the one holding
now; a `total` budget runs from when it was set (or its period last
changed) with no end (`period_end` null). `spent` sums the space's spend
lines in the budget's currency from the period's start to now; lines in
other currencies are totalled in `other_currencies`, not converted.
`forecast` is straight-line: `spent` divided by the share of the period
gone, `(now - period_start) / (period_end - period_start)`; with no end,
or none of it gone, it is `spent`. `remaining` is `amount - spent`.
Amounts are rounded to cents.

| Action | Answer |
| --- | --- |
| `budget_set {space, amount, currency?, period?}` | As `GET /v1/budget` |
| `budget {space}` | As `GET /v1/budget` |
