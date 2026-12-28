# Getting started: sign-in by email, invites, pairing and Git

How a person gets onto a server, and how they bring others. Everything here
is optional for a server; `GET /.well-known/blastfurnace` says, before
anyone has signed in, which ways this one offers now:

```json
{
  "features": { "invites": 2, "pairing": 1, "signin.email": 1, "signup.git": 1 },
  "onboarding": {
    "email": true,
    "pairing": true,
    "invite_links": true,
    "git": [{ "host": "git.example.com", "kind": "gitea", "url": "https://git.example.com",
              "scopes": ["read:user", "read:organization", "read:repository"],
              "token_url": "https://git.example.com/user/settings/applications" }]
  }
}
```

A server leaves `signin.email` out while it can't send mail, and
`signup.git` out while its admin has listed no Git host. The document never
says which domains, organizations or repositories may register.

Only people use these. Every call that needs a session refuses agent
accounts, admin keys, and devices the server signs for (connectors,
integrations, hooks, apps) with 403; the client core marks the actions
person-only, so MCP tools don't include them.

## Tickets

Proving an address or a Git account gives a **ticket**: a secret that works
once, for 15 minutes, on the server that made it. It answers "who is this",
and stands in for an invite when registering:

- **`POST /v1/register`** takes `ticket` beside `invite`. It is enough when
  the address or Git account meets the admin's rule (below), or when an
  invite was mailed to the address. The new account is linked to what the
  ticket proves, and joins the spaces of those invites. Not for agents.
- **`POST /v1/login`** takes `ticket` and `link`. `handle` may then be left
  out if the ticket leads to one account. **The password is still needed**:
  five wrong ones end the ticket. With `link: true` the address or Git
  account is linked to the account once the password was right.

**A ticket alone never signs in to an existing account or adds a device.**
Signing in takes the password, or pairing with a device already signed in.
If a mailed code were enough, whoever took over a mailbox would get the
account's history at once and could ask to be let into encrypted spaces.
Someone who forgot the password pairs a new device, or asks a server admin
to set one.

**An address is never linked by itself.** The ticket's answer lists only
accounts whose owner linked the address: when making the account, with the
password, or while signed in. The list is there so an app can say "sign in
as aiko" to the person who typed the code.

| Method and path | Purpose |
| --- | --- |
| `GET /v1/account/identity` | Your linked address and Git accounts: `{email: {email, verified_at} \| null, git: [{host, login, linked_at}]}`. Only you and server admins see them; they aren't in the directory |
| `POST /v1/account/identity` | `{ticket}`: link what it proves to your account. An account has one address; a Git account belongs to one account |
| `DELETE /v1/account/identity?host=` | Unlink the Git account at `host`, or without it the address |
| `GET /v1/admin/emails` | Everyone's linked addresses (server admins) |
| `GET`, `PUT /v1/admin/signup` | `{domains: ["example.com"], git: [{host or url, kind, orgs, repos}]}`: who may register without an invite (server admins). Both lists are empty until an admin fills them. A domain matches exactly, not its subdomains; a Git host needs at least one organization or repository; one address or Git account makes one account |

## Signing in with an email address (`signin.email`)

| Method and path | Purpose |
| --- | --- |
| `POST /v1/signin/email` | `{email}` → `{sent: true, flow, digits: 8, expires_at}`: mails a code |
| `POST /v1/signin/email/verify` | `{email, code, flow}` → `{ticket, expires_at, email, accounts: [{handle, name}], invites: [{id, spaces: [{id, name}], from: {handle, name}, role, expires_at}], may_register}` |

The answer to the first call is the same for every address, and so is the
work behind it: the server doesn't look for an account, and the mail leaves
after the answer. What the address leads to is only in the second answer.

A code has 8 digits, works once, for 10 minutes, and allows 5 tries. It is
bound to the address and to `flow`, a secret only the asking app has, so
nobody else can try it or use up its tries. Server and app keep neither in
the clear: the server stores a hash of `flow` and an HMAC of the code, and
doesn't put the mail in its outbox. A wrong code, flow or address, and an
expired one, all answer the same 403.

Limits, all 429 and counted alike for known and unknown addresses: 3 codes
to an address in 15 minutes and 10 a day, whoever asks; 10 starts and 30
tries from a network (an IPv4 address or an IPv6 /64) in 15 minutes; 300
codes from a server in an hour. Mail to an address that bounced or
complained isn't sent; the answer doesn't say so.

Client actions: `email_start {server, email}` (keeps `flow` in the
library), `email_verify {server, email, code}`, then `register` or
`sign_in` with the `ticket`; `identity`, `identity_link`,
`identity_unlink`, `account_emails`, `signup_settings`.

## Invites (`invites` 2)

Version 1 is `POST /v1/admin/invites`, a bare one-time code. Version 2
adds mail, links, spaces, and a list:

| Method and path | Purpose |
| --- | --- |
| `POST /v1/invites` | `{people: [{email, name?}], spaces?, role?, note?, days?}` → `{people: [{email, state, link, app_link, invite, expires_at}], queued, mail}`: up to 300 people at once; 14 days unless `days` (1 to 30) |
| `POST /v1/invites/link` | `{spaces?, role?, days?, uses?}` → `{invite, link, app_link, spaces, role, uses, expires_at}`: 7 days and one use unless given (up to 1,000 uses) |
| `GET /v1/invites?all=` | Yours, or everyone's (server admins): `{invites: [{id, email, name, spaces, role, state, uses, max_uses, from, created_at, expires_at}]}`, `state` one of `open`, `queued`, `sent`, `failed`, `bounced`, `accepted`, `expired`, `revoked` |
| `DELETE /v1/invites/{id}` | Revoke one of yours (server admins: anyone's); mail not yet sent isn't |
| `POST /v1/invites/accept` | `{code}` from a link, or `{invite}`, the id of one mailed to your linked address → `{joined, join}` |
| `GET /join/{code}`, `GET /v1/public/join/{code}` | The page behind the link, and the same as JSON (`kind: "invite"`; `kind: "setup"` for [a new team's first admin](admin.md#several-teams-on-one-server-hosting)), as for a community's join link |
| `GET`, `POST /v1/invites/stop/{token}` | The stop link in the mail |

`state` in the answer to a send is `queued`, or why no mail goes: `link`
(this server has no mail), `suppressed` (mail to the address bounced, or
its holder stopped invitations), `limited` (3 invitations to one address in
a week) or `invalid`. **It never says that an address has an account**; the
sender always gets the link, to hand over another way.

**Who may invite** follows the rules that already hold. Server admins
bring people onto the server. Whoever holds `invite.create` in a community
brings them into that community, with the lightweight account its join
links make. For each space the sender must be allowed to add people
(`manage.members`, or `invite.create` in a community), and the role is
`guest` or `member`, never more. All this is checked again when the invite
is used: an invite from someone who lost the right, or whose account was
switched off, stops working.

**@furnace adds the person to the spaces** when they accept, so it must be
an admin there (the client's `add_furnace: true` does that, with the
sender's own signature). In an open space where it isn't, `join` lists the
space and the person's own device joins. End-to-end encrypted spaces are
refused: only a member's device can add someone to one. A community that
checks who joins takes no invite links, only its own join links.

**The link** is `https://<server>/join/<code>`; its page opens the app with
`blastfurnace://join?server=<address>&invite=<code>` (percent-encoded). A
link is a bearer secret: whoever has it can use it. So using one never
proves the address it was mailed to; only a code does.

The mail is plain text: who invites, to which server and spaces (a secret
space isn't named, nor behind the link), the note with each line quoted, the link, and a stop
link with `List-Unsubscribe` and one-click unsubscribing (RFC 8058). No
password or other credential. The note is at most 500 characters, without
control characters, and goes through the prompt firewall's redaction. The
text is deleted from the outbox once the mail has gone. A sender may mail
500 people a day, a server 2,000.

With `via` (`auto`, `public` or `tailscale`, feature `reach`) the links lead
to one of the server's [addresses](basics.md#ways-to-the-server-reach).
`auto`, the default, is the public one, or the tailnet's when the public one
only works on the server's own machine. The answer's `needs` is `tailscale`
when the links open only on the tailnet; the mail then says so first.

Client actions: `invites_send`, `invite_link`, `invites`, `invite_revoke`,
`invite_accept {url | server + code | invite, handle?, name?, password?}`
(makes the account when signed out; takes a community's join link too).

## Pairing a device (`pairing`)

A device that is signed in lets a new one into the account. The new device
makes its own key; **no private key is ever sent**.

1. The old device picks a random 32-byte nonce *Na* and sends its
   **commitment**. It shows a code (10 characters without 0, 1, I and O;
   once, 5 minutes) and the same as a QR code:
   `blastfurnace://pair?server=<address>&code=<code>&k=<its device id>`.
   The address is its own, or the one asked for (`pair_start {via}`).
2. The new device takes the code with its own public key. It gets the old
   device's public key (which must have the id `k`, if it scanned) and the
   commitment, and only then sends its own nonce *Nb*.
3. The old device opens the commitment by sending *Na*; the new one checks it.
4. Both show the **number** (`123 456`). A person compares them.
5. If they match, the old device signs an **approval** with its device key.
   The server checks it, adds the new device, and hands it a session. The
   new device takes the session only with that approval, after checking the
   signature itself.

With `len(x)` the 8-byte big-endian length of `x`, and keys and nonces as
raw bytes:

```text
commitment = SHA-256("blastfurnace-pair-commit-v1" ‖ 0x00 ‖ len(old key) ‖ old key ‖ len(Na) ‖ Na)
digest     = SHA-256("blastfurnace-pair-number-v1" ‖ 0x00 ‖ len(pair id) ‖ pair id ‖ len(old key) ‖ old key
                     ‖ len(new key) ‖ new key ‖ len(Na) ‖ Na ‖ len(Nb) ‖ Nb)
number     = the first 8 bytes of digest, big-endian, modulo 1,000,000, as six digits
```

The number covers both keys and both nonces, so a server (or anyone
between) that swaps a key makes the two screens differ. The commitment
keeps it from trying nonces until they agree: it has to choose before it
knows the other side's, which leaves one chance in a million per attempt,
in front of two people looking.

The approval is the canonical JSON of `{v: 1, pair, account, by, device,
number, ts}`, signed with the context `blastfurnace-pair-v1`: `by` is the
old device's id, `device` the new one's public key. A session token alone
can't approve.

| Method and path | Purpose |
| --- | --- |
| `POST /v1/pair` | Old device: `{commitment}` → `{pair, code, expires_at}` |
| `GET /v1/pair/{id}` | Old device: `{state, expires_at, new_public?, new_name?, new_nonce?}` |
| `POST /v1/pair/{id}/reveal` | Old device: `{nonce}`, once the state is `answered` |
| `POST /v1/pair/{id}/decide` | Old device: `{approve: true, approval, sig}` or `{approve: false}` |
| `POST /v1/signin/pair` | New device: `{code, device: {public, name?}}` → `{pair, claim, commitment, old_public, account, expires_at}`; `claim` is its secret for the next two |
| `POST /v1/signin/pair/nonce` | New device: `{pair, claim, nonce}` |
| `POST /v1/signin/pair/status` | New device: `{pair, claim}` → `{state, expires_at, old_nonce?}`, and once, when approved, `{approval, sig, session: {token, account, device, admin}}` |

States: `waiting`, `claimed`, `answered`, `ready`, `approved`, `done`,
`rejected`, `expired`. A network may try 10 codes in 15 minutes. A paired
device is like one signed in with the password: it reads ordinary spaces'
history, and an encrypted space from when a member's device adds it.

Client actions: `pair_start` on the old device, `pair_claim {url | server +
code}` on the new one, `pair_status {wait?}` on both, then `pair_approve
{number}` (the number the person compared; another is refused) or
`pair_reject`.

## Signing up with a Git account (`signup.git`)

| Method and path | Purpose |
| --- | --- |
| `POST /v1/signin/git` | `{host, token}` → a ticket's answer, with `git: {host, login, name}` |
| `POST /v1/git/people` | `{repo, token?}` → `{repo, people: [{login, name, email}]}`: a repository's collaborators, to invite |

`host` is one the admin listed: GitHub, GitHub Enterprise, Gitea, Forgejo,
GitLab or GitCafe (`git.cafe` only). The person makes a token with the scopes in `onboarding.git`,
which only read. The server asks the forge who the token belongs to, and
whether they are in a listed organization (a GitLab group's members; on
GitHub an active membership) or may write to a listed repository. Then it
drops the token: it isn't stored or logged, and no error repeats it.

GitCafe has no call that answers this directly, so the server looks for the
person in the organization's member list (an outside collaborator doesn't
count) or among the repository's collaborators who may write. That second
list holds only people given access to the repository itself; when access
comes through an organization or a team, list the organization. Their token
must be allowed to read the list; if it isn't, they aren't let in.

A Git account is known by the forge's number for it (GitCafe's `actorId`), so someone who takes
over a freed user name is someone else. The forge's word about mail
addresses isn't used: the ticket shows no invites and links no address.

`git_people` is for server admins, and for people who may add members to a
space connected to that repository. It asks with the given token, else
their linked token for the forge (`forge_token`), else the connection's.

Client actions: `git_verify {server, host, token}`, `git_people {repo,
token?}`.

## Single sign-on (`signin.sso`)

A server admin lists the organization's identity providers: any OpenID
Connect provider (Okta, Microsoft Entra ID, Google Workspace, Keycloak,
WorkOS and others). People then sign in there instead of with a password.

| Method and path | Purpose |
| --- | --- |
| `GET /v1/signin/sso/providers` | `[{id, name}]`: the providers to offer on the sign-in screen |
| `POST /v1/signin/sso/start` | `{provider, flow}` → `{url, expires_at}`: the address to open in a browser |
| `GET /v1/signin/sso/callback` | Where the provider sends the browser back (`code`, `state`); answers a small page |
| `POST /v1/signin/sso/finish` | `{flow}` → `{pending: true}` until the browser came back, then a ticket's answer with `sso: true`, once |
| `GET`, `PUT /v1/admin/sso` | `{providers: [{id, name, issuer, client_id, client_secret, domains, provision}]}` (server admins). The answer never shows a secret (`has_secret` instead) and gives `redirect_uri`, the address to register at the provider. A provider sent without `client_secret` keeps its old one |

`flow` is a secret of 16 to 200 characters that only the asking app holds,
as with mailed codes. The server uses the authorization code flow with PKCE
(S256), a `state` and a `nonce`; it exchanges the code with the client's
secret (HTTP Basic), then checks the ID token: its signature with the
provider's published keys (RS256 or ES256), its issuer, its audience (and
`azp` when there are several), its expiry and its nonce. A sign-in left
for 10 minutes, a callback used twice, and a result collected twice are
refused.

The ticket names the provider's subject. Its account is the one linked to
that subject; else, the first time, the account with the provider's
verified address, when the address is at one of the provider's `domains`;
else, with `provision: true`, a new one (its handle from the address).
An address outside the provider's `domains` is refused when the list
isn't empty. **A ticket from single sign-on signs in without the
password**, and without a second factor: the admin chose to trust the
provider, which should ask for one itself. Switched-off accounts are never
found.

Client actions: `sso_providers {server}`, `sso_start {server, provider}`
(keeps `flow` in the library), `sso_finish {server}`, then `sign_in
{server, ticket}`; `sso_settings {providers?}` for admins.

## Automatic account set-up (`scim`)

An identity provider makes, renames, switches off and on, and removes
accounts with SCIM 2.0 (RFC 7643, 7644), at `/scim/v2`, with a token a
server admin made:

| Method and path | Purpose |
| --- | --- |
| `POST /v1/admin/scim/tokens` | `{name}` → `{token, name, base_url}`, shown once (server admins) |
| `GET /v1/admin/scim/tokens` | `[{id, name, created_by, created_at, last_used}]` |
| `DELETE /v1/admin/scim/tokens/{id}` | Stops a token |
| `GET /scim/v2/ServiceProviderConfig` | What is supported: PATCH and filters; no bulk, sort or passwords |
| `GET /scim/v2/Users` | `filter` (`userName`, `emails.value` or `externalId` `eq "…"`), `startIndex`, `count` |
| `POST /scim/v2/Users` | Makes an account: the handle from `userName`, the name from `displayName` or `name`, the work address linked. 409 `uniqueness` when an account has the address |
| `GET`, `PUT`, `PATCH /scim/v2/Users/{id}` | Reads or changes one; PATCH takes `add` and `replace` (Entra ID's `"False"` too) |
| `DELETE /scim/v2/Users/{id}` | Switches the account off; nothing it wrote is deleted |

A switched-off account can't sign in, and its sessions end at once. Agents'
accounts aren't listed or changed. A user is shown with the extension
`urn:blastfurnace:scim:user` holding its `handle`. Client actions:
`scim_token_create {name?}`, `scim_tokens`, `scim_token_remove {id}`.

## Your devices' log (`devices.log`)

Each account keeps a **device log**: the account's own signed list of the
devices it trusts. Only its trusted devices can extend it. The server
keeps it and hands it out but can't write to it, so a device the server
puts in the directory on its own is **unapproved**. Every entry is checked
the same way by the server and by every client
(`blastfurnace_proto::devicelog`).

An entry, signed with context `blastfurnace-device-log-v1` over its
canonical JSON by the device or recovery key in `by`:

| Field | Meaning |
| --- | --- |
| `v` | 1 |
| `account`, `n`, `gen` | Whose log, its place (0, 1, 2… without gaps), its generation (+1 at each `recover`) |
| `prev` | The head of entry `n − 1`; empty at 0 |
| `kind` | `root`, `add`, `revoke`, `recover` |
| `role` | `device`, or `recovery` for a recovery code's key |
| `device`, `key` | The device (or recovery key) it is about, and SHA-256 of its whole public key (base64url) |
| `public` | Recovery keys only: their whole key, since they aren't in the directory |
| `by` | The signer |
| `basis` | `first`, `paired`, `existing`, `recovery_code`, `none` |
| `ts` | When, in ms; a claim |

The **head** of an entry is SHA-256 of `blastfurnace-device-log-head-v1`,
a zero byte and the canonical entry, base64url; the signature stays out.
Rules: `root` starts the log and `recover` starts a new generation, each
signed by the device it names; `add` and `revoke` are signed by a key
trusted in the current generation; `recover` drops trust in every earlier
key; a recovery key only signs `add` (of the device sending it) and is
only added or revoked; a revoked key never comes back. A device the log
revokes is revoked in the directory too.

| Method and path | Purpose |
| --- | --- |
| `POST /v1/device_logs` | `{entries: [{entry, sig}], publics?: {"d_…": key}}`: extend your own log; `publics` gives keys of devices not yet in the directory (one being paired) → `{n, head, gen}`. 409 `log_moved` when another entry came first |
| `POST /v1/device_logs/get` | `{want: {"a_…": next_n}}` → `{logs: {"a_…": [{entry, sig}]}, more}` |
| `POST /v1/device_logs/mine` | `{log, waiting_until}`: your whole log, and a recovery that is waiting |
| `POST /v1/device_logs/recover` | `{entry}`: a `recover` naming this device. When a device the log trusts was used in the last 30 days it waits 72 hours → `{waiting_until}`; else it applies → `{n, head, gen}` |
| `POST /v1/device_logs/recover/cancel` | From a trusted device |

`GET /v1/directory` adds `logs: {"a_…": {n, head}}` (`n` is the length).
The waiting period stops someone who only has the password; it doesn't
stop a server that lies, which the clients' own checks are for.

How a device gets in: a new account's first device writes `root` at
registration; an account made before writes it with `device_log_start
{approve?: [device]}`, naming its other devices that really are its own;
pairing from a trusted device adds the new one (`pair_approve` answers
`approved`); `device_recovery_code` (from a trusted device; shown once,
replaces the old one) makes a code of 32 characters whose key
(SHA-512 of `blastfurnace-recovery-key-v1`, a zero byte and the code) is
added to the log, and `device_recover {code}` on a new device adds it with
that key. `device_recover` without a code writes `recover`. A password
sign-in works as before but stays unapproved. `revoke_device` revokes in
the log too when the device doing it is trusted (`in_log`).

Client actions: `device_trust` (`{state: none|ok|unapproved|recovering,
log, recovery_code, waiting_until?, devices: [{device, name, fingerprint,
state, this}]}`), `device_log_start`, `device_recovery_code`,
`device_recover`, `device_recover_cancel`, `device_history {account?}`.

Clients pin each person's log and keep unapproved devices out of
encrypted spaces ([e2ee.md](e2ee.md)).

### Verifying a person (`devices.verify`)

Two ways, both against the log as this device pinned it:

- **QR code.** `verify_show {account}` answers this account's own link,
  `blastfurnace://verify?s=<server>&a=<account>&g=<gen>&n=<n>&h=<head>`
  (`n` the log's length, `h` the head of entry `n − 1`). The other person
  scans it with `verify_scan {url}`: their copy of entry `n − 1` must have
  head `h` → `verified`; another head → `mismatch` (the person goes into
  `conflict`); a longer log than theirs → `withheld` (the server kept
  entries from them). This also shows a hidden revocation.
- **Safety number.** `verify_show` also answers 60 digits in 12 groups of
  five: SHA-512 of `blastfurnace-safety-number-v1`, a zero byte, and the
  two (account id, head of the current `root` or `recover` entry) pairs,
  sorted by account id, each string with a 4-byte big-endian length; each
  of the first 12 five-byte groups, mod 100000. It doesn't change when
  devices come and go. Both read it aloud and confirm with
  `verify_confirm {account, number}`, which refuses another number.

A verification is a statement `{v: 1, owner, by, account, gen, n, head,
state: verified|cleared, ts}`, signed with context
`blastfurnace-verify-v1` by the device that made it. `PUT
/v1/verifications {statement, sig}` keeps it on the server (only your own,
signed by the device sending it; a newer `ts` replaces) and `GET
/v1/verifications` hands yours to your other devices, which take one only
when its `by` is approved in your own log. A person counts as verified
while the statement's `gen` is their log's current one and they aren't in
`conflict`: starting again (`recover`) resets it, adding devices doesn't.
`verify_clear {account}` forgets it. `people_keys` answers `verified`.

High-security spaces use verification: see [e2ee.md](e2ee.md). Not yet
built (planned): comparing heads inside encrypted messages, and notices.

## A repository that names its server

A team can put `.blastfurnace.json` at the root of a repository's default
branch:

```json
{ "server": "https://blastfurnace.example.com" }
```

`find_server` then takes the repository's address (`https://host/owner/repo`,
`git@host:owner/repo`, `ssh://…`, `host/owner/repo`) as `query` or `repo`,
or `path`, a checkout on the same computer (only there: a connector can't
use it). The result has `how: "repo"`, is **never `verified`**, and says in
`note` where the name came from: anyone who can change a repository can
name any server in it. An app shows the note and asks; nothing is joined.

The file is fetched without credentials over https from the forge's raw
address: at most 16 KiB, no redirects, and only from public addresses; the
server it names must be public and https too. A private repository answers
"not found"; give the checkout's path instead.

## Setting up a new server

While `/.well-known/blastfurnace` says `"setup": {"needed": true, "message"}`,
the server has no admin. `POST /v1/register` with `setup_token`
(`bfsetup_…`; accepted as `invite` too) makes the admin; any other
registration answers 403 `{"error", "code": "setup_required"}`. Ticket
answers carry `setup_needed`. An app shows a setup-token field instead of
the invite field, and says where the token is: the server's console and
the file `setup-token` in its data folder.

## Sessions

- `GET /v1/session` → `{kind: web|app|agent|internal, created_at,
  last_used, idle_minutes, expires_at, absolute_expires_at, reauth_at,
  fresh, fresh_until}`, and for agents `rotate_after` and `expires_soon`.
  Registering, signing in and `GET /v1/me` carry the same as `session`.
- `POST /v1/session/reauth {password, code?}` → `{ok, session}`. Needed
  after a 403 with `code: "reauth_required"`; then send the request again.
  `code` is the second factor's, when the account has one on.
- `POST /v1/session/rotate` (agent sessions) → `{token, session,
  old_ends_at}`.

## A second factor (`signin.mfa`)

An account may turn on an authenticator app (TOTP, RFC 6238: SHA-1, 30 s
steps, 6 digits). With it on, `POST /v1/login` and
`POST /v1/session/reauth` take `code` beside the password: without it
the answer is 401 `{"code": "mfa_required"}`; a wrong code, or one used
already, is 400. A code is good once and one step either side of now.
Ten recovery codes (`xxxx-xxxx-xxxx`, case and spaces ignored), shown
once, each stand in for a code once; the server keeps only their
SHA-256.

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/mfa` | | `{totp, on_at, recovery_left, required}` |
| `POST /v1/mfa/totp/start` | | `{secret, uri}` (`otpauth://`, for a QR code); fresh password needed |
| `POST /v1/mfa/totp/confirm` | `{code}` | `{ok, recovery_codes}`; turns it on |
| `POST /v1/mfa/recovery` | | `{recovery_codes}`: new ones, the old stop; fresh password needed |
| `POST /v1/mfa/off` | `{code}` | `{ok}`; fresh password needed; refused for admins where required |

The server setting `admin_mfa` (`optional` unless set, or `required`):
when required, an admin without a second factor gets 403
`{"code": "mfa_setup_required"}` for the sensitive requests that need a
fresh password, until they turn one on. Admin keys are exempt. Turning
it on, off, using a recovery code, renewing them and wrong codes are
audited (`mfa_on`, `mfa_off`, `mfa_recovery_used`,
`mfa_recovery_renewed`, `mfa_failed`).

## Passkeys and security keys (`signin.passkey`)

WebAuthn credentials count as the second factor wherever a code does:
`passkey` beside the password at `/v1/login` and
`/v1/session/reauth`, instead of `code`. The relying party is the host
of the server's `public_url`, and answers must come from its origin
(the web client on the server), so a look-alike site gets nothing. ES256
and EdDSA keys; attestation is not checked (`none`). Each challenge
lasts two minutes and works once; a counter that counts must go up.
Values are base64url without padding.

| Route | Body | Answer |
| --- | --- | --- |
| `GET /v1/passkeys` | | `{passkeys: [{id, name, kind, created_at, last_used}]}` |
| `POST /v1/passkeys/register/options` | | options for `navigator.credentials.create`; fresh password needed |
| `POST /v1/passkeys` | `{id, clientDataJSON, attestationObject, name?}` | `{id, name}`; fresh password needed |
| `POST /v1/passkeys/options` | `{handle?}` | options for `navigator.credentials.get`: before signing in with `handle` (limited like sign-in; an unknown handle gets options no key answers), or signed in for a fresh sign-in |
| `DELETE /v1/passkeys/{id}` | | `{ok}`; fresh password needed; an admin where `admin_mfa` is required keeps a second factor |

The answer to `get` is `{id, clientDataJSON, authenticatorData,
signature}`. Audited: `passkey_added`, `passkey_removed`, and failures
as `mfa_failed`.

Limits, and which requests need a fresh password:
[SECURITY.md](../SECURITY.md#session-lifetimes).
