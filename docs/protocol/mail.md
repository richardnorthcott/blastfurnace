# Project mail

Space mail addresses, replies by email, digests and delivery.
Part of the [protocol reference](README.md).

## Project mail (`mail`)

Each space can have a mail address. Mail to it becomes a post or a task,
and replies become comments; people without an account (stakeholders)
follow a space by email, answer by email and approve by email.
Blastfurnace runs no SMTP server: mail arrives from a relay or provider
(or Syrup or Butter) over HTTP, and leaves through the email channel's
relay (`send_url`, see Messaging channels).

| Route | |
|---|---|
| `GET /v1/admin/mail`, `PUT /v1/admin/mail {domain?, enabled?, max_bytes?, authserv_id?, digest_hour?, time_zone?}` | server admins: `{domain, enabled, max_bytes, authserv_id, digest_hour, time_zone, inbound_url, inbound_secret_set, outbound: {ready, from}, how}` |
| `POST /v1/mail/inbound?rcpt=` | the relay's webhook (below); also takes delivery status notifications |
| `POST /v1/mail/status` | the relay's JSON delivery status callback (below), signed as the inbound webhook |
| `GET /v1/mail/spaces/{space}` | members: `{space, name, enabled, ready, address, task_address, alias, alias_address, guests, stakeholders, held, digest_hour, time_zone, digest_default}` |
| `PUT /v1/mail/spaces/{space} {enabled?, alias?, guests?, digest_hour?, time_zone?}` | space admins; `alias: ""` removes it; `guests` is `off`, `guest` or `moderate`; `digest_hour: null` and `time_zone: ""` go back to the server's |
| `GET /v1/mail/spaces/{space}/threads?limit&before` | members: the Mail tab (below) |
| `GET/POST /v1/mail/spaces/{space}/stakeholders` `{email, name?, digest_hour?, time_zone?}` | list (members), add or update (space admins): `[{id, email, name, added_by, added_at, last_digest, unsubscribed_at, unsubscribed_via, bouncing_at, bounce_reason, digest_hour, time_zone}]` |
| `DELETE /v1/mail/spaces/{space}/stakeholders/{id or email}` | space admins; the stakeholder's reply addresses stop working |
| `POST /v1/mail/spaces/{space}/digest` | space admins: send the stakeholders' digest now → `{queued}` |
| `GET /v1/mail/spaces/{space}/held`, `POST /v1/mail/held/{id} {accept}` | space admins: mail held for moderation `[{id, from, name, subject, excerpt, spf, dkim, dmarc, at, expires_at, post, files: [{name, mime, size}], skipped}]`; accept posts it as a guest's, with its files |
| `GET /v1/mail/spaces/{space}/outbox?limit` | space admins: `[{id, post, to, subject, purpose, status, reason, attempts, at, updated_at, delivery}]`; `delivery` is null or `{status: delivered\|deferred\|bounced\|complained, code, detail, at}` |
| `POST /v1/mail/send {post, comment?, to?, note?}` | members: "Email this" / "Reply by email" → `{queued, to}` |
| `POST /v1/mail/approvals {post, action, summary?, to?}` | reviewers and admins: ask by email → `{request, action, native, to}` |
| `GET /v1/mail/approvals?post&request` | members: `[{request, post, action, native, summary, to, asked_by, at, satisfied, answers: [{email, name, approve, assurance, satisfies, via, reason, at}]}]` |
| `GET/POST /v1/mail/act/{token}` | the approval link (unauthenticated: the token is the credential) |
| `GET/POST /v1/mail/unsubscribe/{token}` | the unsubscribe link (unauthenticated; below) |

Client actions: `mail_settings`, `space_mail`, `space_mail_set`,
`mail_threads`, `stakeholders`, `stakeholder_add`, `stakeholder_remove`,
`stakeholder_digest`, `email_post`, `email_approval` (`approval` names the
action, as in `flux_approval_request`), `email_approvals`, `mail_held`,
`mail_moderate`, `mail_outbox`.

Feature `mail` version 2 added the Mail tab, files kept with held mail,
unsubscribing, digest hours and time zones per space and stakeholder, and
delivery status.

**Addresses.** With the mail domain `mail.example.com`, a space named
"Kiln Rebuild" gets `kiln-rebuild+k7d2x9qa@mail.example.com`: the slug of
its name (lowercase ASCII letters, digits and hyphens, at most 24, or
`project`), `+`, and a tag of eight random letters and digits made when
the address is first set up. The tag finds the space, so renaming the
space changes the slug but old addresses keep working. A space admin may
add an alias, `kiln@mail.example.com` (2 to 40 lowercase letters, digits,
dots and hyphens; not `postmaster`, `abuse`, `noreply` and the like;
unique on the server). Either form takes suffixes:

- `+task` (`kiln-rebuild+k7d2x9qa+task@…`, `kiln+task@…`): the message
  makes a task;
- `+r_<token>`: a reply address the server made for one recipient
  (below);
- `+u_<token>`: the mailto form of a stakeholder's unsubscribe link
  (below).

Addresses are case-insensitive. Turning an address on needs the mail
domain set and @furnace in the space (it signs what mail posts).

**Inbound webhook.** The relay posts each message to `/v1/mail/inbound`,
signed with the email channel's `inbound_secret`:
`X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the body>` (as the
email channel's own webhook), or, for providers that can only add a
fixed header, `Authorization: Bearer <inbound_secret>`. Send the bearer
secret (with the signature, if you like): it is checked before the body
is read, so the server reads up to project mail's `max_bytes` (plus
1 MB) from it. With only a signature, the server reads at most four such
bodies at a time and answers 503 with `Retry-After` when busy; without
either, anything over 64 KB is refused with 413. The body is
either the raw RFC 5322 message (any content type but JSON, such as
`message/rfc822`) or JSON: `{raw}` (the message in Base64) or the fields
`{from, from_name?, to?, cc?, recipient?, subject?, text?, html?,
message_id?, in_reply_to?, references?, authentication_results?,
auto_submitted?, attachments?: [{name, mime?, content (Base64)}]}` (the
form Syrup and Butter hand over). `?rcpt=` (or `recipient`) gives the
envelope recipient; otherwise `Delivered-To`, `X-Original-To`, `To` and
`Cc` are tried in that order, and the first address of a space wins.

| Answer | |
|---|---|
| `200 {accepted: true, action: post\|task\|comment\|approval, space, post, comment?, task?, sender, attachments, skipped}` | taken |
| `200 {accepted: true, action: held, held, space, attachments, skipped}` | held for a space admin, its files kept |
| `200 {accepted: true, action: unsubscribed, space}` | mail to a `+u_` address |
| `200 {accepted: true, action: delivery_status, reports, updated, bouncing}` | a delivery status notification (below) |
| `200 {accepted: true, duplicate: true, post, comment}` | a Message-ID seen before (relays retry) |
| `200 {accepted: false, reason, bounce}` | refused; `bounce` is a note the relay may send the sender (null: send nothing). `reason` is `no_such_address`, `disabled`, `not_a_member`, `bad_reply_address`, `bad_unsubscribe_address`, `secret`, `auto_submitted` or `no_furnace` |
| `400 {accepted: false, reason: "malformed", error}` | not a mail message: no header fields, or no From address |
| `401` | the signature doesn't match |
| `404` | project mail isn't set up (no domain, switched off, or no email channel with an inbound secret) |
| `413 {accepted: false, reason: "too_big", bounce}` | over `max_bytes` (default 10 MB; the server's request limit, `upload_limit_mb`, also applies) |
| `429` | more than 20 messages a minute from one sender |

Messages with `Auto-Submitted` other than `no`, `Precedence: bulk`,
`junk` or `auto_reply`, `X-Autoreply` or an empty `Return-Path` are
dropped without a bounce, so auto-replies can't loop.

**Reading.** MIME is parsed with the `mail-parser` crate (all the common
charsets, including ISO-2022-JP and Shift_JIS). The text is the first
text/plain body; an HTML-only message is converted to text (head, style,
script and comments dropped; the card says "converted from HTML"). Text
is cut at 20,000 characters, control characters are removed, and
Markdown images (`![`) are escaped so no app fetches a sender's tracking
pixel. A reply keeps only the new part (up to the quoted original or
the signature line). Up to 10 attachments become file attachments
(`files.attachments`), uploaded as @furnace and attached to the post or
comment; any over the server's upload limit, or of a refused type, are
listed as skipped on the card.

**Who sent it.** The sender's SPF, DKIM and DMARC results come from the
relay's `Authentication-Results` header: the one whose authserv-id is
`authserv_id` when set (recommended), otherwise the topmost. The From
address is *verified* when DMARC passed, or a DKIM signature whose
`header.d` is the From domain (or a parent of it) passed; never when
DMARC failed. In order, the sender is:

1. a **member**: verified, and an address the person linked on the email
   channel with a code (`channel_link_code kind=email`), and a member of
   the space;
2. a **stakeholder** of the space: verified, or writing to a reply
   address made for them with DMARC not failing;
3. a **guest** holding a reply address made for them (someone a member
   emailed from the space), DMARC not failing;
4. anyone else, by the space's `guests` policy: `off` (the default)
   refuses with a bounce; `guest` takes the message as a guest's;
   `moderate` holds it for a space admin. Its files are uploaded as
   @furnace (encrypted, as any upload) and kept unattached with it;
   accepting posts it with them, rejecting deletes them, and held mail
   no one answers goes, files and all, after 30 days.

A reply address whose token doesn't match the From address, or has
expired, is refused (`bad_reply_address`).

**Where it goes.** A reply address names its post (and comment); failing
that, `In-Reply-To` and `References` are looked up among the Message-IDs
of mail that came into or went out of the space. A match is a comment on
that post (under the comment, when there is one); otherwise the message
is a new post titled with its subject (`(no subject)` when empty). A new
message to a `+task` address, or whose subject starts `task:` (removed
from the title), is a Request post with a task (label `email`). Posts and
comments are signed by @furnace, pass the secret firewall (a refusal in
block mode bounces with "Not posted: …") and carry a card:

```json
{"kind": "email", "title": "Email from Ann Lee",
 "fields": [{"label": "Source", "value": "Email"},
            {"label": "From", "value": "Ann Lee <ann@example.net>"},
            {"label": "Sender", "value": "stakeholder"},
            {"label": "To", "value": "kiln-rebuild+k7d2x9qa@mail.example.com"},
            {"label": "SPF", "value": "pass"},
            {"label": "DKIM", "value": "pass (example.net)"},
            {"label": "DMARC", "value": "pass"},
            {"label": "Attachments", "value": "1 attached"}]}
```

`From` is `@handle` for a member. Optional fields: `Format` ("converted
from HTML"), `Attachments` ("2 attached; skipped big.mov (too big)"),
`Note` ("held for moderation; accepted by @aiko"). Cards of kind `email`
and `email_approval` mark their text as from outside: agents get it
fenced as untrusted data.

**Tokens.** A reply address's token, and an approval link's, is a
10-character id and the first 14 hex digits of HMAC-SHA256 over
`blastfurnace-mail-token-v1 ‖ 0x00 ‖ id ‖ 0x00 ‖ recipient address`, with
a server key kept in the encrypted database: it works only for the
address it was made for. Reply tokens last 90 days, approval tokens 14
days and once.

**Stakeholders** (an address on a space, no account; space admins add
and remove them) get:

- a **daily digest** when something happened in the space since the last
  one (a new stakeholder's first covers what happens after they were
  added): each active post's title, type, new comments and a short
  excerpt, with a reply address per post; the digest's own Reply-To is
  the space address, so answering it starts a thread. It goes out once a
  local day, at the first pass from the digest hour on: the stakeholder's
  own `digest_hour` and `time_zone` if set, else the space's, else the
  server's (`mail_settings`, default 9 in `UTC`). A zone is `UTC`, a fixed
  offset (`+09:00`, `UTC-5`) or an IANA name the server's system zoneinfo
  has (`Asia/Tokyo`; its daylight saving rules apply). If nothing
  happened by the hour, that day's digest is skipped;
- **notifications**: the new comments on a thread they wrote to or were
  sent, one mail per thread, Reply-To a reply address under the latest
  comment, threaded with `In-Reply-To` on the mail that started it.

Stakeholders see what the space's members write; add only people who may.
Guests are never mailed automatically.

**Unsubscribing.** Every digest and notification carries

```
List-Id: "Kiln Rebuild" <kiln-rebuild.k7d2x9qa.mail.example.com>
List-Unsubscribe: <mailto:kiln-rebuild+k7d2x9qa+u_<token>@mail.example.com?subject=unsubscribe>, <https://bf.example.com/v1/mail/unsubscribe/<token>>
List-Unsubscribe-Post: List-Unsubscribe=One-Click
```

and a footer line with the link. The token is the stakeholder id's 24
hex digits and the first 20 hex digits of HMAC-SHA256 over
`blastfurnace-mail-unsubscribe-v1 ‖ 0x00 ‖ stakeholder id ‖ 0x00 ‖
address` (the reply-token key), so it needs no row and works until the
stakeholder is removed. `GET` on the link changes nothing: its page offers
Unsubscribe (or Subscribe again) and "Remove me from the project". `POST`
with `List-Unsubscribe=One-Click` (RFC 8058) or `choice=unsubscribe`
unsubscribes; `choice=resubscribe` undoes it; `choice=remove` removes the
stakeholder (their reply addresses stop working). Mail to the `+u_`
address unsubscribes too. Unsubscribing stops the space's digests and
notifications only: the address stays a stakeholder, so members can still
send it posts and approvals. `stakeholders` shows `unsubscribed_at` and
`unsubscribed_via` (`link`, `one_click`, `mail` or `complaint`); adding the
address again doesn't undo it.

**Email this, Reply by email.** `email_post` sends a post (or one of its
comments) with an optional note to the space's stakeholders or to the
people who wrote to that thread by email (the default); other addresses
are refused. Each recipient gets their own reply address, so their answer
comes back as a comment. A thread that came in by mail is answered as
`Re: <subject>` with `In-Reply-To` and `References` set.

**Approvals by email.** `email_approval` mails each recipient (default:
every stakeholder) the request with a one-time link to
`/v1/mail/act/{token}` and their own reply address. Opening the link
changes nothing (mail scanners open links); its page has Approve and
Reject buttons that post the answer. Replying with `approve` (or
`approved`, `yes`, `lgtm`) or `reject` (`rejected`, `no`, `deny`) on the
first line answers too; the rest is the reason. An answer is recorded
with `assurance: "email"` and a comment with an `email_approval` card on
the post. It `satisfies` only an approval of an action the space doesn't
keep for a native approval: the space's ApprovalPolicy `native_only`
list (default `release`, `merge_main`, `money`, `delete`; see Flux) is
never satisfied by email, and the mail says so.

**Out.** Mail goes through the email channel: `POST send_url` with
`{from: "\"<name> via <space>\" <from>", to, subject, text, message_id,
reply_to, headers: {Message-ID, In-Reply-To?, References?,
Auto-Submitted: auto-generated}}`. Message-IDs are `<mo_…@<domain>>`.
Text passes the secret firewall (redacted). A send that fails with a
passing error is tried three times (after 1 and 5 minutes); `mail_outbox`
shows each message's status. Digests and notifications add `List-Id`,
`List-Unsubscribe` and `List-Unsubscribe-Post` to `headers`.

**Delivery status.** When the relay learns what became of a message, it
tells the server one of two ways, each signed as the inbound webhook:

- a delivery status notification (RFC 3464: `multipart/report;
  report-type=delivery-status`) posted to `/v1/mail/inbound`, as raw mail
  or `{raw}`. The original Message-ID comes from its `message/rfc822` or
  `text/rfc822-headers` part; each recipient block's `Action` (`delivered`,
  `relayed` and `expanded` count as delivered, `failed` as bounced,
  `delayed` as deferred), `Status` and `Diagnostic-Code` are read. It is
  never treated as mail, and never bounced;
- JSON posted to `/v1/mail/status`: one report, a list, or `{events:
  [...]}`, each `{status (or event): delivered|bounced|deferred|complained,
  message_id?, recipient?, bounce_type?: hard|soft, code?, diagnostic?}`
  (common provider words such as `bounce`, `failed`, `delayed` and
  `complaint` are understood; others are ignored). Answer `200
  {accepted: true, action: delivery_status, reports, updated, bouncing}`.

A report is matched to the outbox item with that Message-ID (else the
latest mail sent to the recipient in the past 7 days) and shown in
`mail_outbox` as `delivery`; a delay never replaces a final answer. A hard
bounce (a failure whose status isn't 4.x.x, or `bounce_type: hard`) marks
the address as bouncing (`bouncing_at`, `bounce_reason` in
`stakeholders`) on every space it is a stakeholder of, and digests and
notifications to it stop; a later `delivered`, or a space admin adding the
address again, clears the mark. A complaint unsubscribes the address.

**The Mail tab.** `GET /v1/mail/spaces/{space}/threads?limit&before`
(`mail_threads`; members of the space only) lists the posts mail came in
on or went out from, newest mail first:

```json
{"space": "s_…", "held": 1, "next_before": 1797552000000,
 "threads": [{"post": "p_…", "title": "Burner quotes", "type": "Discussion", "state": "open",
   "last_message_at": 1797552000000, "activity_at": 1797552000000, "messages": 3,
   "participants": [{"kind": "member", "name": "Ken", "handle": "ken", "account": "a_…", "email": "ken@example.net"},
                    {"kind": "stakeholder", "name": "Ann Lee", "email": "ann@example.net"},
                    {"kind": "guest", "name": "Mia", "email": "mia@example.org"}],
   "unread": false, "held": 0}]}
```

`messages` counts mail in and out on the thread; `participants` are the
people on it, senders and recipients (up to 50). A member's linked
address shows only to that member and to space admins. `unread` compares
the post's activity with the viewer's synced read mark (`/v1/readstate`),
and is null when the viewer's devices haven't sent one. `held` counts
held mail answering the thread; the top-level `held` all of the space's.
`limit` is 1 to 200 (default 50); `next_before`, when not null, is the
`before` for the next page.

## Email through a person's own mail app (`mail.asks`)

Project mail goes out from the server. This is the other way: a post asks
the mail app of a person (Butter, say) for an email in that person's own
name. The server keeps the request and its state and sends nothing.

`POST /v1/mail/asks` (`mail_ask`), by a member of the post's space:

```json
{"id": "ma_…", "post": "p_…", "to": ["Mori <mori@kiln.example>"], "cc": [], "bcc": [],
 "subject": "Delivery", "body": "When does it come?", "in_reply_to": "abc@kiln.example",
 "send": true, "send_at": 1798700000000, "comment": true, "run": "r_…"}
```

- `id` is optional, `ma_` and 24 hex digits, made by the client: the same
  id again answers with the request already made.
- `send` false (the default) asks for a draft. True asks for one to send,
  now or at `send_at`; that needs a recipient. `comment` asks the app to
  put the sent email on the post, without its Bcc.
- A person asks their own mail app. An agent names the `run` it works on,
  and the person that run works for is asked, with a nudge to say so. An
  agent with no such person is refused.
- Refused in end-to-end encrypted spaces, as the server would see the text.

**What became of it.** `GET /v1/mail/asks?post=&space=&open=` (`mail_asks`)
lists those on a post, or the viewer's own: `[{id, post, space, run, asker,
by_agent, via, person, yours, subject, send, send_at, state, due_at, app,
created_at, updated_at, mail?, note?}]`. Members of the space see the
subject and the state; `mail` (addresses and text) and `note` are only for
the asker and the person. `POST /v1/mail/asks/{id}/withdraw`
(`mail_ask_withdraw`) takes an open one back.

| `state` | Meaning |
|---|---|
| `waiting` | the mail app hasn't got it, or the person hasn't decided |
| `draft` | a draft in the mail app |
| `scheduled` | goes out at `due_at` |
| `sent`, `declined` | the end |
| `failed` | couldn't be sent; `note` says why. It may still be sent later |
| `withdrawn` | taken back in Blastfurnace |
| `expired` | nobody dealt with it in 30 days |

**The mail app's side**, with an integration token that has the `mail`
scope, or a connector's access token whose sign-in allowed it to act
outside Blastfurnace. Both only see requests to their own person, in their
own spaces.

- `GET /v1/integration/mail?device=&by=` → `{asks: [… + taken: no | here |
  elsewhere]}`: what is open for the person, and what this copy of the app
  took and was since taken back. `device` is an id the app gives itself and
  `by` a name to show, as one token may be on two computers. Ask about once
  a minute.
- `POST /v1/integration/mail/{id}` `{state: draft | scheduled | sent |
  declined | failed, device?, by?, at?, note?, take?}`: what became of it.
  The first to answer takes it; another copy of the app is then refused,
  unless it says `take: true`.

A mail app must not send one on its own: `send: true` is a wish, and only
the person's yes in the mail app sends it. Addresses and text are erased 7
days after a request closes, the rest after a year.
