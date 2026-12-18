# blastfurnace-search

**One job:** search everything on a device: posts, comments, code,
tasks, agent runs, memory and the Library, in any language, in an
encrypted Tantivy index.

**Key files** (`src/`): `lib.rs` (the index, what is indexed, queries),
`tokenizer.rs` (Japanese, Chinese and Korean without word segmentation),
`crypt_dir.rs` (the encrypted `Directory`, format "BIX1").

**Read first:** `docs/ARCHITECTURE.md` (Storage). The client's search
action, which merges this with the server's results, is
`crates/blastfurnace-client/src/search.rs`; the server's own search is
`crates/blastfurnace-server/src/search.rs`.

**Don't confuse with:** the engine's SQLite FTS5 search, used where no
Tantivy index is kept.

**Tests:** unit tests in each file.
