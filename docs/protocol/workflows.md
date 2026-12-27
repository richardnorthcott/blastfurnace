# Intake forms and workflows

Intake forms, and workflow triggers and simulating.
Part of the [protocol reference](README.md).

## Intake forms (`forms`)

| Route | |
|---|---|
| `GET /v1/forms?space` | `{forms: [{id, space, space_name, slug, url, form, responses, last_response_at, updated_at, can_edit}]}`; with a space also `posts: [{id, title}]` (its open posts), `counter`, `furnace_in_space`, `can_edit` |
| `POST /v1/forms {space, form}` | space admins; @furnace must be in the space; `{id, slug, url, form}` |
| `PUT /v1/forms/{id} {title?, description?, fields?, target?, public?, open?, pow_bits?, confirmation?}` | space admins; the keys given replace the form's |
| `DELETE /v1/forms/{id}` | space admins; what the form made stays |
| `GET /v1/forms/{id}/submissions?limit` | space admins; `{form, responses: [{id, at, by, via: member\|public, answers, post, task, ticket}]}` |
| `POST /v1/forms/{id}/submit {answers}` | anyone signed in to the server; `{submission, confirmation, post, task?, ticket?, follow?}` |
| `POST /v1/forms/grant {space} or {form}` | `{url, path, expires_in}`: the builder for a space (space admins), or a form to fill in |
| `GET /v1/public/form/{slug}` | `{title, description, fields, open, public, pow_bits, signed_in}` (and `id` with a form grant); internal forms only with a grant |
| `GET /v1/public/form/{slug}/stamp` | `{stamp, bits}`, as the Counter's |
| `POST /v1/public/form/{slug} {answers, stamp, nonce, website}` | public forms; `{submission, confirmation, ticket?, follow?}` |

A form is `{title, description, fields: [{id, label, kind, required,
options, help}], target: {kind: task|post|ticket, post?, owner?, title?,
ticket_kind?}, public, open, pow_bits, confirmation}`. Field kinds:
`short_text`, `long_text`, `choice`, `multi_choice`, `email`, `date`
(`YYYY-MM-DD`), `number`, `checkbox`, `file_link` (an http(s) link). Answers
are `{field id: value}`: a string, a number, `true`/`false` for a checkbox,
an array of options for multi_choice. `target.title` takes
`{{form.title}}` and `{{answers.<id>}}`; it defaults to the form's title
and its first short text answer.

Each response is written by @furnace with a card of kind
`form_submission`: title the form's title, one field per form field (label,
answer; `—` when unanswered; checkboxes `Yes`/`No`, choices joined with
`, `), and a button `{id: responses, action: form_submissions, params:
{form}}`:

- `task`: a comment on `target.post` carrying the card and the answers,
  and a task on it (title from `target.title`, owner `target.owner`, label
  `form`) attached to that comment;
- `post`: a new Request post carrying the card;
- `ticket`: a ticket in the space's Counter (`target.ticket_kind`), from
  the form's first email answer, its post given the card.

The pages: `GET /forms/builder#space=<id>&k=<grant>` and `GET
/form/{slug}` (public), or `/form/{slug}#k=<grant>` for an internal form.
A page sends its grant in `X-Blastfurnace-Grant`; the grant reaches only
the routes above, for its space or form.

## Workflow triggers and simulating (`workflows.bellows`, `workflows.forms`, `workflows.simulate`)

Besides `post`, `comment`, `reaction`, `task_done`, `list_item`,
`schedule`, `webhook` and `manual`, a workflow's trigger can be:

| `trigger.on` | Event fields |
|---|---|
| `bellows_nudge` | `person`, `nudge: {id, why, level, delivered: thread\|digest}`, `task?: {id}`, `post?` |
| `reminder_due` | the same, with `reminder: {id}` |
| `bellows_level` | `author` (who set it), `level: {from, to, rising}`, `target: {kind: space\|post, id}`, `post?` |
| `form_submitted` | `author` (`{name: "public", public: true}` for the public), `form: {id, title, slug}`, `submission: {id, answers: {id: text}, via}`, `post`, `task?: {id}`, `ticket?: {number}` |

Every event also has `space: {id, name}` and `at`; `post` is `{id, title,
body, type, state, author_id, link}`. `trigger.form` limits
`form_submitted` to one form.

`POST /v1/workflows/simulate {id?, space?, workflow?, event?, post?}` (space
admins) runs a saved workflow (`id`) or a draft (`space` and `workflow`;
with `id`, the draft stands in for the saved one) against `event`, or
against the space's most recent event that fits the trigger, without
acting. A `post` (or a post id at `event.post`) fills in `post`. Answer:

```json
{"id": "wf_…", "name": "Thank feedback", "space": "s_…", "trigger": "form_submitted",
 "source": "recent", "event": {"form": {"title": "Feedback"}, "submission": {"answers": {"name": "Mika"}}, "…": "…"},
 "matched": true, "would_act": true, "notes": ["tried the most recent form_submitted event"],
 "conditions": [{"field": "submission.answers.name", "op": "not_empty", "value": "", "have": "Mika", "matched": true}],
 "steps": [{"step": 1, "do": "comment", "resolved": {"body": "Thanks Mika"}, "would_run": true, "would": "comment on p_…"}]}
```

`source` is `given`, `post`, `recent` or `none` (no fitting event; an
empty one was tried). A step that would fail has `would_run: false` and
`error`; the steps after it, and every step when the conditions don't
match, have `would_run: false` and a `note`. Resolved text has passed the
prompt firewall, as it would when sent.


## Who a workflow acts for (`workflows.owner_check`)

A workflow acts on its author's say. Its author is whoever last saved it:
saving a changed workflow makes the person saving it the author. Before
every run, whatever the trigger, the server checks that the author can
still manage the space (its owner or an admin, or a server admin) and
that their account is on. If not, the workflow is turned off before it
does anything (`enabled: false`, `paused_reason: "author_cannot_manage"`,
`paused_at`), the run is logged with the reason, and @furnace tells the
space's admins. An admin who saves it again becomes its author and turns
it back on. Steps that reach another space (`create_post` with `space`)
need the author to manage that space too.

`GET /v1/workflows` rows add `author: {id, handle, name}`,
`paused_reason` (null or `"author_cannot_manage"`) and `paused_at`.

Schedules: a daily one (`at`, UTC) that hasn't run yet first runs at its
next time after it was saved, not at once when today's time has passed.
`ask_agent` in an event with no post (a schedule, a webhook, a run by
hand) starts a Request post titled with the step's `title`, or the
workflow's name, and asks the agent there.

## Standing work (`workflows.standing`)

Recurring work a space hands over. It is made of workflows with
`standing: true`; the space has one level for all of them:

| Step | `work` (default) | `suggest` | not `standing` |
|---|---|---|---|
| `merge` | waits | waits | waits |
| `call_url`, `create_post` in another space | waits | waits | acts |
| any other | acts | waits | acts |

A step that waits ends the run there. @furnace asks with a
`workflow_approval` card, on the event's post or, without one, in a direct
message to the workflow's author; its buttons run `workflow_answer`. The
answer is taken once, within 3 days, from a person who can manage the
space, never from an agent. On a yes the run goes on from that step, with
the workflow and event as they were when it asked, if the workflow is still
on, its author can still manage the space and the space's workflows aren't
stopped. A newer question of the same step about the same post replaces an
older one. A button answers only the question its card was put on: the
app sends the card's post with the answer, and another post is refused. A `merge` is made as the person who said yes, with their own
access to the forge, and is refused when the pull request has another head
commit than the one they were shown, or isn't ready any more.

| Route | Who | |
|---|---|---|
| `GET /v1/standing?space=` | members | `{space, level: work\|suggest, stopped, stopped_by?, stopped_at?, tracks: [{track, on, agent?, schedule?, workflows: [id]}], waiting, can_edit}` |
| `PUT /v1/standing {space, level?, stopped?}` | space admins | the same, with `runs_stopped` and `runs_under_way`. `stopped` stops every workflow in the space, standing or not: a workflow at work does no further step, the questions waiting for a yes are dropped, and every run they asked for that hasn't finished (queued, under way, waiting or paused) is stopped as `run_control` does; `runs_under_way` counts those it couldn't, which follow another program. A run stopped so can't go on or be tried again while `stopped` holds. Starting them again, `level: work` and turning a track on are a person's, never an agent's |
| `PUT /v1/standing/track {space, track, on, agent?, at?, days?, month_day?, time_zone?}` | space admins (`on: true`: a person) | the same. Refused in encrypted spaces. What is left out keeps; the times are the `projects` track's |
| `GET /v1/workflow-approvals?space=` | space admins | what waits: `[{id, workflow, name, space, space_name, post?, would, text, head?, asked_at, expires_at}]` |
| `POST /v1/workflow-approvals/{id} {approve, post?}` | a person who runs the space | `{id, approved, result: {ok, log?}}` |

**Tracks** are workflows the server makes, on the first `on`; they can then
be changed like any other. `triage` asks the agent about each new task;
`projects` asks it for a status update (Fridays at 16:00 UTC unless told
otherwise); `pull_requests` asks it to fix what a pull request needs, and
puts ready ones up for merging. While the triage track is on, the host
refuses an agent's event that declines or cancels a task waiting in triage.

New in a workflow:

- `trigger.on: "task_new"`: a task was made, by a person or by the server
  for one (a form's response, an issue), never by an agent or a workflow.
  Event: `task: {id, title, priority, labels, status, triage, owner?}`,
  `post`, `author`.
- `trigger.on: "pull_request"`: what a forge says about an open pull
  request changed so that it has a need it didn't have. Event:
  `pull_request: {need, needs, checks, review, mergeable}` and `post`;
  `need` is `checks_failed`, `conflict`, `changes_requested` or `ready`
  (checks passed and none of the others; a repository without checks never
  gets there). `trigger.needs` limits it to some. A standing one is left out
  while an agent is at work on the post, and after two tries for the same
  need, until that need has been met once; @furnace says so on the post.
- `trigger.at` takes `time_zone` (an IANA name; UTC if absent) and either
  `days` (`mon` … `sun`) or `month_day` (1 to 31; the last day in a shorter
  month). A time missed by less than a day runs late.
- `do: "merge"`, with `method?` (`merge`, `squash`, `rebase`).
- `max_per_day` (1 to 1440): runs in 24 hours; a track's is 20.

An app that saves a workflow without `standing`, `max_per_day`, `needs` or
the calendar members, as one that doesn't know them does, leaves them as
they were; send `standing: false` to end it.

## Automatic routing (`routing`)

Off unless a space's admins turn it on. When it is on, a person's new
post or comment that tags nobody (no `@handle` of an account, no `@here`,
`@channel`, `@everyone` or `@all`) goes to the server's AI with up to 8
earlier messages in its thread and the handle and name of each agent it
may pick (the space's `agents`, or every agent in the space but
@furnace). The AI names one agent, or none, with a confidence. Only a
handle from that list is taken, and only at or above the space's
`threshold` (default 0.6). Below it, when the AI takes more than 6
seconds or fails, or after 60 decisions in an hour in the space, nobody
is asked and nothing arrives late. An agent's message, @furnace's, a
scheduled one and anything in an encrypted space are never looked at, so
agents can't set each other off.

A pick is one ordinary queued run on the message (its post, and its
comment as `request_comment`), made by @furnace on a node taking work in
the space, if the author and the agent are still in the space. Its
`summary` starts `Chosen automatically`, so apps can say so and offer
Stop.

| Route | Who | |
|---|---|---|
| `GET /v1/routing?space=` | members get `{mode}`; space admins all | `{mode: off\|auto, threshold, agents, candidates: [{handle, name, picked}], ready, reason?, model?, notice}`: `candidates` is every agent in the space, `picked` when routing may choose it |
| `PUT /v1/routing {space, mode, threshold?, agents?}` | space admins | `{mode, threshold, agents}`; `auto` is refused in encrypted spaces |
| `GET /v1/routing/decisions?space=` | space admins | the last 100: `[{id, post, comment?, at, agent?, confidence?, run?, outcome: picked\|none\|timeout\|error\|limit\|not_ready\|no_node\|refused}]` |

`notice` says that untagged messages go to the server's AI provider; show
it where routing is turned on. Client actions: `routing_settings`,
`routing_set`, `routing_decisions`.
