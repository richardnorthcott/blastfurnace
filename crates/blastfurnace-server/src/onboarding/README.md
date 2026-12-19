# Getting people in (`onboarding/`)

**One job:** proving who someone is before they have an account, letting
them make one, and letting a signed-in person bring others or a new device.

| File | What it holds |
| --- | --- |
| `mod.rs` | Tables, signup settings, tickets, linked identities, who may call (`person`) |
| `email.rs` | Mailed codes (`signin.email`) |
| `invites.rs` | Mailed invites, invite links, the stop link (`invites` 2) |
| `pairing.rs` | Letting a new device in from an old one (`pairing`) |
| `git.rs` | Tickets from a Git host's token, a repository's people (`signup.git`) |

`register` and `login` themselves are in `../lib.rs`. The pairing number and
approval are in `blastfurnace-proto`'s `pairing.rs`.

**Read first:** [protocol reference: Getting started](../../../../docs/protocol/onboarding.md)
and [SECURITY.md: Getting in](../../../../docs/SECURITY.md#getting-in-email-invites-pairing-and-git).

**Tests:** end to end in `crates/blastfurnace-client/src/tests_onboarding.rs`
(a stand-in relay and forges).
