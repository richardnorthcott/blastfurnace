# Progress: task lists, hill charts, gauges, boosts and client approvals

How a project is going, said by the people in it: lists of tasks, a hill
chart, a gauge, a few words of thanks, and a client's yes. Everything but
client approvals is signed team data that every replica applies with the
same rules (the engine's `progress.rs`), so it works offline and a server
can't make it up. Time logged on a project is in
[Time tracking](basics.md#time-tracking-and-workload-time-workload), and
events that repeat in
[The team calendar](bellows.md#the-team-calendar-calendar).

None of it is available in end-to-end encrypted spaces, except time and
boosts, whose words are sealed.

**Who may.** Members who may write in the space make lists and move the
hill and the gauge. Guests read task lists, the gauge and boosts; a hill
chart is the team's own, and guests are refused it.

**Brought from another tool.** An integration (an agent account, or the
server's own whatever its role) may add `from: {person?, name?, at, url?}` to the ops below that carry it: whose it
was, as an account here or a plain name, when, and where it still is. Apps
show it as that person's, with where it came from; nobody else's signature
is claimed. From anyone else the op is refused. Ids are the
integration's own choice, so running an import again writes nothing twice.

## Task lists (`tasks.lists`)

A space's tasks in lists with a name, a note, a colour, an order and, when
wanted, a post to talk about the list on. A list inside another is a
group; groups don't nest further. A task is in one list or none.

| Op | Fields |
| --- | --- |
| `task_list_set` | `list` (`tl_…`), `name`, `note?`, `color?` (`#rrggbb`), `parent?`, `position?`, `post?`, `archived?`, `removed?` |
| `task_place` | `task`, `list?` (left out: in no list), `position?` |

Positions are integers and only their order matters; equal ones are
ordered by id. Taking a list away leaves its tasks. Rows of `tasks` carry
`list` and `list_position`.

Actions: `task_lists`, `task_list_save`, `task_list_remove`, `task_place`.

## Hill charts (`hills`)

Work goes up a hill while people work out what to do, and down the other
side while they do it. A hill has up to 100 pieces, each a task list, a
task or a [version](projects.md#versions-and-putting-tasks-off-tasksversions),
at a place from 0 (not begun) over 50 (the top) to 100 (done). People say
where a piece is; nothing is worked out from ticked-off tasks.

| Op | Fields |
| --- | --- |
| `hill_set` | `item` (`hi_…`), one of `task`, `list`, `version`; `removed?` |
| `hill_move` | `update` (`hu_…`), `positions` `{item: 0-100}`, `note?` (10,000 bytes), `post?`, `from?` |

Each move keeps the whole hill as it was then, so its history can be
played back. A piece taken off and put back is where it was. A move by the
same person can be sent again with the same `update` to change its note,
and anyone who may write may give it a post when it has none. `stale` is
true after two weeks without a move; `hills` leaves out charts not moved
for three months.

Actions: `hill`, `hills`, `hill_history`, `hill_track`, `hill_move`,
`hill_note`. `tell: [handles]` on a move makes a post that mentions them;
`discuss: true` makes it without telling anyone.

## Gauges (`gauges`)

One needle for a whole project: 0 to 100, with `on_track`, `at_risk` or
`off_track`, and a note. Projects show theirs unless a space admin hides
it; other spaces show one when an admin turns it on.

| Op | Fields |
| --- | --- |
| `gauge_set` | `on` (space admins) |
| `gauge_move` | `update` (`gu_…`), `position`, `status`, `note?`, `post?`, `from?` |
| `gauge_remove` | `update`: your own, or anyone's with `manage.posts` |

What an update said of the project stays: only its note can be changed, by
whoever wrote it. `gauges` lists every project off track first, then at
risk, then on track.

Actions: `gauge`, `gauges`, `gauge_history`, `gauge_set`, `gauge_move`,
`gauge_note`, `gauge_remove`.

## Boosts (`boosts`)

Up to 16 characters under a post or comment, with the name of whoever said
them. Two people with the same words stay two. Nobody is notified; people
find theirs with `boosts_received`.

| Op | Fields |
| --- | --- |
| `boost_add` | `boost` (`bo_…`), `target` (a post or comment), `text`, `from?` |
| `boost_remove` | `boost`: your own, or anyone's with `manage.posts` |

Skin tones, accents and joined emoji don't count, so a family is one
character; the text is one line of at most 400 bytes.
Posts and comments carry `boosts: [{id, by, at, text, mine}]`, left out when
there are none.

Actions: `boost`, `boost_remove`, `boosts_received`.

## Client approvals (`approvals.clients`)

Someone outside the team, without an account, approves a post by a link in
a mail. This is not a [sign-off](chat.md#sign-offs-signoffs): the answer is
whoever holds the link, kept by the server, and not a signature. For an
approval that proves who gave it, use a sign-off.

**Asking.** `client_approval_ask {post, email, …}` keeps the post's title,
text and files as they are now and mails the client a link to
`/approve#t=…`. The part after `#` isn't sent when the page opens, so it
stays out of logs; the page sends it as `x-approval-token`. The client sees
only what was kept: no comments, no other posts, no names but that of
whoever asked. The space needs @furnace in it, which writes the answers on
the post; encrypted spaces are refused.

**Answering.** The client says yes, or not yet, and may write. @furnace
puts it on the post and mentions whoever asked and those in `cc`; words
from a client mention nobody. What the team does itself (asking, writing,
withdrawing) goes there as a `system` comment, which needs nobody's
attention. A yes stands. When the post changes
afterwards, the client still sees what they were shown and the approval
says `changed`; `do: again` shows them the new one in a new round, and an
answer to an earlier round is refused (`conflict:`).

**The link.** It holds a random key checked against a MAC, and works until
the approval is cancelled or `new_link` ends it. Whoever has it can answer,
so handing it over by another way (`do: link`) is kept on record. Wrong
links are refused alike, whatever is wrong with them.

One reminder goes out the day before `due_at`, if there was no answer. A
client who asked to get no more mail isn't mailed (`mail: suppressed`).

| Route | |
| --- | --- |
| `GET /v1/client-approvals?space=&post=&state=` | Members but guests and agents |
| `POST /v1/client-approvals` | The same; answers the approval with `mail: sent\|no_mail\|suppressed\|limited` |
| `POST /v1/client-approvals/{id}` | `{do: again\|remind\|reply\|cancel\|link\|new_link\|set, …}`: `reply` for the team, the rest for whoever asked or with `manage.posts` |
| `GET /v1/public/approval` | No sign-in; `x-approval-token` |
| `POST /v1/public/approval` | `{answer?: approve\|not_yet, text?, round}` |
| `GET /v1/public/approval/file/{id}` | A file that was kept, as a download |
| `GET /approve` | The page, in English and Japanese |

Actions: `client_approvals`, `client_approval_ask`, `client_approval_do`.
