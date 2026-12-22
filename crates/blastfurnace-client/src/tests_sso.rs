// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! End to end: single sign-on through a stand-in OpenID Connect provider
//! (`signin.sso`), and accounts made and switched off over SCIM (`scim`).

use crate::tests::{client, err, http, ok, start_server, tiny_server};
use aws_lc_rs::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const PW: &str = "correct horse battery";

fn b64(d: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(d)
}

/// What the stand-in provider signs next, and what the last sign-in sent.
#[derive(Default)]
struct Idp {
    nonce: String,
    challenge: String,
    sub: String,
    email: String,
    /// Sign with this nonce instead (a token from another sign-in).
    wrong_nonce: bool,
}

struct Stand {
    url: String,
    idp: Arc<Mutex<Idp>>,
}

/// An OpenID Connect provider: discovery, keys, and a token endpoint that
/// checks the client's secret and the PKCE verifier.
fn provider() -> Stand {
    let rng = aws_lc_rs::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let key = Arc::new(
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap(),
    );
    let idp = Arc::new(Mutex::new(Idp::default()));
    let base = Arc::new(Mutex::new(String::new()));
    let (k, i, b) = (key.clone(), idp.clone(), base.clone());
    let url = tiny_server(Arc::new(
        move |method: &str, path: &str, h: &HashMap<String, String>, body: &[u8]| {
            let me = b.lock().unwrap().clone();
            match (method, path) {
                ("GET", "/.well-known/openid-configuration") => (
                    200,
                    vec![],
                    json!({"issuer": me, "authorization_endpoint": format!("{me}/authorize"),
                           "token_endpoint": format!("{me}/token"), "jwks_uri": format!("{me}/jwks")})
                    .to_string(),
                ),
                ("GET", "/jwks") => {
                    let p = k.public_key().as_ref();
                    (
                        200,
                        vec![],
                        json!({"keys": [{"kty": "EC", "crv": "P-256", "kid": "k1",
                                         "x": b64(&p[1..33]), "y": b64(&p[33..65])}]})
                        .to_string(),
                    )
                }
                ("POST", "/token") => {
                    let form: HashMap<String, String> = reqwest::Url::parse(&format!(
                        "http://x/?{}",
                        String::from_utf8_lossy(body)
                    ))
                    .unwrap()
                    .query_pairs()
                    .into_owned()
                    .collect();
                    let st = i.lock().unwrap();
                    let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bf-client:idp-test-secret"));
                    if h.get("authorization") != Some(&basic) {
                        return (401, vec![], json!({"error": "invalid_client"}).to_string());
                    }
                    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                    use sha2::Digest;
                    if b64(&sha2::Sha256::digest(verifier.as_bytes())) != st.challenge {
                        return (400, vec![], json!({"error": "invalid_grant"}).to_string());
                    }
                    let now = blastfurnace_proto::now_ms() / 1000;
                    let head = b64(br#"{"alg":"ES256","kid":"k1","typ":"JWT"}"#);
                    let claims = json!({"iss": me, "aud": "bf-client", "sub": st.sub, "exp": now + 300,
                        "iat": now, "email": st.email, "email_verified": true, "name": "Ken Sato",
                        "nonce": if st.wrong_nonce { "another".to_string() } else { st.nonce.clone() }});
                    let body = b64(claims.to_string().as_bytes());
                    let rng = aws_lc_rs::rand::SystemRandom::new();
                    let sig = k.sign(&rng, format!("{head}.{body}").as_bytes()).unwrap();
                    (
                        200,
                        vec![],
                        json!({"id_token": format!("{head}.{body}.{}", b64(sig.as_ref())),
                               "access_token": "x", "token_type": "Bearer"})
                        .to_string(),
                    )
                }
                _ => (404, vec![], "{}".into()),
            }
        },
    ));
    *base.lock().unwrap() = url.clone();
    Stand { url, idp }
}

/// Plays the browser: reads the provider address the server made, and
/// comes back to the callback with a code. Answers the page's text.
fn browser(stand: &Stand, start: &Value, server: &str) -> String {
    let u = reqwest::Url::parse(start["url"].as_str().unwrap()).unwrap();
    let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["client_id"], "bf-client");
    {
        let mut st = stand.idp.lock().unwrap();
        st.nonce = q["nonce"].clone();
        st.challenge = q["code_challenge"].clone();
    }
    http()
        .get(format!("{server}/v1/signin/sso/callback"))
        .query(&[("code", "c1"), ("state", q["state"].as_str())])
        .send()
        .unwrap()
        .text()
        .unwrap()
}

#[test]
fn single_sign_on_and_scim_make_and_end_accounts() {
    let (url, _sd) = start_server();
    let stand = provider();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": PW}),
    );
    let set = ok(
        &aiko,
        json!({"action": "sso_settings", "providers": [{"id": "corp", "name": "Corp ID", "issuer": stand.url,
            "client_id": "bf-client", "client_secret": "idp-test-secret", "domains": ["example.com"], "provision": true}]}),
    );
    assert_eq!(set["providers"][0]["has_secret"], true);
    assert!(set["providers"][0].get("client_secret").is_none());
    assert!(set["redirect_uri"]
        .as_str()
        .unwrap()
        .ends_with("/v1/signin/sso/callback"));
    // Saving again without the secret keeps it.
    ok(
        &aiko,
        json!({"action": "sso_settings", "providers": [{"id": "corp", "name": "Corp ID", "issuer": stand.url,
            "client_id": "bf-client", "domains": ["example.com"], "provision": true}]}),
    );

    // Ken signs in through the provider: an account is made for him and
    // the app signs in with the ticket alone.
    {
        let mut st = stand.idp.lock().unwrap();
        st.sub = "u-ken".into();
        st.email = "ken@example.com".into();
    }
    let kdir = tempfile::tempdir().unwrap();
    let ken = client(&kdir, "ken");
    let list = ok(&ken, json!({"action": "sso_providers", "server": url}));
    assert_eq!(list, json!([{"id": "corp", "name": "Corp ID"}]));
    let start = ok(
        &ken,
        json!({"action": "sso_start", "server": url, "provider": "corp"}),
    );
    assert_eq!(
        ok(&ken, json!({"action": "sso_finish", "server": url}))["pending"],
        true
    );
    let page = browser(&stand, &start, &url);
    assert!(page.contains("You're signed in"), "{page}");
    let t = ok(&ken, json!({"action": "sso_finish", "server": url}));
    assert_eq!(t["sso"], true);
    assert_eq!(
        t["accounts"],
        json!([{"handle": "ken", "name": "Ken Sato"}])
    );
    ok(
        &ken,
        json!({"action": "sign_in", "server": url, "ticket": t["ticket"]}),
    );
    assert_eq!(ken.require_session().unwrap().handle, "ken");
    // Collected once; the code can't be used again.
    err(&ken, json!({"action": "sso_finish", "server": url}));
    let again = browser(&stand, &start, &url);
    assert!(again.contains("already finished"), "{again}");

    // A token minted for another sign-in is refused.
    stand.idp.lock().unwrap().wrong_nonce = true;
    let start = ok(
        &ken,
        json!({"action": "sso_start", "server": url, "provider": "corp"}),
    );
    let page = browser(&stand, &start, &url);
    assert!(page.contains("another sign-in"), "{page}");
    let e = err(&ken, json!({"action": "sso_finish", "server": url}));
    assert!(e.to_string().contains("another sign-in"), "{e}");
    stand.idp.lock().unwrap().wrong_nonce = false;

    // A password sign-in with an SSO ticket for someone else's account fails.
    let start = ok(
        &ken,
        json!({"action": "sso_start", "server": url, "provider": "corp"}),
    );
    browser(&stand, &start, &url);
    let t = ok(&ken, json!({"action": "sso_finish", "server": url}));
    let e = err(
        &ken,
        json!({"action": "sign_in", "server": url, "handle": "aiko", "ticket": t["ticket"]}),
    );
    assert!(e.to_string().contains("isn't linked"), "{e}");

    // SCIM: only admins make tokens; the provider makes and ends accounts.
    err(&ken, json!({"action": "scim_token_create", "name": "Corp"}));
    let tok = ok(
        &aiko,
        json!({"action": "scim_token_create", "name": "Corp"}),
    );
    let scim = tok["token"].as_str().unwrap().to_string();
    let h = http();
    let call = |m: reqwest::Method, path: &str, body: Option<Value>, auth: bool| -> (u16, Value) {
        let mut r = h.request(m, format!("{url}/scim/v2{path}"));
        if auth {
            r = r.bearer_auth(&scim);
        }
        if let Some(b) = body {
            r = r
                .header("content-type", "application/scim+json")
                .body(b.to_string());
        }
        let r = r.send().unwrap();
        let s = r.status().as_u16();
        (s, r.json().unwrap_or(Value::Null))
    };
    assert_eq!(call(reqwest::Method::GET, "/Users", None, false).0, 401);
    let (s, rin) = call(
        reqwest::Method::POST,
        "/Users",
        Some(
            json!({"schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"], "userName": "rin@example.com",
                    "name": {"givenName": "Rin", "familyName": "Ito"}, "externalId": "e-rin", "active": true}),
        ),
        true,
    );
    assert_eq!(s, 201, "{rin}");
    assert_eq!(rin["displayName"], "Rin Ito");
    assert_eq!(rin["urn:blastfurnace:scim:user"]["handle"], "rin");
    let (s, _) = call(
        reqwest::Method::POST,
        "/Users",
        Some(json!({"userName": "rin@example.com"})),
        true,
    );
    assert_eq!(s, 409);
    let (_, found) = call(
        reqwest::Method::GET,
        "/Users?filter=userName%20eq%20%22ken%40example.com%22",
        None,
        true,
    );
    assert_eq!(found["totalResults"], 1, "{found}");
    let ken_id = found["Resources"][0]["id"].as_str().unwrap().to_string();
    // Switching Ken off ends his sessions at once.
    let (s, off) = call(
        reqwest::Method::PATCH,
        &format!("/Users/{ken_id}"),
        Some(
            json!({"schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
                    "Operations": [{"op": "Replace", "path": "active", "value": "False"}]}),
        ),
        true,
    );
    assert_eq!(s, 200, "{off}");
    assert_eq!(off["active"], false);
    err(&ken, json!({"action": "devices"}));
    // And he can't sign in through the provider either.
    let start = ok(
        &ken,
        json!({"action": "sso_start", "server": url, "provider": "corp"}),
    );
    browser(&stand, &start, &url);
    let t = ok(&ken, json!({"action": "sso_finish", "server": url}));
    assert_eq!(t["accounts"], json!([]));
    // Removing Rin switches her off; the row stays.
    let rid = rin["id"].as_str().unwrap();
    assert_eq!(
        call(
            reqwest::Method::DELETE,
            &format!("/Users/{rid}"),
            None,
            true
        )
        .0,
        204
    );
    assert_eq!(
        call(reqwest::Method::GET, &format!("/Users/{rid}"), None, true).1["active"],
        false
    );
    let list = ok(&aiko, json!({"action": "scim_tokens"}));
    let id = list[0]["id"].as_str().unwrap();
    ok(&aiko, json!({"action": "scim_token_remove", "id": id}));
    assert_eq!(call(reqwest::Method::GET, "/Users", None, true).0, 401);
}
