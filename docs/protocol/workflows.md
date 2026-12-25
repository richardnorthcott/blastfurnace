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
