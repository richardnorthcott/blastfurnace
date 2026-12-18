# Project mail helpers (`mail/`)

**One job:** the parts of project mail (feature `mail`) that grew out of
`../mail.rs`. Addresses, inbound mail, replies, digests and the routes are
all in `../mail.rs` (large: grep it, don't read it whole).

| File | What it holds |
| --- | --- |
| `delivery.rs` | Delivery status reported by the relay (bounces, delays) |
| `threads.rs` | The Mail tab: a space's email threads, newest first |
| `tz.rs` | Time zones for digest hours, read from the system's zoneinfo |
| `unsubscribe.rs` | `List-Unsubscribe` tokens and one-click unsubscribing |

**Read first:** [protocol reference: Project mail](../../../../docs/protocol/mail.md#project-mail-mail), spec
§9.4, and [SECURITY.md: Project mail](../../../../docs/SECURITY.md#project-mail).

**Tests:** unit tests in each file and in `../mail.rs`; end to end in
`crates/blastfurnace-client/src/tests_mail.rs` (a stand-in relay).
