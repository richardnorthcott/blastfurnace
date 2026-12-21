# blastfurnace-engine

**One job:** apply events to an encrypted SQLite (SQLCipher) store and
answer every query. The same code runs on the server (`Mode::Host`,
which enforces the rules and orders events) and in every client
(`Mode::Replica`, which checks signatures and follows the host's order).

**Key files** (`src/`): `lib.rs` (`Store`), `apply.rs` (`Mode` and the
rules: who may do what; start here for any permission question),
`query.rs` (feeds, lanes, comment trees, tasks), `schema.rs` (tables and
`MIGRATIONS`), `roles.rs` (custom roles, moderation, emoji, polls),
`plan.rs` (task plans, goals), `floor.rs` (Forge Floor), `commissions.rs` (commissions), `activity.rs`
(heat), `memory.rs`, `attach.rs`, `ical.rs`.

**Read first:** `docs/ARCHITECTURE.md`, then spec §5 (operations) and §6
(applying events) ([spec](../../docs/spec/blastfurnace-protocol-1.0.md)).

**Rules:** permission rules live here, never only in the server or an
app. Schema changes append a new `MIGRATIONS` entry; never edit or
reorder an old one (databases in the field have run them).

**Tests:** `src/tests.rs` and `src/roles_tests.rs`; most behaviour is also
covered end to end in `crates/blastfurnace-client/src/tests*.rs`.
