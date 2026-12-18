# More everyday chat (`everyday/`)

**One job:** the second batch of everyday chat features a team leaving
Slack or Discord expects, kept by the server outside the event log. The
first batch (pins, saved, status, user groups, keywords) is `../chat.rs`;
scheduled messages are `../scheduled.rs`.

| File | Feature |
| --- | --- |
| `mod.rs` | Routes for everything here |
| `personal.rs` | A person's settings on every device: `mute`, `folders`, their side of `receipts` and `translate` |
| `categories.rs` | `categories`: ordered groups of spaces |
| `receipts.rs` | `receipts`: who has read a post, and how far |
| `translate.rs` | `translate`: through the server's AI (`../ai.rs`) and the prompt firewall |
| `export.rs` | `space_export`: a space as a signed ZIP |

**Read first:** [protocol reference: More everyday chat](../../../../docs/protocol/chat.md#more-everyday-chat-mute-folders-categories-receipts-translate-space_export-saved-2-scheduled-2-search-2);
privacy rules in [SECURITY.md](../../../../docs/SECURITY.md#read-receipts) (read receipts,
translation, space exports).

**Watch out:** encrypted spaces (`e2ee`) must never be translated or
exported by the server, and receipts there need everyone's opt-in.

**Tests:** `crates/blastfurnace-client/src/tests_parity2.rs`.
