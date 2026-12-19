// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Delivery status for mail the server sent.
//!
//! The relay reports it in one of two ways: it posts a delivery status
//! notification (RFC 3464, `multipart/report; report-type=delivery-status`)
//! to the inbound webhook, or it posts JSON to `/v1/mail/status`, signed
//! the same way. Each report is matched to an outbox item by the original
//! Message-ID (else the latest mail sent to that address in the past week)
//! and recorded on it as `delivered`, `deferred`, `bounced` or
//! `complained`. A hard bounce (a permanent failure, status 5.x.x) marks
//! the address as bouncing on every space it is a stakeholder of, and
//! automatic mail (digests, notifications) to it stops; a later
//! `delivered` clears the mark. A complaint unsubscribes the address.

use super::*;

/// What the relay said about one recipient of one message.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Report {
    pub recipient: String,
    /// The Message-ID of the mail it is about, without angle brackets.
    pub message_id: Option<String>,
    /// `delivered`, `deferred`, `bounced` or `complained`.
    pub kind: String,
    /// A permanent failure.
    pub hard: bool,
    /// The status code, such as `5.1.1`.
    pub code: String,
    pub detail: String,
}

/// Field blocks of a `message/delivery-status` body: the first is about
/// the message, the rest one per recipient. Names are lower case.
fn blocks(text: &str) -> Vec<Vec<(String, String)>> {
    let mut out: Vec<Vec<(String, String)>> = vec![];
    let mut cur: Vec<(String, String)> = vec![];
    for line in text.replace("\r\n", "\n").lines() {
        if line.trim().is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else if line.starts_with([' ', '\t']) {
            if let Some(last) = cur.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            cur.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `rfc822; ann@example.net` → `ann@example.net`.
fn address(v: &str) -> String {
    v.split_once(';')
        .map_or(v, |x| x.1)
        .trim()
        .trim_matches(['<', '>'])
        .to_ascii_lowercase()
}

/// The Message-ID in a block of header fields.
fn header_message_id(text: &str) -> Option<String> {
    blocks(text)
        .into_iter()
        .next()?
        .into_iter()
        .find(|(k, _)| k == "message-id")
        .map(|(_, v)| mid(&v))
        .filter(|v| !v.is_empty())
}

/// The reports in a delivery status notification, or None when the
/// message isn't one.
pub(crate) fn read_dsn(msg: &mail_parser::Message) -> Option<Vec<Report>> {
    use mail_parser::MimeHeaders;
    let top = msg.parts.first()?.content_type()?;
    let is_report = top.ctype().eq_ignore_ascii_case("multipart")
        && top
            .subtype()
            .is_some_and(|s| s.eq_ignore_ascii_case("report"))
        && top
            .attribute("report-type")
            .is_some_and(|t| t.eq_ignore_ascii_case("delivery-status"));
    if !is_report {
        return None;
    }
    let mut status = None;
    let mut original = None;
    for p in msg.parts.iter().skip(1) {
        let Some(ct) = p.content_type() else { continue };
        let sub = ct.subtype().unwrap_or("").to_ascii_lowercase();
        match (ct.ctype().to_ascii_lowercase().as_str(), sub.as_str()) {
            ("message", "delivery-status" | "global-delivery-status") => {
                status = Some(String::from_utf8_lossy(p.contents()).into_owned());
            }
            ("message", "rfc822" | "global") | ("text", "rfc822-headers") if original.is_none() => {
                original = match &p.body {
                    mail_parser::PartType::Message(m) => m.message_id().map(mid),
                    _ => None,
                }
                .or_else(|| header_message_id(&String::from_utf8_lossy(p.contents())));
            }
            _ => {}
        }
    }
    let status = status?;
    let mut out = vec![];
    for b in blocks(&status).into_iter().skip(1) {
        let get = |k: &str| {
            b.iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let recipient = address(&match get("final-recipient") {
            r if r.is_empty() => get("original-recipient"),
            r => r,
        });
        if recipient.is_empty() {
            continue;
        }
        let action = get("action").to_ascii_lowercase();
        let code = get("status")
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        let kind = match action.as_str() {
            "delivered" | "relayed" | "expanded" => "delivered",
            "failed" => "bounced",
            "delayed" => "deferred",
            _ => continue,
        };
        out.push(Report {
            recipient,
            message_id: original.clone(),
            kind: kind.into(),
            hard: kind == "bounced" && !code.starts_with('4'),
            code,
            detail: address_free(&get("diagnostic-code")),
        });
    }
    Some(out)
}

/// A diagnostic, tidied: `smtp; 550 5.1.1 …` → `550 5.1.1 …`.
fn address_free(v: &str) -> String {
    let v = v.split_once(';').map_or(v, |x| x.1);
    tidy(v).chars().take(300).collect()
}

/// Reads the JSON a relay posts to `/v1/mail/status`: one report, a list,
/// or `{events: [...]}`.
fn read_json(v: &Value) -> Vec<Report> {
    let list: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) if o.contains_key("events") => {
            v["events"].as_array().into_iter().flatten().collect()
        }
        Value::Object(_) => vec![v],
        _ => vec![],
    };
    let mut out = vec![];
    for e in list.into_iter().take(1000) {
        let text = |k: &str| e[k].as_str().unwrap_or("").trim().to_string();
        let first = |ks: &[&str]| {
            ks.iter()
                .map(|k| text(k))
                .find(|x| !x.is_empty())
                .unwrap_or_default()
        };
        let status = first(&["status", "event", "type"]).to_ascii_lowercase();
        let code = first(&["code", "status_code", "enhanced_code"]);
        let bounce_type = first(&["bounce_type", "bounce"]).to_ascii_lowercase();
        let kind = match status.as_str() {
            "delivered" | "delivery" | "sent" => "delivered",
            "bounced" | "bounce" | "failed" | "rejected" | "dropped" => "bounced",
            "deferred" | "delayed" | "soft_bounce" => "deferred",
            "complained" | "complaint" | "spam" | "spamreport" => "complained",
            _ => continue,
        };
        let soft = matches!(bounce_type.as_str(), "soft" | "transient" | "temporary")
            || code.starts_with('4');
        let recipient = crate::tuyeres::email::address_of(&first(&["recipient", "to", "email"]));
        let message_id =
            Some(mid(&first(&["message_id", "message-id", "messageid"]))).filter(|m| !m.is_empty());
        if recipient.is_empty() && message_id.is_none() {
            continue;
        }
        out.push(Report {
            recipient: recipient.to_ascii_lowercase(),
            message_id,
            kind: kind.into(),
            hard: kind == "bounced" && !soft,
            code: code.chars().take(20).collect(),
            detail: tidy(&first(&["diagnostic", "reason", "description", "detail"]))
                .chars()
                .take(300)
                .collect(),
        });
    }
    out
}

/// Records reports on the outbox items they are about. Answers the
/// webhook's result.
pub(super) fn record(s: &Store, reports: &[Report]) -> Result<Value> {
    let now = now_ms();
    let (mut updated, mut bouncing) = (0, vec![]);
    for r in reports {
        let by_id: Option<(String, String)> = match &r.message_id {
            Some(m) => s
                .conn()
                .query_row(
                    "SELECT id, to_addr FROM srv_mail_outbox WHERE message_id = ?1",
                    [m],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .optional()?,
            None => None,
        };
        let item = match by_id {
            Some(x) => Some(x),
            None if !r.recipient.is_empty() => s
                .conn()
                .query_row(
                    "SELECT id, to_addr FROM srv_mail_outbox WHERE to_addr = ?1 AND status = 'sent' AND updated_at > ?2
                     ORDER BY updated_at DESC, rowid DESC LIMIT 1",
                    params![r.recipient, now - 7 * 86_400_000],
                    |x| Ok((x.get(0)?, x.get(1)?)),
                )
                .optional()?,
            None => None,
        };
        let to = item
            .as_ref()
            .map(|x| x.1.clone())
            .unwrap_or_else(|| r.recipient.clone());
        if let Some((id, _)) = &item {
            // A delay doesn't hide a final answer.
            updated += s.conn().execute(
                "UPDATE srv_mail_outbox SET delivery = ?2, delivery_code = ?3, delivery_detail = ?4, delivery_at = ?5
                 WHERE id = ?1 AND NOT (?2 = 'deferred' AND coalesce(delivery, '') IN ('delivered', 'bounced', 'complained'))",
                params![id, r.kind, Some(&r.code).filter(|c| !c.is_empty()), Some(&r.detail).filter(|d| !d.is_empty()), now],
            )?;
        }
        if to.is_empty() {
            continue;
        }
        match r.kind.as_str() {
            "bounced" if r.hard => {
                crate::onboarding::invites::suppress(s, &to, "bounced")?;
                let why = [r.code.as_str(), r.detail.as_str()]
                    .iter()
                    .filter(|x| !x.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                let n = s.conn().execute(
                    "UPDATE srv_mail_stakeholders SET bouncing_at = coalesce(bouncing_at, ?2), bounce_reason = ?3 WHERE email = ?1",
                    params![to, now, if why.is_empty() { "bounced".to_string() } else { why }],
                )?;
                if n > 0 && !bouncing.contains(&to) {
                    db::audit(s, "relay", "stakeholder_bouncing", &to)?;
                    bouncing.push(to.clone());
                }
            }
            "delivered" => {
                crate::onboarding::invites::delivered(s, &to)?;
                s.conn().execute(
                    "UPDATE srv_mail_stakeholders SET bouncing_at = NULL, bounce_reason = NULL WHERE email = ?1",
                    [&to],
                )?;
            }
            "complained" => {
                crate::onboarding::invites::suppress(s, &to, "complained")?;
                unsubscribe::by_address(s, &to, "complaint")?;
            }
            _ => {}
        }
    }
    Ok(
        json!({"accepted": true, "action": "delivery_status", "reports": reports.len(),
        "updated": updated, "bouncing": bouncing}),
    )
}

pub(super) fn routes() -> Router<Shared> {
    Router::new().route("/v1/mail/status", post(status_route))
}

/// The relay's JSON status callback, signed as the inbound webhook.
fn status(srv: &Shared, h: &HeaderMap, body: &[u8]) -> Result<(StatusCode, Value)> {
    let (st, secret) = srv.with_store(|s| {
        Ok((
            settings(s),
            crate::tuyeres::email_channel(srv, s)?.map(|(_, k)| k),
        ))
    })?;
    let Some(secret) = secret.filter(|k| !k.is_empty() && !st.domain.is_empty()) else {
        return Ok((
            StatusCode::NOT_FOUND,
            json!({"error": "not found: project mail isn't set up on this server"}),
        ));
    };
    if !signed(&secret, h, body) {
        return Ok((
            StatusCode::UNAUTHORIZED,
            json!({"error": "unauthorized: the signature doesn't match"}),
        ));
    }
    if body.len() > 4 * 1024 * 1024 {
        return Ok((StatusCode::PAYLOAD_TOO_LARGE, json!({"error": "too big"})));
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return Ok((
            StatusCode::BAD_REQUEST,
            json!({"accepted": false, "reason": "malformed", "error": "malformed: that isn't JSON"}),
        ));
    };
    let reports = read_json(&v);
    let out = srv.with_store(|s| record(s, &reports))?;
    Ok((StatusCode::OK, out))
}

async fn status_route(State(srv): State<Shared>, h: HeaderMap, body: Bytes) -> Response {
    let s2 = srv.clone();
    match blocking(move || status(&s2, &h, &body)).await {
        Ok((code, v)) => (code, Json(v)).into_response(),
        Err(e) => {
            crate::report!("mail: status: {}", e.1);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "the server couldn't take that report; try again later"})),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_dsn() {
        let raw = "From: Mail Delivery System <MAILER-DAEMON@mx.example.com>\r\nTo: bounces@mail.example.com\r\nSubject: Undelivered Mail Returned to Sender\r\nAuto-Submitted: auto-replied\r\nMIME-Version: 1.0\r\nContent-Type: multipart/report; report-type=delivery-status; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSorry.\r\n--b\r\nContent-Type: message/delivery-status\r\n\r\nReporting-MTA: dns; mx.example.com\r\n\r\nFinal-Recipient: rfc822; Ann@Example.net\r\nAction: failed\r\nStatus: 5.1.1\r\nDiagnostic-Code: smtp; 550 5.1.1 <ann@example.net>:\r\n  user unknown\r\n--b\r\nContent-Type: text/rfc822-headers\r\n\r\nFrom: furnace@mail.example.com\r\nMessage-ID: <mo_1@mail.example.com>\r\nSubject: digest\r\n--b--\r\n";
        let m = parse_raw(raw.as_bytes(), &[], "").unwrap();
        let r = m.dsn.unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].recipient, "ann@example.net");
        assert_eq!(r[0].kind, "bounced");
        assert!(r[0].hard);
        assert_eq!(r[0].code, "5.1.1");
        assert_eq!(r[0].message_id.as_deref(), Some("mo_1@mail.example.com"));
        assert!(r[0].detail.contains("user unknown"), "{}", r[0].detail);
        // Ordinary mail isn't a report.
        let plain = "From: a@example.net\r\nTo: b@example.net\r\nSubject: hi\r\n\r\nhi\r\n";
        assert!(parse_raw(plain.as_bytes(), &[], "").unwrap().dsn.is_none());
    }

    #[test]
    fn reads_json_status() {
        let r = read_json(&json!({"events": [
            {"status": "delivered", "message_id": "<mo_2@x.example>", "recipient": "a@example.net"},
            {"event": "bounce", "bounce_type": "soft", "message_id": "mo_3@x.example", "to": "B <b@example.net>"},
            {"status": "bounced", "code": "5.1.1", "recipient": "c@example.net"},
            {"status": "opened", "recipient": "d@example.net"}
        ]}));
        assert_eq!(r.len(), 3);
        assert_eq!(
            (r[0].kind.as_str(), r[0].message_id.as_deref()),
            ("delivered", Some("mo_2@x.example"))
        );
        assert_eq!(
            (r[1].kind.as_str(), r[1].hard, r[1].recipient.as_str()),
            ("bounced", false, "b@example.net")
        );
        assert!(r[2].hard);
    }
}
