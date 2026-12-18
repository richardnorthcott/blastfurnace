# blastfurnace-ffi

**One job:** the C interface to the client core, for apps in Swift,
Kotlin, C and others: open a library, make JSON action calls, close it.

**Key files:** `blastfurnace.h` (the whole C API: `blastfurnace_open`,
`blastfurnace_call`, `blastfurnace_unlock_biometric`,
`blastfurnace_new_key`, `blastfurnace_string_free`,
`blastfurnace_close`), `src/lib.rs` (its implementation).

**Read first:** `docs/RUNNING.md` (Linking the client core into an
app) and `docs/ARCHITECTURE.md` (Apps). Actions themselves are the
client core's (`crates/blastfurnace-client`).

**Rules:** the header is written by hand; change it and `src/lib.rs`
together, and keep old functions working (apps link them).

**Tests:** none of its own; it only passes JSON through to the client
core, whose tests cover the actions. Check a header change by building an
app against it.
