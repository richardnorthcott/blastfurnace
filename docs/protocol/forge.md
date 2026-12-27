# Forge and pull requests

Settling pull requests, stacks, the merge queue, swarms, releases, Radicle and Jujutsu.
Part of the [protocol reference](README.md).

## Settling pull requests (`forge.merge`, `forge.review`)

`POST /v1/forge/{post}/action` also merges and reviews the pull request
(GitLab merge request, Radicle patch) a post is linked to, with the same
tokens, roles (members, reviewers, admins), audit log and secret
firewall as the other actions:

- `{action: "merge", method?: "merge" | "squash" | "rebase" (default merge),
  delete_branch?: bool}` →
  `{ok, target, action, method, merged: true, sha, branch_deleted, branch_error, as, url}`.
- `{action: "review", event: "approve" | "request_changes" | "comment",
  body?}` → `{ok, target, action, event, as, url}`. A body is required
  except to approve. Through the connection's token it is signed like a
  comment (`**Name** (from Blastfurnace):` and the text; just the name
  when approving without one).

The server first reads the pull request from the forge, and refuses
(`invalid: …`) one that is already merged or closed, and a merge the forge
says can't happen (conflicts, a draft, GitLab's `detailed_merge_status`
other than `mergeable`). Then:

| Forge | Merge | Review |
| --- | --- | --- |
| Gitea, Forgejo | `POST /repos/{o}/{r}/pulls/{n}/merge` `{Do: method, delete_branch_after_merge, head_commit_id}` | `POST /repos/{o}/{r}/pulls/{n}/reviews` `{event: APPROVED \| REQUEST_CHANGES \| COMMENT, body}` |
| GitHub | `PUT /repos/{o}/{r}/pulls/{n}/merge` `{merge_method, sha}`; with `delete_branch`, `DELETE /repos/{o}/{r}/git/refs/heads/{branch}` (not for a fork's branch: `branch_deleted: false` and why) | `POST /repos/{o}/{r}/pulls/{n}/reviews` `{event: APPROVE \| REQUEST_CHANGES \| COMMENT, body}` |
| GitLab | `PUT /projects/{id}/merge_requests/{iid}/merge` `{squash, should_remove_source_branch, sha}`; `rebase` first runs `PUT …/rebase` and waits (up to 20 s) for it | approve: `POST …/approve` (and a note with the body); request changes: `POST …/unapprove` (ignored if there was no approval) and a note starting `**Changes requested.**`, since GitLab's REST API has no such review; comment: a note |
| Radicle | refused: `rad` has no merge command; a delegate merges by pushing to the default branch, and the next sync marks the patch merged | `rad patch review <id> --revision=<latest> --accept \| --reject --message=… --repo <rid>`; comment is `rad patch comment` |

After a merge the post is resolved, its card's State becomes Merged (with
the closed buttons) and a note says who merged it and how, at once; the
forge's webhook then finds the card already Merged and adds nothing.

**Buttons.** An open `pull_request` card's actions are Comment, Approve
(`{do: "review", event: "approve", confirm: true}`), Request changes
(`{do: "review", event: "request_changes", confirm: true}`), Merge
(`{do: "merge", confirm: true}`), Label and Close; an open Radicle patch
card with write-back has Comment, Approve, Request changes and Archive.
`confirm: true` in a button's params means an app must ask before
running it; `card_action` refuses any `forge_action` other than a comment
without `confirmed: true`. Input (method, delete_branch, body) comes from
the press; the button's params win.

**The list.** `GET /v1/forge/pulls?space=&state=open|merged|closed&sort=updated|heat|priority&limit=`
(limit 1 to 200, default 50; client action `pull_requests`) answers the
pull requests and Radicle patches in the caller's spaces, most recently
active first (`sort=updated`, the default), or hottest first with
`sort=heat`: by heat score, an open one before a merged or closed one of
the same score, then most recently active; the limit applies after
ranking. `sort=priority` (feature `forge.priority`) puts the most
urgent first, those with none last. Any other `sort` is refused
(`invalid: sort is updated, heat or priority`).

Each row also has (feature `forge.priority`) `priority` (0
none, 1 urgent, 2 high, 3 medium, 4 low; tasks count the other way,
3 urgent), from its labels (`P0` urgent
… `P3`/`P4` low, `priority: high`, `priority/low`, `urgent`,
`critical`), else a `P0`–`P4` word early in its title, else the most
urgent task on its post; `labels`, as the forge last delivered them;
`followed` and `snoozed_until`, the caller's own (set with `follow` and
`snooze` on the post); and `auto_merge` (feature `forge.auto_merge`):
`{method, state: waiting|merging|failed, error}` or null.

**Merge when ready (`forge.auto_merge`).** `forge_action do:
"auto_merge" {on?, method?, head?}` asks the server to merge the pull
request as the caller once the forge reports its checks `passed`, no
review asks for changes and it isn't unmergeable. It keeps the head
commit as it is now (or refuses if `head`, what the caller saw, is
older): new commits call it off, as `failed` with the reason, and the
caller asks again. `on: false` calls it off. The server looks after each
delivery from the forge and once a minute, on every forge alike, and
checks the caller's access again before merging. A failure is audited
(`auto_merge_failed`) and shown in the row.

```json
[{
  "post": "p_…", "space": "s_…", "space_name": "Butter", "forge": "gitea",
  "repo": "enfour/butter", "number": 12, "title": "Faster search",
  "author": "ken", "state": "open", "checks": "passed", "mergeable": true,
  "review": "changes_requested", "updated_at": 1797000000000,
  "url": "https://git.example/enfour/butter/pulls/12",
  "heat": {"score": 22, "level": "wildfire", "label": "Wildfire"}
}]
```

`state` is from the card (a draft is open, an archived patch closed).
`number` is the 7-character patch id on Radicle. `checks` (`pending`,
`passed`, `failed`), `mergeable` and `review` (`approved`,
`changes_requested`) are kept from webhooks as they arrive (commit
statuses, check runs and suites, GitLab pipelines; `mergeable` and GitLab's
`detailed_merge_status`; reviews and GitLab approvals) and from reviews
made here; each is `null` until known, and checks go back to `null` when
new commits arrive.

`heat` (`forge.merge` 2) has the shape a post's heat has, on the scale of
ideas: `spark`, `flame` or `wildfire` (labels `Spark`, `Flame`,
`Wildfire`). A merged or closed pull request has no heat, `{score: 0,
level: "none", label: ""}`, as a quiet post shows it. For an open one the
server reads the post's activity over the last 14 days:

| Activity | Weight |
| --- | --- |
| Comment, here or on the forge | 2 |
| Reaction on the post or one of its comments | 1 |
| Approve, request changes (on the forge or here) | 3 |
| Review comment | 2 |
| Push (new commits, head moved; opening counts as one) | 2 |

Each weight halves every 3 days of age, `w × 0.5^(age / 3 days)`, and a
bot's or agent's counts half (forge senders of type `Bot` or logins ending
`[bot]` or `-bot`; accounts marked agent). A reaction has no time of its
own: it takes its comment's time, or the post's last activity. People are
the distinct people active in the last 7 days, matched by handle (a
forge login and an account handle that are the same are one person); the
author always counts, and all bots and agents together count as one.
Then `score = round(Σ weights) + 2 × (people − 1)` and the level is
`wildfire` from 15 with at least 3 people, `flame` from 6, else `spark`
(an open pull request is at least a spark). Forge comments, reviews and
pushes are counted as their webhooks arrive, so a pull request's activity
from before the server knew it, or before this version, is not; a review
made from Blastfurnace counts for the account that made it, and the
forge's echo of it is not counted again. Heat is worked out for a whole
page in one query.

## Stacks, the merge queue, swarms and releases (`forge.stacks`, `forge.queue`, `forge.swarms`, `forge.releases`)

Built on pull request posts. All four are server features: an app shows
the cards and calls the actions; nothing here is a new event or
operation. New `forge_action` values (`POST /v1/forge/{post}/action`,
same roles, tokens, audit log and secret firewall as merging) are
`merge_stack`, `queue_add`, `queue_remove`, `swarm_approve`, `swarm_close`
and `swarm_queue`; no new card action was needed. `merge_stack` and the
`swarm_` ones change several pull requests at once, so the server itself
refuses them without `confirmed: true` in the request (`confirm: …`, 400),
as well as the card's button carrying `confirm: true`; `card_action`
passes the person's `confirmed: true` on. `release_create` asks the same
way.

### Stacked changes (`forge.stacks`)

Among a connection's **open** changes, one is stacked on another when

- its base branch is the other's head branch (GitHub, Gitea, Forgejo,
  GitLab: how stacking tools that push a branch per change, and jj
  stacks pushed with a bookmark per change, usually look). The
  branches come from the card's Branch field, which the server now keeps
  current when a pull request's base changes (GitHub and Gitea `edited`
  with `changes.base`, GitLab updates with `changes.target_branch`; a note
  says "Its base is now `main`");
- its jj change's parent is the other's jj change: `jj_publish` now sends
  each change's first parent (`{change, commit, title, parent}`; `parent:
  ""` at a root, left out by older clients, which keeps what's known), so
  pull requests that all target `main` but carry a jj stack are found;
- (Radicle) its base commit is the other's head commit (the patch card's
  Base/Head).

Sapling's own pull requests (each against `main`, the stack described only
in a footer of the description) aren't recognised yet.

A stack is a bottom change and everything stacked on it, in order (a
change with two changes on it gives a tree, listed depth first). The
**bottom change's post is the stack's post**: its card becomes a `stack`
card, which is the pull request's own card (State, Repository, Author,
Branch, Link and the usual buttons) with a Stack field, a numbered line per
change and a Merge stack button. Every other change keeps its own post
and `pull_request` card, still reviewed and merged piece by piece with
the existing buttons, plus a Stack field saying where it sits. When the
bottom merges, the next change's post becomes the stack's post; a change
left alone loses the stack fields. Cards are refreshed after every forge
delivery, every merge, review, queue change or stack merge from here.

```json
{
  "kind": "stack",
  "title": "enfour/butter#1",
  "fields": [
    { "label": "State", "value": "Open" },
    { "label": "Repository", "value": "enfour/butter" },
    { "label": "Author", "value": "ken" },
    { "label": "Branch", "value": "stack/a → main" },
    { "label": "Link", "value": "https://git.example/enfour/butter/pulls/1" },
    { "label": "Stack", "value": "3 changes, bottom first" },
    { "label": "1. #1", "value": "Parse the header · open · checks passed" },
    { "label": "2. #2", "value": "Use it in search · open · approved · queued #1" },
    { "label": "3. #3", "value": "Show it · open · can't be merged" }
  ],
  "actions": [
    { "id": "comment", "label": "Comment", "action": "forge_action", "params": { "do": "comment", "post": "p_…" } },
    { "id": "approve", "label": "Approve", "action": "forge_action", "params": { "do": "review", "event": "approve", "confirm": true, "post": "p_…" } },
    { "id": "request_changes", "label": "Request changes", "action": "forge_action", "params": { "do": "review", "event": "request_changes", "confirm": true, "post": "p_…" } },
    { "id": "merge", "label": "Merge", "action": "forge_action", "params": { "do": "merge", "confirm": true, "post": "p_…" } },
    { "id": "merge_stack", "label": "Merge stack", "action": "forge_action", "params": { "do": "merge_stack", "confirm": true, "post": "p_…" } },
    { "id": "label", "label": "Label", "action": "forge_action", "params": { "do": "label", "post": "p_…" } },
    { "id": "close", "label": "Close", "action": "forge_action", "params": { "do": "close", "post": "p_…" } }
  ]
}
```

A line is the title, then the state, `checks <pending|passed|failed>`,
`approved` or `changes requested`, `can't be merged` and `queued #n` when
known. A field label is `<n>. <#number | !iid | patch id>`; with more
changes than fit in 20 fields the last line says how many more. Another
change's Stack field reads `2 of 3 in the stack on #1 (p_…)`.

`stacks {space?, repo?}` (`GET /v1/forge/stacks?space=&repo=`) lists them
in the caller's spaces:

```json
[{
  "post": "p_…", "space": "s_…", "space_name": "Butter", "hook": "h_…",
  "forge": "gitea", "repo": "enfour/butter", "via": "branch", "title": "Parse the header",
  "changes": [
    { "post": "p_…", "number": 1, "label": "#1", "title": "Parse the header", "state": "open",
      "checks": "passed", "mergeable": true, "review": null, "head": "stack/a", "base": "main",
      "on": null, "queued": null, "url": "https://git.example/enfour/butter/pulls/1" },
    { "post": "p_…", "number": 2, "label": "#2", "title": "Use it in search", "state": "open",
      "checks": null, "mergeable": null, "review": "approved", "head": "stack/b", "base": "stack/a",
      "on": "p_…", "queued": 1, "url": "…" }
  ]
}]
```

`via` is `branch`, `change` (jj) or `patch` (Radicle); `on` is the post of
the change it sits on.

**Merging a stack.** `forge_action {post, do: "merge_stack", method?,
delete_branch?, confirmed: true}` on any change of the stack merges all
its open changes bottom first, each exactly as `do: "merge"` would (the
forge read first, refused if closed or unmergeable, the post marked
merged at once). Before merging a change whose base branch was the head
of a change just merged, the server moves its base to where that change
went (GitHub and Gitea `PATCH /repos/{o}/{r}/pulls/{n}` `{base}`, GitLab
`PUT …/merge_requests/{iid}` `{target_branch}`), so it doesn't merge into
a branch that's done. `delete_branch` is honoured only for changes nothing
else sits on, so no branch is deleted from under the next change. It stops
at the first failure:

```json
{ "ok": false, "stack": "p_…", "method": "squash",
  "merged": [{ "post": "p_…", "number": 1, "label": "#1", "sha": null }, { "post": "p_…", "number": 2, "label": "#2", "sha": null }],
  "failed": { "post": "p_…", "number": 3, "label": "#3", "error": "the forge refused that (409 Conflict): Required status check \"ci\" is expected" },
  "skipped": [] }
```

and a note in the stack's post says what happened ("Aiko merged the stack
from Blastfurnace (squash); merged #1, #2; stopped at #3: …"). Radicle
stacks are listed but can't be merged (`rad` has no merge command).

### The merge queue (`forge.queue`)

One queue per forge connection (repository), kept by the server.
`queue_add {post, method?: merge|squash|rebase}` (or `forge_action do:
"queue_add"`) puts an open pull request in it; `queue_remove {post}` takes
it out (not while it is being merged). Members, reviewers and admins may;
the merge happens later as the person who queued it (their own token, else
the connection's).

- **GitHub's own queue.** If the base branch's rules include a merge
  queue (`GET /repos/{o}/{r}/rules/branches/{branch}` has a rule of type
  `merge_queue`), the pull request is put in GitHub's queue with GraphQL
  `enqueuePullRequest(input: {pullRequestId})` (its `node_id`; GraphQL at
  `https://api.github.com/graphql`, or `<host>/api/graphql` for GitHub
  Enterprise) and taken out with `dequeuePullRequest(input: {id})`. The item
  is in state `forge`; GitHub merges it, and the server marks it merged when
  the `pull_request` `closed` (merged) delivery comes. A `pull_request`
  `dequeued` delivery drops it with GitHub's `reason`.
- **The server's queue** everywhere else (and on GitHub without a queue
  rule). The first waiting item is merged when its checks have passed,
  or the forge says it has none; checks come from webhooks as they arrive
  (`checks` in the pull request list) and, when none have arrived, from the
  forge (Gitea and GitHub `GET /repos/{o}/{r}/commits/{sha}/status`, GitHub
  also `…/check-runs`; GitLab the merge request's `head_pipeline.status`).
  While they are pending it waits. Then it merges with `do: "merge"`'s
  path, which reads the pull request from the forge first, so one that the
  previous merge put in conflict is refused, not merged. Then the next.
  An item is **dropped** when its checks fail, the forge says it can't be
  merged, the merge is refused, or the person who queued it can no longer
  act on it; one closed or merged elsewhere leaves the queue too.

A drop posts a note in the change's post, "Dropped from the merge queue:
<reason>." If the space has a **fixer** agent (`forge_settings {space,
fixer}`), the server also asks it for a run: a comment `@fixer the merge
queue dropped this pull request (<reason>). Please fix it, …` and a queued
run request (`run_set`, state `queued`, on the node most recently offering
work in the space if any) answering it. Without one, the note ends "No
fixer agent is set for this space (forge_settings fixer), so nobody was
asked to fix it; fix it and queue it again." Every change in or out of the
queue is a note in the change's post ("Aiko added this to the merge queue
(squash); 2 of 3", "Merged by the merge queue", "Aiko took this out of the
merge queue"), and stack and swarm card lines say `queued #n`.

The queue moves when an item is added, after every delivery from that
forge (a check finishing), and once a minute; one connection's queue is
only ever moved by one task at a time, and an item left `merging` by a
restart waits again.

`merge_queue {space?, repo?}` (`GET /v1/forge/queue?space=&repo=`) answers
the queues with anything in them lately (or that repository's):

```json
[{
  "hook": "h_…", "space": "s_…", "space_name": "Butter", "forge": "gitea", "repo": "enfour/butter",
  "mode": "server",
  "items": [{ "post": "p_…", "number": 3, "label": "#3", "title": "Show it", "state": "queued",
              "position": 1, "checks": "pending", "mergeable": true, "review": null, "method": "squash",
              "added_by": "aiko", "added_at": 1797000000000, "updated_at": 1797000000000, "reason": null,
              "url": "…" }],
  "recent": [{ "post": "p_…", "number": 2, "state": "dropped", "position": null,
               "reason": "it conflicts with the target branch (the forge says it can't be merged)", "…": "…" }]
}]
```

Item states: `queued`, `merging`, `forge` (in GitHub's queue) while in the
queue; `merged`, `dropped`, `removed` after (the last ten are `recent`).
`queue_add` answers `{ok, post, mode: "server" | "github", position,
queue}`, `queue_remove` `{ok, post, queue}`. Radicle patches can't be
queued.

### Agent change swarms (`forge.swarms`)

When one task produces many changes, they are grouped. A change belongs
to the swarm of a post when its title, description or head branch names
that post's id (`p_` and 24 hex digits) or the id of a task on it (`t_…`),
the post is in the same space and isn't itself a forge post. Agents
working for a task should put the id in the pull request's description
(`Blastfurnace: p_…`) or branch (`agent/p_…-retry`). Whether the author is
a person or an agent isn't checked: forges don't reliably say.

With two or more changes, the server makes a post of its own, "Swarm:
<task title>" (type `change`), and a note in the task's post pointing to
it. (Only a post's author or a space admin may change its card, so the
card can't live on the person's task post itself.) Its `swarm` card:

```json
{
  "kind": "swarm",
  "title": "Swarm: Retry failed sends",
  "fields": [
    { "label": "Task", "value": "Retry failed sends (p_…)" },
    { "label": "Changes", "value": "3: 2 open, 1 merged, 0 closed" },
    { "label": "Checks", "value": "0 passed, 1 failed, 0 pending" },
    { "label": "Reviews", "value": "0 approved, 0 changes requested" },
    { "label": "Queued", "value": "0" },
    { "label": "Summary", "value": "3 agent changes for “Retry failed sends”: 1 merged, 2 open (1 failing checks), 0 closed" },
    { "label": "enfour/butter#10", "value": "Add the retry loop · open · checks failed" },
    { "label": "enfour/butter#11", "value": "Back off · open" },
    { "label": "enfour/butter#12", "value": "Docs · merged" }
  ],
  "actions": [
    { "id": "approve_all", "label": "Approve all", "action": "forge_action", "params": { "do": "swarm_approve", "confirm": true, "post": "p_…" } },
    { "id": "queue_all", "label": "Queue all", "action": "forge_action", "params": { "do": "swarm_queue", "confirm": true, "post": "p_…" } },
    { "id": "close_all", "label": "Close all", "action": "forge_action", "params": { "do": "swarm_close", "confirm": true, "post": "p_…" } }
  ]
}
```

Checks and reviews count open changes only; the buttons go when nothing
is open. `swarms {space?}` (`GET /v1/forge/swarms?space=`) lists them:
`[{task_post, task_title, space, swarm_post, summary, counts: {total,
open, merged, closed, checks: {passed, failed, pending}, approved,
changes_requested, queued}, changes: [{post, forge, repo, number, label,
title, state, checks, mergeable, review, queued, url}]}]`.

`swarm_action {post, do: approve|close|queue, method?, confirmed: true}`
(or `forge_action do: swarm_approve|swarm_close|swarm_queue`), on the
swarm's post or the task's, does it to every open change, each as its own
action would (a review approving, a close, `queue_add`), skipping ones
already approved or queued and carrying on past failures; a note in the
swarm's post says how it went:

```json
{ "ok": true, "swarm": "p_…", "task_post": "p_…", "do": "approve",
  "done": [{ "post": "p_…", "repo": "enfour/butter", "number": 10, "label": "#10" }],
  "skipped": [{ "post": "p_…", "repo": "enfour/butter", "number": 11, "label": "#11", "why": "already approved" }],
  "failed": [] }
```

### Releases (`forge.releases`)

A release published on the forge (GitHub and Gitea `release` deliveries
with action `published`; GitLab Release Hook `create`) or made here
becomes a Release post, titled `<repo> <tag>` (`: <name>` when it has
one), with a `release` card:

```json
{
  "kind": "release",
  "title": "enfour/butter v1.1",
  "fields": [
    { "label": "State", "value": "Published" },
    { "label": "Version", "value": "v1.1" },
    { "label": "Repository", "value": "enfour/butter" },
    { "label": "Notes", "value": "Faster search" },
    { "label": "Changes", "value": "2 since v1.0" },
    { "label": "Change #3", "value": "Parse the header (p_…)" },
    { "label": "Change #4", "value": "Use it in search (p_…)" },
    { "label": "Asset: Butter.dmg", "value": "https://git.example/attachments/…/Butter.dmg" },
    { "label": "Link", "value": "https://git.example/enfour/butter/releases/tag/v1.1" }
  ]
}
```

State is Published or Draft. Notes is the first paragraph of the release
notes as one line (heading marks dropped, 300 bytes at most). The changes
are the connection's pull requests first seen merged after its previous
published release (all merged ones for the first: "2 (first release
here)"), each with its post; the post's body lists them all under
"**Changes since v1.0**". Assets (up to five) are links: GitHub and Gitea
`assets[].browser_download_url`, GitLab `assets.links[].url`. The card has
no buttons.

Then, once published:

- **Anchoring.** If the space anchors, the release's thread is marked for
  the next anchoring batch (as `anchor` would, marked by the server) and a
  note says so. The space anchors when `forge_settings anchor_releases` is
  true, or, left unset, when any thread in the space has been marked for
  anchoring before. It never does while the space's blockchain proofs are
  off; if `anchor_releases` is true, the note says so.
- **The Scribe's retrospective.** If the space has a Scribe agent
  (`forge_settings scribe`), the server asks it for a run: a comment
  `@scribe please write a short retrospective of <repo> <tag>: what
  shipped …, what went well, what got in the way, and what to change next
  time.` and a queued run request answering it. Without one it is skipped.

`release_create {space, repo, tag, name?, notes?, draft?, target?,
confirmed: true}` (`POST /v1/forge/releases`) makes the release on the
forge of the space's connection for `repo` and the post at once (members
and up; the notes pass the secret firewall and, through the connection's
token, end `*Published by <name> from Blastfurnace*`):

| Forge | Call |
| --- | --- |
| Gitea, Forgejo | `POST /repos/{o}/{r}/releases` `{tag_name, name, body, draft, prerelease: false, target_commitish?}` |
| GitHub | the same path and body |
| GitLab | `POST /projects/{id}/releases` `{tag_name, name, description, ref?}`; no drafts (refused) |
| GitCafe | `POST /repos/{o}/{r}/releases` `{tagName, name, body, targetCommitish?}`; no drafts (refused) |
| Radicle | refused: no releases |

`target` is the branch or commit to tag when the tag doesn't exist yet.
It answers `{ok, post, tag, url, draft, changes, anchored, retrospective
(the run's id or null), as}`. The forge's own delivery for it then adds
nothing; a draft's post has State Draft until the forge reports it
published, when it becomes Published (a note says who) and is anchored and
written up. `releases {space?, repo?}` (`GET /v1/forge/releases`) lists
them, newest first: `[{post, space, repo, tag, name, url, draft, changes,
published_at, notes}]`.

### Settings

`forge_settings {space}` (`GET /v1/forge/settings?space=`, members) answers
`{space, fixer, scribe, anchor_releases, anchors}` (handles or null;
`anchors` is the answer after the default); `forge_settings {space,
fixer?, scribe?, anchor_releases?}` (`PUT`, space admins) changes the
members given (`null` clears). Fixer and Scribe must be agent accounts in
the space; one removed from the space later counts as not set.

### What was checked

Exercised end to end against stand-in Gitea and GitHub APIs only; no live
forge was contacted. The calls are from each forge's API documentation:
Gitea's and GitHub's pull request `PATCH {base}`, commit status, release
creation and release webhook (`assets[].browser_download_url`) shapes;
GitHub's `check-runs`, branch rules (`type: merge_queue`), GraphQL
`enqueuePullRequest`/`dequeuePullRequest` and the `pull_request`
`dequeued` action with its `reason`; GitLab's merge request
`target_branch` update, `head_pipeline`, release creation and Release
Hook `assets.links`. The GitLab paths and GitHub's merge queue are the
least sure: neither has been tried against the real service.

## GitCafe (`forge.gitcafe`)

[GitCafe](https://git.cafe) repositories work like the other forges'
(posts, notes, `forge_action`, the merge queue, stacks, releases), with the
differences below. The kind is `gitcafe`. Tokens go only to
`https://git.cafe`, and redirects aren't followed.

### Connecting

| Method and path | Purpose |
| --- | --- |
| `POST /v1/spaces/{space}/hooks` | `{forge: "gitcafe", repo_url: "https://git.cafe/owner/repo"}`; `repo_url` is required. Answers `{id, url, secret: null, needs_secret: true, events, content_type, secret_header}` |
| `PUT /v1/hooks/{id}/secret` | `{secret}` → `{ok, hook, secret_set: true, replaced}`: the signing secret GitCafe showed, or a new one after rotating it. Space admins, in person: not agents, connectors or admin keys |
| `GET /v1/hooks` | a GitCafe connection also has `needs_secret` |

GitCafe makes the signing secret and shows it once, so it is pasted in
(`forge_hook_secret {hook, secret}`, 20 to 256 characters). It is never
answered. Until then every delivery is refused with 425, which GitCafe
retries.

### Deliveries

A delivery must have, in `X-GitCafe-Signature`, `sha256=` and the hex
HMAC-SHA256 of `<X-GitCafe-Timestamp>.<body>`, a timestamp at most five
minutes from the server's clock, a `type` equal to `X-GitCafe-Event`, and
the connected repository: its name, and its id once the first delivery has
said it. Anything else is 403 (400 when it isn't well formed, 413 over
2 MiB). An organization's webhook is refused. If the repository is renamed,
connect it again.

Events are handled once, by the body's `id`, which is kept for 45 days
(GitCafe redelivers for 30). They may come in any order: each pull request
and issue carries a `version`, and an older one changes nothing. What
differs from the post is noted once, and merged is final.

| Event | What it does |
| --- | --- |
| `pull.created`, `updated`, `synchronized`, `drafted`, `ready`, `closed`, `reopened`, `merged` | the Change post: title, base, head, draft and state |
| `pull.review_submitted`, `review_dismissed` | a note, with comments on lines, and the review state; a late older verdict doesn't replace a newer one |
| `issue.created`, `updated`, `closed`, `reopened` | the Request post (`completed` and `canceled` are Closed) |
| `pull.comment_created`, `issue.comment_created` | a note, unless the server wrote the comment |
| `ci.run_updated` | checks, by the newest version of each run on the head commit |
| others | answered 200 and ignored |

A delivery names people by id only. With a token on the connection the
server reads the author's handle from GitCafe; a name it hasn't seen, or any
name without a token, reads "someone on GitCafe (id …1a2b3c)".

`ci.run_updated` covers Buildkite. Checks from GitCafe Actions and commit
statuses send nothing, so with a connection token the server reads
`…/pulls/{n}/status` after each delivery, and about every two minutes (less
often as it ages) while an open pull request's checks haven't finished.

There is no release event, and repositories synced from GitHub send no
events for the pull requests and issues they import.

### Acting

`forge_action` uses `POST …/comments/` `{body}`, `POST …/close` and
`…/reopen` `{expectedVersion}`, and `PUT …/labels` `{expectedVersion,
labelIds}`. Labels are given by name; one the repository doesn't have is
refused. A GitCafe row of `pull_requests` also has `head` and `base` (commits),
`draft` and `merging`.

**Reviewing** (`POST …/reviews` `{verdict, body?, commitOid,
expectedVersion, requestId}`) names the head commit. Approving and
requesting changes are refused if the pull request moved, as below.

**Merging** (`POST …/merge` `{requestId, expectedVersion, headOid, baseOid,
strategy}`); `method` may also be `fast_forward`:

- The server reads the pull request first. If its head or base branch isn't
  what the thread showed, or its commits aren't the `head` and `base` sent
  with `forge_action` (`pull_requests` has them), the merge is refused
  ("… moved …") and the thread is brought up to date. Nothing was merged;
  the person looks and merges again.
- The head, the base commit and the version just read go with the merge, so
  GitCafe refuses too if anything changes in between.
- The request is written down before it is sent. If no answer comes, the
  error says the outcome isn't known, and merging again sends the same
  request with the same `requestId`. The server also looks, and shows the
  merge if it happened.
- GitCafe may accept a merge and do it later. The server waits a few
  seconds, then answers `{ok, merged: false, merging: true, operation,
  message, …}` and the card's State is Merging. It asks until GitCafe says
  how it ended, then the card becomes Merged, or Open with a note saying
  why not. The merge queue waits; `merge_stack` stops there.
- `delete_branch: true` is refused: deleting merged branches is a
  repository setting on GitCafe.

`release_create` sends `POST …/releases` `{tagName, name, body,
targetCommitish?}`. Drafts are refused, since nothing would say when one is
published, and releases made on GitCafe don't become posts.

When GitCafe answers 429, the error starts `slow down:` and says for how
long.

### What was checked

GitCafe's public documentation and OpenAPI description (version 0.0.0) on
21 December 2026, and a stand-in made from them; the real service hasn't
been tried. The web addresses of its settings pages aren't documented, so
`new_hook_page` is the repository's Settings page.

## Radicle (`forge.radicle`)

Radicle has no webhooks, so the server reads a seed node's radicle-httpd
instead: on connecting, on `POST /v1/hooks/{id}/sync`, and every five
minutes. A connection is a forge hook (`forge: "radicle"`) and shows in
`GET /v1/hooks`; `DELETE /v1/hooks/{id}` ends it. `httpd` must be
`https://` (a loopback `http://127.0.0.1:` stand-in only in debug
builds); `/api/v1` on the end is dropped. `web` (default
`https://app.radicle.xyz/nodes/<httpd host>`) is where links point:
`<web>/<rid>/patches/<id>` and `<web>/<rid>/issues/<id>`.

Each sync reads `GET <httpd>/api/v1/repos/<rid>` (for the name), then
`/patches?status=all&perPage=50&page=N` and
`/issues?status=all&perPage=50&page=N` for N up to 3, so the 200 most
recently active of each are followed. Patches and issues that are already
merged, archived or closed and had no activity since the connection was
made are left out. Each patch becomes a Change post, each issue a
Request post, titled `<repo name> <7-character id>: <title>`, with a card:

```json
{
  "kind": "radicle_patch",
  "title": "heartwood patch c7befa3",
  "fields": [
    { "label": "State", "value": "Open" },
    { "label": "Repository", "value": "heartwood" },
    { "label": "Author", "value": "levitte" },
    { "label": "Revision", "value": "2 (9b6c964)" },
    { "label": "Base/Head", "value": "7b36bd54 → 404453db" },
    { "label": "Labels", "value": "cli" },
    { "label": "Link", "value": "https://app.radicle.xyz/nodes/seed.radicle.xyz/rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5/patches/c7befa3a5a0056e43fae50a879fde825ddf6ff29" }
  ],
  "actions": [
    { "id": "comment", "label": "Comment", "action": "forge_action", "params": { "do": "comment", "post": "p_…" } },
    { "id": "close", "label": "Archive", "action": "forge_action", "params": { "do": "close", "post": "p_…" } }
  ]
}
```

`radicle_issue` cards have State, Repository, Author, Labels and Link.
State is Open, Draft, Merged or Archived for a patch and Open, Closed or
Solved for an issue; Author is the alias, else a shortened DID. A new
revision adds a note ("levitte pushed revision 2 (`9b6c964`); head is now
`404453db00` on `7b36bd5426`") and updates the card; comments on any
revision or on the issue arrive once each as `**alias** on Radicle:`
notes; merging, archiving or closing resolves the post and reopening
reopens it, each with a note. Links are kept in the same table as other
forges' (kinds `rad_patch`, `rad_issue`, `rad_rev`, `rad_comment`), which
is what stops a re-sync posting anything twice.

**Writing back.** Radicle changes are signed by a Radicle key, which the
server doesn't hold. Only if the server's host sets
`BLASTFURNACE_RAD_CLI` (see docs/RUNNING.md) do cards get buttons
(`write: true` in the list); otherwise they have just their Link, and
`forge_action` on the post fails with `invalid: this server can't write
to Radicle…`. With it, `POST /v1/forge/{post}/action` runs `rad` with no
shell and a 30-second timeout, as the identity of the configured
profile: `comment` (`rad patch comment <latest revision> --message=…` or
`rad issue comment <id> --message=…`, text prefixed with who wrote it and
passed through the secret firewall), `close` (`rad patch archive <id>` or
`rad issue state <id> --closed`) and `reopen` (`rad patch archive <id>
--undo` or `rad issue state <id> --open`), each with `--repo <rid>`.
`label` isn't offered. The comment doesn't come back as a duplicate when
the seed reports it.

**What was checked.** The httpd paths, the `status`, `page` and `perPage`
parameters and the shapes of patches (`id`, `author {id, alias}`,
`title`, `state {status, revision?, commit?}`, `labels`, `merges [{author,
commit, timestamp, revision}]`, `revisions [{id, author, description,
base, oid, timestamp, discussions [{id, author, body, timestamp, replyTo,
…}]}]`), issues (`state {status, reason?}`, `discussion`, whose first
entry has the issue's id and is its description) and repositories
(`payloads["xyz.radicle.project"].data.name`) were read from a live
radicle-httpd 0.28.0 (API 6.2.0) on 2026-12-17; timestamps are seconds.
The order of list answers (most recently active first, roughly) and any
`perPage` limit are not documented. `rad patch comment|archive [--undo]`
and `rad issue comment|state --open|--closed` and `--message` are from
radicle-cli's manual and source; `--repo <rid>` is read from the source's
argument handling but not tried against a real `rad`. The explorer link
shape `…/nodes/<seed>/<rid>/patches/<id>` matches links seen in the wild.

## Jujutsu changes (`changes`)

A jj change keeps its change id (32 letters from k to z) while its commit
is rewritten. Forges only see commits, so clients tell the server which
commits belong to which change: the client core's `jj_publish {path}`
runs `jj log` in the repository (by default `mutable() & ~(empty() &
description(exact:""))`) and PUTs the pairs, with the repository named as
the forge names it (`owner/name`, from the `origin` remote). A link from a
post to a change is keyed by the change id, so it stays right after any
rewrite. When a pull request opens or its head moves, the server links its
post to the change at the head if it knows it; when a mapping arrives
later, it links the posts of pull requests whose head is that commit.
Only members' devices can record mappings, and posts are only listed to
people who can see them. Each change may carry `parent`, the change it sits
on (its first parent; `""` at a root; left out keeps what the server
knew), which is how jj stacks are found (see Stacked changes).


## CodeRabbit (`coderabbit`)

[CodeRabbit](https://docs.coderabbit.ai/platforms/overview) reviews pull
requests on GitHub, GitHub Enterprise Server, GitLab, Bitbucket Data
Center and Azure DevOps (not Gitea, Forgejo or GitCafe). It writes as
`coderabbitai` (`coderabbitai[bot]` on GitHub), so its comments reach a
connected repository's post in the forge's own webhooks; the server also
reads them for its review. No CodeRabbit key is needed.

- **State**: a comment saying it is reviewing (`Review in progress`,
  `Currently processing new changes`) is `reviewing`; `Reviews paused` or
  `Review skipped` is `paused`; its walkthrough or summary, or any inline
  finding, is `reviewed`, and the walkthrough is kept as the summary.
- **Findings**: each inline review comment (GitHub
  `pull_request_review_comment`, GitLab diff notes) is a finding:
  `{id, file, line, severity, title, body, suggestion}`. Severity comes
  from its markers: `Critical` → `critical`; `Major` or `Potential issue`
  → `major`; `Minor` or `Refactor suggestion` → `minor`; `Nitpick` or
  `Trivial` → `nit`; otherwise `info`. The title is its first bold line;
  `suggestion` is its ```` ```suggestion ```` block. At most 300 per pull
  request; an edited comment replaces its finding.
- `GET /v1/forge/{post}/coderabbit` (people who can read the post) →
  `{post, state, summary, updated_at, findings}`, most severe first.
  The pull request list (`GET /v1/forge/pulls`) adds
  `coderabbit: {state, findings, by_severity}` or null to each row.
- Comments from accounts the forge marks as bots (or whose login ends in
  `[bot]` or `-bot`) say `(bot)` after the name in the post's thread.

Client actions: `coderabbit {post, do: review|full_review|pause|resume|summary|resolve}`
posts CodeRabbit's command (`@coderabbitai review`, …) as a pull request
comment through `forge_action`; `coderabbit_findings {post}`;
`coderabbit_task {post, finding, owner?, due?}` makes a task on the post
(priority: critical 1, major 2, minor 3, others 4); `coderabbit_fix
{post, finding, agent}` posts a comment asking the agent to fix it on the
branch, with the finding quoted and marked as outside text, and queues a
run for that comment.

Findings and summaries are written outside the workspace. Clients show
them as data, and an agent given one gets it quoted, never as its
instructions.

**From CodeRabbit's side.** CodeRabbit can take review context from MCP
servers a team adds to it. Adding a Blastfurnace server there (its MCP
endpoint, with a token for an account that can only read: an MCP
connection limited to `read`, `read_code` and `tasks`) lets reviews see
the linked task, the post's discussion and specs in the Library. Whatever
that account can read, CodeRabbit can read and keep under CodeRabbit's
own terms, so use an account that is only in the spaces it should see.

**Forges CodeRabbit doesn't review** (Gitea, Forgejo, GitCafe; feature
`coderabbit.cli`). A member (not a guest) runs CodeRabbit's
command-line tool on a checkout of the pull request's branch, with their
own CodeRabbit sign-in, and sends what it found:
`POST /v1/forge/{post}/coderabbit/findings` `{findings: [...]}`, each
as the tool's `finding` event (`severity`, `fileName`, `startLine`,
`title`, `comment`, `codegenInstructions`, `suggestions`), at most 300.
They replace the last such run's findings, with ids `cli:1`, `cli:2`, …;
`trivial` is kept as `nit` and `none` as `info`. The answer is the
report above, `state: reviewed` and a summary naming who ran it. The
client's `coderabbit_review {post, dir, base?}` runs
`coderabbit review --agent --committed --base <base>` in `dir` (the
remote's default branch unless `base` is given) and sends the findings;
it uses the computer it runs on, so it is never offered over MCP unless
the person allows it. A worker can do the same as its command.

## Pull requests that name tasks (`forge.tasks`)

A pull request's title, description, branch name or its post's own text
naming a task's key (`WEB-12`, see `tasks.numbers` in
[projects.md](projects.md)) links the two, for tasks in the pull
request's own space. A key right after a closing word (`close`, `fix`,
`resolve`, `complete`, in any form: `fixes`, `closed`, `resolving`, …)
marks it as one the pull request finishes; any other mention only links.
Branch names count part by part: `ken/web-12-login` names `WEB-12`.

The server then moves the tasks, as `@furnace` (a `task_set` that keeps
everything but the status), by the space's flow in `forge_settings`:

| Setting | When | Unless set |
| --- | --- | --- |
| `task_on_open` | the pull request opens, reopens, is edited or gets commits | `doing` |
| `task_on_review` | a review is asked for or given | `doing` |
| `task_on_merge` | it merges (GitHub, Gitea, GitLab, GitCafe, or from Blastfurnace), only tasks it finishes | `done` |

Each is `todo`, `doing`, `done` or `none` (leave it). A task is never
moved backwards: one that is doing isn't set to todo, and one that is
done or cancelled stays so.

- `GET /v1/forge/task-changes?task=` (people in the task's space) →
  `{task, changes: [{post, title, state, closes}]}` (client
  `task_changes`).
- Each row of `GET /v1/forge/pulls` has `tasks: [{task, key, title,
  status, closes}]`.
