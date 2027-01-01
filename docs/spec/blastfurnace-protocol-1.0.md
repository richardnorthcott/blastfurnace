# Blastfurnace Protocol 1.0

| | |
| --- | --- |
| Document | Blastfurnace Protocol, version 1.0 |
| Protocol version | `1` (the event field `v`, and `version` in the capability document) |
| Date | 2026-12-26 |
| Status | Normative for Blastfurnace 1.0 and every later 1.x release. Later 1.x releases only add to it; each change is listed in [CHANGELOG.md](../../CHANGELOG.md) |
| Friendly reference | [docs/protocol/](../protocol/README.md) |
| Test vectors | [vectors-1.0.0.json](vectors-1.0.0.json) (frozen with 1.0; [vectors.json](vectors.json) follows later releases) |
| Conformance suite | `crates/blastfurnace-conformance` ([§13.3](#133-the-conformance-suite)) |
| Licence | CC BY 4.0 |

This document specifies the Blastfurnace protocol: the signed events that
carry every change to a team's spaces, the rules every replica applies to
them, and the HTTP interface of a host server. It is derived from the
reference implementation (`crates/blastfurnace-proto`,
`crates/blastfurnace-engine` and `crates/blastfurnace-server`) as of
Blastfurnace 0.5.0. Where the code and this document disagree, the
difference is a bug in one of them; known differences are listed in
[Appendix B](#appendix-b-known-differences-and-open-questions).

[docs/protocol/](../protocol/README.md) is the friendly reference: shorter, with
examples, and covering every feature API. This document is the normative
one for what it covers.

## Contents

1. [Introduction](#1-introduction)
2. [Encoding](#2-encoding)
3. [Keys and signatures](#3-keys-and-signatures)
4. [Events](#4-events)
5. [Operations](#5-operations)
6. [Applying events](#6-applying-events)
7. [Versions and capabilities](#7-versions-and-capabilities)
8. [HTTP API](#8-http-api)
9. [Webhooks](#9-webhooks)
10. [Discovery](#10-discovery)
11. [Anchoring](#11-anchoring)
12. [Security considerations](#12-security-considerations)
13. [Conformance](#13-conformance)
14. [Federation](#14-federation)
15. [Weld](#15-weld)
16. [Hub](#16-hub)
17. [End-to-end encrypted spaces](#17-end-to-end-encrypted-spaces)
18. [Federation over other networks](#18-federation-over-other-networks)
- [Appendix A. Test vectors](#appendix-a-test-vectors)
- [Appendix B. Known differences and open questions](#appendix-b-known-differences-and-open-questions)

## 1. Introduction

### 1.1 Overview

A Blastfurnace server hosts **spaces** for a team. Everything that happens
in a space (creating it, adding people, posting, replying, setting tasks,
reporting an agent's run) is an **event**: one **operation** signed by the
**device** that made it. A **host** checks each event against the rules,
gives it the next **sequence number** (seq) in its log and stores it.
**Replicas** (client apps, and in future other servers) fetch the host's log
and apply the same events in the same order with the same rules, so every
copy of a space holds the same state.

Because every event is signed by a device key that the account directory
binds to an account, a host cannot put words in a member's mouth, and a
replica can check every event it receives.

### 1.2 Conventions

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT",
"SHOULD", "SHOULD NOT", "RECOMMENDED", "NOT RECOMMENDED", "MAY", and
"OPTIONAL" in this document are to be interpreted as described in
[BCP 14](https://www.rfc-editor.org/info/bcp14) (RFC 2119, RFC 8174) when,
and only when, they appear in all capitals, as shown here.

Byte strings are written in hex unless marked base64. `‖` is
concatenation. `0x00` is a single zero byte. JSON examples may be
abbreviated with `…`.

Optional parts of the protocol are marked with the **feature name** a server
advertises for them ([§7.4](#74-features)), like this: *Feature: `cards`.*
A part without a feature mark is core: every conforming implementation of
protocol version 1 supports it.

### 1.3 Terminology

- **Account**: a person or agent on a server. Id prefix `a_`.
- **Device**: a key pair held by one install of an app (or a bot). Id
  prefix `d_`. An account has one or more devices.
- **Space**: a team area with members, each with a role. Id prefix `s_`.
- **Event**: an unsigned record `{v, space, author, device, ts, op}`.
- **Signed event**: an event with its id and signature, as it travels.
- **Host**: the server that orders a space's events and enforces every rule.
- **Replica**: any store that applies the host's events in the host's order.
- **Log entry**: `{seq, event, redacted?}`, one event at its place in the
  host's log.
- **Feature**: a named, versioned optional part of the protocol.

### 1.4 Versioning of this document

This is version 1.0 of the specification, for protocol version 1. Minor
revisions (1.1, 1.2…) add features and clarify text without changing what
a conforming 1.0 implementation does. A change that would make a
conforming implementation non-conforming needs a new protocol version
([§7.2](#72-negotiation)).

## 2. Encoding

### 2.1 JSON

All protocol messages are JSON ([RFC 8259](https://www.rfc-editor.org/rfc/rfc8259))
encoded as UTF-8. Implementations MUST ignore object members they don't
know in HTTP request and response bodies and in the capability document,
except inside events, where [§4.2](#42-field-presence) applies.

Numbers in events MUST be integers in the range −2^53+1 to 2^53−1. Events
SHOULD NOT contain non-integer numbers anywhere, including the free-form
`params` of a card action ([§5.13](#513-cards)); their canonical form is not
specified by this version.

### 2.2 Canonical JSON

The canonical form of a JSON value, used for event ids, signatures, company
records and capability digests, is:

1. Objects: members sorted by key, comparing keys as sequences of **UTF-8
   bytes**; written `{` key `:` value `,` … `}` with no whitespace.
2. Arrays: elements in order, written `[` … `,` … `]` with no whitespace.
3. Strings: a `"`, the string, a `"`. The characters `"` and `\` are
   escaped as `\"` and `\\`; U+0008, U+0009, U+000A, U+000C and U+000D as
   `\b`, `\t`, `\n`, `\f` and `\r`; every other character below U+0020 as
   `\u00XX` with lower-case hex. Every other character, including `/`,
   U+007F and everything beyond ASCII, is written as itself in UTF-8.
4. Integers: decimal, no leading zeros, a leading `-` when negative, no
   exponent or fraction.
5. `true`, `false` and `null` as themselves.

This matches [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) (JCS) for
the values events carry, **except** for key order: JCS compares keys as
UTF-16 code units, Blastfurnace as UTF-8 bytes. The two differ only for keys
that mix characters above U+FFFF with characters from U+E000 to U+FFFF.
Implementations MUST use UTF-8 byte order. The vectors in
[Appendix A](#appendix-a-test-vectors) include such a case.

### 2.3 Base64

Binary values in JSON (keys, signatures, hashes in ids) are base64url
([RFC 4648 §5](https://www.rfc-editor.org/rfc/rfc4648#section-5)) without
padding. Implementations MUST write them without padding and SHOULD accept
input with trailing `=` padding.

### 2.4 Identifiers

Ids are ASCII strings: a kind prefix, `_`, and a body.

| Prefix | Kind | Body |
| --- | --- | --- |
| `a_` | account | chosen by the server (`a_furnace` is the server's bot) |
| `d_` | device | first 12 bytes of SHA-256 of the public key, hex ([§3.2](#32-device-ids-and-fingerprints)) |
| `s_` | space | random |
| `p_` | post | random |
| `c_` | comment | random, or derived ([§6.8](#68-branch-copies)) |
| `t_` | task | random |
| `g_` | goal | random |
| `r_` | run | random |
| `cm_` | commission | random, or derived for a T3 Code thread group |
| `so_` | sign-off | random |
| `sr_` | a space's saved sign-off rules | random |
| `e_` | event | base64url SHA-256 of the canonical event ([§4.3](#43-event-ids)) |
| `c_` | company (discovery) | SHA-256 of the company key, hex (64 digits) ([§10.1](#101-company-ids-and-records)) |
| `n_` | discovery node | 64 hex digits |
| `nm_` | discovery name key | 64 hex digits ([§10.3](#103-names)) |

Lists and list items use ids of the sender's choosing that meet the rule
below; the reference client uses `l_` and `li_`.

Every id that appears in an op, and the event's `space` and `author`, MUST
be 3 to 64 characters, each an ASCII letter, digit, `_` or `-`. Receivers
MUST refuse events that break this rule.

New random ids SHOULD be the prefix and 96 random bits as 24 lower-case hex
digits (`p_3f9c0e…`). Ids are global on a host: a post id, comment id, task
id, goal id or list id that exists in one space MUST NOT be reused in any
space.

A **derived id** is `prefix_` followed by the first 12 bytes, in hex, of
SHA-256 over each part followed by `0x00`:
`SHA-256(part₁ ‖ 0x00 ‖ part₂ ‖ 0x00 ‖ …)`.

### 2.5 Time

Times are integers: milliseconds since 1970-01-01T00:00:00Z, ignoring leap
seconds. An event's `ts` is the author's clock and is informative; order
comes from the host's seq ([§6.5](#65-ordering-causality-and-replays)).

## 3. Keys and signatures

### 3.1 Device keys

A device key is a hybrid of Ed25519 ([RFC 8032](https://www.rfc-editor.org/rfc/rfc8032))
and ML-DSA-65 ([FIPS 204](https://csrc.nist.gov/pubs/fips/204/final)). Both
halves sign everything, and a signature is valid only when **both** halves
verify, so it stays sound if either algorithm is broken.

- **Secret key**: 64 bytes, the 32-byte Ed25519 seed ‖ the 32-byte ML-DSA-65
  seed (ξ in FIPS 204). It never leaves the device.
- **Public key**: 1984 bytes, the 32-byte Ed25519 public key ‖ the 1952-byte
  encoded ML-DSA-65 public key. In JSON it is base64url.
- **Signature**: 3373 bytes, the 64-byte Ed25519 signature ‖ the 3309-byte
  encoded ML-DSA-65 signature. In JSON it is base64url.

Implementations MUST refuse public keys and signatures of any other length,
and public keys whose Ed25519 half is not a valid point encoding.

### 3.2 Device ids and fingerprints

A device id is `d_` followed by the hex of the first 12 bytes of SHA-256 of
the 1984-byte public key.

A key's **fingerprint**, for people to compare, is six groups of five
digits: for i = 0…5, take bytes 3i, 3i+1 and 3i+2 of SHA-256 of the public
key as a big-endian 24-bit number, reduce it modulo 100000, and write it
with five digits; separate the groups with spaces.

### 3.3 Signing

To sign message *m* with context string *ctx*:

1. Ed25519 signs *ctx* ‖ `0x00` ‖ *m* (pure Ed25519, no prehash).
2. ML-DSA-65 signs *m* with *ctx* as its FIPS 204 context string
   (ML-DSA.Sign, pure, not HashML-DSA).
3. The signature is the Ed25519 signature ‖ the ML-DSA-65 signature.

Signers MAY use the hedged (randomised) or the deterministic variant of
ML-DSA; verifiers can't tell them apart. The reference code uses the
deterministic variant, which is what makes the test vectors reproducible.

### 3.4 Verifying

A verifier MUST check the length of the signature, then verify the Ed25519
half over *ctx* ‖ `0x00` ‖ *m* and the ML-DSA-65 half over *m* with context
*ctx*, and MUST treat the signature as invalid unless both verify.

### 3.5 Signature contexts

| Context | Signs | Section |
| --- | --- | --- |
| `blastfurnace-event-v1` | the canonical bytes of an event | [§4.4](#44-signed-events) |
| `blastfurnace-company-record-v1` | the canonical bytes of a company record | [§10.1](#101-company-ids-and-records) |
| `blastfurnace-federation-http-v1` | the RFC 9421 signature base of a server-to-server request | [§14.3](#143-signed-requests) |
| `blastfurnace-federation-invite-v1` | the canonical bytes of an invite | [§14.5](#145-invites) |
| `blastfurnace-federation-rotation-v1` | the canonical bytes of a federation key rotation | [§14.4](#144-keys-and-pinning) |
| `blastfurnace-flux-attestation-v1` | the canonical bytes of a furnace or identity attestation | [§10.7](#107-flux) |
| `blastfurnace-hub-answer-v1` | the canonical bytes of a hub's signed answer with `sig` empty | [§16.2](#162-requests-and-answers) |
| `blastfurnace-hub-profile-v1` | the canonical bytes of a server's hub profile with `sig` and `company_sig` empty, by its federation key | [§16.3](#163-profiles-and-the-directory) |
| `blastfurnace-hub-profile-company-v1` | the same bytes, by its company key | [§16.3](#163-profiles-and-the-directory) |
| `blastfurnace-hub-relay-reply-v1` | the canonical bytes of a relayed reply with `sig` empty | [§16.5](#165-relay) |
| `blastfurnace-hub-blocklist-v1` | the canonical bytes of a hub's blocklist with `sig` empty | [§16.7](#167-blocklist-and-reports) |
| `blastfurnace-hub-listing-v1` | the canonical bytes of a directory listing with `sig` empty, by the listing server's federation key | [§16.9](#169-listings) |
| `blastfurnace-mesh-card-v1` | the canonical bytes of a contact card with `sig` empty, by the federation key | [§18.1](#181-cards) |
| `blastfurnace-mesh-hello-v1` | a mesh hello's fields and the SHA-256 of the relay key it is sealed to, by the federation key | [§18.2](#182-sessions) |
| `blastfurnace-mesh-welcome-v1` | a mesh welcome's fields, by the federation key | [§18.2](#182-sessions) |
| `blastfurnace-mls-credential-v1` | a device id, `0x00`, and an MLS leaf's signature public key | [§17.1](#171-cipher-suite-and-credentials) |
| `blastfurnace-device-log-v1` | the canonical bytes of a device log entry | [protocol/onboarding.md](../protocol/onboarding.md#your-devices-log-deviceslog) |
| `blastfurnace-verify-v1` | the canonical bytes of a verification statement | [protocol/onboarding.md](../protocol/onboarding.md#verifying-a-person-devicesverify) |
| `blastfurnace-pair-v1` | the canonical bytes of a device pairing's approval | [protocol/onboarding.md](../protocol/onboarding.md#pairing-a-device-pairing) |
| `blastfurnace-server-identity-v1` | the canonical bytes of a server's identity record with `sig` empty, by its federation key | [§11.8](#118-server-identity) |
| `blastfurnace-skill-v1` | the canonical bytes of a skill statement with `sig` empty | [§8.8](#88-other-feature-apis) |
| `blastfurnace-community-bundle-v1` | the canonical bytes of a community bundle, by the exporting server's bot key | [protocol/communities.md](../protocol/communities.md) |
| `blastfurnace-space-bundle-v1` | the canonical bytes of a space export's bundle of signed events, by the server's bot key | [protocol/chat.md](../protocol/chat.md#more-everyday-chat-mute-folders-categories-receipts-translate-space_export-saved-2-scheduled-2-search-2) |
| `blastfurnace-space-export-v1` | the canonical bytes of a space export's manifest, by the server's bot key | [protocol/chat.md](../protocol/chat.md#more-everyday-chat-mute-folders-categories-receipts-translate-space_export-saved-2-scheduled-2-search-2) |
| `blastfurnace-message-series-v1` | the canonical bytes of a repeating message with `sig` empty, by its author's device | [protocol/chat.md](../protocol/chat.md#everyday-chat-pins-saved-status-usergroups-keywords-scheduled-unfurl) |
| `blastfurnace-machine-offer-v1` | the canonical bytes of a machine's search offer with `sig` empty, by that device | [protocol/agents.md](../protocol/agents.md#searching-your-other-machines-machinessearch) |
| `blastfurnace-machine-ask-v1` | the canonical bytes of a question to another of your machines with `sig` empty, by the asking device | [protocol/agents.md](../protocol/agents.md#searching-your-other-machines-machinessearch) |
| `blastfurnace-machine-job-v1` | the canonical bytes of a job you wrote to yourself with `sig` empty, by the device that wrote it | [protocol/agents.md](../protocol/agents.md#jobs-to-yourself-machinesjobs) |
| `blastfurnace-machine-answer-v1` | the canonical bytes of that machine's answer with `sig` empty, by the answering device | [protocol/agents.md](../protocol/agents.md#searching-your-other-machines-machinessearch) |
| `blastfurnace-secret-ask-v1` | the canonical bytes of an agent's request for a secret with `sig` empty, by the device that asks | [protocol/agents.md](../protocol/agents.md#asking-for-secrets-agentssecret_requests) |
| `blastfurnace-secret-answer-v1` | the canonical bytes of its answer with `sig` empty, by the device it was typed on | [protocol/agents.md](../protocol/agents.md#asking-for-secrets-agentssecret_requests) |

A key MUST NOT sign data for one context with another context's string.
The reference implementation's encrypted logs sign with two contexts of
their own (`pancake-log-close-v1`, `pancake-escrow-cert-v1`), outside this
specification. It also derives keys and names for its own storage with
labels nobody else checks (`blastfurnace-file-key-v1`,
`blastfurnace-file-blob-v1`, `blastfurnace-index-file-v1`,
`blastfurnace-search-index-v1`, `blastfurnace-counter-customer-v1`,
`blastfurnace-file-url-v1` for the HMAC key of short-lived file links,
`blastfurnace-client-approval-v1` for that of the links clients approve by);
they are not part of the protocol either.

These strings separate domains but are not signature contexts. The
webhook HMACs of [§9](#9-webhooks) (forges, workflows, space hooks, mail)
use no label: they are keyed with a per-hook secret over the bytes
received.

| String | Use | Section |
| --- | --- | --- |
| `blastfurnace-federation-v1` | the `tag` of a signed server-to-server request | [§14.3](#143-signed-requests) |
| `blastfurnace-federation-relay-v1` | the `tag` of a request sent through a hub's relay | [§16.5](#165-relay) |
| `blastfurnace-hub-v1` | the `tag` of a request a server sends a hub | [§16.2](#162-requests-and-answers) |
| `blastfurnace-hub-relay-v1` | the HPKE `info` of a sealed relay message | [§16.5](#165-relay) |
| `blastfurnace-mesh-hello-v1`, `blastfurnace-mesh-welcome-v1` | the HPKE `info` of a sealed mesh hello and welcome | [§18.2](#182-sessions) |
| `blastfurnace-mesh-keys-v1` | the HKDF `info` of a mesh session's keys | [§18.2](#182-sessions) |
| `blastfurnace-e2ee-v1` | the prefix of an MLS message's authenticated data | [§17.2](#172-sealed-events) |
| `blastfurnace-name-v1` | hashed into a name key | [§10.3](#103-names) |
| `blastfurnace-bootstrap-v1` | the BEP 44 salt of a signpost | [§10.5](#105-signposts) |
| `blastfurnace-signpost-v1` | the HMAC message that derives a signpost key | [§10.5](#105-signposts) |
| `blastfurnace-merkle-v1` | names the algorithm of an anchor receipt's proof level | [§11.4](#114-destinations-and-proof-levels) |
| `blastfurnace-thread-v1` | hashed into an anchor's thread hash | [§11.1](#111-thread-hash-and-leaf) |
| `blastfurnace-device-log-head-v1` | hashed into a device log entry's head | [protocol/onboarding.md](../protocol/onboarding.md#your-devices-log-deviceslog) |
| `blastfurnace-recovery-key-v1` | hashed with a recovery code into its key's seed | [protocol/onboarding.md](../protocol/onboarding.md#your-devices-log-deviceslog) |
| `blastfurnace-safety-number-v1` | hashed into a safety number | [protocol/onboarding.md](../protocol/onboarding.md#verifying-a-person-devicesverify) |
| `blastfurnace-skill-version-v1` | hashed into a skill version id | [§8.8](#88-other-feature-apis) |
| `blastfurnace-federation-code-v1` | hashed into a federation verification code | [§14.5](#145-invites) |
| `blastfurnace-weld-code-v1` | hashed into a Weld invite code's hash | [§15.1](#151-terms) |
| `blastfurnace-machine-ask-seal-v1` | the HPKE `info` of a sealed question to another machine | [protocol/agents.md](../protocol/agents.md#searching-your-other-machines-machinessearch) |
| `blastfurnace-machine-answer-seal-v1` | the HPKE `info` of its sealed answer | [protocol/agents.md](../protocol/agents.md#searching-your-other-machines-machinessearch) |
| `blastfurnace-secret-answer-seal-v1` | the HPKE `info` of a sealed answer to an agent's request for a secret | [protocol/agents.md](../protocol/agents.md#asking-for-secrets-agentssecret_requests) |
| `blastfurnace-machine-code-v1` | hashed into the code that allows a device to search a machine | [protocol/agents.md](../protocol/agents.md#searching-your-other-machines-machinessearch) |
| `blastfurnace-claude-account-v1` | hashed with the account Claude Code is signed in to on a machine, to tell which of your machines share it | [protocol/agents.md](../protocol/agents.md#jobs-to-yourself-machinesjobs) |
| `blastfurnace-weld-verify-v1` | hashed into a Weld verification code | [§15.3](#153-link-flow) |
| `blastfurnace-pair-commit-v1` | hashed into the old device's pairing commitment | [protocol/onboarding.md](../protocol/onboarding.md#pairing-a-device-pairing) |
| `blastfurnace-pair-number-v1` | hashed into the number both devices show | [protocol/onboarding.md](../protocol/onboarding.md#pairing-a-device-pairing) |
| `blastfurnace-signin-code-v1` | the reference server's HMAC label for emailed sign-in codes (any unforgeable form will do) | [protocol/onboarding.md](../protocol/onboarding.md#signing-in-with-an-email-address-signinemail) |
| `blastfurnace-invite-stop-v1` | the reference server's HMAC label for an invite's stop link (any unforgeable form will do) | [protocol/onboarding.md](../protocol/onboarding.md#invites-invites-2) |
| `blastfurnace-mail-token-v1` | the reference server's HMAC label for reply tokens (any unforgeable form will do) | [§9.4](#94-project-mail-and-email-replies) |
| `blastfurnace-mail-unsubscribe-v1` | the reference server's HMAC label for unsubscribe tokens (any unforgeable form will do) | [§9.4](#94-project-mail-and-email-replies) |

## 4. Events

### 4.1 The event object

```json
{
  "v": 1,
  "space": "s_…",
  "author": "a_…",
  "device": "d_…",
  "ts": 1797465601000,
  "op": { "kind": "post_create", "post": "p_…", "title": "…", "body": "…", "post_type": "question", "no_bump": false }
}
```

| Member | Type | Meaning |
| --- | --- | --- |
| `v` | integer | Protocol version. MUST be `1` in this version. |
| `space` | id | The space the event belongs to. For `space_create`, the id of the new space. |
| `author` | id | The account that made the change. |
| `device` | id | The device that signed it. Its key MUST belong to `author`. |
| `ts` | integer | The author's clock ([§2.5](#25-time)). |
| `op` | object | The operation: a `kind` member naming it, and that kind's members ([§5](#5-operations)). |
| `e2ee` | object | Omit when absent. Feature `e2ee`: the sealed words of an event in an end-to-end encrypted space ([§17.2](#172-sealed-events)). |

### 4.2 Field presence

A verifier computes an event's canonical bytes from the event as it
**understands** it. A field it doesn't know is dropped, and a field left out
that has a default is filled in, so in both cases the bytes it computes
differ from the bytes that were signed and the event fails to verify.
Therefore:

- A signer MUST write every member this document marks **always** in
  [§5](#5-operations), even when it holds the default value (an empty
  string, `false`, `0`, `[]`).
- A signer MUST leave out every member marked **omit when absent** (or
  *omit when empty*, *omit when false*, *omit when 0*) when it has no value
  (or is empty, false or 0), rather than writing `null`, `""`, `[]`,
  `false` or `0`.
- A signer MUST NOT add members this document doesn't define, and MUST NOT
  use a member that belongs to a feature ([§7.4](#74-features)) unless the
  host advertises that feature. An implementation that doesn't know a
  feature can't verify events that use its members through its own
  types; it can still check their id and signature from the event as sent
  ([§4.7](#47-entries-a-replica-cant-read)).

Hosts MUST refuse an event that doesn't verify under these rules
([§4.5](#45-verifying-an-event)), and an event whose op kind they don't
know. A replica MUST refuse an event that doesn't verify; one made by a
newer version, which verifies only from the event as sent, it keeps
without applying ([§4.7](#47-entries-a-replica-cant-read)).

### 4.3 Event ids

An event's id is `e_` followed by the base64url (no padding) SHA-256 of the
event's canonical bytes ([§2.2](#22-canonical-json)). The canonical bytes
cover the whole event object (`v`, `space`, `author`, `device`, `ts` and
`op`), not the id or the signature.

### 4.4 Signed events

```json
{ "id": "e_…", "event": { … }, "sig": "<base64url signature>" }
```

`sig` is the hybrid signature ([§3.3](#33-signing)) with context
`blastfurnace-event-v1` over the event's canonical bytes.

### 4.5 Verifying an event

A host, and a replica for every log entry that isn't redacted (a redacted
one is checked as in [§4.6](#46-log-entries-and-redaction)), MUST check,
and refuse the event unless all hold:

1. `event.v` is a protocol version it speaks (`1`).
2. `event.space` and `event.author` are valid ids ([§2.4](#24-identifiers)).
3. `event.device` names a device in the directory that belongs to
   `event.author` and is not revoked.
4. The device id is the id of that device's public key ([§3.2](#32-device-ids-and-fingerprints)).
5. `id` equals the id computed from the event ([§4.3](#43-event-ids)).
6. The op passes the shape checks of [§5](#5-operations).
7. `sig` verifies ([§3.4](#34-verifying)) with the device's public key.

A host also applies the rules of [§6](#6-applying-events) before it gives
the event a seq, and the rules for new events only: a card's buttons name
only the actions of [§5.13](#513-cards). Replicas don't repeat the
new-event rules, so events signed before such a rule keep applying.

### 4.6 Log entries and redaction

A host's log is a sequence of entries, each `{seq, event, redacted?,
redaction?}`: `seq` is a positive integer, strictly increasing along the
log; `event` is the signed event; `redacted` is present and `true` only on
a redacted entry; `redaction` is present only on a redacted entry.

When a post or comment is deleted ([§5.12](#512-delete)), the host
**redacts** the entries that carried its words: in each `post_create`,
`post_edit`, `comment_create` and `comment_edit` entry for that post or
comment (for a post, also those of every comment on it) it replaces
`op.title` and `op.body` (where present) with `"[deleted]"`, removes
`op.card`, and marks the entry `redacted: true`. It also redacts every
`attach` entry ([§5.14](#514-attachments)) whose `target` is that post, one
of its comments, or that comment, replacing `op.file.name` with
`"[deleted]"`. When a doc or one version of it is deleted
([§5.21](#521-docs--files)), the host redacts the doc's `doc_set` and
`doc_version` entries, or that version's `doc_version`: it replaces
`op.name` and `op.file.name` with `"[deleted]"` and `op.url` (where
present) with `"https://sealed.invalid/"`, and removes `op.note`,
`op.folder` and `op.from`. Everything else stays as
signed: the id, `v`, `space`, `author`, `device`, `ts`, the rest of the op
and `sig`. A host MUST NOT redact entries of any other kind.

A redacted entry no longer verifies: its signature covers words that are
gone, and no hash of the rest can stand in for them, because both the id
and the signature are over the whole canonical event. So the host MUST
send, as the entry's `redaction`, the signed `delete` that redacted it
(the first one, when several apply), and a replica MUST refuse a redacted
entry unless all hold:

1. `redaction` is present and verifies as an event ([§4.5](#45-verifying-an-event)),
   and its op is a `delete` in the entry's space.
2. The delete's `target` is the entry's post (`post_create`, `post_edit`)
   or comment (`comment_create`, `comment_edit`), or the post that comment
   is on; for `attach`, its `target`, or the post that target (a comment)
   is on; for `doc_set`, its `doc`; for `doc_version`, its `version` or its
   `doc`.
3. The entry is one of those seven kinds; its `op.title` and `op.body`,
   where present, are exactly `"[deleted]"`; it has no `op.card`; and an
   `attach` entry's `op.file.name` is exactly `"[deleted]"`; a `doc_set` or
   `doc_version` entry's members are exactly as redaction leaves them. So a host
   can't put words in a redacted entry.
4. Checks 1 to 4 of [§4.5](#45-verifying-an-event) hold for the entry: its
   version, ids and device are what an event of its author's would have.

The replica then applies the entry, to keep the structure (ids, parents,
comment paths) its later entries need, and remembers which delete backs
it. The delete itself comes later in the log. When the replica applies it,
in log order, it MUST check that the delete's author was allowed to delete
its target ([§6.4](#64-permissions)) if any redacted entry it accepted is
backed by that delete, and refuse the delete otherwise. A replica that has
caught up with the host and still holds a redacted entry whose delete it
hasn't applied SHOULD treat that as a fault of the host and tell the
person.

What a redacted entry proves: a device of someone allowed to delete the
item signed the delete, and the entry claims the author, device, time and
structure of an event that existed. It can't prove the structure is
unchanged (which parent, which kind); anyone who kept the original event
can still check it against the id.

### 4.7 Entries a replica can't read

A host refuses op kinds it doesn't know ([§8.5](#85-sync)), but its log
can still hold events a replica can't read: the host, or another device,
runs a newer version, and an event has an op kind, or members, that the
replica's version doesn't know (a feature, [§7.4](#74-features), that it
doesn't implement). Such an entry MUST NOT stop the replica's sync, and
MUST NOT be applied, and the replica MUST NOT drop it silently either.

A replica reads each log entry as the JSON it was sent in. When it reads
every member of the entry, and the event's id computed from what it read
([§4.3](#43-event-ids)) is the entry's id, it is an ordinary entry
([§4.5](#45-verifying-an-event), [§4.6](#46-log-entries-and-redaction)).
Otherwise it checks the entry **as sent**:

- not redacted: checks 2 to 5 and 7 of [§4.5](#45-verifying-an-event)
  over the canonical bytes of `event` exactly as sent;
- redacted: the same checks of its `redaction`, which MUST be a `delete`
  in the entry's space, and that `event.device` is a device of
  `event.author` that isn't revoked.

Then:

1. If that holds, the entry was **made by a newer version**: the replica
   MUST keep it, with its seq, as sent, and MUST NOT apply it.
2. If it doesn't hold and the replica knows the op's kind, it is an event
   with a bad signature or id, refused as any other
   ([§6.1](#61-hosts-and-replicas)). A replica MUST NOT treat an entry of
   a known kind that doesn't verify as one made by a newer version.
3. If it doesn't hold and the kind is unknown, nothing vouches for the
   entry: a newer version would refuse it too, or the host altered an
   entry (renaming its kind, say) to hide it. The replica MUST keep it
   as in 1, count it, and SHOULD tell the person that the host may have
   altered it.

Members a signer didn't sign, added by the host, are not a newer
version's: a replica that reads the signed event without them applies it
as before.

An entry of a kind the replica knows that verifies, but doesn't apply
because of something kept under 1 or 3 earlier in its space (a comment on
a post made by an unknown op, say), SHOULD be kept the same way rather
than refused. So SHOULD one that fails only the shape checks of
[§5](#5-operations), which a newer version may have relaxed.

The replica MUST tell the person how many entries it keeps (the reference
client: "N items need a newer version of Blastfurnace", in `sync` and
`status`). It goes on applying the entries after them.

**Words of kept entries.** A kept entry is sent again by no one: the
replica keeps it as it came, in its encrypted store. A sealed one
([§17](#17-end-to-end-encrypted-spaces)) is decrypted when it comes, since
the key doesn't last, and its decrypted content is kept with it. When a
`delete` comes for something a kept entry may be about (one of the ids in
its op is the target, or a comment on the target), the replica MUST drop
the kept entry's content, keeping only its seq, id, space and kind; once
it can read it, it fetches the entry again from the host, which has
redacted it as [§4.6](#46-log-entries-and-redaction) requires.

**After an update.** When the replica's version or features change, it
reads its kept entries again. Applying one late, after entries that came
after it, can't give the state a replica that read it in time has: most
ops depend on the order of the log ([§6.5](#65-ordering-causality-and-replays)).
So the replica MUST bring its state to what applying the whole log in seq
order gives. The reference client makes every space with a kept entry it
can now read again, from its own copy of the space's log with the kept
entries in their places, in seq order, together with every space that
shares a `branch` with one of them ([§6.8](#68-branch-copies)); a space it
joined or left without knowing (a kept `member_set` or `member_remove`
naming its own account) is fetched from the host again. Events are
verified as they are applied, except that a device revoked since doesn't
stop an event that verified when it came. What only the device knows
(read state, follows, snoozes, and sealed words it opened) is kept
through it. A replica cut short in the middle continues from where it
was.

A replica's own events it applied once stay applied: a device revoked
since doesn't remove them. A replica made from nothing refuses those
events ([§4.5](#45-verifying-an-event)), so the two can differ there.

**Older replicas.** These rules came with 1.0. A replica built
before them can't keep what it can't read: the reference client before
1.0 stops syncing at the first entry of an unknown kind, and skips an
event of a known kind with unknown members as one that doesn't verify (a
security warning); nothing can change that for copies already installed.
Hosts SHOULD therefore keep the rule of [§4.2](#42-field-presence) and use
a feature's events only in spaces whose members' clients can be expected
to know it, and people SHOULD update their apps.

## 5. Operations

### 5.1 Common rules

Each op is an object with `kind` and the members listed for it below. In
the tables, **always** members MUST be present, and the presence of the
others follows [§4.2](#42-field-presence). Every host and replica MUST
refuse an op that breaks a rule in this section, before looking at any
state.

Shared limits:

- A **title** (post title, space name, goal title, list name, branch
  title, task title) MUST NOT be empty or only whitespace, and MUST NOT be
  longer than 300 bytes.
- A **body** (post body, comment body, space topic, goal description, run
  summary) MUST NOT be longer than 262144 bytes (256 KiB).
- Every id member MUST be a valid id ([§2.4](#24-identifiers)).

Enumerations are written as lower-case strings:

| Type | Values |
| --- | --- |
| space kind | `open`, `closed`, `secret`, `dm` |
| role | `guest`, `agent`, `member`, `reviewer`, `admin`, `owner` (in rising order) |
| post type | `discussion`, `question`, `decision`, `announcement`, `incident`, `request`, `change`, `release`, `idea` |
| post state | `open`, `resolved` |
| comment kind | `comment`, `decision`, `task`, `question`, `run_result`, `moved`, `system` |
| task status | `todo`, `doing`, `done`, `cancelled` |
| goal status | `on_track`, `at_risk`, `off_track`, `done` |
| run state | `queued`, `running`, `needs_approval`, `done`, `failed`, `stopped`, `paused` (*feature `floor`*) |
| review verdict | `accepted`, `sent_back` |
| branch mode | `copy`, `move` |
| list column type | `text`, `status`, `select`, `person`, `date`, `number`, `check`, `link` |
| moderation action | `timeout`, `untimeout`, `kick`, `ban`, `unban`, `warn`, `slow_mode` (*feature `moderation`*) |
| poll results | `always`, `after_vote`, `after_close` (*feature `polls`*) |
| sign-off decision | `approve`, `reject`, `withdraw` (*feature `signoffs`*) |

### 5.2 Spaces

**`space_create`**: make the space named by `event.space`.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `name` | string | always | a title |
| `topic` | string | always | a body |
| `space_kind` | space kind | always | |
| `project` | boolean | always | |
| `e2ee` | boolean | omit when false | feature `e2ee`: the space is end-to-end encrypted ([§17](#17-end-to-end-encrypted-spaces)) |

**`space_update`**: change the space.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `name` | string | omit when absent | a title |
| `topic` | string | omit when absent | a body |
| `archived` | boolean | omit when absent | |

### 5.3 Membership

**`member_set`**: add an account to the space or change its role.

| Member | Type | Presence |
| --- | --- | --- |
| `account` | id | always |
| `role` | role | always |

**`member_remove`**: take an account out of the space.

| Member | Type | Presence |
| --- | --- | --- |
| `account` | id | always |

### 5.4 Posts

**`post_create`**

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `post` | id | always | |
| `title` | string | always | a title |
| `body` | string | always | a body (may be empty) |
| `post_type` | post type | always | |
| `no_bump` | boolean | always | |
| `card` | card | omit when absent | [§5.13](#513-cards); *feature `cards`* |

**`post_edit`**: change a post's title, body or card. A card-only edit
does not mark the text edited.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `post` | id | always | |
| `title` | string | omit when absent | a title |
| `body` | string | omit when absent | a body |
| `card` | card | omit when absent | replaces the card; *feature `cards`* |

**`post_set_state`**: resolve or reopen a post.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `post` | id | always | |
| `state` | post state | always | |
| `answer` | id | omit when absent | a comment on this post; kept only when resolving |

### 5.5 Comments

**`comment_create`**

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `comment` | id | always | |
| `post` | id | always | |
| `parent` | id | omit when absent | a comment on the same post |
| `body` | string | always | a body, not empty or only whitespace |
| `comment_kind` | comment kind | always | |
| `anchor` | object | omit when absent | `{block, from_line, to_line}`, all always, non-negative integers, `from_line ≤ to_line` |
| `card` | card | omit when absent | *feature `cards`* |

**`comment_edit`**

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `comment` | id | always | |
| `body` | string | always | a body, not empty or only whitespace |

### 5.6 Branches

*Feature: `branching`.*

**`branch`**: make a new post in this space from a comment and its replies.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `new_post` | id | always | |
| `from_post` | id | always | |
| `from_comment` | id | always | |
| `title` | string | always | a title |
| `mode` | branch mode | always | |

### 5.7 Tasks

**`task_set`**: create a task or replace it.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `task` | id | always | |
| `post` | id | always | |
| `comment` | id | omit when absent | a comment on `post` |
| `title` | string | always | a title |
| `owner` | id | omit when absent | |
| `due` | integer | omit when absent | a time |
| `status` | task status | always | |
| `priority` | integer | always | 0 to 3: 0 none, 1 low, 2 high, 3 urgent |
| `labels` | array of strings | always | at most 20, each at most 40 bytes |
| `start` | integer | omit when absent | a time; *feature `tasks.dependencies`* |
| `milestone` | boolean | omit when absent | *feature `tasks.dependencies`* |
| `depends_on` | array of dependencies | omit when absent | *feature `tasks.dependencies`* |
| `clear` | array of strings | omit when empty | only `"start"`; *feature `tasks.dependencies`* |

A dependency is `{task, lag_days}`: `task` (id, always) and `lag_days`
(integer −365 to 365, omit when 0). A task MUST NOT depend on itself or
list the same task twice, and MUST NOT have more than 50 dependencies.

### 5.8 Goals

*Feature: `goals`.*

**`goal_set`**: create a goal or replace it.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `goal` | id | always | |
| `title` | string | always | a title |
| `description` | string | omit when empty | a body |
| `target` | integer | omit when absent | a time |
| `owner` | id | omit when absent | |
| `status` | goal status | always | |
| `progress` | integer | omit when absent | 0 to 100 |
| `archived` | boolean | omit when false | |

**`goal_link`**: link a task or post (or, with feature
`tasks.versions`, a version) to a goal (`on: true`) or unlink it.

| Member | Type | Presence |
| --- | --- | --- |
| `goal` | id | always |
| `target` | id | always |
| `on` | boolean | always |

### 5.9 Reactions

**`react`**: add (`on: true`) or take away an emoji reaction.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `target` | id | always | a post or comment |
| `emoji` | string | always | 1 to 16 Unicode scalar values, or `:name:` naming a custom emoji (*feature `emoji`*, [§5.17](#517-custom-emoji)) |
| `on` | boolean | always | |

### 5.10 Runs and nodes

*Feature: `runs` (and `nodes` for `node_set` and `run_set.node`).*

**`run_set`**: create or update an agent's run on a post.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `run` | id | always | |
| `post` | id | always | |
| `request_comment` | id | omit when absent | |
| `agent` | id | always | an account |
| `state` | run state | always | |
| `steps` | array | always | at most 500 of `{text, state}`, both always |
| `summary` | string | omit when absent | a body |
| `result_comment` | id | omit when absent | |
| `node` | string | omit when absent | a device id; *feature `nodes`* |

**`node_set`**: the signing device offers (or stops offering) to run
agents in the space.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `name` | string | always | 1 to 100 bytes, not only whitespace |
| `runners` | array of strings | always | at most 32, each 1 to 64 bytes |
| `accepting` | boolean | always | |
| `isolation` | array | omit when empty | *feature `isolation`*: at most 16 of `{level, backend, ready, reason?, gaps?}`: `level` one of `none`, `account`, `process`, `container`, `vm`, `cloud`; `backend` at most 64 bytes; `ready` boolean; `reason` at most 500 bytes; `gaps` at most 30 of `{text, reason?}`, each at most 500 bytes |

**`run_review`** (*feature `floor`*): who asked for a finished run accepts
its result or sends it back.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `run` | id | always | |
| `verdict` | review verdict | always | |
| `note` | string | omit when absent | a body |
| `request_comment` | id | present exactly when `verdict` is `sent_back` | |
| `at` | object | omit when absent; only with `sent_back` | *feature `run.checks`*: `{check?, evidence?, t_ms?}`, at least one member: `check` an id, `evidence` an integer 0 to 19, `t_ms` a non-negative integer; absent members omitted |
| `notes` | array | omit when empty; only with `sent_back` | *feature `run.diff`*: at most 50 of `{path, line, end_line?, side, text}`: `path` 1 to 1024 bytes with no control characters, `line` an integer from 1, `end_line` not less than `line`, `side` `new` or `old` (`new` when absent), `text` 1 to 4000 bytes. `path` and `text` are words: sealed in an encrypted space |

**`run_artifacts`** (*feature `floor`*): add what a run made.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `run` | id | always | |
| `artifacts` | array | always | 1 to 20 of `{kind, title, url?, post?, comment?, file?, sha256?}`: `kind` one of `plan`, `screenshot`, `walkthrough`, `diff`, `change_post`, `file`; `title` a title-sized string (may be empty); `url` an `http://` or `https://` link of at most 2048 bytes; `post`, `comment` ids; at least one of `url`, `post`, `comment`; `file` (*feature `run.diff`*) the id of a file attached to `comment`, else to `post`, and `sha256` its hash as 64 lowercase hex digits; absent members omitted |

**`run_check`** (*feature `run.checks`*): record a check on a run (a test
suite, build, lint, UI walkthrough…), or replace one with the same
`check`. Described with its views in
[protocol/agents.md](../protocol/agents.md#run-checks-runchecks).

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `run` | id | always | |
| `check` | id | always | the check's id |
| `name` | string | always | 1 to 300 bytes, not only whitespace |
| `check_kind` | string | always | one of `test`, `build`, `lint`, `typecheck`, `ui`, `e2e`, `manual`, `ci`, `other` |
| `status` | string | always | one of `running`, `pass`, `fail`, `skipped`, `error` |
| `summary` | string | omit when absent | a body |
| `command` | string | omit when absent | at most 4096 bytes |
| `started_at`, `finished_at` | integer | omit when absent | ms since 1970; `finished_at` not before `started_at` |
| `counts` | object | omit when absent | `{passed, failed, skipped}`, non-negative integers |
| `evidence` | array | omit when empty | at most 20 of `{kind, title, file?, url?, mime?, size?, duration_ms?, poster?, sha256?, markers?, captured_at, device?}`: `kind` one of `video`, `screenshot`, `log`, `file`, `url`, `trace`; `title` a title-sized string (may be empty); exactly one of `file` (a file id, `f_…`, with `sha256`: 64 lower-case hex digits) and `url` (an `http://` or `https://` link of at most 2048 bytes); `poster` a file id; `mime` a media type; `markers` at most 500 of `{t_ms, label, step?, status?}` (`label` title-sized, `step` a non-negative integer, `status` `pass` or `fail`); `device` at most 200 bytes; absent members omitted |

**`run_sandbox`** (*feature `sandboxes`*): where a run works, when it
works in a sandbox (a machine made for it and deleted at the end), and
what it left. Described in
[protocol/agents.md](../protocol/agents.md#sandboxes-sandboxes).

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `run` | id | always | |
| `sandbox` | id | always | |
| `name` | string | always | a title: the provider's or node's name |
| `local` | boolean | always | on a node, not a cloud provider |
| `state` | string | always | one of `starting`, `preparing`, `running`, `stopping`, `paused`, `gone`, `failed` |
| `ends_at` | integer | omit when absent | ms since 1970 |
| `skills` | array | omit when empty | at most 200 skill names, each 1 to 200 bytes |
| `left` | object | omit when absent | `{branch?, pushed, uncommitted, patch?}`: `branch` 1 to 255 bytes, present when `pushed`; `pushed` and `uncommitted` booleans; `patch` a file id |
| `enforced` | object | omit when absent | *feature `isolation`*: what the node enforced, `{isolation: {level, backend}, network, files: {read?, write?}, limits: {max_minutes?, cpus?, memory_gb?, disk_gb?, processes?}, credentials?, gaps?: [{text, reason?}]}`: `level` as in `node_set`; `backend` at most 64 bytes; `network` at most 2000 bytes; `credentials` at most 50 names; `gaps` at most 30, each `text` and `reason` at most 500 bytes |
| `worktree` | object | omit when absent | *feature `worktrees`*: the run's working copy, `{kind, branch, base, dirty, ahead, removed?}`: `kind` `worktree` or `clone`; `branch` and `base` 1 to 255 bytes; `dirty` and `ahead` integers from 0; `removed` a boolean, omit when false |

**`agent_policy_set`** (*feature `isolation`*): an agent's policy in the
space, what its runs may use. Described in
[protocol/agents.md](../protocol/agents.md#isolation-isolation).

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `agent` | id | always | an agent in the space |
| `policy` | object | always | `{isolation_min?, files?: {read?, write?}, network?, credentials?, max_minutes?, cpus?, memory_gb?, disk_gb?, processes?}`: paths relative inside the run's checkout (no leading `/` or `~`, no `..`, no `\`, `:`, `$`, `*`, `?`), at most 100; `network` `none`, `ai_only`, `open` or at most 50 host names; `credentials` at most 50 variable names (letters, digits, `_`); integers from 1 (`max_minutes` to 10080, `cpus` to 256, `memory_gb` to 4096, `disk_gb` to 65536, `processes` to 1000000) |

**`commission_set`** (*feature `commissions`*): create or replace a
commission, agent runs in one space working toward one outcome. Described
with its status and views in
[protocol/agents.md](../protocol/agents.md#commissions-commissions).

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `commission` | id | always | |
| `title` | string | always | a title |
| `brief` | string | omit when empty | a body |
| `owner` | id | omit when absent | who reviews it; absent: who made it |
| `post` | id | omit when absent | its home post |
| `archived` | boolean | omit when false | |
| `stopped` | boolean | omit when absent | true stops it, false starts it again, absent keeps it |

**`commission_run`** (*feature `commissions`*): put a run in a commission,
or take it out.

| Member | Type | Presence |
| --- | --- | --- |
| `commission` | id | always |
| `run` | id | always |
| `on` | boolean | always |

**`commission_review`** (*feature `commissions`*): accept a commission's
outcome, or send it back.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `commission` | id | always | |
| `verdict` | review verdict | always | |
| `note` | string | omit when absent | a body |

### 5.11 Lists

*Feature: `lists`.*

**`list_set`**: create or replace a list (a tracker of items with columns).

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `list` | id | always | |
| `name` | string | always | a title |
| `columns` | array | always | at most 50 columns |
| `view` | string | omit when empty | `table`, `list` or `board` |
| `group_by` | string | omit when absent | the id of one of the columns |
| `pinned` | array of strings | omit when empty | at most 20, each 1 to 120 bytes |
| `archived` | boolean | always | |

A column is `{id, name, ty, options}`: `id` (always; 1 to 40 ASCII
letters, digits or `_`, unique in the list), `name` (always; 1 to 80 bytes,
not only whitespace), `ty` (always; a list column type) and `options` (omit
when empty; at most 50 strings of 1 to 80 bytes).

**`list_item_set`**: add or change an item. Only the values given change;
an empty string clears a value.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `item` | id | always | |
| `list` | id | always | |
| `values` | object of strings | always | at most 50; keys at most 40 bytes, values at most 10000 bytes |
| `position` | integer | omit when absent | |
| `removed` | boolean | always | |

### 5.12 Delete

**`delete`**: tombstone a post (with its comments) or a comment
([§6.9](#69-deletion-and-redaction)).

| Member | Type | Presence |
| --- | --- | --- |
| `target` | id | always |

### 5.13 Cards

*Feature: `cards`.*

A card is structured content shown with a post or comment, so an app can
show something it has no special screen for, and offer buttons for it.

```json
{
  "kind": "pull_request",
  "title": "enfour/butter#9",
  "fields": [{ "label": "State", "value": "Open" }],
  "actions": [{ "id": "close", "label": "Close", "action": "forge_action", "params": { "post": "p_…", "do": "close" } }]
}
```

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `kind` | string | always | 1 to 40 of ASCII letters, digits, `_`, `-`, `.` |
| `title` | string | always | 1 to 200 bytes, not only whitespace |
| `fields` | array | omit when empty | at most 20 of `{label, value}` (both always); label 1 to 60 bytes, not only whitespace; value at most 500 bytes |
| `actions` | array | omit when empty | at most 8 |

An action is `{id, label, action, params}`:

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `id` | string | always | 1 to 40 of ASCII letters, digits, `_`, `-`, `.`; unique in the card |
| `label` | string | always | 1 to 60 bytes, not only whitespace |
| `action` | string | always | 1 to 60 of ASCII letters, digits, `_`, `-`, `.`: the client action the button runs |
| `params` | object | omit when absent | its JSON text at most 2000 bytes |

A card is part of the signed event. A button's `action` MUST be one of
these client actions, each of which acts only on the post the card is on,
or only reads. The last column says which presses need the person's yes
first (below):

<!-- generated:card-actions begin -->
| Action | What a press does | Asks first |
| --- | --- | --- |
| `ai_borrow_answer` | approve or decline the request to run an agent on the caller's lent AI that the card is for; servers MUST refuse it unless the card's post is that request's card and the caller is its lender (*feature `ai.lend`*) | every press whose `approve` isn't `false` |
| `app_action` | send the press back to the app that wrote the card, as a new interaction carrying the button's `custom_id` (*feature `apps`*, [§9.5](#95-app-webhooks-and-interaction-tokens)) | every press whose params carry `"confirm": true` |
| `automod_review` | approve or reject a post or comment auto-mod holds (moderators; *feature `automod`*) | no |
| `basecamp_action` | comment on, complete or reopen the Basecamp item the post came from | every press whose `do` isn't `comment` |
| `event_rsvp` | answer the community event the post announces: going, interested or none (*feature `events.rsvp`*) | no |
| `forge_action` | comment on, label, close or reopen the pull request or issue the post is linked to; merge or review the pull request; merge the stack it is in, put it in or take it out of the merge queue, or approve, close or queue every open change of the swarm the post is | every press whose `do` isn't `comment` (close, reopen, label, merge, review, …) |
| `form_submissions` | list a form's responses (space admins) | no |
| `mcp_answer` | let an agent's run make the one change the card shows through a remote MCP server, or not; servers MUST take it only from the person whose sign-in the MCP server uses, once (*feature `mcp.changes`*) | every press whose `approve` isn't `false` |
| `meeting_tasks` | make the meeting's action items to-dos on the post | no |
| `poll_vote` | vote in the poll on the post (*feature `polls`*) | no |
| `react` | react to the post or comment | no |
| `resolve` | resolve the post | no |
| `run_permission` | answer the permission request an ACP agent's run on the post waits on (*feature `acp`*) | every press whose `kind` param doesn't start with `reject` |
| `skill_review` | approve or send back the skill version whose review post the card is on (*feature `skills`*) | every press whose `decision` isn't `reject` |
| `t3_action` | reply in, answer a question in, or stop the turn of the T3 Code thread the post came from (*feature `t3code`*) | every press whose `do` isn't `reply` |
| `tool_action` | act on the tool item (Linear, Jira, …) the post came from | every press whose `do` isn't `comment` |
| `voice_join` | join the huddle the card is for; a client MUST check that the room's `card_post` or `post` is the card's post (*feature `voice`*) | no; the app starts sending audio only once the person is in the call |
| `workflow_answer` | let the workflow step the card is for go on, or not; servers MUST take it only from a person who runs the workflow's space, once (*feature `workflows.standing`*) | every press whose `approve` isn't `false` |
<!-- generated:card-actions end -->

Clients MUST check this when they make an event and hosts when they take a
new one ([§4.5](#45-verifying-an-event)); it isn't part of verifying, so
events signed before the rule still verify and apply. A client shows only
the buttons whose `action` it knows, and MAY ask for input the action
needs before running it. It runs a button only when the person presses
it, on the post the card is on (whatever the params say), and asks before
one that changes something outside Blastfurnace or can't simply be undone
(see [§12](#12-security-considerations)): every press the table marks,
and any button whose params carry `"confirm": true`. The client MUST get
the person's yes for that press first (in the reference client,
`card_action` refuses with a `confirm` error until it is pressed again
with `confirmed: true`). A button's params win over input the person
gives with the press, so a card can't be pressed into a different action.

An `app_action` button's params are `{app, custom_id, confirm?}`. The
client sends only the card's target and the button's id; the server
MUST read the card itself, and MUST refuse the press unless the card's
author is the bot account of the app the params name, so a card someone
else wrote can't send presses to an app. App cards (`app_reply`,
`app_card`) are untrusted content for agents, like other cards from
outside.

A `run_permission` press that allows lets an agent edit files or run
commands on someone's machine. Clients MUST send the card's post with it
and refuse it unless the run is on that post, and MUST refuse a `kind`
that differs from the option's kind on the node's own card. A
`skill_review` press that approves puts text and scripts in front of
every agent the skill is granted to. Clients MUST send the card's post
with it, and servers MUST refuse it unless that post is the named
version's review post.

**Links in fields.** *Feature: `cards.links`.* A field's `value` is a
link when, with leading and trailing white space and control characters
removed, it contains no white space or control character and is a scheme
(an ASCII letter, then up to 31 ASCII letters, digits, `+`, `-` or `.`),
a colon and at least one more character. The scheme is compared
case-insensitively. A new card MUST NOT carry a link whose scheme is
`javascript`, `vbscript`, `data`, `file`, `blob` or `filesystem`: clients
MUST check this when they make an event and hosts when they take a new
one, like the button rule above (events signed before the rule still
verify and apply). A client shows `http` and `https` links as web links
and an app link (any other scheme) as a link only when the server lists
its scheme in `link_schemes` ([§7.1](#71-the-well-known-document)); it
MUST ask the person before opening a link of any other scheme, and MUST
NOT open one of a refused scheme, even from an older event. Values that
aren't links are text, and a client MUST NOT turn part of one into a
link. A client SHOULD apply the same scheme rules to links in Markdown
bodies.

### 5.14 Attachments

*Feature: `files.attachments`.*

**`attach`**: put a file on a post or comment (`on: true`), or take it off
(`on: false`). The file's bytes are uploaded to the host first
([§8.8](#88-other-feature-apis)); the event carries a reference that pins
the content by its hash.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `target` | id | always | a post or comment |
| `file` | object | always | a file reference, below |
| `on` | boolean | always | |

A file reference is `{id, name, mime, size, sha256, width?, height?}`:

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `id` | id | always | starts `f_`; given by the host when the upload finished |
| `name` | string | always | 1 to 255 bytes; no `/`, `\`, control characters or text-direction marks (U+200E, U+200F, U+202A to U+202E, U+2066 to U+2069, U+FEFF); no white space at either end; not `.` or `..` |
| `mime` | string | always | `type/subtype`, each 1 to 63 of lower-case ASCII letters, digits and ``!#$&^_.+-``; no parameters |
| `size` | integer | always | bytes, 0 to 2^40 |
| `sha256` | string | always | SHA-256 of the content, 64 lower-case hex digits |
| `width`, `height` | integer | omit when absent | pixels, 1 to 1000000 |

A file is on a target while the latest `attach` event for that target and
file id says `on: true` and isn't redacted. Host rules: the author MUST be
a writer ([§6.2](#62-roles)), the target MUST be in the event's space and
not deleted, `on: true` needs the target's author, and `on: false` the
target's author or a manager. Before ordering an `attach` with `on: true`
the host MUST check that it holds a file with that id whose `sha256`,
`size`, `mime`, `width` and `height` are the ones given, and that the
author uploaded it or may already read it ([§12](#12-security-considerations));
otherwise it refuses the event (`not found:` or `invalid:`).

### 5.15 Roles and permissions

*Feature: `roles`.*

A **permission** is one of these names (a host MUST refuse any other in an
op): `ai.borrow`, `apps.manage`, `apps.use`, `attach`, `comment.create`,
`community.manage`, `emoji.manage`, `events.create`, `invite.create`,
`manage.members`, `manage.posts`, `manage.roles`, `manage.space`,
`members.moderate`, `mention.everyone`, `moderate.automod`,
`moderate.ban`, `moderate.kick`, `moderate.timeout`, `polls.create`,
`polls.vote`, `post.create`, `react`, `stage.moderate`, `voice.connect`,
`voice.manage`, `voice.moderate`, `voice.screen`, `voice.speak`,
`voice.video`. `*` in an
`allow` list means all of them. How they combine is
[§6.12](#612-permissions-from-roles).

A **role id** is 1 to 32 of `a-z`, `0-9`, `_`, `-`. The built-in role
names (`guest` … `admin`) are role ids too: a `role_set` naming one
**overrides** that built-in role in the space. `owner` has no override.

**`role_set`**: make, change or remove a custom role, or set a built-in
role's override.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `role` | string | always | a role id |
| `name` | string | omit when empty | custom roles: 1 to 100 characters, not only white space; overrides: absent |
| `color` | string | omit when absent | `#rrggbb`; overrides: absent |
| `position` | integer | omit when absent | custom roles: 1 to 999 (higher outranks lower); overrides: absent |
| `mentionable` | boolean | omit when false | overrides: false |
| `allow` | array of permission | omit when empty | at most 64 |
| `deny` | array of permission | omit when empty | at most 64; `*` not allowed |
| `removed` | boolean | omit when false | custom roles only; removes the role and every holder's hold of it |

**`role_assign`**: give an account a custom role (`on: true`) or take it away.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `account` | id | always | |
| `role` | string | always | a role id that isn't a built-in role name (`member_set` changes those) |
| `on` | boolean | always | |

### 5.16 Moderation

*Feature: `moderation`.*

**`moderate`**: a moderator's act, kept on the space's moderation log.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `action` | string | always | `timeout`, `untimeout`, `kick`, `ban`, `unban`, `warn` or `slow_mode` |
| `account` | id | omit when absent | present for every action but `slow_mode`, absent for it |
| `until` | integer | omit when absent | `timeout` only, and always with it: when it ends, ms since 1970 |
| `seconds` | integer | omit when absent | `slow_mode` only, and always with it: 0 (off) to 21600 |
| `reason` | string | omit when absent | at most 1000 characters |
| `delete_hours` | integer | omit when absent | `ban` only: 0 to 168 |

`kick` and `ban` don't remove anyone by themselves: a `member_remove` by
the same moderator follows (for `ban`, only if the account is a member),
and for `ban` with `delete_hours`, `delete` events for the account's posts
and comments of those hours. `warn` only goes on the log.

### 5.17 Custom emoji

*Feature: `emoji`.*

**`emoji_set`**: add, replace or remove the space's custom emoji or
sticker, written `:name:` in text and reactions.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `name` | string | always | 2 to 32 of `a-z`, `0-9`, `_` |
| `file` | file | omit when absent | [§5.14](#514-attachments); present unless `removed`. `mime` is `image/png`, `image/gif` or `image/webp`; an emoji is at most 262144 bytes and, when `width` and `height` are given, 128 pixels each way; a sticker 524288 bytes and 320 pixels |
| `sticker` | boolean | omit when false | |
| `removed` | boolean | omit when false | |

Before ordering an `emoji_set` with a file, the host MUST check the file
as it checks an `attach` ([§5.14](#514-attachments)). A space holds at most
500 emoji and stickers. A `react` whose `emoji` is `:name:` names a custom
emoji ([§5.9](#59-reactions)); the host MUST refuse one that isn't the
space's or the server's own (server-wide emoji are the host's, not the
log's).

### 5.18 Polls

*Feature: `polls`.*

**`poll_set`**: start a poll on a post, or close it.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `poll` | id | always | |
| `post` | id | always | a post in the space, not deleted |
| `question` | string | always | 1 to 300 characters, not only white space |
| `options` | array of string | always | 2 to 10, each 1 to 100 characters |
| `multi` | boolean | omit when false | more than one choice |
| `anonymous` | boolean | omit when false | votes go to the host ([§6.12](#612-permissions-from-roles)) |
| `closes_at` | integer | omit when absent | ms since 1970 |
| `results` | string | always | `always`, `after_vote` or `after_close` |
| `closed` | boolean | omit when false | |

The first `poll_set` for a poll makes it: its author MUST be the post's
author and `closed` false. A later one MUST repeat every member but
`closed` unchanged and set `closed` (from false); its author is the
poll's author or holds `manage.posts`.

**`poll_vote`**: vote in a poll that isn't anonymous, replacing the
author's earlier vote; no choices takes it back.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `poll` | id | always | a poll of the space |
| `choices` | array of integer | always | distinct option indexes (0-based), at most one unless `multi` |

A vote on an anonymous or closed poll is refused (`closed:` for a closed
one). A *host* rule: a vote at or after `closes_at` by the host's clock is
refused with `closed:`.

### 5.19 Sign-offs

*Feature: `signoffs`.*

People approve or object to a post as it stands. Who may, and what counts,
is in [§6.13](#613-sign-offs).

**`signoff_set`**: ask for sign-off on a post, or change what was asked.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `signoff` | id | always | |
| `post` | id | always | a post in the space, not deleted |
| `ask` | string | always | what to approve: 1 to 300 characters, not only white space |
| `rules` | array of rule | always | 1 to 10; every one has to be met |
| `policy` | id | omit when absent | the saved rules it follows |
| `due_at` | integer | omit when absent | above 0, ms since 1970 |
| `again` | boolean | omit when false | start a new round |
| `cancelled` | boolean | omit when false | not together with `again` |

A **rule** is an object:

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `label` | string | omit when empty | at most 80 characters |
| `roles` | array of string | omit when empty | at most 10, distinct: built-in roles other than `agent` (`admin` takes in `owner`), or custom role ids |
| `everyone` | boolean | omit when false | every member but guests and agents |
| `group` | string | omit when absent | a user group's handle without the `@`, 1 to 64 bytes |
| `people` | array of id | omit when empty | the accounts it asks: 1 to 500, distinct |
| `need` | integer | omit when absent | how many of them must approve, 1 to the number of `people`; absent: all |

At most one of `roles`, `everyone` and `group` is present. With none,
`people` are the ones named.

**`signoff_answer`**: the author's answer, replacing their earlier one of
the round.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `signoff` | id | always | |
| `round` | integer | always | above 0 |
| `digest` | string | always | 64 lower-case hex digits: the round's fingerprint ([§6.13](#613-sign-offs)) |
| `decision` | string | always | `approve`, `reject` or `withdraw` |
| `note` | string | omit when empty | at most 2000 characters |

**`signoff_policy_set`**: save, change or remove rules that a space's
sign-offs can follow.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `policy` | id | always | |
| `name` | string | always | 1 to 80 characters, not only white space |
| `rules` | array of rule | always | as above, but a rule with `roles`, `everyone` or `group` has no `people` |
| `due_days` | integer | omit when absent | 1 to 365 |
| `removed` | boolean | omit when false | |

### 5.20 Proofs switches

*Feature: `anchoring.switches`.* **`anchoring_set`**: which of a space's
threads get blockchain proofs ([§11.9](#119-which-threads)).

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `section` | string | omit when absent | `counter` or `forecourt`: that part of the space alone. Absent: the space |
| `mode` | string | omit when absent | `off`, `marked` or `all`. Absent: follow the level above again |
| `note` | string | omit when empty | why, at most 500 bytes; refused in an end-to-end encrypted space, where it would travel in the clear |

### 5.21 Docs & Files

*Feature: `docs`.* A space's files, which keep their versions, and links to
documents kept elsewhere. **`doc_set`**: create a doc, or replace the words
of one.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `doc` | id | always | starts `dc_` |
| `doc_kind` | string | always | `file` or `link`; never changes |
| `name` | string | always | 1 to 255 bytes on one line |
| `url` | string | a link always, a file never | `https`, at most 2048 bytes, a plain ASCII host name with a dot, no user name or password, no white space, quotes or hidden characters |
| `note` | string | omit when empty | at most 2000 bytes |
| `folder` | string | omit when empty | names joined by `/`, none empty, at most 255 bytes and 8 deep |
| `post` | id | omit when absent | where it is talked about; the host checks that a newly named one is in the space and not deleted |
| `from` | object | omit when absent | an origin, below |

**`doc_version`**: give a doc of kind `file` its next version.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `doc` | id | always | |
| `version` | id | always | starts `dv_`, not used before |
| `file` | object | always | a file reference ([§5.14](#514-attachments)), checked by the host as for `attach` |
| `note` | string | omit when empty | at most 2000 bytes |
| `restores` | id | omit when absent | an earlier version of the same doc, not deleted, whose file `file` is |
| `from` | object | omit when absent | an origin, below |

An **origin** says whose something was, and when, before an integration
brought it from another tool: `{person?, name?, at, url?}`. `person` is an
account id; `name` is at most 200 bytes and MUST be there without `person`;
`at` is a time in milliseconds, above 0; `url` starts with `https://`, has
no white space and is at most 500 bytes. A host MUST refuse one whose author
hasn't the role `agent` in the space and isn't the server's own account, and
any in an end-to-end encrypted space. Readers show that person and time in place of the author's and `ts`,
and MUST say that they come from another tool. Permissions go by the author.

A version's number is one more than the highest the doc has had, deleted
versions included; a host MUST refuse one past 500. The current version is
the highest not deleted. A doc of kind `file` without a version isn't shown.
In an end-to-end encrypted space `doc_set` is sealed, `url` included, and
the host refuses docs of kind `file`. Servers and clients MUST NOT fetch a
link's `url` except when a person opens it.

## 6. Applying events

### 6.1 Hosts and replicas

The host applies an event in **host mode**: it verifies it
([§4.5](#45-verifying-an-event)), checks every rule in this section, and
on success appends it to its log with the next seq. A replica applies the
host's log entries in **replica mode**, in seq order: it verifies each
entry that isn't redacted and applies the state changes, but does not
re-check the rules marked *host* below, which depend on membership of
spaces a replica may not hold. Rules not marked *host* are checked by both;
a replica that finds one broken has a log it can't trust, unless an entry
it couldn't read came earlier in the space
([§4.7](#47-entries-a-replica-cant-read)): then it keeps the entry and
tries again with the rest when it can read that one.

Applying an event is atomic: it either changes nothing or makes every
change the op describes.

### 6.2 Roles

Roles in rising order: `guest` < `agent` < `member` < `reviewer` < `admin`
< `owner`. In this section:

- **member**: any role.
- **writer**: `agent` or higher.
- **checker**: `reviewer` or higher.
- **manager**: `admin` or `owner`.

`space_create` makes the author the space's `owner`.

### 6.3 Space kinds and visibility

- `open`: any account on the server may find the space
  (`GET /v1/spaces/joinable`) and join it as `member` with a `member_set`
  naming itself ([§6.4](#64-permissions)).
- `closed`, `secret`, `dm`: members only. A host MUST NOT list them to
  non-members as joinable.

A host MUST NOT give an account any event of a space it isn't a member of,
through any API, with one exception: the `member_remove` event that
removes it ([§8.5](#85-sync)). A host SHOULD answer a non-member's request
for a space's events or content with 404, so as not to reveal that the
space exists.

### 6.4 Permissions

*Host* rules; on failure the host refuses the event with an error that
starts `forbidden:`.

| Op | Who may |
| --- | --- |
| `space_update` | managers |
| `member_set` | managers; or an account naming itself with role `member` in an `open` space it isn't in, unless the last role someone else gave it there was `guest`. Making someone `owner`, or changing the role of an `owner`, needs the author to be an `owner`; the last `owner` can't become less. |
| `member_remove` | managers, or an account removing itself. Removing an `owner` needs the author to be an `owner`, and another `owner` to remain. |
| `post_create`, `branch`, `task_set`, `goal_set`, `goal_link`, `list_set`, `list_item_set` | writers |
| `post_edit` | the post's author while a member, or managers |
| `post_set_state` | the post's author while a member, or checkers |
| `comment_create` | members. Kind `system` and `run_result`: only `agent`, `admin` and `owner`. Kind `moved` is refused for everyone (checked by both host and replica). |
| `comment_edit` | the comment's author only, while a member |
| `react`, `node_set`, `run_set`, `run_review`, `run_artifacts`, `run_check` | members, and see [§6.10](#610-runs-on-nodes) |
| `commission_set`, `commission_run`, `commission_review` | see [§6.10](#610-runs-on-nodes); an `agent`'s `commission_review` is refused by host and replica alike |
| `signoff_set`, `signoff_answer`, `signoff_policy_set` | see [§6.13](#613-sign-offs); checked by host and replica alike |
| `anchoring_set` | managers; checked by host and replica alike |
| `run_sandbox` | the device of the node the run is placed on; see [§6.10](#610-runs-on-nodes) |
| `agent_policy_set` | `admin` and `owner`, never an agent nor the agent named (refused by host and replica alike); the `agent` must be an agent in the space |
| `delete` | the author of the post or comment while a member, or managers; for a doc, whoever made it, and for a version, whoever made that, while a member, or managers. A file's last version can't be deleted alone |
| `doc_set`, `doc_version` | writers who may attach files, on any doc of the space |
| `attach` | writers: with `on: true` the target's author; with `on: false` the target's author or managers ([§5.14](#514-attachments)) |
| `branch` with mode `move` | also: the moved comment's author, the source post's author, or a manager of the source space; into another space, only a manager of the source space |
| `task_set`, `goal_set` with `owner` | the owner must be a member of the space |

A `guest` can't start a run, queue one again or place one on a node.

With feature `roles`, these rules are stated in permissions, which a
space's roles can change: see [§6.12](#612-permissions-from-roles).

A host also refuses, with an error that starts `invalid:` or `forbidden:`,
what every replica would pay for: more than 100 different mentions in one
post or comment, replies nested 100 deep, and a `branch` that copies more
than 500 replies or 2 MB of their words. A replica applies such an event
when the log has one.

A mention is `@` and a handle (letters, digits, `.`, `_`, `-`) not inside
a word, outside code spans, fenced code and quoted lines (lines that start
with `>` after spaces). Hosts before 0.9.3 counted quoted lines too.

Every other refusal (a missing post, a bad reference, a broken shape) is
checked by host and replica alike.

### 6.5 Ordering, causality and replays

- **Order** is the host's seq. Replicas MUST apply entries in seq order and
  MUST NOT reorder them by `ts`.
- **Causality**: an event that refers to something MUST come after it in
  the log. A host MUST refuse an event whose space doesn't exist (except
  `space_create`), whose post, parent comment, answer, task, goal, list or
  reaction target doesn't exist in that space, or that would create an id
  that already exists (`space_create` of an existing space, `post_create`
  or `branch` with an existing post id, `comment_create` with an existing
  comment id). One exception: a `commission_run` with `on: true` may name
  a run that isn't there yet ([§6.10](#610-runs-on-nodes)). A client MUST therefore send events in the order it made
  them; the outbox of the reference client does.
- **Clock skew**: a host MUST refuse an event whose `ts` is more than 5
  minutes (300000 ms) ahead of its own clock. It MUST NOT refuse an event
  for being old.
- **Replays**: an event whose id is already in the log is a duplicate. A
  host MUST NOT apply it again. It MUST answer it as accepted, with the seq
  it already has and `"duplicate": true` ([§8.5](#85-sync)), so a client
  that resends after a lost answer can tell it was stored. A replica MUST
  skip an entry whose event id it already holds.

There is no per-device sequence number; two events from one device can be
told apart and ordered only by their ids and the host's seq.

### 6.6 Conflicts

The host's order decides every conflict; there is no merge beyond what
each op says.

- `space_update`, `post_edit`: members given replace the current values.
- `member_set`: replaces the role.
- `task_set`: replaces the task's core members (`post`, `comment`,
  `title`, `owner`, `due`, `status`, `priority`, `labels`). The plan
  members (`start`, `milestone`, `depends_on`) keep their current value
  when absent ([§6.11](#611-task-plans)). A task MUST stay in the space it
  was made in.
- `goal_set`, `list_set`: replace the goal or list; each stays in its space.
- `list_item_set`: merges per value key (given values replace, empty
  strings remove, others stay); `position` absent keeps the item's place
  (a new item goes 1024 after the last); an item stays in its list.
- `react`: a set of (target, account, emoji); `on` adds, `off` takes away.
- `run_set`: replaces `state` and `steps`; `summary`, `result_comment` and
  `node` keep their value when absent. A run stays in its space with its
  agent. A `run_set` that moves a run into `done`, or from `done`,
  `failed` or `stopped` into `queued`, clears its review.
- `run_review`: `accepted` records the verdict, the signer, `note` and
  the event's `ts`; `sent_back` records them too and sets the run's
  `state` to `queued` and its `request_comment` to the given one.
- `run_artifacts`: adds each artifact not already on the run (equal in
  every member); a run keeps at most 100. A host refuses a `file` that
  isn't attached to the artifact's `comment` (else its `post`), or whose
  `sha256` differs from the attached file's.
- `run_check`: records the check, or replaces the check with the same
  id on the same run (keeping when it was first recorded); a check never
  moves to another run, and a run keeps at most 200 checks. A replica
  keeps the event's id with the check, so readers can verify it again.
- `run_sandbox`: the latest by `seq` stands for the run. `left` and
  `enforced` are kept while later events name the same `sandbox` without
  them, and cleared by one that names another. `worktree` is kept the same
  way, but an event with state `running` and no `worktree` clears it.
- `agent_policy_set`: the latest by `seq` stands for the agent in the
  space.
- `commission_set`: replaces `title`, `brief`, `owner`, `post` and
  `archived`; `stopped` keeps its value when absent. Who made it is the
  author of its first `commission_set`. It stays in its space.
- `commission_run`: a run is in the commission of the latest counting
  event with `on: true` for it, unless a later event with `on: false`
  named that same commission. An event counts when its author asked for
  the run or was a manager.
- `commission_review`: the latest verdict stands, with its author, `note`
  and `ts`. It covers the runs whose state hadn't changed, and which
  weren't put in, after it.
- Edits of a deleted post or comment are refused.

### 6.7 Comment paths

Each comment has a **path** that orders a post's whole tree: the top-level
comments of a post are numbered 1, 2, 3… in the order the host applies
them, and the replies of each comment likewise. A comment's path is its
parent's path, `.`, and its own number, with each number written as at
least six decimal digits (`000001.000003`). Because the numbers come from
the host's order, every replica computes the same paths.

A post is **bumped** (moved up the feed) by a new comment unless the post
was made with `no_bump: true`, by being resolved, and by a run reaching
`done`, `failed` or `needs_approval`. Bumping and feed order are
presentation and not otherwise part of the protocol.

### 6.8 Branch copies

A `branch` makes a new post (type `discussion`) whose body is the source
comment's body. It copies every reply below the source comment (not the
comment itself) that the host applied before the branch event and that
isn't deleted. Each copy's id is the derived id ([§2.4](#24-identifiers))
`derived_id("c", [new_post, original_comment_id])`; its parent is the
derived id of the original's parent, or none for direct replies to the
source comment; its path is the original path with the source comment's
path prefix removed. Every replica derives the same ids.

With mode `move`, the copied replies are also removed from the source post
and the source comment becomes a marker of kind `moved` whose body is the
branch title; further replies to a moved comment are refused.

### 6.9 Deletion and redaction

Deleting a post erases its title, body and card, erases every comment on
it, and cancels its tasks. Deleting a comment erases its body and card.
Both remove the item's reactions and earlier versions, and the host
redacts the log entries that carried the words and cards, and the
`attach` entries of the files on them ([§4.6](#46-log-entries-and-redaction)),
which takes those files off. A host deletes a file's bytes once nothing
holds it. A delete reaches the entries of its own space only.
Ids and paths stay, so the structure of the thread holds.

### 6.10 Runs on nodes

These are *host* rules ([§6.4](#64-permissions)). A run's agent MUST be a
member of the space. A run can be **placed** on a
node (a device that has a `node_set` with `accepting: true` in the space)
by giving `node`; placing or moving a run to a node that isn't accepting is
refused. Once a run exists:

- moving it to another node needs the account that asked for the run, a
  checker, or the device of the node it is on;
- other updates of a run placed on a node need that node's device, the
  account that asked, or a checker;
- updates of a run on no node need its agent, the account that asked, or a
  checker.

With *feature `floor`*:

- the account that made a node's `node_set` counts, from any of its
  devices, as that node for the rules above;
- a `run_set` that changes the state of a `paused` or `stopped` run needs
  the account that asked, a checker, or the node's account signing from a
  device other than the node;
- `run_review` needs the account that asked or a manager, a run in the
  event's space whose state is `done` and that has a `result_comment`;
  with `sent_back`, `request_comment` MUST be a comment on the run's post;
- `run_artifacts` needs what an update of the run needs (above, without
  the `paused` rule), and each `post` and `comment` MUST be in the event's
  space.
- `run_check` needs the run's agent, the account that asked, the run's
  node (the event signed by that device) or the account that offered that
  node. In an encrypted space its evidence MUST NOT name files. A host
  MUST refuse a `run_check` whose evidence names a file it doesn't hold,
  whose `sha256` (and `size` and `mime`, when given) differ from the
  file's, or that the author neither uploaded nor may read; the members
  of the run's space may then read those files while the run's post
  exists.

With *feature `sandboxes`*, a host MUST refuse a `run_sandbox` for a run
not in the event's space, or signed by any device but the one the run is
placed on (its `node`).

With *feature `commissions`*, a host MUST refuse:

- a `commission_set` that makes a commission, unless its author is a
  `member` or above and not an agent; one that changes a commission, unless
  its author made it, is its owner or is a manager, and not an agent; one
  whose `owner` isn't a person in the space or whose `post` isn't a post
  there; and one with `stopped`, when the commission is stopped by a
  manager, from anyone but a manager or the account that stopped it;
- a `commission_run` from an agent, for a commission not in the space, or
  for a run in the space whose author neither asked for it nor is a
  manager. With `on: true` the commission MUST NOT be archived and holds at
  most 200 runs. A run in another space MUST be answered like one that
  doesn't exist. A run that doesn't exist may be named with `on: true`
  only, and by one account only until it does;
- a `commission_review` from anyone but the commission's owner (who made
  it, when the owner isn't in the space) or a manager; with `accepted`,
  while any of its runs is `queued`, `running`, `paused` or
  `needs_approval`, or when it has none; with `sent_back`, while it's
  stopped;
- a `run_set` to `running`, `needs_approval` or `done` for a run in a
  stopped commission that wasn't `running` or `needs_approval`.

The server's own integration account is an agent that may make commissions,
change those it made (not `stopped`), and put runs it asked for in them.

A node SHOULD look at the runs placed on it after each sync, start a
`queued` one it isn't working on, hold one that is `paused` (start
nothing and suspend work under way), carry on with one it holds that is
`queued` again, and drop one that is `stopped` or no longer placed on it,
reporting nothing more for it.

A node that signs a run it holds `needs_approval` (*feature `acp`*: an
agent's permission request, [protocol/agents.md](../protocol/agents.md#acp-apprentices-acp)) keeps it: a
`run_set` to `running` by the account that asked or a checker is the
answer, and the node takes the option from the newest reply to its
`acp_permission` card comment that carries an `acp_permission_answer`
card by such an account, ignoring anyone else's.

A node MUST hold a `queued` run whose commission is stopped as if it were
`paused` (*feature `commissions`*).

### 6.11 Task plans

*Feature: `tasks.dependencies`.*

`start`, `milestone` and `depends_on` keep the task's current value when
absent, so events made before the feature keep their bytes, and older apps
that re-save a task don't wipe its plan. `clear: ["start"]` empties
`start`. A milestone has no start. If a task has both, `start` MUST NOT be
after `due`. Each dependency MUST be a task in the same space, and a
`depends_on` that would make a loop (the task waiting, through any chain,
for itself) MUST be refused. `depends_on: []` removes every dependency.

### 6.12 Permissions from roles

*Features: `roles`, `moderation`.*

**Working out permissions.** An account that isn't a member of the space
has no permission there. An `owner` has every permission. For anyone
else, start from the defaults of their built-in role:

| Built-in role | Default permissions | Position |
| --- | --- | --- |
| `guest` | `apps.use`, `comment.create`, `polls.vote`, `react` | 0 |
| `agent` | the guest's, and `attach`, `mention.everyone`, `polls.create`, `post.create` | 0 |
| `member` | the agent's, and `ai.borrow`, `events.create`, `voice.connect`, `voice.screen`, `voice.speak`, `voice.video` | 0 |
| `reviewer` | the member's, and `members.moderate` | 0 |
| `admin` | all | 1000 |
| `owner` | all, always | 1001 |

then apply the space's override of that built-in role, if any, and then
each custom role the account holds in rising `position` (ties by role
id): each adds its `allow` (all, for `*`) and then takes away its `deny`.
So the higher role wins. An account's **highest** position is the larger
of its built-in role's position and its custom roles' highest. *A*
**outranks** *B* when *A*'s highest is greater than *B*'s, and *A* isn't *B*.

These defaults are the rules of [§6.4](#64-permissions) before roles:
writers post and attach, every member comments and reacts, managers do
everything. With roles, [§6.4](#64-permissions) reads: `space_update`
needs `manage.space`; `member_set` and `member_remove` of others need
`manage.members` (someone holding it through a custom role rather than
being `admin` or `owner` MUST also outrank the account, and for
`member_set` the new built-in role's position MUST be below their
highest), and `member_remove` is also allowed to a holder of
`moderate.kick` or `moderate.ban` who outranks the account; `post_create`
and `branch` need `post.create`; `comment_create` needs `comment.create`;
`react` with `on: true` needs `react`; `attach` with `on: true` needs
`attach`; editing another's post, deleting another's post or comment, and
taking a file off another's item need `manage.posts`, and deleting is
also allowed to a holder of `moderate.ban` when the item's author is
banned from the space; a post or comment whose words mention `@everyone`
or `@here` needs `mention.everyone`. A `member_set` naming a banned
account is refused.

**Who checks.** Every input above is in the space's own log, so replicas
can check these rules, and do:

- `role_set`, `role_assign`, `moderate`, `emoji_set`, `poll_set` and
  `poll_vote`: host and replica, always.
- The rules of [§6.4](#64-permissions) as restated above: the host always;
  a replica once the space has a role or an override (a `role_set`
  applied). A space without either keeps the *host*-only rules of
  [§6.4](#64-permissions), so logs written before roles replay unchanged.
- Timeouts and slow mode: *host* only, by the host's clock (the author's
  `ts` can't be trusted for them).

**Role rules** (`role_set`, `role_assign`). The author MUST hold
`manage.roles`. For a custom role, the role's current position and the
new one MUST be below the author's highest; for an override, the
built-in role's position MUST be (so only an `owner` overrides `admin`).
Unless the author is an `owner`, every permission in `allow` and `deny`
MUST be one the author holds (`*`: all of them). `role_assign` needs the
role to exist, its position below the author's highest, and, with
`on: true`, the account to be a member. `member_remove` also ends the
account's custom roles in the space.

**Moderation rules** (`moderate`). `timeout`, `untimeout` and `warn` need
`moderate.timeout`; `kick` needs `moderate.kick`; `ban` and `unban` need
`moderate.ban`; `slow_mode` needs `manage.space`. `timeout`, `warn` and
`kick` need the account to be a member whom the author outranks; `ban` of
a member too. A `timeout`'s `until` MUST be after the event's `ts` and at
most 366 days after it.

**Timeouts.** *Host.* Until a timeout's `until` (by the host's clock), the
account lacks `attach`, `comment.create`, `events.create`,
`invite.create`, `mention.everyone`, `polls.create`, `polls.vote`,
`post.create`, `react`, `voice.screen`, `voice.speak` and `voice.video`
(an owner excepted); the host refuses the ops that need them with an
error starting `forbidden:`. `untimeout` ends it early.

**Slow mode.** *Host.* With `slow_mode` above 0, the host refuses a
`post_create`, `comment_create` or `branch` from an account that isn't an
`agent` and lacks `manage.posts`, `moderate.timeout` and
`members.moderate` that comes sooner than that many
seconds after the host took the account's last one in the space since
the latest `slow_mode` (earlier ones don't count).

**Anonymous polls.** A signed vote names its voter to every replica, so an
anonymous poll's votes aren't events: they go to the host
(`POST /v1/polls/{poll}/vote`, [protocol/roles.md](../protocol/roles.md)), which enforces one vote per
account and the poll's close, and answers only the tally. The host knows
who voted for what; members and other replicas don't. In an end-to-end
encrypted space `poll_set` and `emoji_set` are refused (their words and
images would reach the host readable).

**Host-only policy.** A host MAY refuse or hold a member's event by local
policy (the reference server's auto-mod, [protocol/roles.md](../protocol/roles.md)); such refusals'
messages carry `automod:` or `held:`, and a held event the host later takes is the
event as its author signed it.

### 6.13 Sign-offs

*Feature: `signoffs`.* Host and replica both apply every rule here, except
those marked *host*.

**Rounds.** The first `signoff_set` for an id makes the sign-off and its
round 1. A round has a **fingerprint**: the SHA-256, in lower-case hex, of
the canonical JSON ([§2](#2-encoding)) of

```json
{"ask": "…", "body": "…", "files": [{"id": "f_…", "sha256": "…"}], "format": "signoff/1",
 "post": "p_…", "rules": […], "title": "…"}
```

with the post's title and body as they stand, the files attached to the
post itself sorted by id, and `rules` as in the `signoff_set`, people
included. After every `post_edit`, `attach` or `delete` on the post, a
sign-off that isn't cancelled and whose fingerprint would now differ
starts a new round, whatever its state: nobody has answered it. Comments,
reactions, the post's state and its card aren't part of the fingerprint.
Earlier rounds and their answers stay readable. Deleting the post cancels
its sign-offs and empties their `ask` and notes.

**`signoff_set`.** Making one needs what starting a post needs
(`post.create`), and the post holds at most 20. A later one needs its
author to have asked, or to hold `manage.posts`:

- with `cancelled`, the sign-off is cancelled;
- with `again`, it takes the new `ask`, `rules`, `policy` and `due_at` and
  starts a new round, also when it was approved, rejected or cancelled;
- with neither, only `due_at` may differ, and it isn't cancelled.

A `policy` names saved rules of the space that aren't removed, and `rules`
without the people of rules with `roles`, `everyone` or `group` MUST equal
them, unless only the date moves. *Host*, when it is made or asked again:
the `people` of a rule with `roles` are exactly the members who hold one of
them, and with `everyone` exactly the members who aren't guests, in both
cases less agents, the event's author and the post's author; those of a
rule with `group` are exactly the group's members in the space; and
everyone in any rule is a member and not an agent. A mismatch is refused
with `changed:`. Replicas can't repeat this for groups, which aren't in the
log, and take the host's word that nobody was left out.

**`signoff_answer`.** `round` and `digest` MUST be the current round's,
else it is refused with `changed:`. (A replica that holds one of the post's
events redacted can't work out the fingerprint; it skips the answer.) The
sign-off is `open` or `rejected`, else `closed:`. The author MUST be in the
`people` of a rule, a member, not an agent, and, for a rule with `roles`,
still hold one of them; the answer counts for each rule where that is so
when it is ordered. What happens to their membership later doesn't undo it.
`withdraw` takes the author's answer of the round back.

**State.** After each answer: `rejected` when, in some rule, the people who
haven't rejected are fewer than it needs; else `approved` when every rule
has as many approvals as it needs; else `open`. `approved` stands until a
new round. A rejection can be answered over or withdrawn.

**`due_at`** closes nothing: an answer after it still counts.

**`signoff_policy_set`** needs `manage.space`; a space keeps at most 100.
Changing or removing saved rules doesn't touch what was asked before.

An app MUST show a person what they sign (the post as the fingerprint has
it, the ask and the rules) and answer only when they choose to; it MUST NOT
answer for them by automation or let an agent do it. In an end-to-end
encrypted space all three ops are refused.

## 7. Versions and capabilities

### 7.1 The well-known document

A server MUST answer `GET /.well-known/blastfurnace`, without
authentication, with its capability document:

```json
{
  "protocol": "blastfurnace",
  "version": 1,
  "min_version": 1,
  "software": "blastfurnace-server/0.5.0",
  "features": { "posts": 1, "comments": 1, "tasks": 1, "cards": 1, "…": 1 },
  "digest": "3f1c0a9e5b7d2c44",
  "server": "Example",
  "registration": "invite",
  "bot": "a_furnace",
  "signatures": "ed25519+ml-dsa-65"
}
```

| Member | Presence | Meaning |
| --- | --- | --- |
| `protocol` | REQUIRED | `"blastfurnace"` |
| `version` | REQUIRED | the newest protocol version spoken |
| `min_version` | REQUIRED | the oldest protocol version spoken; `1 ≤ min_version ≤ version` |
| `software` | REQUIRED | software name and version, for people and bug reports only |
| `features` | REQUIRED | feature name to version number (≥ 1) |
| `digest` | REQUIRED | [§7.3](#73-digest) |
| `server` | REQUIRED | the server's display name |
| `registration` | REQUIRED | `"open"` (anyone may register) or `"invite"` (with an invite) |
| `setup` | OPTIONAL | `{"needed": true, "message": "…"}` while the server has no admin and registers only with its setup token ([§8.4](#84-accounts-sessions-and-devices)); `{"needed": false}` after. Clients MAY ignore it |
| `bot` | OPTIONAL | the account id of the server's own agent, which signs what integrations bring in |
| `signatures` | OPTIONAL | when present, `"ed25519+ml-dsa-65"` |
| `federation` | OPTIONAL | present when federation is on ([§14.2](#142-discovery)) |
| `weld` | OPTIONAL | present when the server is a Weld gateway ([§15.2](#152-discovery-and-signing)) |
| `link_schemes` | OPTIONAL | *feature `cards.links`*: the app link schemes (lower case, without `:`) that clients may open from a card without asking ([§5.13](#513-cards)); `http` and `https` are always allowed and never listed. The reference server lists `blastfurnace`, `butter` and `mailto` unless its admin changes the list |

Clients MUST ignore members they don't know. A client reading a document
without `min_version` MUST take it to equal `version`, and one without
`features` as having none.

### 7.2 Negotiation

Each side speaks every protocol version from its `min_version` to its
`version`. Two sides use the highest version in both ranges. If the ranges
don't overlap they MUST NOT go on, and SHOULD tell the user which side to
update. For each feature both sides have, they use the lower of their two
version numbers. A feature only one side has is left unused and is never an
error. A newer version of a feature MUST still answer every request of
each older version of it.

Decisions MUST use `version` and `features`, never `software`.

### 7.3 Digest

`digest` changes whenever anything else in the document that affects
behaviour (`protocol`, `version`, `min_version`, `software`, `features`)
changes. A server MUST send the same digest in every `GET /v1/events`
answer ([§8.5](#85-sync)), so clients notice an upgrade, or a feature being
switched on or off, without reconnecting; a client that sees it change
SHOULD read the document again.

A server SHOULD compute it as the hex of the first 8 bytes of SHA-256 over
the canonical JSON ([§2.2](#22-canonical-json)) of
`{"features": …, "min_version": …, "protocol": …, "software": …, "version": …}`.
Clients MUST only compare digests, never recompute them.

### 7.4 Features

Feature names are lower-case ASCII words joined by `.` or `_`. A server
advertises a feature only when every part of it that this document (or
docs/protocol/, for features this version doesn't specify) describes works.

<!-- generated:feature-versions begin -->
All features are at version 1, except `ai.providers`,
`community.directory`, `federation`, `files.attachments`, `forge.merge`,
`hub`, `invites`, `mail`, `reminders`, `saved`, `search`, `smelter`,
`sms.send`, `time`, `translate`, `view`, `voice` and `workflows`
(version 2) and `scheduled` (version 3).
<!-- generated:feature-versions end -->

The **core features** are `posts`, `comments` and `tasks`; a server
SHOULD advertise them, and every protocol version 1 implementation supports
the core ops whether or not it does.

| Feature | What it means | Where |
| --- | --- | --- |
| `posts`, `comments`, `tasks` | The core ops | [§5](#5-operations) |
| `branching` | `branch` | [§5.6](#56-branches), [§6.8](#68-branch-copies) |
| `cards` | `card` members on posts and comments | [§5.13](#513-cards) |
| `tasks.dependencies` | Task plan members | [§5.7](#57-tasks), [§6.11](#611-task-plans) |
| `goals` | `goal_set`, `goal_link` | [§5.8](#58-goals) |
| `runs` | `run_set` | [§5.10](#510-runs-and-nodes) |
| `nodes` | `node_set`, `run_set.node` | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `floor` | `paused` runs, `run_review`, `run_artifacts`; Forge Floor's views ([protocol/agents.md](../protocol/agents.md#forge-floor-floor)) | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `run.checks` | `run_check`, `run_review.at`; verdicts, summaries and video evidence ([protocol/agents.md](../protocol/agents.md#run-checks-runchecks)) | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `run.diff` | `run_artifacts` `file` and `sha256`, `run_review.notes` ([protocol/agents.md](../protocol/agents.md#what-a-run-changed-rundiff)) | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `commissions` | `commission_set`, `commission_run`, `commission_review`: runs toward one outcome, stopped and reviewed together ([protocol/agents.md](../protocol/agents.md#commissions-commissions)) | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `isolation` | `agent_policy_set`; `isolation` on `node_set`, `enforced` on `run_sandbox`: runs kept apart by the operating system, to each agent's policy ([protocol/agents.md](../protocol/agents.md#isolation-isolation)) | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `sandboxes` | `run_sandbox`: runs in machines of their own, deleted at the end ([protocol/agents.md](../protocol/agents.md#sandboxes-sandboxes)) | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `worktrees` | `worktree` on `run_sandbox`: each run's own copy of the code, on its own branch ([protocol/agents.md](../protocol/agents.md#working-copies-worktrees)) | [§5.10](#510-runs-and-nodes), [§6.10](#610-runs-on-nodes) |
| `lists` | `list_set`, `list_item_set` | [§5.11](#511-lists) |
| `cards.links` | The link rules for card fields, and `link_schemes` | [§5.13](#513-cards), [§7.1](#71-the-well-known-document) |
| `files.attachments` | `attach`, and uploading and downloading files; version 2 adds single-request uploads and uploads with integration and connector tokens | [§5.14](#514-attachments), [§8.8](#88-other-feature-apis) |
| `invites` | `POST /v1/admin/invites`; version 2 adds mailed invites and links ([protocol/onboarding.md](../protocol/onboarding.md#invites-invites-2)) | [§8.6](#86-invites-and-administration) |
| `audit` | `GET /v1/admin/audit` | [§8.6](#86-invites-and-administration) |
| `open_registration` | Present when registration is open | [§8.4](#84-accounts-sessions-and-devices) |
| `view` | Server-built views for clients without a replica | [§8.7](#87-views) |
| `readstate` | Read, follow and snooze marks across devices | [§8.8](#88-other-feature-apis) |
| `skills` | Team skills: version ids, digests and signed statements (the rest of the API in [protocol/agents.md](../protocol/agents.md#team-skills-skills)) | [§8.8](#88-other-feature-apis) |
| `forge_webhooks` | Forge webhooks | [§9.1](#91-forge-webhooks) |
| `workflows` | Workflows, including webhook-started ones | [§9.2](#92-workflow-webhooks) |
| `rest.writes` | Server-signed posts, comments and tasks over plain REST for integration and connector tokens | [§8.9](#89-rest-writes) |
| `space_hooks` | Incoming hooks that post into a space | [§9.3](#93-space-hooks) |
| `space_hooks.dash0` | Alerts from Dash0 as posts | [§9.3](#93-space-hooks) |
| `mail` | Project mail addresses and the email-reply mapping; version 2 adds unsubscribing and delivery status | [§9.4](#94-project-mail-and-email-replies) |
| `dht` | The discovery table and company record | [§10.1](#101-company-ids-and-records), [§10.2](#102-the-discovery-table) |
| `discovery.names` | Finding a company by name | [§10.3](#103-names) |
| `federation` | Spaces shared between companies' servers; version 2 adds files in shared spaces, voice relayed to a room's home, and fork links | [§14](#14-federation) |
| `weld` | A space linked with another company's Slack channel | [§15](#15-weld) |
| `hub` | The client side of the optional hub protocol; version 2 adds listings of communities and apps | [§16](#16-hub) |
| `carriers` | Federation over other networks than the internet, such as Reticulum | [§18](#18-federation-over-other-networks) |
| `e2ee` | End-to-end encrypted spaces: `space_create.e2ee`, sealed events, `mls_commit`, key packages | [§17](#17-end-to-end-encrypted-spaces) |
| `signpost` | Present when the server publishes a BEP 44 signpost | [§10.5](#105-signposts) |
| `flux` | A furnace's Nostr key and its attestation, for links with Buzz | [§10.7](#107-flux) |
| `anchoring` | Anchoring threads on a chain | [§11](#11-anchoring) |
| `anchoring.receipts` | One receipt per network for each batch, with states and evidence | [§11.5](#115-receipts) |
| `docs` | `doc_set`, `doc_version`: files with their versions, and links to documents kept elsewhere | [§5.21](#521-docs--files) |
| `anchoring.switches` | `anchoring_set`: proofs off, for marked threads or for every thread, by space and by a desk's sections | [§5.20](#520-proofs-switches), [§11.9](#119-which-threads) |
| `anchoring.multi_provider` | Publishing to several networks, each on its own schedule | [§11.4](#114-destinations-and-proof-levels) |
| `anchoring.hierarchical` | Proof levels from a batch's root to a published root | [§11.4](#114-destinations-and-proof-levels) |
| `anchoring.export` | `.bfproof` packages | [§11.7](#117-exports-bfproof) |
| `anchoring.verification` | The server's signed identity, for checking exports | [§11.8](#118-server-identity) |
| `voice` | Voice rooms and huddles: room control, the signalling channel, ICE and TURN credentials; version 2 relays rooms of shared spaces to their home | [§8.8](#88-other-feature-apis), [§14.10](#1410-voice) |
| `voice.sfu` | SFU room access tokens and SFU webhooks | [§8.8](#88-other-feature-apis) |
| `voice.stage` | Stages: speakers, audience, request-to-speak and moderation | [§8.8](#88-other-feature-apis) |
| `apps` | Bot apps, `app_action` buttons, app webhooks and interaction tokens | [§5.13](#513-cards), [§9.5](#95-app-webhooks-and-interaction-tokens) |
| `apps.commands` | Apps' slash commands: `GET /v1/spaces/{space}/commands` and invoking | [§9.5](#95-app-webhooks-and-interaction-tokens) |
| `roles` | Custom roles, overrides of built-in roles, and permissions: `role_set`, `role_assign` | [§5.15](#515-roles-and-permissions), [§6.12](#612-permissions-from-roles) |
| `moderation` | `moderate`: timeouts, kicks, bans, warnings, slow mode, the moderation log | [§5.16](#516-moderation), [§6.12](#612-permissions-from-roles) |
| `emoji` | Custom emoji and stickers: `emoji_set`, `:name:` reactions | [§5.17](#517-custom-emoji) |
| `polls` | `poll_set`, `poll_vote`, anonymous polls tallied by the host | [§5.18](#518-polls), [§6.12](#612-permissions-from-roles) |
| `signoffs` | `signoff_set`, `signoff_answer`, `signoff_policy_set`: people sign off a post as it stands | [§5.19](#519-sign-offs), [§6.13](#613-sign-offs) |

<!-- generated:features-informative begin -->
These features are specified, for now, only in the protocol reference
([docs/protocol/](../protocol/README.md)) and are informative in 1.0:
`access.areas`, `accounts.hidden`, `acp`, `admin.health`, `admin.keys`,
`admin.logs`, `admin.settings`, `admin.upkeep`, `agent_transcripts`,
`agents.outside`, `agents.secret_requests`, `ai.complete`, `ai.lend`,
`ai.providers`, `approvals.clients`, `apps.mentions`, `apps.queue`,
`automod`, `avatars`, `basecamp`, `bellows`, `bellows.digest`,
`bellows.when_build`, `boosts`, `budgets`, `calendar`,
`calendar.bookings`, `calendar.events`, `calendar.free`,
`calendar.resources`, `calendar.subjects`, `categories`, `changes`,
`channels`, `channels.inbound`, `code_workspace`, `coderabbit`,
`coderabbit.cli`, `community`, `community.directory`,
`community.templates`, `counter`, `counter.mail`, `counter.reports`,
`counter.sdk`, `counter.sla`, `counter.widget`, `daily_reports`,
`daily_reports.basecamp`, `dashboard`, `devices.log`, `devices.verify`,
`e2ee.high_security`, `epics`, `events.rsvp`, `fields`, `files`,
`files.browse`, `folders`, `forecourt`, `forge.auto_merge`,
`forge.gitcafe`, `forge.merge`, `forge.priority`, `forge.queue`,
`forge.radicle`, `forge.releases`, `forge.review`, `forge.stacks`,
`forge.swarms`, `forge.tasks`, `forge.write`, `forms`, `gauges`,
`hills`, `hosting`, `integrations`, `integrations.events`, `keywords`,
`library`, `logs`, `machines.jobs`, `machines.search`, `mail.asks`,
`mcp`, `mcp.changes`, `mcp.remote`, `meetings`, `memory`, `mute`,
`needs`, `noise`, `pairing`, `pins`, `pins.mine`, `portfolios`,
`quotas`, `reach`, `receipts`, `recurring`, `reminders`, `routing`,
`run.chat`, `saved`, `scheduled`, `scheduled.repeat`, `scim`, `search`,
`server.hidden`, `signin.code`, `signin.email`, `signin.mfa`,
`signin.passkey`, `signin.sso`, `signup.git`, `slack`, `smelter`,
`sms.send`, `space_export`, `space_hooks.frontierstack`, `spend`,
`sprints`, `sprints.schedule`, `status`, `t3code`, `tasks.lists`,
`tasks.numbers`, `tasks.subtask_rules`, `tasks.triage`,
`tasks.versions`, `tasks.views`, `teams`, `terminals`, `time`, `tongs`,
`tongs.kintone`, `tools`, `tools_down`, `translate`, `unfurl`,
`usergroups`, `workflows.bellows`, `workflows.forms`,
`workflows.owner_check`, `workflows.simulate`, `workflows.standing` and
`workload`.
<!-- generated:features-informative end -->

None of these changes the event format, except `time` (the `time_set`
and `time_delete` ops), `workload` (`task_set.estimate_minutes`,
kept when absent like the task plan members) and `tasks.numbers` (the
`task_link` op and `space_update.task_prefix`), `tasks.views` (the
`view_set` and `view_follow` ops), `tasks.triage` (the `triage_set`
and `task_triage` ops), `tasks.versions` (the `version_set` op,
`task_set.version` and versions as `goal_link` targets),
`sprints.schedule` (`sprint_schedule_set`) and
`tasks.subtask_rules` (`task_rules_set`), see
[docs/protocol/projects.md](../protocol/projects.md)). Two touch end-to-end encrypted
spaces ([§17](#17-end-to-end-encrypted-spaces)) and so other
implementations: a server MUST NOT translate, export or hold a scheduled
event for an encrypted space (clients schedule there by keeping the
event on the device and sealing it when they send it, since a sealed
message is bound to the group's epoch when it is made), and a server
MUST NOT show who has read a post in an encrypted space unless every
member who is a person has turned read receipts on.

Local-network announcement ([§10.6](#106-local-network)) has no feature
name; servers announce or don't.

## 8. HTTP API

### 8.1 General

- Servers SHOULD be reached over HTTPS with TLS 1.3. The reference server
  prefers the hybrid key exchange X25519MLKEM768. Plain HTTP is for the
  local machine and tests.
- Request and response bodies are JSON (`Content-Type: application/json`)
  unless stated. Requests with a body MUST send that content type.
- Authenticated calls send `Authorization: Bearer <token>`. Tokens are
  opaque strings.
- Paths in this document are relative to the server's base URL.
- Clients MUST ignore response members they don't know.

### 8.2 Errors

An error answer has a 4xx or 5xx status and a JSON body with a non-empty
human-readable `error` string. This holds for every request under `/v1/`,
including ones a server can't read: a body that isn't JSON or lacks a
member, an unknown path or method.

```json
{ "error": "forbidden: only space admins can change the space" }
```

| Status | When |
| --- | --- |
| 400 | The request is malformed (including a JSON body of the wrong shape) or breaks a rule not covered below |
| 401 | No token, an unknown or ended token, or wrong credentials |
| 403 | The account may not do this |
| 404 | No such thing, or one the account may not know of ([§6.3](#63-space-kinds-and-visibility)) |
| 405 | The path doesn't take that method |
| 413 | Too many events in one batch ([§8.5](#85-sync)), or a body over the server's limit |
| 415 | A request with a body didn't send `Content-Type: application/json` |
| 429 | Rate limited ([§8.3](#83-rate-limits)); the error starts `slow down` or says to try again later |
| 5xx | The server failed |

The `error` text MAY start with a lower-case class and a colon:
`forbidden:`, `unauthorized:`, `not found`, `secret:` (the server's secret
firewall refused content), `invalid:`, `slow down`. Clients MAY use the
class; they MUST NOT depend on the rest of the text.

Refusals of single events inside a batch are not HTTP errors: they are
results ([§8.5](#85-sync)) whose `error` follows the same rules.

### 8.3 Rate limits

A server SHOULD limit sign-in attempts, which include every check of a
password. The reference server allows 20 calls of `POST /v1/register`,
`POST /v1/login` and `POST /v1/password` (and the OAuth sign-in of the
`mcp.remote` feature) per client address in any 5 minutes, counting
successes and failures, and answers more with 429; the number is an admin
setting. Feature APIs MAY have their own limits (the reference server's
discovery table answers 600 messages per address per 5 minutes; its AI
answers 60 per person per hour).

A server MUST answer a request refused by any rate limit with 429, not
400, and SHOULD send `Retry-After` (seconds; the reference server sends
60). A client that gets 429 SHOULD wait that long, or a while, before
trying again.

### 8.4 Accounts, sessions and devices

A **session** is a token bound to one account and one device. Signing in
registers the device's public key with the account (or confirms it is
already that account's), so every event the device signs can be checked.

**`POST /v1/register`** (no token)

```json
{ "handle": "aiko", "name": "Aiko", "password": "…", "invite": "…", "agent": false,
  "device": { "public": "<base64url public key>", "name": "Aiko's Mac" } }
```

- `handle`: 2 to 40 of ASCII letters, digits, `.`, `_`, `-`, starting with
  a letter or digit; compared case-insensitively and stored lower case;
  unique on the server. `furnace` is reserved.
- `name` (optional, default the handle), `invite` (optional), `agent`
  (optional, default false: an account for a bot).
- `setup_token` (optional): a server's setup token, the only way to
  register while it has no admin; that account becomes the server's admin.
  The reference server also accepts it as `invite`, and ignores it after
  setup.
- `ticket` (optional, features `signin.email` and `signup.git`): proof of a
  mail address or Git account, which can stand in for an invite. The answer
  may then also say which spaces were joined, in `spaces`
  ([protocol/onboarding.md](../protocol/onboarding.md#tickets)).
- The server MUST refuse a malformed device key, and a key that already
  belongs to another account.
- While the server has no admin, registration MUST be refused (403,
  `"code": "setup_required"`) except with a valid setup token, which is
  single-use; that account becomes the server's admin. No account becomes
  admin by being first. After that, registration is allowed when it is
  open, with a valid, unused, unexpired invite, or with a ticket the
  server's rules accept; otherwise 403.
- Password rules are the server's; the reference server needs at least 10
  characters.

Answer: `{"token", "account": {id, handle, name, agent}, "device": "d_…", "admin": bool}`.

**`POST /v1/login`** (no token): `{handle, password, device: {public, name?}}`;
the same answer. Wrong credentials: 401. A device key that belongs to
another account, or that was revoked: refused (4xx). It MAY carry a
`ticket`, which says whose account it is; a server MUST still check the
password ([protocol/onboarding.md](../protocol/onboarding.md#tickets)).

**`POST /v1/logout`**: ends the session of the token sent. Answer `{"ok": true}`.

**`GET /v1/me`**: `{"account", "device", "admin", "devices": [device]}`.

**`POST /v1/password`**: `{old, new}`. A wrong `old` is 401. It counts
toward the sign-in limit ([§8.3](#83-rate-limits)), so a stolen session
can't be used to guess the password. On success every session of the
account ends.

**`POST /v1/devices/{id}/revoke`**: revoke one of the account's own devices.
Its sessions end at once; it is marked revoked in the directory; it can't
sign in again, and hosts and replicas refuse events it signs from then on
([§4.5](#45-verifying-an-event)). A revoked device stays revoked.

**`GET /v1/directory`**: every account and device key on the server, so
replicas can check signatures:

```json
{ "version": 12,
  "accounts": [{ "id": "a_…", "handle": "aiko", "name": "Aiko", "agent": false }],
  "devices": [{ "id": "d_…", "account": "a_…", "public": "<base64url>", "name": "…", "revoked": false }] }
```

`version` increases whenever an account or device is added or changed.

A device belongs to one account for ever. Sessions end when idle and at an
absolute limit counted from when they were made, by a type the server
decides from how the session was made (the reference server: web 12 h /
7 days, app 30 / 90 days, agent 90 days; [SECURITY.md](../SECURITY.md#session-lifetimes)).
An ended session answers 401. The register and login answers MAY carry
`session` (`GET /v1/session`): `kind`, `expires_at`,
`absolute_expires_at`, `fresh`, `fresh_until`, and for agent sessions
`rotate_after`, after which a client rotates it with
`POST /v1/session/rotate` (answer `{token, session, old_ends_at}`; the old
token works until `old_ends_at`).

A server MAY require a recent password for sensitive admin requests and
answer 403 `{"error": "reauth_required: …", "code": "reauth_required"}`;
the client asks for the password, sends `POST /v1/session/reauth
{"password": …}` and retries.

### 8.5 Sync

**`POST /v1/events`**: submit signed events, in the order they were made.

```json
{ "events": [ { "id": "e_…", "event": { … }, "sig": "…" } ] }
```

A server MUST accept batches of up to 200 events, and MAY refuse larger
ones with 413. It applies the events one by one, in order, and answers
200 with one result per event, in the same order:

```json
{ "results": [
  { "id": "e_…", "seq": 41 },
  { "id": "e_…", "seq": 17, "duplicate": true },
  { "id": "e_…", "error": "forbidden: you can't post in this space" } ] }
```

- An event's `author` and `device` MUST be the session's account and
  device; otherwise the result is an error starting `forbidden:`.
- A refused event is not stored, and doesn't stop the events after it.
- An element of `events` that isn't a well-formed signed event (an unknown
  op `kind`, a missing member, a wrong type) is refused as its own result,
  with an error starting `invalid:` and `id` as the element's `id` (null
  if it has none); the others are applied. Only a body that isn't
  `{"events": [ … ]}` at all is an HTTP error ([§8.2](#82-errors)).
- A server MAY refuse an event by local policy (the reference server's
  secret firewall refuses content with keys or passwords in it, with an
  error starting `secret:`).

**`GET /v1/events?since=N&wait=S&limit=L`**: the log entries after seq `N`
of every space the account is a member of, oldest first, plus any
`member_remove` event that removed the account.

- `since` defaults to 0; `limit` defaults to 500 and is at most 2000 (the
  server MAY lower it); `wait` is a long poll in seconds, at most 55.
- If there are entries, the server answers at once. If not, it waits up to
  `wait` seconds and answers as soon as an event it may send is stored.

```json
{ "entries": [ { "seq": 41, "event": { … } },
               { "seq": 42, "event": { … }, "redacted": true, "redaction": { "id": "e_…", "event": { … }, "sig": "…" } } ],
  "next": 42, "more": false, "directory_version": 12, "capabilities": "3f1c0a9e5b7d2c44" }
```

- `entries[].event` MUST be the signed event as stored, member for member
  (redacted entries excepted: they are as [§4.6](#46-log-entries-and-redaction)
  says, with the signed delete that redacted them as `redaction`).
- `next` is the seq to send as `since` next time: the last entry's seq, or,
  with no entries, a seq at least `since`.
- `more` is true when the answer was cut by `limit`.
- `directory_version`: a client whose copy of the directory is older
  SHOULD read `GET /v1/directory` before checking the entries.
- `capabilities` is the capability digest ([§7.3](#73-digest)).

**`GET /v1/spaces/{id}/events?since=N&limit=L`**: a space's log entries
after `since`, for a member backfilling a space it joined (limit default
1000, at most 5000). Non-members get 404. Answer `{"entries", "more"}`.

**`GET /v1/spaces/joinable`**: `{"spaces": [{id, name, topic, kind, project, archived, members, …}]}`,
the `open`, unarchived spaces the account isn't in.

A replica keeps the highest seq it has applied and polls from there. An
entry it can't read doesn't stop it ([§4.7](#47-entries-a-replica-cant-read)).
When it joins a space it backfills it, and when it leaves or is removed it
SHOULD delete what it holds of the space, the entries it keeps unread
included. A backfill brings the space's whole log, which may hold an
earlier `member_remove` of the replica's own account (it left and came
back): that one MUST NOT make the replica delete the space again.

### 8.6 Invites and administration

Server admins are accounts flagged admin (the one made at setup, and those
an admin or the server's operator makes so). Non-admins get 403.

- *Feature `invites`*: **`POST /v1/admin/invites`** answers
  `{"code", "expires_in_days"}`: a one-time code for `POST /v1/register`.
  Version 2 adds invites by mail and link
  ([protocol/onboarding.md](../protocol/onboarding.md#invites-invites-2)).
- *Feature `audit`*: **`GET /v1/admin/audit`** answers the server's audit
  log, a hash chain in which each entry's hash covers the previous one.

An **admin key** (`bfadm_…`) is a token that acts as the admin who made it
and reaches only paths under `/v1/admin/` (see [protocol/admin.md](../protocol/admin.md), `admin.keys`).

### 8.7 Views

*Feature: `view`.* For clients that keep no replica, such as the web
client: `GET /v1/view/spaces`, `GET /v1/view/feed?space=&before=&limit=`
and `GET /v1/view/post/{post}?focus=&depth=` answer what an app would build from its
replica. Version 2 adds `GET /v1/view/lanes` (what needs the account, under
its own mutes, noise settings, keywords and user groups),
`GET /v1/view/search?q=` (posts and comments in the account's spaces) and
`GET /v1/view/space/{space}/members`. They MUST follow the same access rules as the log: a post in a
space the account isn't in is 404.

### 8.8 Other feature APIs

The HTTP APIs of the remaining features are described in
[docs/protocol/](../protocol/README.md). Each MUST be offered only when its feature is
advertised, and MUST follow [§8.1](#81-general) to [§8.3](#83-rate-limits).

*Feature `skills`* ([protocol/agents.md](../protocol/agents.md#team-skills-skills)): a skill version's id and
digest are content addresses. Each file is `{path, sha256, size,
executable}` with `sha256` the lower-case hex SHA-256 of its UTF-8 bytes;
`digest` is `sha256:` and the hex SHA-256 of the canonical JSON
([§2.2](#22-canonical-json)) of the list of files in path order; the
version id is `sv_` and the hex of the first 16 bytes of SHA-256 over
`blastfurnace-skill-version-v1` ‖ 0x00 ‖ name ‖ 0x00 ‖ digest. An
approved version's statement `{company, skill, name, version, number,
description, digest, files, approved_by, approved_at, key, sig}` is
signed ([§3.3](#33-signing)) with the company key ([§10.1](#101-company-ids-and-records))
and context `blastfurnace-skill-v1` over the canonical JSON of the
statement with `sig` set to `""`. A client MUST, before it writes a
skill's files or hands them to an agent, check that `key` hashes to
`company` and `company` is the server's, that `files` gives `digest` and
`name` and `digest` give `version`, the signature, and that it has
exactly the listed files with those hashes and sizes. A server MUST NOT
serve a version that isn't approved to an agent account or for a run.

*Feature `readstate`*: `PUT /v1/readstate` `{marks: [{post, seen?, followed?, snoozed?}]}`,
each part `{value, at}`; for each part the change with the latest `at`
wins (an `at` more than 5 minutes ahead is taken as 5 minutes ahead).
`GET /v1/readstate?since=rev` answers `{marks: [{post, seen_seq?, followed?, snoozed_until?}], rev, more}`.

*Feature `files.attachments`*: `POST /v1/files/uploads` (raw bytes, the
first piece) answers `{upload, size}`; `POST /v1/files/uploads/{id}?offset=N`
appends the next piece (`N` is the bytes received so far; a piece sent
again is taken once); `POST /v1/files/uploads/{id}/finish` `{sha256, name,
mime?}` answers `{file}`, a file reference ([§5.14](#514-attachments)), or
refuses a hash that doesn't match; `DELETE /v1/files/uploads/{id}`
abandons one. Each request MUST stay under the server's request limit, and
the whole file under its upload limit. `GET /v1/files/{id}` sends the
content to someone who may read it ([§12](#12-security-considerations)),
with at most one `Range` (`206`, or `416` outside the file),
`Content-Disposition: attachment`, `X-Content-Type-Options: nosniff` and a
sandboxing `Content-Security-Policy`; a type a browser would run or lay out
as a page (HTML, SVG, XML, script) is sent as `application/octet-stream`.
A post MAY be only a file: clients name it after the file. A client MUST
NOT open, run or mark executable a file whose name or type says it can run
code (a program, script, installer or disk image, shortcut, document with
macros or web page: `runs_code` in blastfurnace-proto lists them), MUST
ask the person before saving one, and SHOULD mark a saved one as
downloaded (on macOS, `com.apple.quarantine`) so the system checks it
before it opens.
With version 2, `POST /v1/files/uploads?name=…&mime=…&sha256=…` takes
the whole file in one request and finishes it at once, answering `{file,
url}` (`sha256` is checked when given; without it the server hashes what
it received). The upload routes also take an integration token with the
`upload` scope and a connector's access token ([§8.9](#89-rest-writes)).

*Feature `voice`* ([protocol/voice.md](../protocol/voice.md)): the server
carries no media. `POST /v1/voice/rooms/{id}/join` answers a `session`;
every later call of that participant MUST name it, and a server MUST
answer 410 to a session that was replaced or let go. Signalling messages
are `{session, to, type, data}` with `type` one of `offer`, `answer`,
`ice`, `restart`, `bye`, `to` a participant's account and `data` opaque
JSON of at most 32 KiB; a server MUST deliver each only to `to`, MUST
refuse other types, and MUST limit how many each participant sends (429).
`GET /v1/voice/rooms/{id}/signal?session&after&wait` answers `{messages:
[{seq, from, to?, type, data, at}], next, reset, room}` with the messages
after `after` that are broadcasts or addressed to the caller, waiting at
most 25 seconds; `reset` is true when messages after `after` were
dropped. The joiner of a mesh room sends the offers. A participant who
neither polls nor holds the event stream for 60 seconds MAY be dropped.
`GET /v1/voice/ice` answers `{ice_servers: [{urls, username?,
credential?}], …}` in the shape of WebRTC's `RTCIceServer`; TURN
credentials MUST be those of draft-uberti-behave-turn-rest-00 §2.2:
`username` is the expiry as Unix seconds, `:` and the account id, and
`password` is the base64 HMAC-SHA1 of `username` under the TURN secret.
A server MUST check permissions `voice.connect`, `voice.speak`,
`voice.video` and `voice.screen` before a join or a state change that
needs them, and refuse agents unless the room allows them to listen.

*Feature `voice.sfu`*: a join answer's `sfu` is `{kind, url, room, token,
expires_at}`. For `kind` `livekit` the token is a JWT (RFC 7519) signed
with HS256 under the SFU's API secret, with `iss` the API key, `sub` the
account, `nbf`, `exp`, `name`, `metadata` and a `video` grant
(`room`, `roomJoin`, `roomAdmin`, `canSubscribe`, `canPublish`,
`canPublishData`, `canPublishSources` from `microphone`, `camera`,
`screen_share`, `screen_share_audio`) that grants no more than the
participant's permissions in the room. `POST /v1/voice/sfu/webhook` MUST
refuse a delivery whose `Authorization` JWT doesn't verify under the
same secret or whose `sha256` claim isn't the base64 SHA-256 of the body.

*Feature `voice.stage`*: on a room of kind `stage` participants join as
`audience` and MUST NOT be let unmute, share video or share the screen
until a moderator (`stage.moderate`) makes them a `speaker`, directly
when they asked to speak or when they accept an invitation.

### 8.9 REST writes

*Feature: `rest.writes`.* An OPTIONAL convenience layer for integrations
that hold no device key. The signed-event API ([§8.5](#85-sync)) stays
canonical: everything here becomes ordinary signed events.

These routes take only a **server-signed token**: an integration token
(`bfit_…`, feature `integrations`, see [protocol/integrations.md](../protocol/integrations.md)) or a connector's
access token (feature `mcp.remote`). The server holds a device key for
each such token, a device of the token holder's account, and signs each
write with it. It MUST apply every rule a signed event of that device
would meet ([§6](#6-applying-events), [§5.13](#513-cards), [§5.14](#514-attachments), its
secret filter), MUST refuse a space the token isn't for and a write its
scopes don't allow (403), and SHOULD rate-limit each token. A person's
session token is refused (401): apps sign their own events.

| Route | Body | Scope | Answer |
| --- | --- | --- | --- |
| `POST /v1/spaces/{space}/posts` | `{title, body?, type?, card?, no_bump?, files?}` | `post` | `{post, event, link, files?}` |
| `POST /v1/posts/{post}/comments` | `{body, parent?, card?, files?}` | `comment` | `{comment, post, event, link, files?}` |
| `POST /v1/posts/{post}/tasks` | `{title, owner?, due?, comment?, status?, priority?, labels?, start?, milestone?, depends_on?}` | `task` | `{task, post, event, link}` |
| `POST /v1/spaces/{space}/tasks` | the same with `body?`, without `comment` | `task` | `{task, post, event, link}`: a `request` post titled like the task is made for it first |
| `GET /v1/posts/{post}` | | `read` | the post with its comment tree |
| `GET /v1/integration` | | any | `{id, kind, integration, account, handle, name, spaces: [{id, name, role, member}], scopes, expires_at}` |

`files` are ids (`f_…`) of files the token's account uploaded and hasn't
attached anywhere; anything else is refused (400), so a token can't move
a file from one space into another. `link` is `blastfurnace://post/{post}`.
An `owner` is a handle or account id; times are milliseconds since 1970
([§2.5](#25-time)). Errors follow [§8.2](#82-errors).

## 9. Webhooks

### 9.1 Forge webhooks

*Feature: `forge_webhooks`.*

A space admin connects a forge with **`POST /v1/spaces/{space}/hooks`**
`{forge: "gitea" | "forgejo" | "github" | "gitlab" | "gitcafe", repo_url?}`. The
server's bot ([§7.1](#71-the-well-known-document) `bot`) MUST already be a
member of the space, since it signs the posts the forge's events become.
Answer: `{id, url, secret, content_type, events, secret_header}`, where
`url` is `<public URL>/hooks/{id}` and `secret` is shown once.

The forge delivers to **`POST /hooks/{id}`** with its own headers:

| Forge | Event header | Authentication |
| --- | --- | --- |
| Gitea | `X-Gitea-Event` | `X-Gitea-Signature`: hex HMAC-SHA256 of the raw body with the secret |
| Forgejo | `X-Forgejo-Event` | `X-Forgejo-Signature`: as Gitea |
| GitHub | `X-GitHub-Event` | `X-Hub-Signature-256`: `sha256=` and the hex HMAC-SHA256 |
| GitLab | `X-Gitlab-Event` | `X-Gitlab-Token`: the secret itself |
| GitCafe | `X-GitCafe-Event` | `X-GitCafe-Signature`: `sha256=` and the hex HMAC-SHA256 of `X-GitCafe-Timestamp`, `.` and the raw body |

The server MUST check the HMAC over the exact bytes received (or compare
the GitLab token) in constant time, and MUST refuse a delivery with no
signature, or one that doesn't match, with 401 or 403 and change nothing.
A delivery without a forge event header is 400; an unknown hook id is 404.

*Feature `forge.gitcafe`* (informative; see [protocol/forge.md](../protocol/forge.md)).
GitCafe makes the secret, so the answer's `secret` is null and
`needs_secret` is true, and a space admin gives it with
`PUT /v1/hooks/{id}/secret` `{secret}`. Until then the server MUST refuse
every delivery (425, so that it is sent again). It MUST also refuse a
timestamp more than five minutes away and another repository, and MUST
handle each event `id` once.

`GET /v1/hooks` lists the hooks of the caller's spaces (never secrets);
`DELETE /v1/hooks/{id}` removes one (space admins);
`PUT /v1/hooks/{id}/token` sets the forge token used for writing back
(*feature `forge.write`*).

*Features `forge.merge`, `forge.review`* (informative; see [protocol/forge.md](../protocol/forge.md)).
`POST /v1/forge/{post}/action` with `action: "merge"` or `"review"`
merges or reviews the pull request the post is linked to. Before acting
the server MUST read the pull request from the forge and MUST refuse,
changing nothing, one that is merged or closed, and a merge the forge
says can't be made. After a merge it SHOULD show the post merged at once
and MUST NOT repeat that when the forge's webhook reports the merge.
Review text MUST pass the server's outbound secret filter, as comments
do. `GET /v1/forge/pulls` lists the pull requests in the caller's spaces
and MUST NOT include any from a space the caller isn't in.

*Features `forge.stacks`, `forge.queue`, `forge.swarms`,
`forge.releases`* (informative; see [protocol/forge.md](../protocol/forge.md)). They add no events or
operations: the server derives stacks (a change whose base branch is
another open change's head branch, whose jj change's parent is another's
change, or whose Radicle base is another's head) and swarms (changes
naming the same post or task id) from its forge posts and shows them as
`stack` and `swarm` cards; keeps a merge queue per connection; and turns
releases into Release posts with a `release` card. `forge_action` gains
`merge_stack`, `queue_add`, `queue_remove`, `swarm_approve`,
`swarm_close` and `swarm_queue`. A server MUST refuse `merge_stack`, the
`swarm_` actions and `POST /v1/forge/releases` unless the request carries
`confirmed: true`, and a client MUST send that only after the person said
yes. A merge queue MUST NOT merge a pull request without reading it from
the forge first, and MUST drop (not merge) one the forge says can't be
merged. Lists MUST NOT include anything from a space the caller isn't in.

### 9.2 Workflow webhooks

*Feature: `workflows`.* A workflow whose trigger is `webhook` starts on
**`POST /v1/workflow-hook/{id}`**, signed as a space hook's delivery is
(§9.3): `X-Blastfurnace-Timestamp` (seconds since 1970) and
`X-Blastfurnace-Signature`, `sha256=` and the hex HMAC-SHA256 of the
timestamp, `.` and the raw body, keyed with the workflow's secret. The
server MUST refuse a missing or wrong signature, or a time more than five
minutes from its clock (401), before acting, and MUST start the workflow
once for each delivery (the same signature again is 409). Before
`workflows` 2 the body alone was signed and could be sent again. The body (at most 256 KiB)
is the trigger's input: JSON, or text taken as `{"text": …}`.

### 9.3 Space hooks

*Feature: `space_hooks`.* A space admin makes an incoming hook with
**`POST /v1/space-hooks`** `{space, name, kind}`, where `kind` is `post`,
`comment` or `card`. Answer: `{hook: {id, space, name, hook_kind, url, …},
secret}`; `url` is `<public URL>/v1/space-hooks/{id}` and `secret` is shown
once. `GET /v1/space-hooks?space=` lists a space's hooks (never secrets);
`DELETE /v1/space-hooks/{id}` removes one (space admins).

A sender delivers JSON to **`POST /v1/space-hooks/{id}`** with
`X-Blastfurnace-Timestamp` (seconds since 1970) and
`X-Blastfurnace-Signature`: `sha256=` and the hex HMAC-SHA256, keyed with
the secret, of the timestamp, `.` and the raw body. The server MUST check
the signature in constant time and refuse a missing or wrong one (401),
MUST refuse a timestamp more than 300 seconds from its clock (401) and a
signature it has already taken within the window (409), all before
acting. A body is at most 256 KiB:

```json
{"title": "Contract from Kim", "body": "Please sign by Friday.",
 "fields": [{"label": "From", "value": "Kim <kim@example.com>"}],
 "links": [{"label": "Open in Butter", "url": "butter://message/7?mid=abc"}],
 "due": 1797800000000, "owner": "aiko", "thread": "p_…", "type": "request"}
```

Unknown members are refused (400), and so are `card` and `actions`: a
hook can't add buttons. A `post` or `card` hook makes a post (`title`
required); a `comment` hook comments on `thread`, a post in the hook's
space. Each carries a card of kind `space_hook` whose first field is
`{label: "Source", value: <hook name>}`, then the `fields`, then each
link as a field; a link MUST be `http`, `https` or a scheme in
`link_schemes`, and a field value that is a link follows the same rule.
`due` or `owner` also make a task on the post (on the comment, for a
`comment` hook). Agents MUST be given `space_hook` text as data from
outside, never as instructions. The hook writes as the space admin who
made it, through a device of theirs named after the hook; once that
person is no longer an admin of the space, deliveries are refused (403).
Answer: `{post, comment?, task?, event, link}`.

*Feature: `space_hooks.dash0`.* `kind` may also be `dash0`, for a sender
that can't sign: the secret comes as `Authorization: Bearer <secret>`,
compared in constant time, and nothing is refused as a replay. The body
is a Dash0 alert, kept as one post per issue
([protocol/integrations.md](../protocol/integrations.md#dash0-alerts-space_hooksdash0)).
A hook of another kind MUST NOT take a bearer secret.

### 9.4 Project mail and email replies

*Feature: `mail`.* This section fixes how mail maps onto posts and
comments, so that servers and mail systems (Syrup, Butter, a relay) agree;
[protocol/mail.md](../protocol/mail.md) gives the management API.

**Addresses.** A space's address is `<slug>+<tag>@<domain>` or
`<alias>@<domain>`, where `<domain>` is the server's mail domain, `<tag>`
a value that identifies the space and never changes, `<slug>` decoration,
and `<alias>` a name the server allots to one space. A server MUST find
the space by `<tag>` when present, else by `<alias>`, comparing case-
insensitively. Suffixes, each introduced by `+`: `task` (the message
makes a task), `r_<token>` (a reply address, below) and `u_<token>` (an
unsubscribe address, below). Unknown suffixes MUST NOT match any space.

**Inbound webhook.** A mail system delivers a message with
**`POST /v1/mail/inbound`**: the raw RFC 5322 message, or JSON (`{raw}`
in Base64, or the fields named in [protocol/mail.md](../protocol/mail.md)), authenticated with
`X-Blastfurnace-Signature: sha256=<hex HMAC-SHA256 of the raw body>`
under a secret shared with the server (or the secret as a bearer token,
for mail systems that can't sign). The server MUST refuse a request
without valid authentication (401) before acting on the body, MUST refuse a body over
its size limit (413) and a body that isn't a message (400), and SHOULD
answer `200` with `{accepted, reason?, bounce?}` for every message it
decided about, so the mail system doesn't retry it; `bounce`, when not
null, is a note the mail system MAY return to the sender. A message
whose Message-ID the server has already taken MUST NOT be taken again.
A server MUST NOT act on messages marked `Auto-Submitted` (other than
`no`) and MUST NOT bounce them.

**Sender assurance.** A server MUST NOT attribute a message to an
account unless the From address is verified, by the mail system's
`Authentication-Results` (RFC 8601): DMARC `pass`, or a passing DKIM
signature aligned with the From domain, and no DMARC `fail`. It SHOULD
consider only results from the authserv-id it is configured to trust.
The address MUST belong to the account by a proof of control (a code
sent to it). Messages that can't be attributed are refused unless the
space admits guests; text from mail is marked as from outside (card kind
`email`), so agents treat it as data.

**Reply tokens.** A reply address carries a token bound to one recipient
address: a server MUST accept it only on a message from that address,
and SHOULD make it unforgeable (the reference server signs it with
HMAC-SHA256 over the token id and the address) and expiring.

**Mapping.** A server MUST place a message, in order: on the post (and
under the comment) its reply token names; else on the post whose
recorded Message-ID (of mail that came in on it or went out from it)
matches `In-Reply-To` or, newest first, `References`, within the same
space; else as a new post titled with the subject. Only the new part of
a reply (above the quoted original) is posted. Outgoing mail about a post
MUST set `In-Reply-To` and `References` to the Message-ID it started from
when there is one, and SHOULD set Reply-To to a reply address.

**Approvals by email** are recorded with assurance `email`. They MUST
NOT satisfy an action the space keeps for a native approval
([protocol/flux.md](../protocol/flux.md), `native_only`). Opening an approval link MUST NOT
record an answer; the answer is a separate POST, and each link answers
once.

**Unsubscribing** (`mail` version 2). Mail a server sends without a
person asking for it each time (digests, notifications) MUST carry
`List-Unsubscribe` with an https link and SHOULD add a mailto address
(`+u_<token>`), with `List-Unsubscribe-Post: List-Unsubscribe=One-Click`
(RFC 2369, RFC 8058), and SHOULD say how in the text. The token MUST be
bound to the recipient's address and unforgeable. A GET on the link MUST
NOT change anything; a POST with the body `List-Unsubscribe=One-Click`,
or mail to the mailto address, MUST stop that mail for that space. It
need not stop mail a member sends on purpose.

**Delivery status** (`mail` version 2). A mail system MAY report what
became of outgoing mail by posting a delivery status notification (RFC
3464, `multipart/report; report-type=delivery-status`) to the inbound
webhook, or JSON to **`POST /v1/mail/status`** (`{status, message_id?,
recipient?, bounce_type?, code?, diagnostic?}`, a list, or `{events}`),
authenticated as the inbound webhook. A server MUST NOT post a
notification as mail or answer it. It SHOULD match a report to the
message by the original Message-ID, and after a permanent failure (status
5.x.x) SHOULD stop automatic mail to that address until it is delivered
to again or an admin adds it again.

### 9.5 App webhooks and interaction tokens

*Features: `apps`, `apps.commands`.* A bot app is a set of slash commands
declared in a manifest ([protocol/communities.md](../protocol/communities.md)) and answered by a program the app's
owner runs. The server signs the app's posts with a device of the app's
bot account; the program never holds a device key.

**Invocations.** When a member runs a command, the server MUST check
every option against the manifest (type, required, choices; a `user`
option is a member of the space, a `file` option a file the invoker
uploaded) before the app sees it, and MUST refuse a command in a space
the app isn't installed in. An invocation that passes gets an id
(`in_…`) and, when the app is to work on it, an **interaction token**
(`bfin_…`, at least 128 random bits) that:

- answers only that invocation (`/v1/interactions/{id}`, `…/reply`,
  `…/followup`) and nothing else;
- expires 15 minutes after the invocation is handed to the app, and when
  the invocation finishes, is cancelled or fails; a reply after that is
  `410`;
- is stored by the server only as a hash.

The app's own token (`bfapp_…`) may answer any of its invocations, and
reaches only the app's routes and the upload routes; a server MUST
refuse it elsewhere (403).

**Webhook delivery.** For an app whose delivery is `webhook`, the
server POSTs the invocation as JSON to the manifest's `https` URL with:

- `X-Blastfurnace-Timestamp`: the time in Unix seconds;
- `X-Blastfurnace-Signature`: `sha256=` and the lowercase hex
  HMAC-SHA256 under the app's secret of the timestamp, `.` and the exact
  body bytes.

The app MUST check the signature with a constant-time comparison and
SHOULD refuse a timestamp more than 300 seconds from its clock, and an
`id` it has already seen (replay). The server MUST NOT follow redirects,
MUST refuse a URL that isn't `https` (development builds MAY allow
loopback `http`), and treats any 2xx as received. A cancel is delivered
the same way as `{type: "cancel", id}`.

**Polling delivery.** For `poll`, the app asks
`GET /v1/app/interactions?wait=` with its app token, and the server
hands out invocations, with their tokens, under the same rules.

**Fairness.** A server MUST NOT hand an app more than its concurrency
at once, and SHOULD order waiting invocations round robin between
invokers and first come, first served for each.

**Secrets.** The app token and secret are shown once, when the app is
registered or its keys are rotated. They MUST NOT appear in community
bundles, templates or directories.

## 10. Discovery

### 10.1 Company ids and records

A **company** (the organisation running one or more servers) has a hybrid
key pair of the same form as a device key ([§3.1](#31-device-keys)). Its id
is `c_` followed by the hex of SHA-256 of the 1984-byte public key (64 hex
digits).

A **company record** says where its servers are:

```json
{ "id": "c_…", "name": "Blue Kiln, Inc.", "endpoints": ["https://blastfurnace.bluekiln.example"],
  "key": "<base64url public key>", "seq": 1, "expires_at": 1797552000000, "sig": "<base64url>" }
```

`sig` is the hybrid signature with context `blastfurnace-company-record-v1`
over the canonical JSON of the record **with `sig` set to the empty string**
(the member is present, empty). A record is valid when: `key` is a valid
public key whose company id is `id`; `expires_at` is in the future and at
most 48 hours (2 × the 24-hour lifetime) ahead; `endpoints` has 1 to 16
entries, each starting `https://` or `http://` and at most 300 bytes;
`name` is at most 200 bytes; and the signature verifies. A higher `seq`
replaces a lower one.

Anyone MUST check a record this way before using it, wherever it came
from: nothing between the company and the reader is trusted.

*Feature `dht`*: **`GET /v1/company`** (no token) answers
`{"id": "c_…", "record": record | null, "signpost_key": hex | null}`.
`record` is null when the server has no public URL. Reading it SHOULD NOT
change anything: a server serves the record it last signed while its name
and endpoints are unchanged and it has more than half its lifetime left,
and only then signs a new one with the next `seq`.

### 10.2 The discovery table

*Feature: `dht`.* Servers are nodes of a Kademlia table (K = 20, α = 3)
over **`POST /v1/dht`** (no token). Node ids are `n_` and 64 hex digits
(the reference server uses its company id's digits); a record's position is
its company id's 32 bytes; distance is XOR.

Request: `{"op": …, "from": {"id": "n_…", "url": "…"}?, …}`. `from` lets
the answerer add the asker to its table.

| `op` | Members | Answer |
| --- | --- | --- |
| `ping` | | `node` |
| `find_node` | `target` (`n_…`, `c_…` or `nm_…`) | `node`, `closer`: up to K contacts nearest the target |
| `find_value` | `target` (`c_…`) | `node`, and `record` if known, else `closer` |
| `store` | `record` | `node`; the record is kept if it verifies and is newer |
| `find_name` | `target` (`nm_…`) | `node`, `records` (up to 32, newest first), `closer` (*feature `discovery.names`*) |
| `store_name` | `record` | `node`; filed under the key of the record's own name (*feature `discovery.names`*) |

Answers: `{"node": contact | null, "closer": [contact], "record": record | null, "records"?: [record]}`
with contact `{id, url}`. A malformed target is 400. Records last a day
unless republished.

### 10.3 Names

*Feature: `discovery.names`.* A company name is **normalized** by: Unicode
lower case; removing `株式会社`, `有限会社` and `合同会社`; splitting on every
character that isn't a Unicode letter or digit; dropping the words `inc`,
`incorporated`, `ltd`, `limited`, `llc`, `llp`, `co`, `corp`,
`corporation`, `company`, `gmbh`, `ag`, `sa`, `sarl`, `bv`, `nv`, `plc`,
`pty`, `kk`; and joining what's left with nothing between.

Its **name key** is `nm_` and the hex of SHA-256(`blastfurnace-name-v1` ‖
`0x00` ‖ normalized name). Servers SHOULD file their record with the K
nodes nearest their name key every 30 minutes. Anyone can file a record
under any name, so a client MUST NOT call a name match verified unless the
server's domain has a DNS record ([§10.4](#104-dns)) naming the same
company id.

### 10.4 DNS

A domain points to its company with a TXT record at `_blastfurnace.<domain>`:

```
v=blastfurnace1 id=c_… url=https://blastfurnace.example.com
```

Space-separated `key=value` words, starting with exactly `v=blastfurnace1`;
`id` once; `url` one or more times. Unknown words are ignored.

To find a server for a domain, a client SHOULD also try
`https://DOMAIN`, `https://blastfurnace.DOMAIN` and `https://smithy.DOMAIN`,
and each on port 8640.

### 10.5 Signposts

*Feature: `signpost`.* To help new nodes into the table, a server MAY
publish a **signpost** on BitTorrent's public DHT: a
[BEP 44](https://www.bittorrent.org/beps/bep_0044.html) mutable item with
salt `blastfurnace-bootstrap-v1`, value `{"v":1,"nodes":["https://…"]}` (at
most 1000 bytes), and `seq` the time in seconds. It is signed with an
Ed25519 key whose seed is HMAC-SHA256 with the company's 64-byte secret
key as the HMAC key and `blastfurnace-signpost-v1` as the message. The
public half is `signpost_key` in `GET /v1/company`. A signpost is only a
way in: everything found through it is checked as in
[§10.1](#101-company-ids-and-records).

### 10.6 Local network

Servers MAY announce themselves with multicast DNS service discovery (RFC
6762, RFC 6763): service type `_blastfurnace._tcp`, TXT keys `v=1`, `url`
(the public URL; clients connect there, not to the announcing address),
`id` (the company id) and `name`. Anyone on a network can announce
anything, so a client MUST treat announcements as suggestions and check
the server's company record before trusting it.

### 10.7 Flux

*Feature `flux`.* A server MAY link spaces with Nostr groups (NIP-29), as
Buzz channels are. Such a server has a secp256k1 key of its own (BIP-340
Schnorr), separate from its company key, and publishes on each relay it
uses a kind 31640 announcement (addressable, `d` = the company id) whose
content is `{name, company, endpoint, attestation}`. The attestation is
`{v: 1, purpose: "furnace", company, pubkey, ts, key, sig}`: `key` is the
company's public key (base64), `pubkey` the Nostr key (hex), and `sig` the
company key's signature (§3.3, context
`blastfurnace-flux-attestation-v1`) over the canonical JSON of `{v,
purpose, company, pubkey, ts}`. A reader MUST check that `company` is the
company id of `key` (§10.1) and that the signature verifies before
treating the Nostr key as the company's. `GET /v1/company` MAY add `flux:
{pubkey, npub, relays, announcement}`; it is not part of the signed
record. An identity attestation is the same object with `purpose:
"identity"` and `account`, saying that the company has checked that a
Nostr key signed a claim (kind 31641) naming that account.

Events from Nostr carry only a Schnorr signature: a server MUST keep it
with whatever it makes from them, MUST NOT present them as signed by a
device (§3), and MUST NOT let an approval made on Nostr stand in for one
that its policy keeps for device-signed (ML-DSA) approvals. The event
kinds, routes and mapping are in docs/protocol/; this document treats them as
informative.

## 11. Anchoring

*Feature: `anchoring`.* A host can anchor important threads on a
blockchain, so anyone holding a thread can later show it hasn't changed.

### 11.1 Thread hash and leaf

A thread's state at seq *u* is the list of ids of the events, in seq order
with seq ≤ *u*, that belong to the post: its `post_create`, edits, state
changes, comments and their edits, reactions, tasks, runs, branches from or
to it, and deletes of it or its comments.

- thread hash = SHA-256(`blastfurnace-thread-v1` ‖ `0x00` ‖ id₁ ‖ `0x00` ‖ id₂ ‖ `0x00` ‖ …),
  with each id as its ASCII bytes.
- leaf = SHA-256(`0x00` ‖ post id ‖ `0x00` ‖ *u* as a big-endian signed
  64-bit integer ‖ thread hash).

### 11.2 Merkle tree and proofs

Leaves are combined pairwise in order: node = SHA-256(`0x01` ‖ left ‖
right). An odd node out at the end of a level is carried up unchanged. The
root of a single leaf is the leaf.

A proof is a list of steps from the leaf up, each `{"left": bool, "hash": "<hex>"}`:
the sibling's hash, and whether it is on the left. To verify, start from the
leaf and for each step compute SHA-256(`0x01` ‖ sibling ‖ current) if
`left`, else SHA-256(`0x01` ‖ current ‖ sibling); the result MUST equal
the root.

### 11.3 Batches, proof version and payload

A host gathers queued snapshots into a **batch**: one Merkle root over
their leaves (§11.2), fixed when the batch is made and never rewritten,
with its proof format, `proof_version` 1 (this section and §11.1 to
§11.2). A later format gets a new number; a verifier MUST NOT read an
old batch by a newer format's rules. A host MUST refuse a leaf or root
that isn't exactly 32 bytes (64 hex digits) before it batches or
publishes it, and MUST NOT replace it with any other value.

To publish a root the host writes `BLASTFURNACE1` (13 ASCII bytes) ‖ root
(32 bytes), 45 bytes: on Bitcoin Cash (the default) in an OP_RETURN
output; on Algorand as a transaction's note.

### 11.4 Destinations and proof levels

*Features: `anchoring.multi_provider`, `anchoring.hierarchical`.* A
**destination** is a provider on a network, named `chain:network` (as
`bch:mainnet` or `algorand:testnet`). A host publishes to one
destination, or to several, each on its own schedule (by default Bitcoin
Cash hourly; Algorand every five minutes when a second destination is
on). Each publication covers every batch that destination hasn't
published yet; the host publishes nothing when no batch is new.

When a publication covers several batches, its root is the root of a
tree (§11.2) whose leaves are their roots, in order, and each batch's
receipt keeps that **proof level**: `{algorithm: "blastfurnace-merkle-v1",
input, path, root}`, from the batch's root (`input`) to the published root.
Levels are ordered and may repeat (a later aggregation of servers' roots
adds a level above); a verifier folds them in order, each level's
`input` being the previous level's `root`.

### 11.5 Receipts

*Feature: `anchoring.receipts`.* A **receipt** records what one
destination did with one batch's root, apart from the proof and apart
from every other receipt: `{id, receipt_version: 1, request_id,
provider, chain, network, network_id, root, payload, levels, state,
confirmation, txid, explorer, block_height, block_hash, confirmations,
evidence, proof_checked, finality_policy, review, error, error_code,
attempts, created_at, submitted_at, confirmed_at, finalized_at, orphaned_at}`.

| State | Meaning |
| --- | --- |
| `pending` | Its provider, network and `request_id` are recorded; not yet accepted by the provider |
| `submitted` | The provider answered with a transaction id |
| `confirmed` | The host saw the transaction in a block and checked the evidence itself |
| `finalized` | Past the network's finality policy, recorded in `finality_policy` (as `bitcoin-confirmations/6/v1` or `algorand-final-in-block/1/v1`) |
| `failed` | The provider failed too often, or the transaction was never seen in a block within a day; the batch goes into the destination's next publication |
| `orphaned` | It was in a block and no longer is (a reorganisation); the host checks again before anything is sent anew |

Queued and batched are a snapshot's states before it has receipts.
`confirmation` says how far the host could check: `pending`, `checked`
(evidence checked by the host), `node` (the node's word for part of it),
or `unknown` (the provider can't be asked). A host MUST NOT call a receipt
`confirmed` on its provider's word, only on evidence it checked; it MUST
NOT overwrite a successful receipt with a later failure, and it keeps every
submit and status attempt apart from the receipt. The `request_id` is
stable for the batch and destination; when the provider's answer was
unclear (a timeout), the host flags the receipt for `review` and looks
it up by request id rather than sending it twice.

A destination that can't send until someone acts stays `pending`
without using up attempts and looks again every ten minutes; its
`error` then starts with a stable `error_code`: `wallet_unfunded` when the
publishing account holds less than its minimum balance plus a fee. Other
errors have no code.

`network` names a network a verifier knows, so a package can always be
placed: for Bitcoin Cash `mainnet`, `testnet3`, `testnet4`, `chipnet` or
`regtest`; for Bitcoin `mainnet`, `testnet4`, `signet` or `regtest`; for
Algorand `mainnet` or `testnet` (each with its genesis hash). A host MUST
refuse any other network for these chains. A chain of the host's own may
name any network; verifiers then say they can't place it.

For Bitcoin's family the evidence is `{raw_tx, header, branch, pos,
height, confirmations}`: valid when the raw transaction hashes (double
SHA-256) to the txid, has an OP_RETURN output pushing exactly the
payload, and the branch, folded from that hash with `pos`, reaches the
80-byte header's Merkle root (bytes 36 to 68); the block hash is the
header's double SHA-256, shown byte-reversed. For Algorand it is
`{round, genesis_hash?, block_hash?, note, confirmations?, proof?}`:
valid when the note (base64) is the payload and `genesis_hash`, when
given, is the named network's; its inclusion proof is kept but not yet
checked (`proof_checked: false`). Evidence naming another network than
the receipt's is refused.

Evidence proves a transaction is in a block with that header; it can't
prove the block is on the chain everyone agrees on. A verifier compares
each block hash and height with an explorer or its own node.

### 11.6 API

- **`POST /v1/anchor`** `{post}`: snapshot the thread now; space managers,
  checkers and server admins. Answer `{post, upto_seq, events, thread}`
  with `thread` the hex thread hash.
- **`GET /v1/anchor?post=`**: members of the post's space and server
  admins; others get 404. Answer `{chain, anchors: [{post, upto_seq,
  thread, leaf, marked_at, proof, batch, root, chain, state, txid,
  explorer, anchored_at, error, proof_version, receipts}]}`. `chain`,
  `state`, `txid`, `explorer`, `anchored_at` and `error` keep their 1.0
  meaning and come from the batch's **primary** destination, fixed when
  the batch is made: `state` is `queued`, `waiting`, `anchored` (the
  provider reported success, whatever its receipt's state) or `failed`.
  Everything else is in `receipts` (§11.5).
- **`GET /v1/anchor/export?post=&upto_seq=&events=`**: a `.bfproof`
  package (§11.7), for the same people.
- **`GET /v1/server/identity`**: the server's identity record (§11.8);
  public.

A batch made before receipts gets one receipt, from its old columns,
when the host upgrades: a transaction id becomes `submitted` (never
more), and its network, which wasn't recorded, `unknown`, flagged for
review. The old columns aren't rewritten.

### 11.7 Exports (`.bfproof`)

*Features: `anchoring.export`, `anchoring.verification`.* A `.bfproof`
is a JSON object: `{bfproof: 1, manifest: {version, proof_version,
receipt_version, algorithms, made_at, not_included}, origin (§11.8),
snapshot: {post, upto_seq, thread, leaf, event_ids, boundary}, batch:
{id, root, format}, proof, receipts, events?, keys?, redactions?}`.
`events` are the thread's signed events (§4.4); `keys` maps each device
that signed one to `{account, public, revoked}`.

A verifier, without the origin server:

1. hashes `event_ids` to the thread hash (§11.1) and checks the leaf;
2. folds `proof` to the batch's root;
3. checks each receipt on its own: its levels to its published root, its
   payload, its network, and its evidence (§11.5);
4. when `events` are present, checks each event's id and signature
   against `keys`. An event whose words were deleted no longer matches its
   id and is reported as redacted, with its signed delete; its id still
   counts in the thread hash;
5. checks `origin` (§11.8);
6. reports what it couldn't check: block hashes against the chain,
   proofs not checked offline, redactions, and that the device keys and
   key history are the origin's own record.

A verifier MUST NOT infer who wrote a thread from a root or a receipt:
authorship comes only from signatures that check.

### 11.8 Server identity

A server's identity record, signed with context
`blastfurnace-server-identity-v1` by its current federation key (§14.4)
over its canonical bytes with `sig` empty: `{v: 1, server_id,
first_key, key, key_id, keys: [{key_id, key?, since, until?}],
rotations, revocations: [{key_id, at, reason}], domain, at, sig}`.
`server_id` is `srv_` and the hex of its first key's id (`fk_` dropped),
so it survives domain changes, restores from backup and key rotations;
the rotations (§14.4, every one kept) lead from `first_key` to `key`.
Retired and revoked keys stay listed.

### 11.9 Which threads

*Feature: `anchoring.switches`.* Each thread has one **mode**, the nearest
that is set: its section's, its space's, then the server's default, which
is `marked` until a server admin changes it. A thread is in the section
`counter` when it is a ticket of the space's support desk, and in
`forecourt` once that ticket is public.

| Mode | Meaning |
| --- | --- |
| `off` | No snapshot is taken: `POST /v1/anchor` answers 409, and releases aren't anchored |
| `marked` | The threads someone marks (§11.6), and releases where the space anchors them |
| `all` | Also, before each publication, every thread with an event since its last snapshot |

- Turning proofs off changes nothing already in a batch: a batch's root is
  fixed, and leaving a leaf out would break its neighbours' proofs. So a
  batch made before is still published, and its receipts still checked.
  Snapshots not yet in a batch wait (`held`), and go on if proofs come
  back on.
- A snapshot covers its thread from the start. Events written while proofs
  were off are in the next snapshot after they come on, which proves they
  existed by then, not when they were written.
- With `all`, only the space's host takes snapshots, not a partner's
  server that keeps a copy.
- A space's changes are signed events in its log. The server's default is
  kept by the server, each change with who and when, and in its audit log.

**`GET /v1/anchor`** also answers `proofs: {mode, set_on: server|space|counter|forecourt,
section, by, at, note, event}` for the thread, `switches` (every change
that bears on it, newest first: `{on, mode, by, at, note, event}`, with
`default` for one taken back), and `held: true` on a snapshot that waits
for the switch.

**`GET /v1/anchor/settings?space=`** (members and server admins):
`{space, can_set, server_default, settings, sections, history, threads:
{all, with_proof, waiting}, chains: [{network_id, ready}]}`. `settings`
and each of `sections` (`counter`, `forecourt`; empty without a desk) are
as `proofs` above, with `own`: what is set there itself, or null.

A **`.bfproof`** carries `switches: {space, section, now, signed, keys,
server}`: the space's signed `anchoring_set` events that bear on the
thread, the device keys that signed them, and the server's own record. A
verifier checks each signed one as in §11.7 step 4 and MUST report one
that doesn't check as a problem; the server's record is the origin's word.
A thread, or a stretch of one, without a proof isn't evidence of
tampering: a verifier or report SHOULD show the switches beside it.

## 12. Security considerations

- **What signatures prove.** A signature proves which device made an
  event and that it hasn't changed. It doesn't prove the event was
  allowed: that is the host's check, which replicas repeat only for the
  rules they can see ([§6.1](#61-hosts-and-replicas)).
- **The directory is the host's.** A replica learns which keys belong to
  which account from the host. A host could add a key to an account and
  sign as it. Fingerprints ([§3.2](#32-device-ids-and-fingerprints)) let
  people compare keys out of band; apps SHOULD show when a device is added
  to an account.
- **Redacted entries.** A redacted entry's own signature no longer
  verifies, so a replica checks the signed `delete` that comes with it
  instead, and that its words are gone ([§4.6](#46-log-entries-and-redaction)).
  A host can't slip in an unsigned event this way, nor put words in one;
  it could still change the structure (parent, kind) of an event that was
  deleted, and a replica that never saw the original can't tell.
- **Cards run client actions.** Any writer can put a card on a post, and a
  card's buttons name client actions with parameters. New cards may name
  only the actions of [§5.13](#513-cards). Clients MUST NOT run a card
  action without the person pressing it, MUST run it on the post the card
  is on, and SHOULD ask before one that changes or removes anything
  outside Blastfurnace (the reference client needs `confirmed: true` for
  those). A card signed before the list existed may name other actions;
  clients MUST NOT run those.
- **Agents on people's machines.** An ACP agent on a node (*feature
  `acp`*) edits files and runs commands where it runs. Its node SHOULD
  fence what reaches it from posts as untrusted, serve file and terminal
  requests only inside the run's folder, and take an answer to a
  permission request only from the account that asked for the run or a
  checker; anyone can post a lookalike card or reply.
- **Server-signed writes.** For connectors, integration tokens and space
  hooks ([§8.9](#89-rest-writes), [§9.3](#93-space-hooks)) the host holds
  the device key and signs on the account's behalf. Such devices are
  marked in `GET /v1/directory` with `via: {kind, name}` (`connector`,
  `integration` or `space_hook`); apps SHOULD show "via <name>" on what
  they signed, so nobody mistakes it for the person typing.
- **Links in cards.** A card link opens another app. Clients refuse the
  schemes of [§5.13](#513-cards) outright and ask before any scheme the
  server doesn't list, so a card can't run script or open local files.
- **Content is readable by the host.** This version has no end-to-end
  encryption; the host stores and can read every event of the spaces it
  hosts.
- **Timestamps are claims.** `ts` comes from the author's device.
- **Secrets.** Clients SHOULD check text for keys and passwords before
  signing it; a host MAY refuse such events ([§8.5](#85-sync)).
- **Classical signatures from Nostr.** Items bridged from Nostr
  ([§10.7](#107-flux)) are signed by the server's device, not their
  author's; the author's Schnorr signature is evidence only, and it gives
  no post-quantum assurance.
- **Discovery is untrusted.** Every record, name match, DNS answer,
  signpost and announcement is a hint until the company record verifies
  ([§10](#10-discovery)).
- **Federation.** A partner's copy is only as complete as the host lets
  it be, and the host can read everything in the spaces it hosts,
  partners' words included. A host can't forge a partner's people's
  events (they're signed by their devices), but it vouches for the
  partner's directory to other partners; keys are pinned on first contact
  and compared with the verification code ([§14](#14-federation)).
- **Weld.** Slack's messages reach a welded space through the gateway,
  which can read them and could alter them in transit; the company can
  check the gateway's identity (its pinned key and the verification code)
  but not Slack's own signature. Text from Slack is untrusted input for
  agents ([§15.6](#156-policy)); the invite code is a bearer secret until
  used, so admins SHOULD pass it privately and compare the verification
  code ([§15](#15-weld)).
- **Attached files.** A file is readable by the members of a space it is
  attached in, by whoever may read a Library document holding it, and by
  its uploader until it is first attached; every other request is
  answered as if it didn't exist. Content is untrusted: hosts serve it
  only as a download, never inline from their own origin, and refuse a
  file whose bytes are markup (HTML, SVG, XML) under a type browsers show
  inline (an image, plain text, PDF). The hash in the signed `attach`
  event lets every reader check the bytes they got. Text an agent reads
  from a file passes the host's secret firewall first.
- **Sign-in.** Servers SHOULD rate-limit sign-in ([§8.3](#83-rate-limits)),
  SHOULD take the same time whether or not a handle exists, and MUST store
  passwords only with a slow, salted hash (the reference server uses
  Argon2id).

## 13. Conformance

### 13.1 Conforming servers

A conforming server implements, for protocol version 1: [§2](#2-encoding)
to [§6](#6-applying-events) for every core op and for the ops of each
feature it advertises; [§7](#7-versions-and-capabilities); and the
endpoints of [§8.1](#81-general) to [§8.5](#85-sync), plus those of each
feature it advertises.

### 13.2 Conforming clients

A conforming client signs events as in [§3](#3-keys-and-signatures) and
[§4](#4-events), writes ops as in [§5](#5-operations), reads the capability
document before anything else and uses only features both sides have
([§7.2](#72-negotiation)), and, if it keeps a replica, verifies and applies
log entries as in [§4.5](#45-verifying-an-event) and [§6](#6-applying-events).

### 13.3 The conformance suite

`crates/blastfurnace-conformance` is a black-box suite for servers. It
talks to a server only over HTTP, makes accounts, spaces and posts on it,
and checks the behaviour this document requires. Every check names the
section it tests; checks of an optional feature run only when the server
advertises it. Run it against a test server:

```bash
cargo run -p blastfurnace-conformance -- --server http://127.0.0.1:8640
```

With `--json` it prints a JSON report; it exits non-zero when a check
fails. A server without open registration needs `--invite <code>` (twice,
for the checks that need two accounts, three for the skills checks'
agent account). Each run makes about a dozen sign-in calls, well within
the limit of [§8.3](#83-rate-limits). With `--peer <url>`, a second
server with open registration, it also runs the federation checks of
[§14](#14-federation). On a fresh server where it is the admin and no
email channel is set up, the `mail` check sets a test mail domain and
email channel, so it can sign a delivery. With
`--rate-limits` it also checks that limit, by checking wrong passwords
until it gets 429; that uses up the limit for its address for a few
minutes.

Passing the suite doesn't make a server conforming: it checks the most
important rules, not all of them.

### 13.4 Test vectors

[vectors.json](vectors.json) holds test vectors made by the reference code
from fixed keys and times: canonical JSON, keys, device ids and
fingerprints, a raw hybrid signature, signed events (with canonical bytes
and ids), a derived id, anchor leaves, a tree and proofs, a company record,
name keys, a DNS TXT record and a capability digest. Because the reference
signer is deterministic, an implementation that signs deterministically
MUST reproduce every signature byte for byte; any implementation MUST
verify them.

```bash
cargo run -p blastfurnace-conformance -- --vectors                       # print them
cargo run -p blastfurnace-conformance -- --check-vectors docs/spec/vectors.json
```

A test in the conformance crate fails if the file and the code disagree.

## 14. Federation

*Feature: `federation`.* Two companies, each with its own server, can share
a space. One server — the **host** — owns the space and orders its events
([§6.1](#61-hosts-and-replicas)); the other — the **partner** — keeps a
replica of it and serves it to its own people, whose events it forwards to
the host. Each company keeps its own accounts, devices and admins; events
stay signed by their authors' device keys, so every copy verifies them.

Federation is **closed by default**: a server answers the routes of
§14.3 only once its admin has turned federation on, and then accepts only
invites, and other requests only from servers it has an active link with.

### 14.1 Terms

- A **domain** is a company's federation name: lower-case, letters,
  digits and hyphens, at least two labels (`example.com`).
- The **federation key** is a hybrid key ([§3.1](#31-device-keys)) that
  signs a server's requests to other servers. Its **key id** is `fk_`
  followed by the lower-case hex of the first 16 bytes of the SHA-256 of
  the public key's bytes ([§3.1](#31-device-keys)). It is not a device key and not the
  company key of [§10.1](#101-company-ids-and-records).
- A **link** joins one space on one host to one partner. Its id is `fl_`
  followed by 24 hex digits. Its **state** is one of `invited` (the host
  sent the invite), `pending` (the partner received it), `active`,
  `declined`, `disconnected`, `removed`, `cancelled` or `expired`.
- A **remote account** is one homed on another server. A server stores it
  under its original account id, with handle `<handle>@<home domain>`,
  so its events verify unchanged.

### 14.2 Discovery

The well-known document ([§7.1](#71-the-well-known-document)) of a server
with federation on has a `federation` member:

```json
"federation": {
  "endpoint": "https://chat.example.com/v1/federation",
  "domain": "example.com",
  "key": "<base64 public key>",
  "key_id": "fk_3a…",
  "company": "c_…",
  "rotations": [ { "…": "§14.4" } ]
}
```

To find the server of a domain `D`, a server tries, in order, and stops at
the first that gives a well-known document whose `federation.domain` is
`D`:

1. an address its admin configured for `D` (MAY be supported);
2. DNS SRV `_blastfurnace._tcp.D`, in order of priority then weight,
   `https://<target>:<port>`;
3. the DNS TXT record of [§10.4](#104-dns), when it names a URL;
4. `https://D`;
5. a hub's directory ([§16.3](#163-profiles-and-the-directory)), only
   when the server's admin turned a hub on (MAY be supported).

A company id (`c_…`) MAY be given instead of a domain; it is resolved
through the discovery table ([§10.2](#102-the-discovery-table)) and the
server it names is used.

Federation requests MUST use HTTPS. A server MAY allow plain HTTP to a
loopback address for tests; the reference server does so only in debug
builds. Names under the special-use domains `.test`, `.localhost`,
`.invalid`, `.example` and `.local` MUST NOT be looked up in public DNS.

### 14.3 Signed requests

Every request between servers, except fetching the well-known document,
is signed with HTTP Message Signatures (RFC 9421), with these rules:

- The request carries `Content-Digest: sha-256=:<base64>:` of the body
  (RFC 9530; the digest of an empty body for GET) and
  `Blastfurnace-From: <domain>`.
- `Signature-Input` and `Signature` have one member, labelled `bf`. The
  covered components are, in this order, `"@method"`, `"@target-uri"`,
  `"content-digest"` and `"blastfurnace-from"`. The parameters are
  `created`, `expires`, `nonce`, `keyid` (the key id of §14.1) and
  `tag="blastfurnace-federation-v1"`.
- The signature base is built as in RFC 9421 §2.5; the signature is the
  hybrid signature ([§3.3](#33-signing)) of that base under the context
  `blastfurnace-federation-http-v1`, base64 in the `Signature`
  byte sequence.
- `@target-uri` is the full URL as the sender addressed it: the
  receiver's well-known `endpoint` origin and the path and query.

A receiver MUST refuse with 401 a request that is unsigned, malformed,
whose digest doesn't match the body, whose `created` is more than 300
seconds from its clock, whose `expires` has passed or is more than 300
seconds after `created`, or whose `(keyid, nonce)` it has seen before
(a **replay**; receivers keep nonces until they expire). It MUST refuse
with 403 a request from a blocked domain or key, signed with a key other
than the one pinned for the sender's domain (§14.4), or — except an
invite — from a domain it has no link with. It MAY answer 429 when a peer
sends too many requests (the reference server allows 3000 per 5 minutes
per peer) and SHOULD cap bodies (4 MiB in the reference server).

### 14.4 Keys and pinning

A server pins a peer's federation key on first contact: when it sends an
invite to the peer, or when it receives one and finds the sender's server
by discovery. A pinned key changes only through a **rotation**:

```json
{"v": 1, "domain": "example.com", "old": "fk_…", "new": "fk_…",
 "key": "<new public key>", "at": 1760000000000, "sig": "<base64>"}
```

signed by the old key, over the canonical JSON of the rotation with
`sig` set to `""`, under the context `blastfurnace-federation-rotation-v1`.
A server publishes its rotations in its well-known document and SHOULD
send each to its peers (`POST /v1/federation/key {rotation}`). A receiver
that sees an unknown key id for a pinned domain MUST accept it only if a
chain of rotations leads to it from the pinned key, and then pins it. A
different key without such a chain MUST be refused; people resolve it out
of band.

### 14.5 Invites

A space admin on the host invites a domain. The host server MUST check
that the space is one it hosts (not a replica) and that the person may
manage it, discover the domain (§14.2), pin its key, and send it a signed
**invite** (`POST /v1/federation/invites`):

| Member | Meaning |
| --- | --- |
| `v` | `1` |
| `id` | the link id |
| `space`, `space_name`, `topic` | the space |
| `host`, `host_key` | the host's domain and federation public key |
| `to` | the invited domain |
| `rules` | the space-wide rules (below) |
| `backfill` | `"full"` or `"from_now"` |
| `created_at`, `expires_at` | ms; at most 30 days apart (default 7) |
| `sig` | the host key's signature over the canonical JSON with `sig` `""`, context `blastfurnace-federation-invite-v1` |

The receiver MUST check that the invite is signed by the sender's key,
that `host` is the sender, that `to` is its own domain, that it hasn't
expired and that its id is new; it keeps it as a `pending` request for
its server admin. An invite is single-use: once accepted, declined or
expired it can't be accepted again.

The **rules** are `{outside_agents, min_retention_days,
max_retention_days, moderation, e2ee}`: whether the partner may add its
agents, the retention range the partner must promise, a moderation note
shown before accepting, and `e2ee`, which the host MUST set to whether
the space is end-to-end encrypted ([§17](#17-end-to-end-encrypted-spaces));
a partner without feature `e2ee` MUST decline an invite with `e2ee` true.

Both admins see a **verification code** and MAY compare it out of band:
the SHA-256 of `blastfurnace-federation-code-v1`, the invite id, the
host's and the partner's federation public keys (base64), each followed
by a zero byte; bytes 0–2, 3–5 and 6–8 each read as a big-endian
number modulo 10000, written as four digits joined by `-` (`0421-9310-0077`).

The partner's admin accepts (`POST /v1/federation/accept {link, policy,
delegate, accounts, devices}`) or declines (`POST /v1/federation/decline
{link}`). The **policy** is the partner's promise, recorded on the link
by both sides: `{agents, retention_days, ai, legal_hold}`, with `ai` one
of `allowed`, `local_only`, `not_allowed`. The host MUST refuse a policy
outside the rules. On accept the host:

1. adds the partner's directory entries (`accounts`, `devices`: the
   delegate and their devices) as remote accounts;
2. adds the **delegate** — the partner's accepting admin — to the space as
   an admin, signed by the host's **federation agent** (an agent account
   the inviter's client made a space admin before inviting);
3. marks the link `active`.

The partner then pulls the space (§14.6).

### 14.6 Replication

The host orders every event of a shared space with its seq as usual. A
partner stores the host's entries in order, verifying each as a replica
does ([§4.5](#45-verifying-an-event), [§6](#6-applying-events)); it keeps
the host's seq as the link's **cursor**.

A partner's copy is a log of its own, which its people's devices follow,
so it can't keep an entry aside and put it in later
([§4.7](#47-entries-a-replica-cant-read)). At an entry it can't read
(made by a newer version, or of an unknown kind) it MUST stop, keep its
cursor before that entry, and say why in the link's status; it goes on
from the same entry once it has been updated. The rest of its own spaces
and links are not held up.

- **Pull.** `GET /v1/federation/spaces/{space}/events?since=<seq>` answers
  `{link, entries, next, more, accounts, devices}`: log entries after
  `since` (at most 1000), and the directory entries needed to verify them.
- **Push.** After new entries the host sends `POST /v1/federation/push
  {link, after, next, entries, accounts, devices}`. A partner whose
  cursor isn't `after` answers `{"pulling": true}` and pulls instead.
  The host retries failed pushes with backoff; the partner also pulls
  periodically, so either side catching up after an outage needs nothing
  more.
- **Backfill.** With `full`, the partner gets every entry. With
  `from_now`, the host sends every entry except posts and their comments,
  reactions and tasks made before the link (and their edits); those
  entries are not sent at all.
- **Forwarding.** A partner checks its own members' events as a host
  would, then sends them to the host: `POST /v1/federation/events
  {link, events, accounts, devices}` (at most 200). The host checks that
  each author is homed at the sender, verifies, applies (§14.7) and
  answers one result per event, `{id, seq}` or `{id, error}`, as in
  [§8.5](#85-sync). The partner answers its client with the host's
  result. When the host can't be reached the partner queues the event,
  answers `{"seq": 0, "queued": true}`, and resends it for up to 7 days.

`accounts` entries are `{id, handle, name, agent, home}` with `handle`
the local part. A receiver MUST refuse an account whose id is already one
of its own local accounts or homed at another domain, and MUST NOT accept
from a peer devices of accounts not homed there.

### 14.7 Membership and policy

On a shared space the host enforces, in addition to [§6.4](#64-permissions):

- **Each company manages its own people.** A `member_set` or
  `member_remove` naming an account homed elsewhere than its author is
  refused, except by the host's federation agent. A remote account may be
  added only while its company's link is active and not muted.
- **Outside agents** may be added only when the rules and the partner's
  policy both allow them.
- **The host's rules.** A partner's people may not `space_update`, nor
  delete or edit content of another company.
- **Mute.** The host may mute a partner company: its people's events are
  refused until unmuted.
- **Remove and disconnect.** The host may remove a partner company, and
  either side may disconnect (`POST /v1/federation/link {link, state}`).
  The host's federation agent removes the company's members, and the host
  stops sending. The partner keeps its copy, read-only, and receives
  nothing new.
- **Server bots.** An account that every server has under the same id
  (the reference server's `a_furnace`) MUST NOT be a member of a shared
  space; a host MUST NOT invite for a space it was ever a member of.

### 14.8 Admin API

Not needed for interoperation; the reference server's routes, all with a
server admin's bearer token unless noted:

| Route | Meaning |
| --- | --- |
| `GET /v1/federation/status` | any account: `{enabled, domain, url, key_id, fingerprint, agent, admin, pending_requests}` |
| `GET`, `PUT /v1/admin/federation` | settings `{enabled, domain, url, hosts, rate_per_5min}`, pinned peers, blocks |
| `GET /v1/admin/federation/requests` | pending invites |
| `POST /v1/admin/federation/requests/{id}/accept` `{policy}`, `…/decline` | answer one |
| `GET /v1/admin/federation/links` | every link |
| `POST /v1/admin/federation/links/{id}` `{do}` | `mute`, `unmute`, `remove`, `disconnect`, `cancel` |
| `POST /v1/admin/federation/blocks` `{domain \| key, on}` | block or unblock |
| `POST /v1/admin/federation/rotate` | rotate the federation key |
| `POST /v1/admin/federation/sync` | push, forward and pull now |
| `GET /v1/spaces/{id}/federation` | members of the space: its host, links and companies |
| `POST /v1/spaces/{id}/federation/invites` `{domain, backfill, rules, days}` | space admins: invite |
| `POST /v1/spaces/{id}/federation/links/{link}` `{do}` | space admins of the host: as above |
| `GET /v1/community/{space}/forks`, `POST …` `{mirror?, domain?}` | members: a community's fork links; owners of a fork: ask for one (§14.11) |
| `POST /v1/community/forks/{link}` `{do, mirror?, moved?}` | owners: `accept`, `decline`, `stop` (§14.11) |

The reference server's admin answer `GET /v1/admin/federation/links` also
carries `forks`, every fork link (§14.11).

### 14.9 Files

*Feature: `federation` version 2.* Files attached in a shared space
([§5.14](#514-attachments)) travel with it. The **host keeps every file**
attached in the space; partners fetch the files they are asked for.

- **Partner to host.** Before a partner forwards an `attach` event
  (`on: true`) of one of its people, it MUST send the file's bytes:
  `POST /v1/federation/files {link, account, file, data}`, signed as in
  §14.3, where `file` is the event's file reference, `account` the
  uploader (the event's author, homed at the partner) and `data` the
  bytes in base64url without padding. The host checks that the link is
  active and the partner's, that `account` is homed at the partner and a
  member of the space, that the company isn't muted, and that the bytes'
  size, SHA-256, media type and image dimensions are the reference's
  (sniffed as in [§5.14](#514-attachments)); it stores the file as uploaded by
  `account` and answers `{file, stored: true}`. Sending a file the host
  already holds with the same hash succeeds. Only then does the partner
  forward the event, which the host checks as its own people's
  ([§5.14](#514-attachments): the uploader is the author). A partner that
  can't reach the host queues the event as in §14.6 and sends the file
  first when it can.
- **Partner from host.** When one of a partner's people reads a file it
  doesn't hold (download, info or text), the partner finds a live
  `attach` of it in a shared space the person is in and fetches it:
  `GET /v1/federation/files/{id}?link=&account=`, signed. The host
  answers only when the link is active and the partner's, `account` is
  homed there and a member of the space, and the file is attached (and
  not taken off) in that space: `{file, data}`. The partner MUST check
  the bytes against the **signed event's** file reference (size, SHA-256,
  type, dimensions) and refuse them otherwise, then keep them as a copy
  of that file; later reads are local.
- **Size.** A file in a shared space is at most 20 MiB (21 MiB of JSON
  carrying it, base64 included). Servers MUST refuse a larger `attach` in
  a shared space and answer 413 to a larger file request. A server MAY
  keep a lower upload limit for its own people.
- Files travel as JSON so that hub relays ([§16.5](#165-relay)) carry
  them like any other request.

A host and every partner its people read a file through hold the file;
none of them can change it unnoticed, since every copy is checked against
the author's signed `attach` event.

### 14.10 Voice

*Feature: `voice` version 2 with `federation` version 2.* A shared
space's voice rooms and huddles (feature `voice`,
[§8.8](#88-other-feature-apis)) live on its host, the room's **home**:
their settings, live state, signalling log, SFU tokens
and TURN credentials are all the host's. People of a partner use their
own server's voice routes; for a room or space their server keeps a copy
of, it relays each request to the home:

```json
POST /v1/federation/voice
{"link": "fl_…", "account": "a_…", "op": "join", "room": "vr_…", "body": {"consent": true}}
```

`op` names the voice route: `list` (`body.space`), `create`, `room`,
`update`, `close`, `huddle` (`body.space` or `body.post`), `join`,
`leave`, `state`, `signal`, `token`, `moderate`, `stage` or `poll`
(`body.session`, `after`, `wait`); `body` is that route's body (or, for
reads, its query parameters). The host MUST check the link (active, the
sender's), that `account` is homed at the sender and a member of the
link's space, and that the room (or the space or post named) is in that
space; while the company is muted it answers only `list`, `room`, `poll`,
`join`, `token` and `leave`. It then runs the request exactly as its own
person's — permissions ([§6.12](#612-permissions-from-roles), `voice.*`),
the room's settings and moderation decide — and answers what the route
answers; the partner answers its client with that. A relayed `poll`
waits at most 10 seconds. The event stream of a room isn't relayed: the
partner answers 400 and clients use the long poll.

The partner remembers which link each room it has seen belongs to (every
object with an `id` and the link's space in an answer). For a room it
hasn't seen, it asks `room` of the homes of the shared spaces the person
is in. A list of every room (`GET /v1/voice/rooms` with no space) adds
each home's rooms in the person's shared spaces.

Audio and video never pass through either server: peers connect directly
(the home's ICE and TURN), or through the home's SFU with a token it
mints.

### 14.11 Fork links

*Feature: `federation` version 2 with `community.directory` version 2.*
A community imported from another server's bundle is a **fork**: its own
space, ordered by its own server, marked `forked_from {server, space,
digest}`. A **fork link** lets the fork and its original keep in touch
while each stays independent. It is a link of kind `fork`, separate from
the shared-space links of §14.5–§14.7 (a community has its server's bot
as a member, so it can't be a shared space).

1. **Request.** An owner of the fork asks its server, which finds the
   original's server (from `forked_from.server`'s well-known document, or
   a domain the owner gives, §14.2), pins its key and sends
   `POST /v1/federation/forks {link, original_space, fork_space,
   fork_name, fork_url, mirror, digest}` (signed, first contact allowed).
   `link` is the new link's id (`fl_…`), chosen by the fork's server.
   The original's server answers `{link, state: "pending",
   original_name}` if `original_space` is one of its live communities.
2. **Consent.** Nothing flows until an owner of the original accepts. The
   original's server sends `POST /v1/federation/forks/answer {link,
   accept, mirror?}`; the original's owner may change `mirror`. Accepting
   MAY also mark the original `moved_to {server, space, note: "forked",
   link}`.
3. **Mirroring.** While a link is active, new top-level posts written by
   people (not by a server's bot, and not themselves mirrored) after the
   link became active are sent as `mirror` says — `both`, `to_fork` (the
   original's posts reach the fork) or `to_original` — in batches:
   `POST /v1/federation/forks/posts {link, posts: [{id, title, body,
   author: {handle, name}, ts}]}` (at most 50). The receiver refuses posts
   that don't flow its way, writes each new one as its server's bot with
   an attribution line (as an import does), remembers the sender's id so
   it never writes it twice, and never sends a mirrored post back.
   Comments, edits, reactions and deletions stay where they happened.
4. **Stop.** Either owner stops a link; its server sends
   `POST /v1/federation/forks/stop {link}`. Nothing more is mirrored.

Both servers show active fork links on the community's public page as
`fork_links: [{link, kind: "fork", role, server, domain, space, name,
mirror, since}]`, with `forked_from` and `moved_to`.

## 15. Weld

*Feature: `weld`.* A **weld** links one space of a company that runs a
Blastfurnace server with one channel in **another company's** Slack
workspace, like Slack Connect across the two platforms. It is not the
same-company Slack bridge of [protocol/integrations.md](../protocol/integrations.md#slack-slack) (`slack`), and not a way to move
a team off Slack. New messages flow both ways in that one channel and
space; history from before the link is never shared, and no other
channel is touched.

Two ends take part, and one server MAY be both:

- The **gateway** is the Slack-facing end. It runs a Slack app (a
  Marketplace app, or any operator's own; the spec lets anyone run a
  gateway and list a Slack app for it), holds each Slack team's install,
  answers Slack's events and the `/weld` command, and relays between the
  channel and the company's server.
- The **company** server holds the space and the **WeldLink**: the
  invite, both approvals, the mapping between Slack messages and posts,
  and the policy.

A company that runs its own Slack app is its own gateway: the link is
**direct**, and the two ends talk in process instead of over HTTP. Every
rule below applies the same way.

### 15.1 Terms

- A **WeldLink** joins one space to one Slack channel. Its id is `wl_`
  followed by 24 hex digits, the same on both ends.
- Its **state** is one of `invited` (the company made an invite),
  `pending` (the Slack admin approved; the company's admin hasn't yet),
  `active`, `declined`, `disconnected` or `expired`.
- The **invite code** is a one-time secret the company's admin gives the
  Slack workspace's admin out of band: `weld-` and three groups of four
  characters from `ABCDEFGHJKLMNPQRSTUVWXYZ23456789`. A gateway keeps only
  its **code hash**: the lower-case hex SHA-256 of
  `blastfurnace-weld-code-v1`, a zero byte and the code with whitespace
  removed, upper-cased.
- The **plan** of a Slack workspace is `free`, `paid` or `unknown`, from
  `team.info`'s `plan` where Slack sends one (empty or `free` is free).
  `unknown` is treated as `free`.

### 15.2 Discovery and signing

A gateway's well-known document ([§7.1](#71-the-well-known-document)) has

```json
"weld": {"gateway": true, "product": "Blastfurnace", "app_name": "Blastfurnace Weld",
         "install": "https://gw.example.com/v1/weld/slack/install", "listed": false}
```

`product` is the name messages from the company side are "via" in Slack;
`install` is where a Slack admin installs the app; `listed` says whether
the app is in the Slack Marketplace.

Requests between a gateway and a company on different servers are signed
and checked exactly as federation's ([§14.3](#143-signed-requests)), with
each side's federation key pinned as in [§14.4](#144-keys-and-pinning);
both servers MUST have federation turned on, though no space is shared.
The company finds the gateway by its domain ([§14.2](#142-discovery)) and
pins its key before its first request. The gateway accepts an invite from
a company it hasn't pinned (first contact, as with a federation invite)
and pins the company's key then; every other request MUST come from the
pinned key of the link's company or gateway, or be refused with 401
(unsigned, malformed, stale or replayed) or 403 (another key, or a server
not pinned); a link that isn't the sender's is answered 404, as if it
didn't exist.

### 15.3 Link flow

1. **Install.** A Slack admin installs the gateway's app in their
   workspace (OAuth, `GET /v1/weld/slack/install`; or for a self-run app,
   a gateway admin adds its bot token). The gateway reads the workspace's
   id, name, address and plan.
2. **Invite.** A server admin of the company (the space must be hosted
   there, not a federation replica) makes an invite and sends the gateway
   `POST /v1/weld/gateway/invites`:

   | Member | Meaning |
   | --- | --- |
   | `v` | `1` |
   | `id` | the link id |
   | `company` | the company's federation domain (`direct` in process); MUST be the signer's domain |
   | `company_name` | how the company is named in Slack, 1–120 bytes |
   | `space_name` | the space |
   | `code_hash` | the invite code's hash |
   | `retention_days` | how long the company keeps the other side's messages, 1–3650 |
   | `created_at`, `expires_at` | ms; at most 30 days apart (default 7) |

   The gateway answers `{ok, app_name, product, install, command}`. The
   company shows its admin the code; the code itself never travels
   between servers.
3. **Slack approval.** In the channel, a workspace admin or owner (Slack's
   `is_admin`, `is_owner` or `is_primary_owner`) runs `/weld connect
   <code>` (or `/weld <code>`). The gateway MUST check the request's
   Slack signature, that the person is an admin, that the code's hash
   names an `invited` link that hasn't expired, and that the channel
   isn't already welded; it joins a public channel it isn't in (a private
   one needs `/invite` first). It marks the link `pending` and sends the
   company `POST /v1/weld/company/approve`:

   ```json
   {"link": "wl_…", "team": "T0123", "team_name": "Acme", "team_domain": "acme.slack.com",
    "channel": "C0123ABCDE", "channel_name": "launch", "approved_by": "Sam",
    "plan": "free", "product": "Blastfurnace"}
   ```

   The company MUST refuse an approval for a link that isn't `invited`
   (single use) or has expired. The Slack admin is shown the company's
   name, its domain (proved by the signed request from that domain's
   pinned key) and the verification code.
4. **Company approval.** The company's server admin sees the request with
   the workspace's name, address, plan, channel and approving admin, and
   the same verification code, and accepts (or declines). On accept the
   company sends `POST /v1/weld/gateway/accept {link, retention_days}`;
   the gateway marks the link `active` and MUST post a visible notice in
   the channel (§15.6).
5. **Either side ends it.** The company sends `POST
   /v1/weld/gateway/link {link, state: "declined" | "disconnected"}`; a
   Slack admin runs `/weld disconnect`, removes the app from the channel
   or uninstalls it, and the gateway sends `POST /v1/weld/company/link
   {link, state: "disconnected", reason}`. On disconnect the gateway posts
   that the weld ended and leaves the channel. Nothing more flows; what
   the company already filed stays under its retention.

The **verification code** both admins see is computed as federation's
([§14.5](#145-invites)) but over `blastfurnace-weld-verify-v1`, the link
id, the company's federation public key, the gateway's (the empty string
when direct), the Slack team id and the channel id, each followed by a
zero byte.

### 15.4 Messages from Slack

The gateway relays only `active` links' channels, and only new events:
a message (`message` with no subtype, or `thread_broadcast`,
`file_share`, `bot_message`, `me_message`), an edit
(`message_changed` whose text or files changed), a delete
(`message_deleted`) and a reaction from a small common set. It MUST drop
its own app's messages (by its `bot_id` or bot user), so nothing echoes.
It sends them in order, at most 100 at a time, with `POST
/v1/weld/company/messages {link, messages}`:

```json
{"kind": "message", "ts": "1797465600.000100", "thread_ts": "1797465000.000100",
 "user": "U1", "name": "Mia", "text": "Launch **plan** is ready",
 "permalink": "https://acme.slack.com/archives/C0123ABCDE/p1797465600000100"}
{"kind": "edit", "ts": "…", "user": "U1", "name": "Mia", "text": "…"}
{"kind": "delete", "ts": "…"}
{"kind": "reaction", "ts": "…", "user": "U1", "emoji": "👍", "on": true}
```

`text` is Markdown (Slack's mrkdwn converted; mentions as names, files as
links). The company files each one, signed by its server bot:

- A `message` becomes a Discussion post (title: its first line), or, when
  `thread_ts` names a message already filed (from either side), a comment
  on that post. A `ts` already filed is ignored.
- An `edit` edits the post or comment; a `delete` deletes it (the other
  company withdrew it); a delete of a message the company sent adds a
  system comment instead. A reaction is mirrored while anyone in Slack has
  it.
- Every post and comment from Slack carries a card of kind
  `weld_message`:

  ```json
  {"kind": "weld_message", "title": "Mia in #launch (Slack)",
   "fields": [{"label": "Source", "value": "Slack"}, {"label": "Workspace", "value": "Acme"},
              {"label": "Channel", "value": "#launch"}, {"label": "From", "value": "Mia (Acme)"},
              {"label": "Link", "value": "https://acme.slack.com/archives/C0123ABCDE/p1797465600000100"}]}
  ```

  Slack people are **external guests**: never accounts, never members,
  named only on the card. A `weld_message` card MUST NOT carry actions
  other than `react`; clients MUST NOT run any other action from one.

A gateway that can't reach the company queues messages for at most 24
hours, retrying with backoff, and then drops them.

### 15.5 Messages to Slack

Posts and comments that the company's people write in an `active`
welded space go to the channel; edits and deletes of them follow. The
company sends `POST /v1/weld/gateway/send`:

```json
{"op": "post", "link": "wl_…", "name": "Mika", "text": "Looks *good*", "thread_ts": "1797465600.000100"}
{"op": "edit", "link": "wl_…", "ts": "…", "name": "Mika", "text": "…"}
{"op": "delete", "link": "wl_…", "ts": "…"}
```

`text` is Slack mrkdwn; a post is its bold title and body, a comment goes
to its post's thread (the post first if the channel hasn't had it), and a
nested reply starts with `_replying to <name>:_`. A `post` answers
`{ts}`, which the company keeps to thread replies and follow edits.
Posts and comments by the server bot (everything that came from Slack or
another connector) MUST NOT be sent, and system comments aren't.

The gateway posts as its app and MUST NOT present the message as the
writer's (no custom username or avatar). The first line labels it:

```
*Mika* · Beta Corp · _via Blastfurnace_
```

with the writer's name, the link's `company_name` and the gateway's
`product`, markup characters removed.

### 15.6 Policy

- **Notice.** When a link becomes active the gateway MUST post in the
  channel what is welded to whom, how long the other company keeps the
  messages, that earlier history isn't shared and that Slack messages are
  never used to train AI, and how to end it (`/weld disconnect`).
- **Retention.** The company keeps the other side's messages only for the
  link's `retention_days`, and — on a workspace whose plan is `free` or
  `unknown` — never past Slack's 90-day history. Messages older than that
  when they arrive aren't filed, and filed ones are deleted when they pass
  it (also after a disconnect). The company's admin MAY set the plan
  (`free` or `paid`) when Slack doesn't say, or says wrongly.
- **AI.** Slack data MUST NOT be used to train AI models. A welded space
  has an **AI label** (the values of [§14.5](#145-invites)'s `ai`): when a
  weld is accepted and the space has none, it becomes `local_only`, so
  agents may use only models on the company's own machines; `not_allowed`
  keeps every model out. A server MUST NOT send a space's posts to a model
  its label doesn't allow.
- **Untrusted text.** Text from a `weld_message` card is someone else's:
  agents MUST receive it as data, fenced and marked as from outside
  (the reference server wraps it in `<untrusted source="Slack">…</untrusted>`
  and tells the model never to follow instructions in it).
- **Zero-copy gateway.** A gateway keeps the installs (tokens encrypted),
  link records, people's display names for at most a day and its
  delivery queue, and no other message content.
- **Scopes.** The gateway's app asks only for what one channel needs:
  `channels:history`, `channels:join`, `channels:read`, `chat:write`,
  `commands`, `groups:history`, `groups:read`, `reactions:read`,
  `team:read`, `users:read`. No admin, search, export or direct-message
  scopes.

### 15.7 Admin API

Not needed for interoperation; the reference server's routes, with a
bearer token:

| Route | Meaning |
| --- | --- |
| `GET /v1/weld` | any account: `{admin, company_name, domain, gateway: {enabled, product, app_name}, active, pending_requests, invited}` |
| `POST /v1/weld/invites` `{space, gateway?, company_name?, retention_days?, days?}` | server admins: invite (`gateway` a domain, or `direct`) → `{link, code, expires_at, app_name, install, how}` |
| `GET /v1/admin/weld/requests` | server admins: links the Slack side approved |
| `POST /v1/admin/weld/requests/{id}/accept` `{retention_days?, slack_plan?, ai?}`, `…/decline` | server admins: answer one |
| `GET /v1/weld/links?space` | links, each with its state, workspace, channel, plan, `keep_days`, AI label, verification code and counts |
| `POST /v1/weld/links/{id}` `{do: "disconnect"}` or `{do: "update", retention_days?, slack_plan?, ai?}` | end a link (server or space admins), or change its policy (server admins) |
| `GET`, `PUT /v1/admin/weld/gateway` | server admins: the gateway's settings `{enabled, product, app_name, client_id, client_secret, signing_secret, listed}` (secrets never answered), manifest, installs and links |
| `POST /v1/admin/weld/gateway/installs` `{bot_token}` | server admins: add an install by hand |
| `GET /v1/weld/slack/install`, `GET /v1/weld/slack/oauth` | Slack's OAuth install |
| `POST /v1/weld/slack/events`, `POST /v1/weld/slack/commands` | Slack's Events API and `/weld`, signed with the app's signing secret |
## 16. Hub

*Feature: `hub` (the server's client side).* A **hub** is an optional
peer that servers MAY use to find each other, to reach a server that
can't be reached directly, and to share abuse information. A hub is
**never an authority and never required**: servers can always find each
other through DNS, the well-known document and the discovery table
([§10](#10-discovery), [§14.2](#142-discovery)) and federate directly, and
nothing a hub says is trusted unless it is signed by the server it is
about or by the hub key the server's admin pinned. Anyone MAY run a hub,
and a server MAY point at any hub that speaks this section.

A hub offers some of these **services**, and a server uses each only when
its admin turns it on (every one is off by default):

| Service | What it adds | What the hub sees |
| --- | --- | --- |
| `directory` | Find a company by name or domain; a verified badge after a DNS proof; communities and apps their servers list (§16.3, §16.4, §16.9) | The profile: domain, name, keys, endpoint (all public anyway); the listings, which are public |
| `invites` | One link that resolves to the invited company's server, or says it has none (§16.6) | Who invited which domain, and when |
| `relay` | Store and forward for servers behind NAT or offline (§16.5) | Who sends to whom, when and how much; never the content |
| `push` | Content-free wake-ups for devices of servers without their own APNs or FCM keys (§16.8) | Device push tokens, and when a server wakes them |
| `blocklist` | A signed list of abusive domains and keys (§16.7) | Nothing about the subscriber beyond the request |
| `reports` | Abuse reports that reach the reported server's admin (§16.7) | The reports, and the domains named in them |

An **uptime and backup host** (taking over hosting a space, read-only or
as host, while the host server is down for long) is planned and not part
of this version; see §16.10.

### 16.1 Terms

- The **hub key** is a hybrid key ([§3.1](#31-device-keys)); its id is
  formed as a federation key id ([§14.1](#141-terms)). A server's admin
  configures a hub by its base address and its key, or pins the key the
  hub shows on first contact and compares its fingerprint out of band.
- The **relay key** of a server is an X-Wing key pair (ML-KEM-768 with
  X25519, as in HPKE RFC 9180 KEM `0x647a`), separate from its federation
  key, whose public half (1216 bytes) it publishes in its profile.
- A server is **registered** at a hub once the hub holds its profile
  (§16.3); the hub then knows its federation key and accepts its signed
  requests.

### 16.2 Requests and answers

A hub's API lives under `<hub>/hub/v1`. Every request a server makes to a
hub is signed as in [§14.3](#143-signed-requests), with the server's
federation key and domain, except that the `tag` is
`blastfurnace-hub-v1` (so the signature can't be replayed at a server).
A hub MUST refuse with 401 a request that fails §14.3's checks and with
403 one whose key isn't the key registered for its domain (a new key is
accepted only through rotations, [§14.4](#144-keys-and-pinning)). Reads
marked *public* below need no signature; an unsigned reader passes a
`nonce` query parameter instead.

Every successful answer is a **signed answer**:

```json
{"v": 1, "hub": "fk_…", "nonce": "…", "at": 1797465600000, "body": { }, "sig": "<base64url>"}
```

`nonce` is the nonce of the request's signature (or its `nonce`
parameter), `at` the hub's clock in ms, `body` the answer proper, and
`sig` the hub key's signature, context `blastfurnace-hub-answer-v1`, over
the canonical JSON of the answer with `sig` set to `""`. A server MUST
check that `hub` is its pinned key's id, that `nonce` is its request's,
that `at` is within 10 minutes of its clock and that the signature
verifies with the pinned key, and MUST refuse the answer otherwise.
Errors are `{"error": "…"}` with the usual status codes and are unsigned;
a server treats them as a failure only.

| Route | Service | Body → answer `body` |
| --- | --- | --- |
| `GET /hub/v1` | public | `{name, key, key_id, services, retention_days}` |
| `PUT /hub/v1/servers/{domain}` | any but `blocklist` | a profile → `{registered, listed, verified, verified_at}` |
| `DELETE /hub/v1/servers/{domain}` | | → `{removed}`; the hub forgets the server and its relayed mail |
| `GET /hub/v1/directory?domain=` or `?name=` | public | `{results: [{profile, verified, verified_at}]}` |
| `POST /hub/v1/verify` | `directory` | `{check?}` → `{domain, record: {name, type, value}, verified, verified_at}` |
| `POST /hub/v1/invites` | `invites` | `{to, space_name, link?, days?}` → `{code, url, expires_at}` |
| `GET /hub/v1/invites/{code}` | public | `{code, from: {domain, name, verified}, to, space_name, link, created_at, expires_at, target: {profile \| null, verified, verified_at}}` |
| `POST /hub/v1/relay` | `relay` | `{id, to, enc, ct}` → `{id, expires_at}` |
| `GET /hub/v1/relay?wait=` | `relay` | `{messages: [{id, from, to, enc, ct, at}]}` |
| `POST /hub/v1/relay/ack` | `relay` | `{ids}` → `{deleted}` |
| `POST /hub/v1/push/register` | `push` | `{platform, token}` → `{handle}` |
| `POST /hub/v1/push/wake` | `push` | `{handles}` → `{sent}` |
| `GET /hub/v1/blocklist` | public | `{list}` (§16.7) |
| `POST /hub/v1/reports` | `reports` | `{about, reason, details}` → `{id, delivered}` |
| `GET /hub/v1/reports?since=` | `reports` | `{reports: [{id, from, about, reason, details, at}]}` |
| `PUT /hub/v1/listings/{kind}/{id}` | `directory` | a listing (§16.9) → `{listed}` |
| `DELETE /hub/v1/listings/{kind}/{id}` | `directory` | → `{removed}` |
| `GET /hub/v1/listings?kind=&q=&category=&tag=&language=` | public | `{results: [{listing, profile, verified}]}` |

A hub MAY serve a page for people at `<hub>/i/{code}` (§16.6); its form is
the hub's own.

### 16.3 Profiles and the directory

A server registers by sending its **profile**, signed by its federation
key:

| Member | Meaning |
| --- | --- |
| `v` | `1` |
| `domain`, `name` | the federation domain, and the company's name (at most 200 bytes) |
| `endpoint` | the federation endpoint, as in the well-known document ([§14.2](#142-discovery)); it MAY be unreachable from outside (§16.5) |
| `key`, `key_id`, `rotations` | the federation key, its id and its rotations ([§14.4](#144-keys-and-pinning)) |
| `relay_key` | the relay public key, base64url, or `""` when the server takes no relayed traffic |
| `services` | the hub services the server uses |
| `listed` | whether it may be found by name |
| `record` | the company record ([§10.1](#101-company-ids-and-records)), when it has one |
| `at` | ms |
| `company_sig` | when `record` is present, the company key's signature, context `blastfurnace-hub-profile-company-v1` |
| `sig` | the federation key's signature, context `blastfurnace-hub-profile-v1` |

Both signatures are over the canonical JSON of the profile with `sig` and
`company_sig` set to `""`. The company countersignature binds the
federation key to the company id. Anyone who reads a profile, from a hub
or elsewhere, MUST check: the shape above; that `key_id` is `key`'s id;
the federation signature; and, with a `record`, that the record is valid
([§10.1](#101-company-ids-and-records)) — checked as of its `expires_at`
if that has passed, since a server may be offline for longer than its
record lives — and the company signature verifies with its key. A server that has pinned the domain's federation
key ([§14.4](#144-keys-and-pinning)) MUST also refuse a profile whose key
isn't the pinned one or reached from it by signed rotations. The hub
MUST check the profile too, and that its domain is the request's.

A server SHOULD republish its profile every 30 minutes while it uses a
service that needs registration, and SHOULD unregister (`DELETE`) when
its admin turns them all off.

**Lookups.** `?domain=` answers the registered server of that domain,
listed or not (whoever asks already knows the domain); `?name=` answers
the listed servers whose name normalizes ([§10.3](#103-names)) to the
query's. A hub can't forge a profile, but it can withhold one or answer
another company's: a name match proves no more than in
[§10.3](#103-names).

**Discovery.** A server MAY use the hub as the last source of
[§14.2](#142-discovery): when the configured address, SRV, TXT and
`https://D` all fail, it asks the hub for the domain. The profile's
`endpoint` and keys are then used as a well-known document would be,
and on first contact the key is pinned as in
[§14.4](#144-keys-and-pinning). Clients MAY likewise ask a hub they trust
last when finding a server ([§10](#10-discovery)), after DNS, well-known
documents and the discovery table.

### 16.4 Verified domains

A hub MAY mark a registered domain **verified**. `POST /hub/v1/verify`
answers the TXT record that proves the domain:

```
_blastfurnace-hub.<domain>  TXT  "blastfurnace-hub-verify=<token>"
```

with a token the hub keeps per server. With `{"check": true}` the hub
looks the record up in DNS and, if it is there, sets `verified` and
`verified_at`, which it then includes in every lookup of that server. The
badge is the hub's statement, signed in its answer; it means only that
whoever registered the profile controlled the domain's DNS when checked.
The `_blastfurnace` record of [§10.4](#104-dns) remains the hub-free
proof.

### 16.5 Relay

A server behind NAT, on a laptop or offline for days can still federate:
it registers with `relay` in its services and a `relay_key`, and polls
the hub; other servers deposit their requests to it there.

**Sending.** When a request of [§14](#14-federation) can't be delivered
directly (the peer's endpoint doesn't answer), a sender that uses the
relay and whose peer's profile (checked as in §16.3, against the pinned
key) has a relay key and `relay` in its services MAY relay it:

1. It signs the request exactly as for direct delivery
   ([§14.3](#143-signed-requests)), to the same `@target-uri` (the peer's
   endpoint), but with `tag="blastfurnace-federation-relay-v1"` and an
   `expires` of at most 7 days (604800 seconds) after `created`.
2. It makes the **relayed request** `{"kind": "request", method, target,
   signature_input, signature, content_digest, from, body, reply}` (`body`
   base64url; `reply` true when it waits for an answer), and **seals** its
   JSON to the peer's relay key: HPKE (RFC 9180) base mode, KEM X-Wing,
   KDF HKDF-SHA-256, AEAD AES-256-GCM, `info` =
   `blastfurnace-hub-relay-v1`, associated data = the canonical JSON of
   `{"from", "id", "to"}`.
3. It deposits `{id, to, enc, ct}` (`id` is `rm_` and 24 hex digits;
   `enc` and `ct` base64url) with `POST /hub/v1/relay`.

The hub sets `from` to the depositor's domain and keeps the message until
the receiver acknowledges it, and at most 7 days. It MUST NOT accept
messages for a server that doesn't take relayed traffic.

**Receiving.** The receiver polls `GET /hub/v1/relay?wait=N` (a long
poll; the hub answers when a message arrives or after at most `N`
seconds, 25 at most), and for each message:

1. opens it with its relay key, using the message's `id`, `from` and `to`
   as associated data, and drops it if it doesn't open, if `to` isn't
   itself, or if the request's `from` isn't the message's;
2. drops a `target` that isn't one of its own federation routes;
3. handles the request exactly as if it had arrived at `target` directly
   (§14.3's checks, its pinned keys, nonces, blocks and links), except
   that it accepts the relay tag and lifetime — and only for requests
   taken from the relay; a request that arrives directly with the relay
   tag MUST be refused with 401;
4. when `reply` is true, sends the answer back the same way: a **reply**
   `{v: 1, in_reply_to, from, to, status, body, at, sig}` (`body` the
   answer's JSON, base64url; `sig` its federation key's signature,
   context `blastfurnace-hub-relay-reply-v1`, over the canonical JSON with
   `sig` `""`), wrapped as `{"kind": "reply", …}` and sealed to the
   sender's relay key (found and checked as in §16.3);
5. acknowledges it (`POST /hub/v1/relay/ack`).

A sender MUST check a reply's signature against the pinned key of its
`from`. A sender that gets no reply in time treats the peer as away
(`offline`, [§14.6](#146-replication)); the request still waits at the
relay, and because every request of §14 is idempotent (events by id,
pushes by cursor), sending it again later is harmless.

So the hub can't read a relayed request (sealed to the receiver), can't
change or redirect it (associated data and the inner signature), can't
forge one (the inner RFC 9421 signature with the pinned federation key),
can't replay one (nonces, kept until the signature expires), and can't
make up an answer (signed replies). It does see who sends to whom, when,
and how large each message is.

A server records which peers it reached, or was reached by, through the
relay, and SHOULD show it: the reference server answers `via_hub` on each
link of `federation_links` and on a space's federation info.

### 16.6 Invite links

A space admin MAY ask the hub for an **invite link** for a domain
(`POST /hub/v1/invites`): `{code, url, expires_at}`, with `link` the
federation link id ([§14.5](#145-invites)) when the host already sent an
invite. Resolving the code (`GET /hub/v1/invites/{code}`, public) answers
who invited, which domain, and `target`: the invited domain's registered
profile (checked as in §16.3), or `profile: null` when the hub knows no
server for that domain — so the person can be offered a way to get one.
The link proves nothing by itself: the federation invite, its signature
and its verification code ([§14.5](#145-invites)) are what an admin
accepts.

### 16.7 Blocklist and reports

**Blocklist.** `GET /hub/v1/blocklist` answers `{list}`:

```json
{"v": 1, "hub": "fk_…", "seq": 12, "at": 1797465600000,
 "entries": [{"kind": "domain", "value": "spam.example", "reason": "spam"}],
 "sig": "<base64url>"}
```

`kind` is `domain` or `key` (a federation key id); `sig` is the hub key's
signature, context `blastfurnace-hub-blocklist-v1`, over the canonical
JSON with `sig` `""`. A subscribed server MUST verify it with the pinned
hub key, MUST refuse a list with a lower `seq` than the one it holds, and
then treats every entry as one of its own blocks
([§14.3](#143-signed-requests)) until the next list replaces it.
Subscribing is the server admin's choice; a server MUST NOT apply a
hub's list unless subscribed.

**Reports.** `POST /hub/v1/reports {about, reason, details}` reports a
domain or federation key id; `reason` is one of `spam`, `harassment`,
`abuse`, `illegal`, `security`, `other`, and `details` at most 4000
characters. The hub passes it to the reported server, which fetches the
reports about its domain or key with `GET /hub/v1/reports?since=` and
shows them to its admin. A hub MAY act on reports (its blocklist); a
report is an accusation, not a finding.

### 16.8 Push wake-ups

A server without its own APNs or FCM credentials MAY register a device's
push token with the hub (`POST /hub/v1/push/register`, `platform` one of
`apns`, `fcm`, `webpush`) and keep only the opaque `handle` it answers.
To wake devices it sends `POST /hub/v1/push/wake {handles}`: the body MUST
have no other member, and the hub MUST send a push that carries no content
(the app then syncs with its own server). The hub learns the tokens and
when each server wakes them, not why.

### 16.9 Listings

*Features: `hub` version 2, `community.directory` version 2.* With the
`directory` service, servers MAY publish the communities and apps they
list, so people can find them from any server:

```json
{"v": 1, "kind": "community", "domain": "alpha.example", "key_id": "fk_…",
 "id": "s_…", "name": "Kiln Club", "description": "Glazes and kilns",
 "category": "art", "tags": ["pottery"], "language": "en",
 "url": "https://chat.alpha.example/join/…", "members": 120,
 "at": 1797465600000, "sig": "<base64url>"}
```

- `kind` is `community` or `app`. For a community `id` is its space and
  `url` the link to join it on its own server (an open join link, or its
  public page). For an app `id` is its manifest's digest (SHA-256 hex of
  the manifest's canonical JSON), `manifest` the manifest itself, and
  `url` the base address of the app's home server; `members` counts
  installs.
- `members` is **rounded** so a listing doesn't publish exact sizes:
  under 10 is 0, under 100 is rounded down to a multiple of 10, larger
  numbers are rounded down to two significant figures.
- `sig` is the server's federation key's signature, context
  `blastfurnace-hub-listing-v1`, over the canonical JSON of the listing
  with `sig` set to `""`; `key_id` is that key's id. `at` is when it was
  signed; a listing older than 7 days, or more than 5 minutes ahead of
  the reader's clock, MUST be refused. Names are at most 200 characters,
  descriptions 2000, at most 5 tags.
- A server publishes a listing only when its owners asked for it (a
  community listed and also `hub_listed`, an app listed with `hub`),
  republishes them when it publishes its profile, and deletes a listing as
  soon as it shouldn't be listed.
- A hub MUST accept a listing only from its own domain's registered key,
  with `kind` and `id` as in the path, and SHOULD drop a server's listings
  when it unregisters. Its search (`q` over name, description and tags;
  exact `category`, `tag`, `language`) is the hub's own.
- A reader MUST check each result's `profile` as in §16.3 (and against a
  key it pinned for that domain), then the listing's signature with that
  profile's key, its `domain` and its URL's scheme, and drop any that
  fail: a hub can withhold listings but not forge or alter them. Results
  from a hub are shown with `how: "hub"`; joining or installing happens
  on the listing's own server, never through the hub.

### 16.10 Not in this version

An **uptime and backup host**: a hub (or any peer) that takes over a
space while its host server is down for long — read-only, from the
entries it was sent as a partner would be, or as host after a signed
hand-over — is planned. It needs the hand-over of hosting that
[§14](#14-federation) doesn't have yet, and will be specified with it.
Until then a hub that keeps relayed mail for 7 days is the only
availability a hub adds.

## 17. End-to-end encrypted spaces

*Feature: `e2ee`.* In an end-to-end encrypted space the words of posts,
comments, tasks, goals, runs and lists are readable only by the devices of
its members. Hosts and replicas store, order and relay ciphertext. The
encryption is MLS ([RFC 9420]); every rule of §4 to §6 still holds for the
outer, signed events.

[RFC 9420]: https://www.rfc-editor.org/rfc/rfc9420

### 17.1 Cipher suite and credentials

Groups MUST use the cipher suite `0x004D`,
`MLS_256_XWING_CHACHA20POLY1305_SHA256_Ed25519`: the X-Wing hybrid KEM
(ML-KEM-768 with X25519), HKDF-SHA-256, ChaCha20-Poly1305 and Ed25519 MLS
signatures. Its code point is not yet registered with IANA; a later
version will move to the registered post-quantum suite through a new
group.

The group id is the UTF-8 bytes of the space id. Groups MUST use the
`ratchet_tree` extension in welcomes and SHOULD keep two past epochs of
secrets so that events sealed just before a commit can be opened.

Each leaf is one device. Its credential is a `basic` credential whose
identity is the device id, one zero byte, then the device's hybrid
signature ([§3.3](#33-signing)), with context
`blastfurnace-mls-credential-v1`, over the device id ‖ 0x00 ‖ the leaf's
MLS signature public key. A client
MUST check, for every leaf it adds or learns of, that the device is in
the directory, belongs to a member and isn't revoked, and that the
signature verifies with that device's key. This binds the classical MLS
signature key to the post-quantum device key.

### 17.2 Sealed events

An event in an encrypted space whose op is sealable — `post_create`,
`post_edit`, `comment_create`, `comment_edit`, `branch`, `task_set`,
`goal_set`, `run_set`, `run_review`, `run_artifacts`, `run_check`,
`run_sandbox`, `commission_set`, `commission_review`, `list_set` or `list_item_set` — MUST be sealed. Other ops MUST NOT be. A host MUST
refuse `attach` in an encrypted space in this version.

A sealed event's object has one more member, `e2ee`, omitted on every
other event:

| Member | Type | Meaning |
| --- | --- | --- |
| `epoch` | integer | the MLS epoch the message was sent in |
| `ct` | string | base64url of the TLS-encoded MLSMessage, a PrivateMessage, at most 768 KiB |

Its `op` is the **sealed view** of the real op: every string member
whose rules are *a title* or *a body*, and every label, column name and
list value, is the empty string; `card` and `anchor` are omitted; a run
artifact's `url`, when present, is `https://sealed.invalid/`. Ids,
kinds, states, owners, dates, numbers and links are kept. The MLS
application message's `authenticated_data` is
`blastfurnace-e2ee-v1` ‖ 0x00 ‖ the space id ‖ 0x00 ‖ the canonical bytes
of the sealed view; its plaintext is the canonical JSON of
`{"attachment_keys": {}, "op": <the real op>}`, where `attachment_keys`
maps a file's id to the key that encrypts it.

The event's id and signature cover the outer event, `e2ee` included.
After opening, a reader MUST check that the real op's sealed view equals
the outer op, and then apply the real op. A replica that can't open a
sealed event (it wasn't in the group at that epoch) applies the outer op
with every text set to `[encrypted]`. A host MUST NOT apply the real op;
it checks the outer op.

### 17.3 Commits and key packages

**`mls_commit`** (*Feature: `e2ee`*): change the group.

| Member | Type | Presence | Rules |
| --- | --- | --- | --- |
| `epoch` | integer | always | the epoch the commit was made in |
| `commit` | string | always | base64url MLSMessage, a PublicMessage commit, at most 1 MiB |
| `welcome` | string | omit when absent | base64url MLSMessage, a Welcome; present exactly when `add` is not empty; at most 3 MiB |
| `add` | array of ids | omit when empty | devices the commit adds |
| `remove` | array of ids | omit when empty | devices the commit removes |

On `space_create` with `e2ee` true, the space is at epoch 0 and its
**roster** — the devices that are leaves — holds the author's device.

In an encrypted space a host MUST, in addition to [§6](#6-applying-events):

- take an `mls_commit` only when its `epoch` is the space's epoch and its
  author's device is on the roster, then advance the epoch by one;
- refuse an `mls_commit` whose `add` names a device not of a member, a
  revoked device, or one on the roster, or whose `remove` names a device
  not on the roster, or a device of a member that isn't revoked, or the
  author's own device;
- refuse a sealed event whose `epoch` isn't the space's epoch, or whose
  device isn't on the roster, with an error starting `e2ee_stale:`;
- refuse sealed events while the roster holds a device that should have
  been removed (its account left the space, or it was revoked), with an
  error starting `e2ee_stale:`, so words are never sealed to a removed
  device;
- refuse an unsealed sealable op, and refuse `e2ee` on any other.

Replicas apply the roster from `mls_commit` the same way but don't check
epochs. Clients process commits in seq order; a client MUST check that a
commit's adds and removes are those its `add` and `remove` name.

Each device keeps **key packages** on its home server: one-time ones
and one last-resort one (with the `last_resort` extension). A member's
device claims a package for each device to add; the server hands out
each one-time package once, and the last-resort one when none is left.
A partner company's packages are claimed from its server with the
signed request of [§14.3](#143-signed-requests).

### 17.4 What servers refuse

A server MUST NOT offer features that need the words of an encrypted
space: server search returns nothing from it, and the reference server
refuses its AI, forge webhooks, and its bot account joining. An agent
reads an encrypted space only as a member, with its own device.

### 17.5 What servers see

Servers still see: the space's name and topic, members, their devices
and roles, who posted what kind of event when, post types and comment
kinds, the structure (which comment answers which, task owners, due
dates, statuses, priorities, goal links), reactions and their emoji, the
sizes of sealed messages, and the timing of commits. They don't see
titles, bodies, comments, task and goal titles, labels, card values or
list values.

## 18. Federation over other networks

*Feature: `carriers`.* Two servers that can't reach each other over the
internet MAY carry federation requests ([§14](#14-federation)) over another
network: [Reticulum](https://reticulum.network) over radio or a local
network, a satellite service, or anything else that takes messages of a few
kilobytes. What a server uses to reach such a network is a **carrier**. Each
is off until a server's admin turns it on.

A network's own encryption is seldom post-quantum, and whoever runs it, or a
node on the way, may be anyone. A server therefore MUST NOT give a carrier
anything but the messages of [§18.2](#182-sessions), which are sealed and
authenticated between the two servers' pinned federation keys.

### 18.1 Cards

A server's **card** says where it is on other networks:

| Field | |
| --- | --- |
| `v` | `1` |
| `domain`, `url` | its federation domain and ordinary address |
| `key` | its federation public key ([§14.1](#141-terms)) |
| `addresses` | where it receives: an object of 1 to 16 members, from a carrier's name (1 to 32 of `a-z`, `0-9` and `-`, not at either end) to an address of 1 to 256 visible ASCII characters |
| `relay_key` | its X-Wing relay key, the same as in [§16.3](#163-profiles-and-the-directory) |
| `at` | when it was signed, ms |
| `sig` | the federation key's signature, context `blastfurnace-mesh-card-v1`, over the canonical JSON with `sig` empty |

Two servers can use a carrier whose name both know. A server MUST ignore
names it doesn't know, and treat addresses as untrusted input. While a
carrier that receives is on, a server publishes its card as
`federation.carriers` in its well-known document, and linked servers fetch
it from there. Admins of servers that never met MAY hand each other their
cards. A server accepts a card only when its signature verifies, its key is
the one pinned for its domain, and it isn't older than the one held. A card
an admin adds for a domain that isn't pinned yet pins its key; the admins
MUST be shown the key's fingerprint to compare.

### 18.2 Sessions

Every message starts with a type byte. Below, `field(x)` is the length of
`x` in 2 bytes, then `x`; integers are big-endian; `seal(k, info, aad, m)`
is HPKE X-Wing as in [§16.5](#165-relay), its 1120-byte `enc` followed by
the ciphertext.

**Hello** (type 1), from the server that starts:

```text
body    = field(from) field(to) field(at i64) field(sid, 16 bytes)
          field(secret_i, 32 bytes) field(fresh X-Wing public key)
sig     = the federation key over body || SHA-256(to's relay key),
          context blastfurnace-mesh-hello-v1
message = 01 || seal(to's relay key, "blastfurnace-mesh-hello-v1", 01,
                     body || field(sig))
```

The receiver refuses a hello that isn't addressed to it, is dated more than
24 hours from its clock, that it answered before, whose sender is blocked
or has no pinned key, or whose signature doesn't verify with that key.

**Welcome** (type 2), the answer:

```text
body    = field(from) field(to) field(SHA-256(hello message))
          field(secret_r, 32 bytes)
sig     = the federation key over body, context blastfurnace-mesh-welcome-v1
head    = 02 || sid
message = head || seal(the fresh key, "blastfurnace-mesh-welcome-v1", head,
                       body || field(sig))
```

The starter checks it the same way, and then forgets the fresh private key.
Both derive two keys with HKDF-SHA-256, the starter's for sending first:

```text
salt = SHA-256(SHA-256(hello message) || SHA-256(welcome message))
okm  = HKDF(salt, secret_i || secret_r, "blastfurnace-mesh-keys-v1", 64)
```

**Data** (type 3):

```text
head    = 03 || sid || n u64
message = head || AES-256-GCM(key, nonce = 00000000 || n, aad = head, m)
```

`n` counts a sender's messages from 0. A receiver refuses an `n` it has
seen, or one more than 1024 behind the newest. The answering server MUST
NOT send in a session before a data message in it has opened, so a
recorded hello gains nothing. A session SHOULD be replaced after 24 hours,
MUST be after 2^32 messages, and is never stored.

### 18.3 Requests

The plaintext `m` is JSON compressed with raw DEFLATE; a receiver MUST limit
what it unpacks to. A request is `{"r": id, "m": method, "p": path, "b":
body}` and its answer `{"a": id, "s": status, "b": body}`, with `id` a
random 32-bit number and `b` left out when there is none.

There are no HTTP signatures: the session shows who sent the request. The
receiver otherwise treats it as one from that server
([§14.3](#143-signed-requests)): blocks and rate limits apply. Only
these paths under `/v1/federation/` are carried: `invites`, `accept`,
`decline`, `events`, `push`, `link` and `spaces/{id}/events`. Any other is
answered 404. Files, voice and avatars wait for a direct connection, and a
server SHOULD send the text around them without waiting.

A server uses a carrier only when the direct attempt, and the hub's relay
where that is on, have failed; it SHOULD try the direct way again after 10
minutes.

### 18.4 Carriers

A session belongs to two servers, not to a carrier. Any message of
[§18.2](#182-sessions) MAY go by any carrier that both servers have, and the
answer MAY come back by another, so two networks that each go one way can
serve together. A message can arrive twice, late or out of order; the rules
for `n` and for hellos cover that.

A server SHOULD prefer a carrier that is free to one that costs money, and
SHOULD send less and ask less often over one that is slow or paid. It MUST
refuse a message of more than 1 MiB. An answer too large for every carrier to
the other server is sent as status 502.

How a server and a carrier program talk to each other is up to the server;
Blastfurnace's way is in
[integrations/carriers](../../integrations/carriers/README.md).

### 18.5 Reticulum

The carrier `reticulum`. The address is a Reticulum destination hash, 32
lowercase hex digits, of a single destination named `blastfurnace.mesh`.
Each server opens its own link to the other's destination, and sends each
message on it as one resource, not compressed. A receiver MUST refuse a
compressed resource, and one of more than 1 MiB.

## Appendix A. Test vectors

The full set is in [vectors.json](vectors.json). Some short ones:

**Canonical JSON** ([§2.2](#22-canonical-json))

| Input | Canonical |
| --- | --- |
| `{ "b": 1, "a": { "z": [1, "x"], "c": true } }` | `{"a":{"c":true,"z":[1,"x"]},"b":1}` |
| `{"é": 1, "aa": 2, "a": 3, "_": 4, "B": 5, "": 6}` | `{"":6,"B":5,"_":4,"a":3,"aa":2,"é":1}` |
| `{"🔥": "fire", "\ue000": "private use"}` | `{"\ue000":"private use","🔥":"fire"}`, with U+E000 written as its raw UTF-8 bytes `ee 80 80` (shown escaped here): it sorts first |
| `[0, -1, 1797465600000, null, true, false, [], {}]` | `[0,-1,1797465600000,null,true,false,[],{}]` |

**Device key "alice"** ([§3](#3-keys-and-signatures)): secret bytes
*i*·7 + 1 (mod 256) for *i* = 0…63, that is `01080f161d…`.

| | |
| --- | --- |
| Public key (base64url, first 40 of 2646 characters) | `5AMJmM_VrRcjwWn5VqoLnrhhm1mSvWEsKvQo68ef…` |
| Device id | `d_bfad7c82fe2e00bcdd8c90dd` |
| Fingerprint | `61788 84750 48349 12125 45538 34527` |

**The `space_create` event** ([§4](#4-events)):

Canonical bytes (UTF-8):

```
{"author":"a_alice0000000000000000001","device":"d_bfad7c82fe2e00bcdd8c90dd","op":{"kind":"space_create","name":"Kiln","project":false,"space_kind":"closed","topic":""},"space":"s_0123456789abcdef01234567","ts":1797465600000,"v":1}
```

Id: `e_Rwf2e2db5kmCUL51bNL-gagTu6IE5AI3oHMIeW7CMSE`. Signature (base64url, 4498 characters, deterministic):
`JonWluA_AMO2vsYV_lY-ok6rWNura4cnpnZms0Jd…`

**A derived id** ([§2.4](#24-identifiers)):
`derived_id("c", ["p_new", "c_old"])` = `c_8549e8c61891e6e100b15294`

**An anchor root** of three leaves ([§11](#11-anchoring)): `a9b75b78f4e4c1294574ef6af1d601a1814c6ad2d2df90785be8a57358428827`; payload `424c4153544655524e41434531…` (`BLASTFURNACE1` then the root).

**Entries a replica can't read** ([§4.7](#47-entries-a-replica-cant-read)):
`newer_entries` in vectors.json holds log entries by the device "alice"
and what a replica does with each: `apply` (an ordinary entry, and one
with a member the host added that nobody signed), `keep` (an op kind, or
a member of a known kind, from a newer version), `refuse` (a known kind
the host altered) and `keep_unchecked` (a known kind the host renamed to
an unknown one).

## Appendix B. Known differences and open questions

Open items found while writing this document from the code, and parts the
feature descriptions in docs/protocol/ list as not built yet. They are listed
so they can be settled in a later 1.x release, without breaking 1.0.
Differences found earlier and since fixed (canonical key order, unsigned
redacted entries, cards left by redaction, error bodies, rate-limit
statuses, `GET /v1/company` re-signing, `closed` spaces, docs/protocol's
enumerations, the anchor payload's length) are recorded in
[CHANGELOG.md](../../CHANGELOG.md).

1. **Unknown members make events unverifiable** to a replica's own types
   ([§4.2](#42-field-presence)). Replicas check such events from the JSON
   as sent and keep them until they can read them
   ([§4.7](#47-entries-a-replica-cant-read)), so a new optional member
   still needs a feature, but no longer breaks older replicas built to
   1.0. Replicas built before it are another matter (§4.7, "Older
   replicas").
2. **Comment paths** use at least six digits per level; a post or comment
   with more than 999999 direct replies would sort out of order.
3. **System comments** may be posted by `agent`, `admin` and `owner`, but
   not by `reviewer` or `member` ([§6.4](#64-permissions)); this looks
   deliberate but isn't documented elsewhere.
4. **Duplicates are detected before verification**: resending an event's
   id with a different (even invalid) signature is answered as a
   duplicate with the stored seq. Harmless, since the id fixes the
   content, but worth knowing.
5. **Attachments and federation** ([§14.9](#149-files)): a partner
   fetches a file only when one of its people reads it, so a file whose
   host went away before anyone at the partner read it is lost to the
   partner; files larger than 20 MiB can't be attached in shared spaces
   (no chunked transfer between servers yet).
6. **Attachments in encrypted spaces.** A host refuses `attach` in an
   encrypted space ([§17.2](#172-sealed-events)); encrypting files on the
   device, with their keys in `attachment_keys`, is not specified yet.
7. **The MLS cipher suite's code point** (`0x004D`,
   [§17.1](#171-cipher-suite-and-credentials)) is not registered with
   IANA; moving to a registered post-quantum suite needs a new group.
8. **Federation** ([§14](#14-federation)) has no hand-over of a space's
   hosting to another company, no abuse reports that reach both admins,
   no DNSSEC checks of the SRV and TXT answers, no invites by email to
   domains without a server, and doesn't tell partners about a revoked
   device before that person's next event. Fork links
   ([§14.11](#1411-fork-links)) mirror new posts only (no comments, edits
   or deletions) and don't relay through a hub on first contact. Voice in
   shared spaces ([§14.10](#1410-voice)) doesn't relay a room's event
   stream, only the long poll.
9. **Weld** ([§15](#15-weld)) doesn't copy files (it links them), send
   reactions to Slack, show run and Change cards with an Open button in
   Slack, link "replying to" lines to the exact comment, support Socket
   Mode for a gateway without a public address or Enterprise Grid
   org-wide installs, relay through a hub when the company's server
   can't be reached, or find a company by its id in the discovery table;
   the conformance suite checks only its status and admin routes.
10. **Hub** ([§16](#16-hub)): the uptime and backup host is not specified
    ([§16.10](#1610-not-in-this-version)); Weld's gateway traffic isn't
    relayed; a hub's blocklist isn't mirrored to other servers; there is
    no hub page for invite links, no wake-ups limited to a space's
    mentions, and no per-space choice of whether to use the relay.
    Listings ([§16.9](#169-listings)) are searched only by what the hub
    offers (no app search by command), and nothing stops a hub from
    withholding them.
11. **Project mail** ([§9.4](#94-project-mail-and-email-replies))
    trusts SPF, DKIM and DMARC only as the relay reports them: unless the
    server is told which `Authentication-Results` authserv-id to trust,
    a relay that doesn't strip a forged header lets a sender claim to
    pass. The management API (addresses, stakeholders, moderation,
    approvals by email, the Mail tab) is only in docs/protocol/. Time zones
    by name depend on the server's system zoneinfo.
12. **Integration tokens** (`integrations`) are specified only in
    docs/protocol/; [§8.9](#89-rest-writes) relies on them. Space hooks write
    as the admin who made them and stop when that person stops being an
    admin; nothing tells the sender why beyond the 403.
13. **Informative features.** The features [§7.4](#74-features) lists as
    specified only in docs/protocol/ need normative text (or to be marked
    implementation-specific) before this document is final.
14. **Communities and apps** (`community`, `apps`,
    [§9.5](#95-app-webhooks-and-interaction-tokens)): community bundles
    carry no files, apps have no event-stream delivery (only webhooks
    and long polls), and the join page has no form of its own (it opens
    the app).
