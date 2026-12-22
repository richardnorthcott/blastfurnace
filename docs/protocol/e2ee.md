# Encrypted spaces

MLS spaces the server cannot read.
Part of the [protocol reference](README.md).

## End-to-end encrypted spaces (`e2ee`)

**Preview in 1.0.** Encrypted spaces work and are tested, but are a
preview: they rest on OpenMLS 0.10, which is still a release candidate,
and the outside security review isn't finished. Their wire format may
still change in a 1.x release, with an upgrade path. `e2ee_status`
answers `preview: true`, and apps should say so where a space is made.

A space can be made end-to-end encrypted when it is created. Its words
are then readable only on its members' devices: the server stores, orders
and relays ciphertext. It uses MLS (RFC 9420) through OpenMLS, with the
hybrid post-quantum cipher suite
`MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519` (`0x004D`: X-Wing, that is
ML-KEM-768 with X25519, then ChaCha20-Poly1305 and SHA-256). Spec §17 is
normative.

**Making one.** `create_space {name, kind, e2ee: true}`. The setting is
fixed for the life of the space; an existing space can't be converted.
`e2ee_status {space}` shows the cipher suite, the epoch, whether this
device has joined, every member with their devices and whether each can
read, agents that can read, and devices still waiting to be removed.

```json
{"action": "create_space", "name": "Board", "kind": "closed", "e2ee": true}
-> {"space": "s_…", "e2ee": true, "pending": false}

{"action": "e2ee_status", "space": "s_…"}
-> {"space": "s_…", "e2ee": true, "protocol": "MLS 1.0 (RFC 9420)",
    "ciphersuite": "MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519",
    "ciphersuite_id": 77, "epoch": 3, "joined": true, "device_epoch": 3,
    "devices": 3, "pending_removals": [], "held": [], "agents_reading": [],
    "waiting": [], "members": [{"account": "a_…", "handle": "ken",
    "can_read": true, "devices": [{"device": "d_…", "in_group": true}]}]}
```

Everything else is automatic: apps use `post`, `comment`, `task` and the
rest as usual. On each `sync` the client keeps its key packages stocked
and, when members or their devices changed, commits the change to the
group before it sends anything sealed. Posts, comments, titles, card
values and search are local, over the decrypted text.

**Groups.** One MLS group per space; its group id is the space id's
bytes. Every device of every member (people and agents alike) is a leaf.
A leaf's MLS credential is the device id and a hybrid device-key
signature over the leaf's MLS signature key, so a leaf is tied to a
device listed in the directory.

**Before sealing** a client checks every leaf of the group as it is, not
as the host lists it: a device in the directory, not signed out, a
member's, whose key signed the leaf's credential. While one fails, sealed
words wait in the outbox, `held` in `e2ee_status` says why, and the next
`sync` removes the leaf. (A commit that brings such a leaf is still
merged: refusing it would split the group.)

**Approved devices only (`devices.log`).** When a member's account has a
device log ([onboarding.md](onboarding.md#your-devices-log-deviceslog)),
only the devices it approves are leaves: a client adds no other device,
removes any it finds, and holds sealing while one is there. A password
sign-in alone isn't approved; pairing from a trusted device or a recovery
code approves it. Each client pins the logs it has seen (the first copy
is trusted as it is) and takes only extensions of the pinned copy, fetched
with `/v1/device_logs/get` when the directory's `logs` head changes:

- a **shorter** log keeps the pinned copy and notes it (the server may
  hide a revocation);
- a log that **isn't an extension** (another entry at a place, a bad
  signature or signer) puts the person in `conflict`: all of their devices
  are kept out and sealing in every space shared with them is held. It is
  never accepted from the server's word alone;
- a log **started again** (`recover`) puts them in `changed`: their
  devices are kept out until someone accepts it with `keys_accept
  {account, head}`. Your own account's is accepted by your devices.

`people_keys {account? | space?}` lists each person's state (`none`, `ok`,
`changed`, `conflict`), the pinned `log` and their `unapproved` devices.
Accounts without a log work as before.

**High-security spaces (`e2ee.high_security`).** An encrypted space can
be made high-security, at creation (`create_space {e2ee: true,
high_security: true}`) or later (`space_security {space, high_security:
true}`). It can't be turned off. From then on a device is a leaf only when:

1. its account's device log approves it; and
2. a space admin vouched for that member's log, with the event
   `{"kind": "member_verify", "account", "gen", "n", "head"}` (entry `n −
   1` of generation `gen` has head `head`). The space's creator needs none.

An admin vouches only for people they verified themselves
(`verify_show`, `verify_scan`, `verify_confirm`), so members don't each
have to verify everyone. `space_security` vouches for every member the
admin verified and answers `{ready: false, missing: [{account, handle,
why}]}` while any member has no log or isn't verified; `check: true` only
asks. `member_verify {space, account}` vouches for someone who joins
later. After a member starts their log again (`recover`) the generation
differs, so they are out until an admin vouches again.

Enforced in two places. The host (event `space_high_security`, engine
rules) refuses a commit that adds another device and counts such devices
among those to remove, from its mirror of the accounts' logs. Every
client checks each leaf before sealing whatever the host allowed: the
vouched head must be in its own pinned copy of the log. High-security
spaces aren't shared with partner servers yet. `e2ee_status` answers
`high_security`.

**Sealed events.** An event that carries words keeps its outer form and
signature, with the words taken out, and gains an `e2ee` field:

```json
{
  "id": "e_…",
  "event": {
    "v": 1, "space": "s_…", "author": "a_…", "device": "d_…", "ts": 1797241166378,
    "op": {"kind": "post_create", "post": "p_…", "title": "", "body": "",
           "post_type": "decision", "no_bump": false},
    "e2ee": {"epoch": 3, "ct": "<base64url MLS PrivateMessage>"}
  },
  "sig": "…"
}
```

The outer op is the sealed view: every text (titles, bodies, labels,
descriptions, list values…) empty, `card` and comment `anchor` left out;
ids, kinds and links stay, so the server can still order and check the
event. The MLS message's authenticated data is `blastfurnace-e2ee-v1` ‖ 0
‖ space ‖ 0 ‖ the canonical outer op, and its plaintext is JSON
`{"op": <the full op>, "attachment_keys": {}}` (`attachment_keys` is
for files' keys). A reader checks that the opened op's sealed view is the
outer op. Sealable kinds: `post_create`, `post_edit`, `comment_create`,
`comment_edit`, `branch`, `task_set`, `goal_set`, `run_set`,
`run_review`, `run_artifacts`, `run_sandbox`, `commission_set`, `commission_review`, `list_set`, `list_item_set`; in an
encrypted space they must be sealed. A run artifact's `url` shows as
`https://sealed.invalid/` outside. Files can't be attached (`attach`) in
an encrypted space yet: the host would hold them readable, so it refuses;
encrypting files on the device, with their keys in `attachment_keys`, is
to come. Events
without `e2ee` are unchanged, so the ids and vectors of other spaces stay
the same. What can't be opened (sent before this device joined) shows as
`[encrypted]`.

**Commits.** `mls_commit {epoch, commit, welcome?, add, remove}` carries
an MLS commit (and the welcome for added devices). The host takes one
commit per epoch, for the epoch the space is at; a second one for the
same epoch is refused and its sender tries again. The host also checks
that `add` lists only devices of members that aren't revoked, and that
`remove` lists only devices that shouldn't be there any more (their
account left, or the device was revoked). Sealed events must be at the
space's current epoch, and while a removed device is still in the group
the host refuses sealed events (`e2ee_stale`), so a removed device never
gets words sent after its removal. Clients add and remove devices on
sync; any member's device may commit.

**Key packages.** Each device uploads 20 one-time key packages and a
last-resort one (replaced every 30 days), and tops up below 8:

| Route | Meaning |
| --- | --- |
| `GET /v1/e2ee/key_packages` | `{device, count, last_resort_at}` for the calling device |
| `PUT /v1/e2ee/key_packages` `{packages, last_resort?}` | upload (base64url TLS-encoded KeyPackages, each at most 16 KiB; 100 at a time, 100 kept) |
| `POST /v1/e2ee/claim` `{space, accounts, have}` | a member takes one package for each device of those accounts that isn't in `have`: a one-time one, else the last-resort one -> `{packages: [{device: {id, account, public, name, revoked}, key_package}], unreachable}` (`unreachable`: partner domains that didn't answer) |
| `POST /v1/federation/e2ee/claim` | the same between servers (signed, §14.3), for a shared space's partner's people |

**Refused in encrypted spaces.** The server's AI (`ai_complete` with the
space), forge hooks, and the server's bot (`@furnace`, which signs
bridges, connectors and imports) can't be used; connectors (`/mcp`)
never hold keys. An agent can work in the space only as a member, with
its own device. Server search finds nothing in it.

**Federation.** An encrypted space can be shared: `rules.e2ee` is set by
the host from the space and shown to the partner's admin. The partner
replicates ciphertext; its people's devices join the same group, with
key packages claimed from their server. When a company is removed or
disconnects, its people leave the space and the next sync removes their
devices from the group.

