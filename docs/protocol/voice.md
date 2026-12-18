# Voice, video and stages

Rooms, huddles, stages, SFUs and TURN.
Part of the [protocol reference](README.md).

## Voice, video and stages (`voice`, `voice.sfu`, `voice.stage`)

Persistent voice rooms and stages in a space (Discord's voice and Stage
channels) and huddles on a space or a post (Slack's huddles). The server
does **signalling and room control only**; it carries no audio or video.
Media is pluggable:

- **Mesh** (`media: "mesh"`): WebRTC between the participants, which
  exchange offers, answers and ICE candidates through the room's
  signalling channel. Up to `mesh_max` people (6 unless the admin
  changes it).
- **SFU** (`media: "sfu"`, feature `voice.sfu`): when the server admin set
  up an SFU, stages and rooms larger than `mesh_max` use it. Joining
  returns the SFU's address and a room access token the server minted;
  the SFU itself (LiveKit, or one that takes LiveKit's tokens) is run by
  the admin.

Room definitions are kept in the server's database (`srv_voice_rooms`);
who is in a room, their flags and the signalling log live in the server's
memory and are gone when it restarts (clients rejoin on `gone`).

### Rooms and huddles

| Route | |
|---|---|
| `GET /v1/voice/rooms?space` | Rooms and live huddles in your spaces: each room object below |
| `POST /v1/voice/rooms {space, name, kind?: voice\|stage, max?, locked?, allow_agents?, allow_guests?, recording_consent?}` | `voice.manage` (space admins); `max` 2–1000, default 25 (voice) or 500 (stage); at most 200 rooms a space |
| `GET /v1/voice/rooms/{id}` | One room |
| `POST /v1/voice/rooms/{id} {name?, max?, locked?, allow_agents?, allow_guests?, recording_consent?}` | `voice.manage`, or a huddle's moderators; people no longer allowed in are let go (`kicked`, reason `not_allowed`) |
| `DELETE /v1/voice/rooms/{id}`, `POST /v1/voice/rooms/{id}/end` | Delete a room / end a huddle; everyone gets `ended` |
| `POST /v1/voice/huddles {space? \| post?, name?}` | `voice.connect`; one live huddle per space or post: starting again answers the live one with `existing: true` |

A room object: `{id, space, name, kind: voice|stage|huddle, max, locked,
allow_agents, allow_guests, recording_consent, post, card_post,
started_by, created_at, ended_at, media: mesh|sfu, e2ee, live, you,
recordings}`. `live` is null when nobody is in it, else
`{participants, speakers, audience, queue, started_at, seq}`; `you` is
what the caller may do there: `{connect, speak, video, screen, moderate,
agent}`; `recordings` is `[{url, egress, at}]`.

A participant: `{account, handle, name, role: speaker|audience|listener,
muted, deafened, video, screen, speaking, hand, invited, server_muted,
agent, joined_at}`.

**Huddle cards.** When @furnace is in the space (the client's
`huddle_start` adds it as an agent when the person is a space admin) and
the space isn't end-to-end encrypted, a huddle gets a card of kind
`huddle`: on a space, a Discussion post of its own; on a post, a comment
on it. Live, the card has fields State `Live` and Started by, and a
`Join` button (`voice_join {room}`). When the huddle ends (the last one
leaves, a moderator ends it, or nobody joined within 2 minutes), the
space's post is edited, or a second comment is added on a post, with
State `Ended`, Duration (`under a minute`, `12 min`, `1 h 5 min`) and
Participants, and a body such as "Huddle with Aiko and Ken, 12 min." so
it is found by search. A recording reported by the SFU adds a comment
with its link.

**Transcripts.** Recording and transcription are the SFU's or an agent's
job. A Scribe (an Apprentice) may join a room that has `allow_agents` as a
listener, then post the notes with `meeting_import {space, title,
minutes, source: "Huddle", id: <room id>}` (Meeting notes), which finds
the action items.

### Joining and the signalling channel

| Route | |
|---|---|
| `POST /v1/voice/rooms/{id}/join {consent?, muted?, as?: speaker}` | `{session, participant, media, peers, after, ice, sfu?, room}` |
| `POST /v1/voice/rooms/{id}/leave {session}` | |
| `POST /v1/voice/rooms/{id}/state {session, muted?, deafened?, video?, screen?, speaking?, hand?}` | Your flags; answers your participant |
| `POST /v1/voice/rooms/{id}/signal {session, to, type, data}` | One message to one participant; `{seq}` |
| `GET /v1/voice/rooms/{id}/signal?session&after&wait` | Long-poll (wait ≤ 25 s): `{messages, next, reset, room}` |
| `GET /v1/voice/rooms/{id}/events?session&after` | The same as Server-Sent Events (`Last-Event-ID` resumes) |
| `POST /v1/voice/rooms/{id}/token {session}` | A fresh SFU token |
| `GET /v1/voice/ice` | ICE servers and TURN credentials |

Joining needs `voice.connect` (below), the room not locked (moderators
excepted), not full, no ban, and `consent: true` when the room has
`recording_consent` (else 428, `consent: …`); a locked room answers 403. Joining again from another
device takes over the place: the old session's calls answer 410. Each
join returns a new `session`; every later call names it. A participant
who hasn't polled (or held the event stream) for 60 seconds is dropped
(`left`, reason `timeout`).

In a mesh, **the joiner offers**: it sends an `offer` to each of `peers`;
each peer answers with `answer`; both trickle `ice`. Message types a
client may send: `offer`, `answer`, `ice`, `restart` (ICE restart),
`bye`. `data` is opaque to the server (for example `{sdp}` or
`{candidate, sdpMid, sdpMLineIndex}`) and at most 32 KiB as JSON; a
request is at most 64 KiB.

```json
POST /v1/voice/rooms/vr_…/signal
{"session": "vs_…", "to": "a_aiko", "type": "offer", "data": {"sdp": "v=0…"}}
```

A poll answers the messages after `after` that the caller may see:
broadcasts, and those sent to it (never its own private ones back):

```json
{"messages": [
   {"seq": 7, "from": "a_ken", "type": "joined", "data": {"account": "a_ken", "role": "speaker", "muted": false, …}, "at": 1765…},
   {"seq": 8, "from": "a_ken", "to": "a_aiko", "type": "offer", "data": {"sdp": "v=0…"}, "at": 1765…}],
 "next": 8, "reset": false, "room": {"id": "vr_…", …, "live": {…}}}
```

Messages the server sends: `joined` (a participant), `left` `{account,
reason: left|timeout|kick|ban|not_allowed}`, `state` (a participant),
`queue` `{queue}`, `invited` (to the invitee) `{by}`, `kicked` (to the
one let go) `{reason, by}`, `room` (the room's settings changed),
`token` (to one participant: a fresh SFU token after their rights
changed), `recording` `{url}` and `ended`. The log keeps the last 1,000
messages; `reset: true` means some were missed, and the client should
take `room.live` as the truth and renegotiate.

**Limits.** Each participant may send `signal_rate` signalling messages,
state changes and stage moves per 10 seconds (200 unless the admin
changes it); more answer 429 `slow down: …`.

### Stages (`voice.stage`)

A stage has speakers and an audience. People join as `audience` (muted,
no video or screen); moderators (`stage.moderate`) may join with `as:
"speaker"`. An audience member asks to speak with `POST
/v1/voice/rooms/{id}/stage {session, do: request}` (`hand` set, added to
`queue`; `cancel` withdraws). `live.speakers`, `live.audience` and
`live.queue` give the counts and the queue.

| Route | |
|---|---|
| `POST /v1/voice/rooms/{id}/stage {session, do: request\|cancel\|accept\|decline\|audience}` | Your own moves: ask, accept an invitation, step down |
| `POST /v1/voice/rooms/{id}/moderate {do, account}` | Moderators: `mute`, `unmute` (a server mute the person can't lift), `kick`, `ban`, `unban`, and on stages `invite` and `audience` |

`invite` brings someone who asked straight up as a speaker (and the
moderator themself); anyone else is `invited` and becomes a speaker when
they `accept`. Moving to the audience mutes and turns off video and
screen. In voice rooms and huddles `moderate` needs `voice.moderate`
(space admins, and a huddle's starter); on stages `stage.moderate`.

### Permissions

Rights are asked of one function, `perms::can(account, space, perm)` in
the server, the single place a roles system plugs in. With the built-in
roles:

| Permission | Owner, admin | Member, reviewer | Guest | Agent |
|---|---|---|---|---|
| `voice.connect` | yes | yes | if the room has `allow_guests` | listen only, if the room has `allow_agents` |
| `voice.speak` | yes | yes | if `allow_guests` | no |
| `voice.video`, `voice.screen` | yes | yes | no | no |
| `voice.manage`, `voice.moderate`, `stage.moderate` | yes | no | no | no |

People outside the space get 404. Audience members can't unmute, share
video or screen. On an SFU the token carries the same rights (below), so
the SFU enforces them; when they change, the server tells the SFU
(LiveKit's `RoomService/UpdateParticipant`, `RemoveParticipant` on kick)
and sends the participant a `token` message.

### SFU tokens (`voice.sfu`)

`sfu` in a join answer is `{kind: "livekit", url, room: "bf_<room id>",
token, expires_at}`. The token is a JWT signed with HMAC-SHA256 with the
admin's API secret, with LiveKit's claims
([Tokens & grants](https://docs.livekit.io/frontends/reference/tokens-grants/)):

```json
{"iss": "<API key>", "sub": "a_ken", "jti": "a_ken", "nbf": 1765000000, "exp": 1765003600,
 "name": "Ken", "metadata": "{\"space\":\"s_…\",\"room\":\"vr_…\",\"role\":\"audience\"}",
 "video": {"room": "bf_vr_…", "roomJoin": true, "roomAdmin": false, "canSubscribe": true,
           "canPublish": false, "canPublishData": true, "canPublishSources": [],
           "canUpdateOwnMetadata": false, "hidden": false}}
```

`canPublishSources` lists `microphone` (may speak), `camera` (may share
video) and `screen_share`, `screen_share_audio` (may share the screen);
`canPublish` is whether there is any. Moderators get `roomAdmin`. Tokens
last `token_ttl` seconds (an hour unless the admin changes it).

`POST /v1/voice/sfu/webhook` takes the SFU's webhooks: LiveKit signs each
with a JWT in `Authorization` (same key and secret) whose `sha256` claim
is the base64 SHA-256 of the body; anything else answers 401. An
`egress_ended` event's `egressInfo.fileResults[].location` (and `file`,
`segmentResults[].playlistLocation`) for room `bf_<id>` is kept as a
recording (https, s3 or gs URLs only).

### ICE servers and TURN

`GET /v1/voice/ice` answers `{ice_servers: [{urls: [stun…]}, {urls:
[turn…], username, credential}], username, password, ttl, uris,
expires_at}`. TURN credentials follow draft-uberti-behave-turn-rest-00
(coturn's `use-auth-secret`): `username` is `<expiry unix
seconds>:<account>`, `password` is base64(HMAC-SHA1(TURN secret,
username)), valid for `turn_ttl` seconds (a day unless the admin changes
it). Without a TURN secret only STUN servers are given.

### Settings

`GET/PUT /v1/admin/voice` (server admins): `{mesh_max, signal_rate,
sfu_kind: livekit, sfu_url, sfu_api_key, sfu_api_secret (write only),
stun: [], turn: [], turn_secret (write only), turn_ttl, token_ttl}`; the
answer adds `sfu_secret_set`, `turn_secret_set`, `sfu_ready` and
`webhook_url`. Secrets are kept in the server's encrypted database.

### Presence in views

`GET /v1/view/spaces` adds `voice: [{room, space, name, kind,
participants: [{account, name, muted, video, screen, speaking, hand}],
count, audience, started_at}]` for rooms with someone in them (a stage
lists its speakers only); `GET /v1/view/feed?space=` adds the same for
that space.

### End-to-end encrypted spaces

Room names and who is in a room are known to the server in every space.
A mesh call is encrypted end to end by WebRTC itself (DTLS-SRTP between
the participants). An SFU decrypts SRTP; in an `e2ee` space (the room's
`e2ee` is true) clients SHOULD add insertable-streams (SFrame) encryption
with a key exported from the space's MLS group (`MLS-Exporter("blastfurnace
voice", room id, 32)`), so the SFU forwards only ciphertext. No huddle
cards are posted in encrypted spaces, since the server can't write in
them.

### Federation (`voice` version 2)

People of another company in a shared space join its voice rooms and
huddles through their own server, which relays each voice request to the
space's host, the room's home (spec §14.10). The home decides with its
own permissions and room settings, keeps the live state and signalling
log, and mints SFU tokens and TURN credentials; the person's client talks
only to their own server, with the same routes and actions as for local
rooms (`voice_rooms`, `voice_join`, `voice_signal`, `voice_poll`, …).
Differences: a relayed long poll waits at most 10 s, and a room's SSE
stream (`/events`) isn't relayed (400; use `voice_poll`). A room a server
hasn't seen yet is found by asking the homes of the person's shared
spaces. Mesh calls with remote members expose addresses as below.

