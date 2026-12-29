// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the providers that only carry texts from apps share: Vonage,
//! Plivo, Amazon (AWS End User Messaging SMS) and SOLAPI.
//!
//! An app such as Syrup sends with `POST /v1/channels/sms/messages`; the
//! server picks a provider by the number's country (each channel's
//! `countries`, such as `["+82"]`), or the app names one (`provider`).
//! These channels take no webhooks and nobody links to them, so they are
//! never used for Blastfurnace's own reminders and digests.
//!
//! The customer brings their own account with the provider: its keys are
//! saved like every channel's, in the server's encrypted database, and
//! never shown again.

use super::*;

/// The settings every app-texts provider has, besides its own.
pub const COMMON: [&str; 4] = ["from", "numbers", "api_send", "countries"];

/// Webhooks aren't taken: answers why.
pub fn no_hooks() -> Result<()> {
    bail!("this provider only sends texts from apps; it takes no webhooks here")
}

/// What a person is told when they try to link to one of these.
pub fn no_link(name: &str) -> String {
    format!("{name} only sends texts from apps; link to another channel to hear from Blastfurnace.")
}

/// The capabilities of an app-texts provider.
pub fn caps(verified_by: &'static str, max_len: usize) -> Caps {
    Caps {
        inbound: "none",
        verified_by,
        threaded_replies: false,
        buttons: false,
        receipts: &[],
        max_len,
        window_hours: None,
    }
}

/// A calling-code prefix for `countries`: `+` and 1 to 4 digits.
pub fn good_prefix(p: &str) -> bool {
    p.strip_prefix('+').is_some_and(|d| {
        (1..=4).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()) && !d.starts_with('0')
    })
}

/// How well a channel's `countries` fit a number: the longest prefix that
/// matches, 0 for a channel with no `countries` (it takes any number),
/// and `None` when it lists countries and the number is in none of them.
pub fn fit(cfg: &Value, to: &str) -> Option<usize> {
    match cfg["countries"].as_array() {
        None => Some(0),
        Some(a) if a.is_empty() => Some(0),
        Some(a) => a
            .iter()
            .filter_map(Value::as_str)
            .filter(|p| to.starts_with(p))
            .map(str::len)
            .max(),
    }
}

/// HTTP Basic, for providers that take a key and a secret that way.
pub fn basic(user: &str, password: &str) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

/// A time in UTC: year, month, day, hour, minute, second.
pub fn utc(ms: i64) -> (i64, i64, i64, i64, i64, i64) {
    let (y, m, d) = blastfurnace_proto::projects::civil_from_days(ms.div_euclid(86_400_000));
    let s = ms.div_euclid(1000).rem_euclid(86_400);
    (y, m, d, s / 3600, s / 60 % 60, s % 60)
}

/// `2026-12-29T13:05:09Z`.
pub fn iso_seconds(ms: i64) -> String {
    let (y, mo, d, h, mi, s) = utc(ms);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_fits_the_numbers_of_its_countries() {
        let any = json!({});
        let kr = json!({"countries": ["+82"]});
        let us = json!({"countries": ["+1", "+1787"]});
        assert_eq!(fit(&any, "+821012345678"), Some(0));
        assert_eq!(fit(&kr, "+821012345678"), Some(3));
        assert_eq!(fit(&kr, "+819012345678"), None);
        assert_eq!(fit(&us, "+17875551234"), Some(5));
        assert_eq!(fit(&json!({"countries": []}), "+1"), Some(0));
        assert!(good_prefix("+81") && good_prefix("+1787"));
        assert!(
            !good_prefix("81")
                && !good_prefix("+")
                && !good_prefix("+01")
                && !good_prefix("+12345")
        );
    }

    #[test]
    fn times_are_written_in_utc() {
        // 2026-12-29 13:05:09.5 UTC.
        let ms = 1_798_549_509_500;
        assert_eq!(iso_seconds(ms), "2026-12-29T13:05:09Z");
        assert_eq!(utc(0), (1970, 1, 1, 0, 0, 0));
    }

    #[test]
    fn basic_auth_is_the_pair_in_base64() {
        assert_eq!(basic("key", "secret"), "Basic a2V5OnNlY3JldA==");
    }
}
