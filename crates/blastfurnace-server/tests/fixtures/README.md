# Test fixtures

`server-0.5.0.sqlcipher` is a server database written by the 0.5.0
release (tag `v0.5.0`), kept so every later server is tested opening it
(`tests_upgrade_050` in `blastfurnace-client`). Never edit or regenerate
it: it stands for data people already have.

It was made on 2026-12-23 with the 0.5.0 `blastfurnace-server` and
`blastfurnace` programs, `BLASTFURNACE_DB_KEY` set to 32 bytes of `0x09`
(a test key), and open registration:

- Aiko (admin) and Ken registered, password `correct horse battery` (test
  only); a space, Decisions, with Ken added.
- A post, "Choose the supplier", with comments from both, a comment
  deleted, a reaction, a decision, a task, a list, a calendar entry, a
  calendar feed link and an invite code.
- The thread marked for anchoring twice, then `anchor --command` with a
  stand-in that printed `fixture-tx-…`, so one batch is `anchored`.
