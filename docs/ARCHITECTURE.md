# Architecture

## The shape

```
Apps (Swift, Kotlin, C…)        blastfurnace CLI / bots / agents
        │  blastfurnace.h (C)                   │
        ▼                                 ▼
 ┌────────────── blastfurnace-client ───────────────┐
 │ JSON action API · outbox · sync · sign-in        │
 │ local replica: blastfurnace-engine on SQLCipher  │
 └────────────────────────┬─────────────────────────┘
                          │ HTTPS (TLS 1.3, X25519MLKEM768 preferred)
                          ▼
 ┌────────────── blastfurnace-server ───────────────┐
 │ accounts · tokens · invites · audit chain        │
 │ host: blastfurnace-engine on SQLCipher (order)   │
 │ forge webhooks (Gitea, Forgejo, GitHub, GitLab)  │
 └──────────────────────────────────────────────────┘
```

Every change anyone makes is an **event**: an operation (create a post,
reply, set a task, report a run…) signed by the device that made it. The
server is the **host**: it checks each event against the rules (is this
account a member, may this role do this, does the parent exist), gives it
the next sequence number, and stores it. Clients keep a **replica**: they
apply the same events, in the host's order, with the same engine code, so
a client's library is exactly the server's state for the spaces it is in.

The same `blastfurnace-engine` crate runs on both sides. `Mode::Host` enforces
the rules; `Mode::Replica` checks signatures and trusts the host's order.
Because the rules live in one place, the apps can't drift from the server.

## Data model

- **Space**: a team area (open, closed, secret, or a DM). Members have a
  role: guest < agent < member < reviewer < admin < owner. A space can be marked a
  project, which turns on its board.
- **Post**: the unit of discussion. Types: discussion, question,
  announcement, decision, request, change (a PR), release, incident,
  idea. Questions can be resolved with an accepted answer.
- **Comment**: a reply, nested to any depth. Each has a materialized path
  of six-digit segments (`000001.000003`), so a whole subtree is one
  ordered range query. Comment kinds: comment (which may be anchored to
  lines of code), decision, task, question, system (forge events), run
  result, and the marker a moved branch leaves.
- **Bumping**: a reply, an agent's report or an accepted answer moves the
  post up the feed and says why ("Ken replied to your comment"). A post
  can be made without bumping for low-value updates.
- **Branch**: any comment can start a new post. *Copy* keeps the original
  thread intact and copies the comments up to that point into the new
  post; *move* moves that subtree and leaves a marker.
- **Tasks**: belong to a post (and optionally to a comment), with owner,
  due date, priority, labels and status (todo, doing, done, cancelled).
  The board view of a project space is the tasks of its posts.
- **Runs**: an agent's piece of work on a post: state (queued, running,
  needs approval, done, failed, stopped), steps, summary, and the
  comment that asked for it and the one that reports the result.
- **Read state, follows and snoozes** are local to the device for now.

## Home: lanes, not a firehose

Home sorts what is new into lanes, scored and ordered:

1. **Needs you**: mentions, replies to you, approvals and tasks assigned to you
2. **Agent reports**: runs that finished or need approval
3. **Following**: posts you wrote, replied to or followed
4. **Everything else**, grouped by space
5. **My tasks**

## Storage

Both the server and every client use SQLCipher (SQLite with AES-256
page encryption) with a random 256-bit raw key. Builds without
SQLCipher refuse to open a store. Full-text search uses FTS5 with the
trigram tokenizer, so Japanese, Chinese and Korean search works
without word segmentation; queries under three characters fall back to
`LIKE`.

Deletes are tombstones: the row is marked deleted, the text in the
stored event is replaced with `[deleted]`, and the event is flagged
redacted so replicas know not to expect a valid signature on it.

## Sync

- **Push**: the client's outbox sends signed events in batches of up to
  200. If the server is unreachable the events wait and the app shows
  them as pending; the server's refusals are kept so the person can
  retry or discard.
- **Pull**: `GET /v1/events?since=N&wait=25` is a long poll. The server
  wakes waiting clients as soon as a new event is stored.
- **Joining a space** backfills its history from `/v1/spaces/{id}/events`.
  Leaving or being removed deletes the space from the device.
- The directory of accounts and device keys has its own version number,
  so clients refresh it only when it changes.

## The action API

Every app talks to the client core through one call: a JSON request
`{"action": "...", ...}` in, `{"ok": true, "result": ...}` or
`{"ok": false, "error": "...", "code": "..."}` out. Error codes are
`signed_out`, `offline`, `locked`, `forbidden`, `not_found` and
`invalid`. `blastfurnace help` lists every action. The CLI and every app built on the
client core use exactly the same list, and a test fails if an
action isn't documented.

## Apps

Apps link the client core through the C interface in
`crates/blastfurnace-ffi/blastfurnace.h`: one function takes a JSON action and returns
a JSON answer, and a second runs the long-poll sync on its own thread. The
app keeps the library key in the platform's secure store (Keychain,
Android Keystore, DPAPI, Secret Service) and passes it in when it opens
the library. Reference apps that show every protocol call are planned for
Blastfurnace 1.1.

## Everything else

[FEATURES.md](FEATURES.md) is a tour of the rest: workflows, Make me a
tool, the Library and file stores, The Counter and The Forecourt, Spend,
logs, the second lock, anchoring and discovery.

## What is not built yet

- Reference apps (a basic web client is at `/web`)
- Federation beyond sharing spaces: handing a space's hosting to another company, DNSSEC (shared spaces between two companies' servers are built, and an optional hub adds a directory, a relay, invite links, a blocklist and abuse reports; see PROTOCOL.md)
- End-to-end encrypted spaces (MLS); today the server can read content
- Push notifications (APNs, FCM, Web Push) from the server itself (an optional hub can send content-free wake-ups)
- Hardware keys (FIDO2) for the second lock
- Calls and meetings themselves (the calendar and meeting kinds are built)
- Writing back to the forge (comments from Blastfurnace onto the PR)
- Read state that follows you between devices
