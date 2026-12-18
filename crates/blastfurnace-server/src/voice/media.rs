// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pluggable media for voice rooms. Blastfurnace carries no audio or video
//! itself: small rooms are a WebRTC mesh it only signals for, larger rooms
//! and stages use an SFU the server admin runs. This file holds what the
//! server needs to hand clients to reach either:
//!
//! - [`Sfu`], the adapter interface, and [`LiveKit`], an adapter that mints
//!   LiveKit-compatible room access tokens (JWT, HS256) and checks LiveKit's
//!   webhooks. Claim names follow LiveKit's "Tokens & grants" reference
//!   (<https://docs.livekit.io/frontends/reference/tokens-grants/>): `iss`
//!   is the API key, `sub` the participant identity, `nbf`/`exp` the
//!   validity, `name` and `metadata` the participant's, and `video` the
//!   grant (`roomJoin`, `room`, `canPublish`, `canSubscribe`,
//!   `canPublishData`, `canPublishSources` from `camera`, `microphone`,
//!   `screen_share`, `screen_share_audio`, `roomAdmin`, `hidden`). Webhooks
//!   carry a JWT in `Authorization` whose `sha256` claim is the base64
//!   SHA-256 of the body (<https://docs.livekit.io/home/server/webhooks/>).
//! - Time-limited TURN credentials in the form of
//!   draft-uberti-behave-turn-rest-00 (coturn's `use-auth-secret`): the
//!   username is `expiry:user` and the password is base64(HMAC-SHA1(secret,
//!   username)).

use anyhow::{anyhow, ensure, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Seconds of clock difference allowed when checking a token.
const LEEWAY: i64 = 60;

/// A JSON Web Token signed with HMAC-SHA256 (RFC 7519, RFC 7515).
pub fn jwt_hs256(claims: &Value, secret: &[u8]) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap_or_default());
    let input = format!("{header}.{body}");
    let mut m = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    m.update(input.as_bytes());
    format!(
        "{input}.{}",
        URL_SAFE_NO_PAD.encode(m.finalize().into_bytes())
    )
}

/// Checks an HS256 token's signature and times; returns its claims.
pub fn jwt_verify_hs256(token: &str, secret: &[u8], now_s: i64) -> Result<Value> {
    let mut parts = token.trim().split('.');
    let (Some(h), Some(b), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(anyhow!("unauthorized: not a JWT"));
    };
    let header: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(h)
            .context("unauthorized: bad JWT header")?,
    )
    .context("unauthorized: bad JWT header")?;
    ensure!(
        header["alg"] == "HS256",
        "unauthorized: the JWT isn't HS256"
    );
    let sig = URL_SAFE_NO_PAD
        .decode(sig)
        .context("unauthorized: bad JWT signature")?;
    let mut m = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    m.update(format!("{h}.{b}").as_bytes());
    m.verify_slice(&sig)
        .map_err(|_| anyhow!("unauthorized: the JWT's signature doesn't match"))?;
    let claims: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(b)
            .context("unauthorized: bad JWT claims")?,
    )
    .context("unauthorized: bad JWT claims")?;
    if let Some(exp) = claims["exp"].as_i64() {
        ensure!(now_s <= exp + LEEWAY, "unauthorized: the JWT has expired");
    }
    if let Some(nbf) = claims["nbf"].as_i64() {
        ensure!(
            now_s + LEEWAY >= nbf,
            "unauthorized: the JWT isn't valid yet"
        );
    }
    Ok(claims)
}

/// What a participant may do in an SFU room.
#[derive(Debug, Clone, PartialEq)]
pub struct Grant {
    /// The SFU's room name (`bf_` and the Blastfurnace room id).
    pub room: String,
    /// The participant's account id.
    pub identity: String,
    pub name: String,
    /// JSON the other participants see: `{space, room, role}`.
    pub metadata: String,
    pub microphone: bool,
    pub camera: bool,
    pub screen: bool,
    /// Moderators may manage the room on the SFU.
    pub admin: bool,
}

impl Grant {
    fn sources(&self) -> Vec<&'static str> {
        let mut v = vec![];
        if self.camera {
            v.push("camera");
        }
        if self.microphone {
            v.push("microphone");
        }
        if self.screen {
            v.push("screen_share");
            v.push("screen_share_audio");
        }
        v
    }
}

/// A recording the SFU finished, from its webhook.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    /// The SFU's room name.
    pub room: String,
    pub url: String,
    pub id: String,
}

/// The SFU adapter interface. An adapter turns grants into the SFU's access
/// tokens, checks the SFU's webhooks and builds its admin calls; it never
/// carries media itself.
pub trait Sfu: Send + Sync {
    /// `livekit`, say.
    fn kind(&self) -> &'static str;
    /// Where clients connect, as the admin gave it.
    fn url(&self) -> &str;
    /// A room access token valid from `now_s` for `ttl_s` seconds.
    fn token(&self, g: &Grant, now_s: i64, ttl_s: i64) -> String;
    /// Checks a webhook delivery and returns its event.
    fn webhook(&self, authorization: &str, body: &[u8], now_s: i64) -> Result<Value>;
    /// The recordings a webhook event reports finished.
    fn recordings(&self, event: &Value) -> Vec<Recording>;
    /// An admin request that changes a participant's rights in place:
    /// `(url, bearer token, JSON body)`.
    fn update_participant(&self, g: &Grant, now_s: i64) -> (String, String, Value);
    /// An admin request that removes a participant from the SFU room.
    fn remove_participant(&self, room: &str, identity: &str, now_s: i64)
        -> (String, String, Value);
}

/// A LiveKit (or LiveKit-compatible) SFU.
pub struct LiveKit {
    pub url: String,
    pub api_key: String,
    pub api_secret: String,
}

impl LiveKit {
    /// The HTTP base of the server API (`wss://` becomes `https://`).
    fn api_base(&self) -> String {
        let u = self.url.trim_end_matches('/');
        if let Some(r) = u.strip_prefix("wss://") {
            format!("https://{r}")
        } else if let Some(r) = u.strip_prefix("ws://") {
            format!("http://{r}")
        } else {
            u.to_string()
        }
    }

    fn admin_token(&self, room: &str, now_s: i64) -> String {
        jwt_hs256(
            &json!({"iss": self.api_key, "sub": "blastfurnace", "nbf": now_s, "exp": now_s + 300,
                    "video": {"room": room, "roomAdmin": true}}),
            self.api_secret.as_bytes(),
        )
    }
}

impl Sfu for LiveKit {
    fn kind(&self) -> &'static str {
        "livekit"
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn token(&self, g: &Grant, now_s: i64, ttl_s: i64) -> String {
        let sources = g.sources();
        let publish = !sources.is_empty();
        let claims = json!({
            "iss": self.api_key,
            "sub": g.identity,
            "jti": g.identity,
            "nbf": now_s,
            "exp": now_s + ttl_s,
            "name": g.name,
            "metadata": g.metadata,
            "video": {
                "room": g.room,
                "roomJoin": true,
                "roomAdmin": g.admin,
                "canSubscribe": true,
                "canPublish": publish,
                "canPublishData": true,
                "canPublishSources": sources,
                "canUpdateOwnMetadata": false,
                "hidden": false,
            },
        });
        jwt_hs256(&claims, self.api_secret.as_bytes())
    }

    fn webhook(&self, authorization: &str, body: &[u8], now_s: i64) -> Result<Value> {
        let token = authorization
            .trim()
            .strip_prefix("Bearer ")
            .unwrap_or(authorization.trim());
        let claims = jwt_verify_hs256(token, self.api_secret.as_bytes(), now_s)?;
        // A token with no end would be good for ever: one seen once could
        // be sent again at any time.
        ensure!(
            claims["exp"].is_i64(),
            "unauthorized: the webhook's token has no expiry"
        );
        ensure!(
            claims["iss"] == self.api_key.as_str(),
            "unauthorized: the webhook was signed with another API key"
        );
        let want = STANDARD.encode(Sha256::digest(body));
        ensure!(
            claims["sha256"].as_str() == Some(want.as_str()),
            "unauthorized: the webhook's body doesn't match its signature"
        );
        serde_json::from_slice(body).context("invalid: the webhook isn't JSON")
    }

    fn recordings(&self, event: &Value) -> Vec<Recording> {
        if event["event"] != "egress_ended" {
            return vec![];
        }
        let e = &event["egressInfo"];
        let room = e["roomName"].as_str().unwrap_or("").to_string();
        let id = e["egressId"].as_str().unwrap_or("").to_string();
        let mut urls: Vec<String> = vec![];
        for f in e["fileResults"].as_array().into_iter().flatten() {
            if let Some(l) = f["location"].as_str() {
                urls.push(l.to_string());
            }
        }
        if let Some(l) = e["file"]["location"].as_str() {
            urls.push(l.to_string());
        }
        for f in e["segmentResults"].as_array().into_iter().flatten() {
            if let Some(l) = f["playlistLocation"].as_str() {
                urls.push(l.to_string());
            }
        }
        urls.dedup();
        urls.into_iter()
            .filter(|u| !u.is_empty())
            .map(|url| Recording {
                room: room.clone(),
                url,
                id: id.clone(),
            })
            .collect()
    }

    fn update_participant(&self, g: &Grant, now_s: i64) -> (String, String, Value) {
        let sources: Vec<String> = g.sources().iter().map(|s| s.to_uppercase()).collect();
        (
            format!(
                "{}/twirp/livekit.RoomService/UpdateParticipant",
                self.api_base()
            ),
            self.admin_token(&g.room, now_s),
            json!({"room": g.room, "identity": g.identity, "permission": {
                "canSubscribe": true, "canPublish": !sources.is_empty(), "canPublishData": true,
                "canPublishSources": sources}}),
        )
    }

    fn remove_participant(
        &self,
        room: &str,
        identity: &str,
        now_s: i64,
    ) -> (String, String, Value) {
        (
            format!(
                "{}/twirp/livekit.RoomService/RemoveParticipant",
                self.api_base()
            ),
            self.admin_token(room, now_s),
            json!({"room": room, "identity": identity}),
        )
    }
}

/// Time-limited TURN credentials (draft-uberti-behave-turn-rest-00 §2.2):
/// `(username, password, expires_at_s)`.
pub fn turn_credentials(
    secret: &[u8],
    user: &str,
    now_s: i64,
    ttl_s: i64,
) -> (String, String, i64) {
    let expires = now_s + ttl_s;
    let username = format!("{expires}:{user}");
    let mut m = Hmac::<sha1::Sha1>::new_from_slice(secret).expect("HMAC takes any key length");
    m.update(username.as_bytes());
    (
        username,
        STANDARD.encode(m.finalize().into_bytes()),
        expires,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lk() -> LiveKit {
        // Built at runtime: not a real key.
        LiveKit {
            url: "wss://sfu.example.test".into(),
            api_key: format!("TEST{}", "KEY"),
            api_secret: "s".repeat(32),
        }
    }

    #[test]
    fn livekit_token_has_the_documented_claims() {
        let g = Grant {
            room: "bf_vr_1".into(),
            identity: "a_ken".into(),
            name: "Ken".into(),
            metadata: "{}".into(),
            microphone: true,
            camera: false,
            screen: true,
            admin: false,
        };
        let t = lk().token(&g, 1_000_000, 3600);
        let c = jwt_verify_hs256(&t, "s".repeat(32).as_bytes(), 1_000_010).unwrap();
        assert_eq!(c["iss"], "TESTKEY");
        assert_eq!(c["sub"], "a_ken");
        assert_eq!(c["nbf"], 1_000_000);
        assert_eq!(c["exp"], 1_003_600);
        assert_eq!(c["name"], "Ken");
        assert_eq!(c["video"]["room"], "bf_vr_1");
        assert_eq!(c["video"]["roomJoin"], true);
        assert_eq!(c["video"]["canPublish"], true);
        assert_eq!(
            c["video"]["canPublishSources"],
            json!(["microphone", "screen_share", "screen_share_audio"])
        );
        // Wrong key, expired, tampered: refused.
        assert!(jwt_verify_hs256(&t, b"other", 1_000_010).is_err());
        assert!(jwt_verify_hs256(&t, "s".repeat(32).as_bytes(), 1_010_000).is_err());
        let mut parts: Vec<&str> = t.split('.').collect();
        let forged = URL_SAFE_NO_PAD.encode(br#"{"sub":"a_admin"}"#);
        parts[1] = &forged;
        assert!(jwt_verify_hs256(&parts.join("."), "s".repeat(32).as_bytes(), 1_000_010).is_err());
        // An audience member publishes nothing.
        let quiet = Grant {
            microphone: false,
            screen: false,
            ..g
        };
        let c = jwt_verify_hs256(&lk().token(&quiet, 5, 60), "s".repeat(32).as_bytes(), 5).unwrap();
        assert_eq!(c["video"]["canPublish"], false);
        assert_eq!(c["video"]["canPublishSources"], json!([]));
    }

    #[test]
    fn livekit_webhooks_are_checked() {
        let l = lk();
        let body = br#"{"event":"egress_ended","egressInfo":{"egressId":"EG_1","roomName":"bf_vr_1","fileResults":[{"location":"https://files.example.test/r.mp4"}]}}"#;
        let sum = STANDARD.encode(Sha256::digest(body));
        let auth = jwt_hs256(
            &json!({"iss": "TESTKEY", "nbf": 100, "exp": 700, "sha256": sum}),
            l.api_secret.as_bytes(),
        );
        let ev = l.webhook(&auth, body, 200).unwrap();
        let r = l.recordings(&ev);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].room, "bf_vr_1");
        assert_eq!(r[0].url, "https://files.example.test/r.mp4");
        assert!(l.webhook(&auth, b"{\"event\":\"x\"}", 200).is_err());
        let other = jwt_hs256(
            &json!({"iss": "OTHER", "sha256": STANDARD.encode(Sha256::digest(body))}),
            l.api_secret.as_bytes(),
        );
        assert!(l.webhook(&other, body, 200).is_err());
        // Without an expiry, or past it: refused.
        let forever = jwt_hs256(
            &json!({"iss": "TESTKEY", "sha256": sum}),
            l.api_secret.as_bytes(),
        );
        assert!(l.webhook(&forever, body, 200).is_err());
        assert!(l.webhook(&auth, body, 100_000).is_err());
        let (url, _, b) = l.remove_participant("bf_vr_1", "a_ken", 200);
        assert_eq!(
            url,
            "https://sfu.example.test/twirp/livekit.RoomService/RemoveParticipant"
        );
        assert_eq!(b["identity"], "a_ken");
    }

    #[test]
    fn turn_rest_credentials() {
        let (u, p, exp) = turn_credentials(b"turnsecret", "a_ken", 1_700_000_000, 86_400);
        assert_eq!(u, "1700086400:a_ken");
        assert_eq!(exp, 1_700_086_400);
        let mut m = Hmac::<sha1::Sha1>::new_from_slice(b"turnsecret").unwrap();
        m.update(u.as_bytes());
        assert_eq!(p, STANDARD.encode(m.finalize().into_bytes()));
        assert_eq!(STANDARD.decode(&p).unwrap().len(), 20);
    }
}
