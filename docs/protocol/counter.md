# The Counter and The Forecourt

The support desk and the user forum.
Part of the [protocol reference](README.md).

## The Counter and The Forecourt (`counter`, `forecourt`, `counter.mail`, `counter.reports`, `counter.sdk`, `counter.sla`, `counter.widget`)

A space opened to the public as a support desk (The Counter) with a user
forum (The Forecourt). Each ticket is a post in the desk's space, written
by @furnace; only replies sent with `desk_reply` (`ticket_reply`) reach
the customer, and other comments stay internal. The five `counter.*`
features are additions to the `counter` feature (version 1): a server
that lacks one simply hasn't got that part, and apps hide it.

**For staff** (signed in; members of the desk's space, settings for space
admins):

| Route | |
|---|---|
| `GET /v1/desks` | `[{space, slug, name, open, forum, waiting, overdue}]` |
| `GET /v1/desk?space&status` | `{slug, config, tickets: [ticket]}`, most urgent first |
| `PUT /v1/desk {space, slug, config}` | space admins; the keys of `config` given replace the desk's, the rest stay → `{slug, email_secret, config, mail_address, widget}` |
| `GET /v1/desk/ticket?id` | one `ticket` with `messages: [{at, customer, author, body, avatar}]` (what the customer sees; `avatar` with `avatars`) |
| `PUT /v1/desk/ticket {ticket, status?, priority?, assignee?, kind?, public?, tags?}` | `{ok}` |
| `POST /v1/desk/reply {ticket, comment}` | lets the member's comment out to the customer → `{ok, mailed}` (`mailed`: the outbox id when it went by project mail) |
| `POST /v1/desk/link {ticket, kind: post\|list_item, target, title}` | notes an escalation or a list item |
| `GET /v1/desk/report?space&from&to` | `counter.reports`: the report (below) |
| `GET /v1/desk/report.csv?space&from&to` | `counter.reports`, space admins: the tickets opened in the period as CSV; the client action `desk_report_csv {space, from?, to?, to_file?}` fetches it with the session (`to_file` only on your own device) |

`config` is `{name, open, forum, pow_bits (8–24), welcome, notify_url,
sla_hours, resolution_hours, sla_warn_percent, business_hours,
sla_alerts, widget_origins, mail, forum_posting}`. `sla_hours` and
`resolution_hours` give hours to a first response and to resolution by
priority (`urgent`, `high`, `normal`, `low`; defaults 4/24/72/168 and
24/72/168/336, 1 to 8760). `sla_warn_percent` (default 80) is when a
warning goes out. `business_hours` is `null` (every hour counts) or
`{days: [1..7] (1 Monday; default Monday to Friday), start: "HH:MM", end:
"HH:MM", tz_offset_minutes}` (a fixed offset from UTC, as the Bellows'
`tz_offset`). Settings sent as `null` keep their value; send
`business_hours: false` (or `{}`) to turn business hours off. `sla_alerts` (default true) turns the cards and nudges
on. `widget_origins` lists up to 20 origins (`https://host[:port]`, or
`http://localhost[:port]` / `http://127.0.0.1[:port]` for development)
that may embed the widget and call the public API from a browser. `mail`
(default true) lets mail open tickets and staff replies go out by mail.
`forum_posting` is `off`, `review` (the default: a person makes each
customer topic public) or `open`.

A `ticket` is `{id, number, post, name, email, kind, subject, status,
priority, assignee, public, created_at, updated_at, sla_due,
first_reply_at, overdue, links, tags, votes, source, wants_public,
sla}`. `kind` is `question`, `bug`, `suggestion` or `other`; `status` is
`new`, `open`, `waiting`, `solved` or `closed`; `source` is `web`,
`forum`, `email`, `form` or `api`; `wants_public` says the customer asked
for it on The Forecourt. `tags` (at most 10, lowercase, up to 40
characters each) are for reports. `sla` (`counter.sla`):

```json
{"first_response_due": 1797253200000, "resolution_due": 1797325200000,
 "state": "warning", "first_response": "warning", "resolution": "ok",
 "first_response_target_ms": 14400000, "resolution_target_ms": 86400000,
 "first_response_ms": 11100000, "resolution_ms": 11100000}
```

The SLA clock runs while the ticket is `new` or `open`, and stands still
while it is `waiting` (on the customer), `solved` or `closed`; with
business hours, only those hours count. `first_response_ms` and
`resolution_ms` are the clock's time so far (to the first staff reply,
or to resolution). Each target is `ok`, `warning` (at
`sla_warn_percent`), `breached`, `paused` (the clock is stopped) or
`met`; `state` is `breached` if either is, else `met` once the ticket is
solved or closed, else `paused`, `warning` or `ok`. A due time is `null`
while the clock is stopped. A customer's reply to a waiting or solved
ticket opens it and starts the clock again; resolution counts until the
last time it was solved or closed.

Every five minutes the server checks open tickets. When a target newly
reaches its warning point, or is missed, @furnace posts a comment in the
ticket's thread with a card of kind `sla` (title `SLA warning: first
response · #1042` or `SLA missed: …`; fields Ticket, Target, Priority,
Due, State, Owner) that @mentions the ticket's owner, records a Bellows
nudge for them, and sends it on their messaging apps outside their quiet
hours. Each warning and miss is posted once per ticket (a miss covers its
warning). Tickets opened before the server had `counter.sla` get no
cards, so an upgrade doesn't post one on every old ticket.

**The report** (`counter.reports`). `from` and `to` are milliseconds or
dates (`2026-12-01`, UTC midnight); by default the last 30 days.

```json
{"space": "s_…", "slug": "help", "from": 1796083200000, "to": 1798761600000,
 "totals": {"opened": 3, "closed": 2, "median_first_response_ms": 18000000,
            "median_resolution_ms": 14400000, "sla_met": 1, "sla_breached": 1, "sla_met_percent": 50.0},
 "by_priority": {"urgent": {…}, "normal": {…}}, "by_owner": {"aiko": {…}, "(nobody)": {…}},
 "by_tag": {"web": {…}},
 "top_suggestions": [{"number": 1002, "subject": "Add a calendar view", "status": "solved", "votes": 2}]}
```

`opened` counts tickets created in `[from, to)`; `closed`, tickets solved
or closed in it. The median first response is over tickets opened in the
period that have one; the median resolution over tickets closed in it
(wall-clock milliseconds, `null` when there are none). `sla_met_percent`
is met / (met + breached) over tickets opened in the period whose SLA is
settled, to one decimal, or `null`. Groups with nothing in the period are
left out. `top_suggestions` are the Forecourt's public suggestions with
the most votes (ten). The CSV has a header row and one row per ticket
opened in the period: `number, opened_at, closed_at, kind, status,
priority, owner, tags, first_response_minutes, resolution_minutes, sla,
subject`; every cell is quoted, and one starting with `=`, `+`, `-` or
`@` gets a leading `'`. It holds no customer names or addresses.

Client actions: `counter_setup` (also changes a desk; settings left out
stay), `counters`, `counter`, `ticket`, `ticket_update` (`tags`),
`ticket_reply`, `ticket_escalate`, `ticket_to_list`, `desk_report`.

**For the public** (no account; see [COUNTER-SDK.md](../COUNTER-SDK.md)):

| Route | |
|---|---|
| `GET /v1/public/desk/{slug}` | `{name, open, forum, welcome, kinds, pow_bits, forum_posting, email}` |
| `GET /v1/public/desk/{slug}/stamp` | `{stamp, bits}`: a proof-of-work challenge |
| `POST /v1/public/desk/{slug}/tickets {name?, email, kind?, subject, body, public?, stamp, nonce, website}` | `{number, token, follow, public, review}` |
| `GET /v1/public/desk/{slug}/ticket` | with the ticket token: `{number, subject, status, kind, messages}` |
| `POST /v1/public/desk/{slug}/ticket {body, stamp, nonce}` | with the ticket token: the customer adds to their ticket |
| `POST /v1/public/desk/{slug}/link {email, stamp, nonce}` | `counter.sdk`: mails a link to all the address's tickets here → `{ok}` (the same answer for unknown addresses) |
| `GET /v1/public/desk/{slug}/mine` | `counter.sdk`, with a customer token: `{email, tickets: [{number, subject, status, kind, created_at, updated_at, token, public}]}` |
| `GET /v1/public/desk/{slug}/forum?number&q&kind&sort` | `{name, posting, topics: [{number, subject, status, kind, updated_at, votes, messages?}]}`; `sort` is `recent` or `votes` |
| `POST /v1/public/desk/{slug}/forum {name?, email, kind: question\|suggestion, subject, body, stamp, nonce}` | `counter.sdk`: a Forecourt topic → as for tickets |
| `POST /v1/public/desk/{slug}/forum/vote {number, up?, stamp, nonce}` | `counter.sdk`: `{number, votes, voted}` |
| `POST /v1/public/desk/{slug}/email` | signed mail in (Syrup, Butter): `X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the body with the desk's email_secret>`, body `{from, name?, subject, body, token?}` |
| `GET /desk/{slug}` | the desk's page; `?embed=1` for the widget's frame |
| `GET /desk/{slug}/widget.js` | `counter.widget`: the widget |
| `GET /desk/{slug}/sdk.js` | `counter.sdk`: a small JavaScript client |

A **ticket token** goes in `X-Counter-Token` (or `token` in the query or
body, as before); a **customer token** in `X-Counter-Customer`. A ticket
token is an HMAC-SHA256 of the ticket's id under the desk key (43
characters, base64url); the server keeps only its SHA-256 and finds the
ticket by that, and tokens from before 0.9 keep working. A customer
token is a stored id and an HMAC over the id, the desk and the address
(40 lowercase letters and digits); it expires after 30 days. A wrong or
expired ticket token answers 404; a wrong customer token 401. Every
write needs a stamp: `GET …/stamp` gives `"<ms>.<hmac>"` and `bits`;
find a `nonce` (a decimal string) such that SHA-256 of
`"<stamp>:<nonce>"` starts with `bits` zero bits; a stamp is good for 10
minutes, once. A vote counts once per customer token, or without one
once per network address; voters are kept only as a keyed hash.

The public routes under `/v1/public/desk/{slug}` answer CORS requests
from the desk's `widget_origins` only (`Access-Control-Allow-Origin`
that origin, methods `GET, POST`, headers `content-type, x-counter-token,
x-counter-customer`, never credentials); a preflight from another origin
is refused with 403.

**The widget** (`counter.widget`). `GET /desk/{slug}/widget.js` answers
404 unless the desk has `widget_origins`, and 403 when the request's
`Origin` is not one of them. It is `text/javascript`, `nosniff`,
`Cross-Origin-Resource-Policy: cross-origin`, cached five minutes. On a
listed origin it adds a button (`data-label`, `data-position=left|right`,
`data-button=none` on the script tag) and opens
`/desk/{slug}?embed=1#o=<the site's origin>` in a sandboxed frame. The
frame's page carries `Content-Security-Policy: … frame-ancestors <the
desk's widget origins>` (`'none'` outside embed mode, or without origins)
and a per-response script nonce. The two talk only by `postMessage`, with
`{type: "blastfurnace-counter", …}`: the site posts `{cmd: "open", tab:
ask|forum|mine, q?, prefill?: {name, email, subject, body, kind}}` to the
desk's origin; the frame posts `{event: "ready" | "resize" (height) |
"ticket" (number) | "close"}` to the one listed origin that framed it.
Each side checks the message's source window and origin. A ticket's
token never leaves the frame. `window.BlastfurnaceCounterWidget.open(...)`
and `.close()` are there for the site's own buttons, and a
`blastfurnace-counter:ticket` event fires on `window` when a ticket is
opened.

**Mail** (`counter.mail`). With project mail set up (a mail domain and
the email channel), a desk's address is `<slug>+desk@<mail domain>`
(`mail_address` in `counter_setup`, `email` in the public desk). Mail
reaches it through `POST /v1/mail/inbound` like other project mail. Mail
to that address, and mail to the space's own project address from
anyone who isn't a member (or a stakeholder, or answering a reply address
of a post), opens a ticket (`{"accepted": true, "action": "ticket",
"ticket": 1042, "post", "space", "attachments", "skipped"}`), its
attachments on the ticket's post. A message is a customer's reply on an
existing ticket (`"action": "ticket_reply"`) when it is sent to the
reply address the desk gave that customer for that ticket
(`<slug>+desk+r_<token>@<mail domain>`; from another address it is refused
with `bad_reply_address`), or answers (`In-Reply-To`, `References`) mail
of that ticket from the ticket's own address, or has `[#<number>]` in the
subject and comes, verified by SPF or DKIM, from the ticket's address.
Only the new part of a reply is kept. A reply to a closed ticket opens a
new one. New mail failing DMARC is refused (`dmarc`). Nobody outside is
added to the ticket's thread, so comments never go out by mail. A staff
reply goes out through the email channel's relay to the customer, from
`<person> at <desk>`, subject `Re: [#1042] <subject>`, threaded under the
customer's first mail, with the reply address above and the ticket's
link. When the desk has a `notify_url`, that address gets the events
instead (`reply`, `ticket_solved`, `ticket_waiting`, and
`customer_link {to, link}`) and sends the mail. `notify_url` is an
`https://` address on the internet; the server refuses addresses on
private networks when it is saved and again when it sends (as for app
webhooks and workflow `call_url` steps; docs/SECURITY.md, "Outbound
requests").

### Customers' pictures (`avatars`)

Counter customers choose `none` (the default), `upload` or
`gravatar`, with their ticket's token (`X-Counter-Token`) or their link's
(`X-Counter-Customer`); the choice is kept per desk and address:

| Route | |
|---|---|
| `GET /v1/public/desk/{slug}/picture` | `{use, chosen, avatar, gravatar_default}` |
| `POST /v1/public/desk/{slug}/picture {use: none\|upload\|gravatar, data?, stamp, nonce}` | `data` is the picture in base64 (`upload`) → `{use, avatar}`. A proof-of-work stamp as for every public write; 10 an hour per address, 20 a day per customer |

```json
POST /v1/public/desk/help/picture  (X-Counter-Token: …)
{"use": "gravatar", "stamp": "1797…", "nonce": "4411"}
-> {"use": "gravatar", "avatar": {"url": "/v1/avatars/77ad…", "hash": "77ad…"}}
```

For `gravatar` the server itself fetches
`https://gravatar.com/avatar/<SHA-256 of the trimmed, lower-cased address>?d=404&s=256`
(through its outbound guard), cleans and caches the picture for 7 days
(a missing one for a day, a failure for 10 minutes), and serves it at
`/v1/avatars/<sha256 of the picture>`: browsers never contact Gravatar,
and the address's hash is never shown. The admin setting
`counter_gravatar_default` (off unless set; `set_admin_settings`) gives
customers who haven't chosen their Gravatar, fetched in the background
the first time they are shown. Messages a customer sees (their ticket,
The Forecourt, and the staff views of a ticket) carry `avatar` for each
writer: the team member's picture or the customer's, and nothing else
about them. Tickets in `GET /v1/desk` and `GET /v1/desk/ticket` carry the
customer's `avatar`. The Counter's page shows them (`img-src 'self'`) and
lets a customer pick one on their ticket.

Pictures themselves, their cleaning and serving: see [Profile pictures](basics.md#profile-pictures-avatars).
