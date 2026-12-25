# Tuyeres: messaging channels (`tuyeres/`)

**One job:** reach people on the messaging apps they already use
(features `channels`, `channels.inbound`): Telegram, WhatsApp, LINE,
Discord, Matrix, SMS (Twilio; NTT CPaaS for urgent alerts in Japan) and email, both ways, and texts from apps (`POST /v1/channels/sms/messages`).

| File | What it holds |
| --- | --- |
| `mod.rs` | Channels, linking people, inbound webhooks, sending, the routes (start here) |
| `telegram.rs`, `whatsapp.rs`, `line.rs`, `discord.rs`, `matrix.rs`, `twilio.rs`, `ntt.rs`, `email.rs` | One provider each (`ntt.rs`: NTT CPaaS SMS in Japan, urgent alerts only, with the monthly yen cap in `mod.rs`) |

**Read first:** [protocol reference: Messaging channels](../../../../docs/protocol/integrations.md#messaging-channels-channels-channelsinbound)
and [SECURITY.md: Messaging channels](../../../../docs/SECURITY.md#messaging-channels) (webhook
signatures per provider).

**Adding a provider:** one file here, its webhook check and unit tests,
like the others.

**Tests:** unit tests in every file; end to end with `tuyere_setup` in
`crates/blastfurnace-client/src/tests.rs`.
