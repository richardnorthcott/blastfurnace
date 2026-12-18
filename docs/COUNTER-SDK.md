<!--
SPDX-FileCopyrightText: 2026 Enfour, Inc.
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# The Counter for your app and site

The Counter is a Blastfurnace space opened to the public as a support
desk, with The Forecourt as its user forum. This page is for people who
build a customer-facing app or site and want to put the desk in it: the
widget (one script tag), the public JSON API, and a small JavaScript
client. The protocol details are in [protocol/counter.md](protocol/counter.md) under
"The Counter and The Forecourt"; the security rules in
[SECURITY.md](SECURITY.md).

Servers that have these parts list the features `counter.widget`,
`counter.sdk`, `counter.mail`, `counter.sla` and `counter.reports` in
`/.well-known/blastfurnace`.

In the examples the server is `https://furnace.example.com` and the
desk's address (its slug) is `help`.

## Setting up (space admins)

The desk's space needs @furnace as an agent (it writes the tickets).
Then, in an app or with the `blastfurnace` command line:

```json
{"action": "counter_setup", "space": "s_…", "slug": "help", "name": "Help",
 "widget_origins": ["https://www.example.com", "https://shop.example.com"],
 "forum_posting": "review"}
```

The answer has the widget's tag (`widget.snippet`) and, when project mail
is set up, the desk's mail address (`mail_address`). Run `counter_setup`
again to change settings; the ones you leave out stay as they are.

## The widget

Paste one tag on each page of a listed origin:

```html
<script src="https://furnace.example.com/desk/help/widget.js" async></script>
```

It adds a "Help" button at the bottom right that opens the desk in a
frame: ask a question, report a bug, suggest something, search The
Forecourt, and follow your tickets. Options on the tag:

| Attribute | |
|---|---|
| `data-label="Support"` | the button's text |
| `data-position="left"` | bottom left instead of bottom right |
| `data-button="none"` | no button; open it from your own |

From your own code:

```js
BlastfurnaceCounterWidget.open({ tab: "ask", prefill: { email: user.email, name: user.name } });
BlastfurnaceCounterWidget.open({ tab: "forum", q: "export" });
window.addEventListener("blastfurnace-counter:ticket", e => console.log("ticket", e.detail.number));
```

If your site has a Content-Security-Policy, allow the server in
`script-src` and `frame-src`:

```
script-src 'self' https://furnace.example.com; frame-src https://furnace.example.com
```

The widget works only on the listed origins: elsewhere the script does
nothing, and browsers refuse to show the frame. It sets no cookies and
loads nothing from anyone else.

## The JSON API

Customers have no accounts. Two tokens stand in:

- A **ticket token** comes back when a ticket is opened. It reads that
  ticket and adds to it. Send it in `X-Counter-Token`.
- A **customer token** proves an email address. The desk mails it in a
  link when the customer asks; it lists all their tickets at this desk
  for 30 days. Send it in `X-Counter-Customer`.

Keep both like passwords: anyone with a ticket token can read the ticket.

Browsers can call the API from the desk's `widget_origins` (CORS); apps
and servers can call it from anywhere.

### Stamps

Every write needs a proof-of-work stamp instead of a CAPTCHA. Ask for a
challenge, then find a `nonce` (a decimal number, as text) such that
SHA-256 of `<stamp>:<nonce>` starts with `bits` zero bits. A stamp works
once, for 10 minutes.

```bash
curl -s https://furnace.example.com/v1/public/desk/help/stamp
# {"stamp":"1797238800000.5d1c…","bits":16}
```

In a shell, for trying things out:

```bash
stamp() {
  S=$(curl -s https://furnace.example.com/v1/public/desk/help/stamp)
  python3 - "$S" <<'PY'
import hashlib, json, sys
s = json.loads(sys.argv[1]); i = 0
while True:
    h = hashlib.sha256(f"{s['stamp']}:{i}".encode()).digest()
    z = next((n * 8 + 8 - b.bit_length() for n, b in enumerate(h) if b), 256)
    if z >= s["bits"]:
        print(json.dumps({"stamp": s["stamp"], "nonce": str(i)})); break
    i += 1
PY
}
```

### Open a ticket

```bash
curl -s https://furnace.example.com/v1/public/desk/help/tickets \
  -H 'content-type: application/json' \
  -d "$(stamp | jq '. + {name: "Mia Lane", email: "mia@example.org", kind: "bug",
        subject: "Export does nothing", body: "Clicking Export does nothing on Safari."}')"
# {"number":1042,"token":"…","follow":"https://furnace.example.com/desk/help#t=…","public":false,"review":false}
```

`kind` is `question` (the default), `bug`, `suggestion` or `other`. With
`"public": true` the customer asks to have it on The Forecourt too.

### Read it, and add to it

```bash
curl -s https://furnace.example.com/v1/public/desk/help/ticket -H "X-Counter-Token: $TOKEN"
# {"number":1042,"subject":"Export does nothing","status":"open","kind":"bug",
#  "messages":[{"at":…,"customer":true,"author":"Mia Lane","body":"Clicking Export…"},
#              {"at":…,"customer":false,"author":"Aiko","body":"Thanks, we're on it."}]}

curl -s https://furnace.example.com/v1/public/desk/help/ticket -H "X-Counter-Token: $TOKEN" \
  -H 'content-type: application/json' \
  -d "$(stamp | jq '. + {body: "It happens on Firefox too."}')"
# {"ok":true}
```

A wrong token answers 404. A closed ticket takes no more replies; open a
new one.

### List my tickets

```bash
curl -s https://furnace.example.com/v1/public/desk/help/link \
  -H 'content-type: application/json' \
  -d "$(stamp | jq '. + {email: "mia@example.org"}')"
# {"ok":true,"sent_if_known":"mia@example.org"}
```

The customer gets a mail with `https://furnace.example.com/desk/help#c=<customer token>`
(nothing is sent if the address has no tickets here, and the answer is
the same either way). Then:

```bash
curl -s https://furnace.example.com/v1/public/desk/help/mine -H "X-Counter-Customer: $CUSTOMER"
# {"email":"mia@example.org","tickets":[{"number":1042,"subject":"Export does nothing",
#   "status":"open","kind":"bug","created_at":…,"updated_at":…,"token":"…","public":false}]}
```

An expired or wrong customer token answers 401.

### The Forecourt

```bash
# Recent topics, or the most voted, or a search:
curl -s 'https://furnace.example.com/v1/public/desk/help/forum?sort=votes'
curl -s 'https://furnace.example.com/v1/public/desk/help/forum?q=export&kind=suggestion'
# {"name":"Help","posting":"review","topics":[{"number":1007,"subject":"CSV export","status":"open",
#   "kind":"suggestion","updated_at":…,"votes":12}]}

# One topic with its public messages (customers by first name only):
curl -s 'https://furnace.example.com/v1/public/desk/help/forum?number=1007'

# Start a topic (a question or a suggestion):
curl -s https://furnace.example.com/v1/public/desk/help/forum \
  -H 'content-type: application/json' \
  -d "$(stamp | jq '. + {name: "Ken Ito", email: "ken@example.org", kind: "suggestion",
        subject: "Dark mode", body: "Please add a dark mode."}')"
# {"number":1043,"token":"…","follow":"…","public":false,"review":true}

# Vote, or take a vote back with "up": false:
curl -s https://furnace.example.com/v1/public/desk/help/forum/vote \
  -H 'content-type: application/json' -H "X-Counter-Customer: $CUSTOMER" \
  -d "$(stamp | jq '. + {number: 1007}')"
# {"number":1007,"votes":13,"voted":true}
```

With `forum_posting: review` a person on the team makes each new topic
public; with `open` it is public at once; with `off` the desk takes no
topics. A vote counts once per customer token, or without one once per
network address.

### Your picture

A customer may show a picture next to their messages: none (the
default), one they upload, or their Gravatar. With Gravatar the server
fetches the picture itself (it sends Gravatar only a hash of the
address) and serves it, so no browser contacts Gravatar. Pictures are
PNG, JPEG, GIF or WebP up to 2 MB and 1024×1024; their metadata is
removed.

```bash
curl -s https://furnace.example.com/v1/public/desk/help/picture -H "X-Counter-Token: $TOKEN"
# {"use":"none","chosen":false,"avatar":null,"gravatar_default":false}
curl -s -X POST https://furnace.example.com/v1/public/desk/help/picture -H "X-Counter-Token: $TOKEN" \
  -H 'content-type: application/json' -d '{"use":"gravatar","stamp":"…","nonce":"…"}'
# {"use":"gravatar","avatar":{"url":"/v1/avatars/77ad…","hash":"77ad…"}}
```

`use` is `none`, `gravatar` or `upload` (with `data`, the picture in
base64). Messages carry each writer's `avatar` (`{url, hash}` or null);
`url` is on the desk's server.

### Limits

Writes: 10 new tickets an hour per network address, 20 a day per email
address, 30 writes an hour per address, 5 customer links an hour per
email address, 10 picture changes an hour per address and 20 a day per
customer. Reads: 120 a minute. Text: subjects up to 200 characters,
messages up to 20,000. Over a limit the API answers 429. Anything that
looks like a password or key is removed before anyone sees it.

## The JavaScript client

`https://furnace.example.com/desk/help/sdk.js` is a small client with no
dependencies (it works in browsers and in Node 18 and later, with
`fetch` and Web Crypto):

```js
const desk = new BlastfurnaceCounter({ server: "https://furnace.example.com", slug: "help" });
const { number, token } = await desk.openTicket({ email, subject, body, kind: "bug" });
const ticket = await desk.ticket(token);
await desk.reply(token, "It happens on Firefox too.");
await desk.requestLink(email);
const mine = await desk.myTickets(customerToken);
const top = await desk.forum({ sort: "votes" });
await desk.startTopic({ email, kind: "suggestion", subject: "Dark mode", body: "Please." });
await desk.vote(1007, true, customerToken);
await desk.setPicture(token, "gravatar");          // or "none", or "upload" with base64 data
const { use, avatar } = await desk.picture(token);
```

Each write does its own stamp. Errors are thrown as `Error` with
`status` set to the HTTP status.

## Mail

With project mail set up on the server, customers can also write to the
desk's address, `help+desk@<the server's mail domain>`. New mail opens a
ticket; replies to the desk's mail land on the customer's ticket; the
team's answers go back by mail. See [protocol/counter.md](protocol/counter.md) for the rules.
