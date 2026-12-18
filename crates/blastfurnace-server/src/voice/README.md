# Voice, video and stages (`voice/`)

**One job:** signalling and room control for voice rooms, huddles and
stages (features `voice`, `voice.sfu`, `voice.stage`). The server carries
no media: small rooms are a WebRTC mesh it signals for; bigger rooms and
stages use an SFU the admin runs.

| File | What it holds |
| --- | --- |
| `mod.rs` | Rooms, huddles, stages, the signalling channel, ICE/TURN credentials, routes |
| `media.rs` | The pluggable SFU side: access tokens and SFU webhooks |

Rooms in shared spaces are relayed to their home: `../federation/voice.rs`.
The client's side is `crates/blastfurnace-client/src/voice.rs`.

**Read first:** [protocol reference: Voice, video and stages](../../../../docs/protocol/voice.md#voice-video-and-stages-voice-voicesfu-voicestage),
spec §8.8 and §14.10, [SECURITY.md: Voice and video calls](../../../../docs/SECURITY.md#voice-and-video-calls).

**Tests:** unit tests in both files;
`crates/blastfurnace-client/src/tests_voice.rs`.
