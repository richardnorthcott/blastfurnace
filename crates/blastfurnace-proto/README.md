# blastfurnace-proto

**One job:** the wire format, shared by every server and client: the
operations, signed events and their checks, hybrid Ed25519 + ML-DSA-65
device keys, canonical JSON, and the records of federation, the hub and
Weld. No I/O and no storage.

**Key files** (`src/`): `lib.rs` (`Op`, `Event`, `Card`,
`CARD_ACTIONS`, `EVENT_CTX`), `keys.rs`, `canonical.rs`,
`capabilities.rs` (feature negotiation), `perms.rs` (roles and
permissions), `links.rs` (card link schemes), `files.rs`, `e2ee.rs`,
`federation.rs`, `httpsig.rs` (RFC 9421), `hub.rs`, `weld.rs`,
`skill.rs`, `apps.rs`, `dht.rs`, `anchor.rs`, `seclog.rs` (PLE1 logs),
`firewall.rs` (prompt firewall), `untrusted.rs`, `text.rs`.

**Read first:** spec §2 to §5 and §7 ([spec](../../docs/spec/blastfurnace-protocol-1.0.md)). Each file names the
spec section it implements.

**Rules:** any change to an op or the event format is a protocol change:
update the spec (or [docs/protocol](../../docs/protocol/README.md)) and keep old events readable. A
new signature context string goes in spec §3.5. A new card button action
goes in `CARD_ACTIONS` and spec §5.13.

**Tests:** unit tests in each file; the spec's test vectors are made from
this crate by `crates/blastfurnace-conformance/src/vectors.rs` and checked
in `crates/blastfurnace-conformance/tests/conformance.rs`.
