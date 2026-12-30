// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The signpost on BitTorrent's public DHT (BEP 44).
//!
//! The public DHT only points the way: a signpost is a small signed list of
//! Blastfurnace nodes (URLs) to join Blastfurnace's own DHT through. Everything found
//! there is still checked against its ML-DSA-signed record, so a false
//! signpost can only waste a lookup, never misdirect one.
//!
//! A server publishes its signpost only when the host turns it on
//! (`--signpost`), because that makes its address public. The key is an
//! Ed25519 key derived from the company key for this one use, and the
//! signpost key (its public half, in hex) is what others pass as
//! `--signpost-key` to find nodes through it.

use crate::{dht, Shared};
use anyhow::{Context, Result};
use blastfurnace_proto::dht::{Signpost, SIGNPOST_SALT};
use hmac::{Hmac, Mac};
use mainline::{Dht, MutableItem, SigningKey};
use std::time::Duration;

/// The Ed25519 key for this server's signpost, derived from its company key.
pub fn signing_key(company: &blastfurnace_proto::DeviceKey) -> Result<SigningKey> {
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(&company.to_secret_bytes()[..])?;
    m.update(b"blastfurnace-signpost-v1");
    let seed: [u8; 32] = m.finalize().into_bytes().into();
    Ok(SigningKey::from_bytes(&seed))
}

pub fn public_hex(k: &SigningKey) -> String {
    hex::encode(k.verifying_key().to_bytes())
}

/// The item to publish: `seq` is the time in seconds, so newer wins.
pub fn item(k: &SigningKey, nodes: Vec<String>) -> Result<MutableItem> {
    let value = Signpost { v: 1, nodes }.encode()?;
    Ok(MutableItem::new(
        k.clone(),
        &value,
        chrono_secs(),
        Some(SIGNPOST_SALT),
    ))
}

fn chrono_secs() -> i64 {
    blastfurnace_proto::now_ms() / 1000
}

/// Reads one signpost; only https (or loopback) node URLs are kept.
pub fn parse(item: &MutableItem) -> Vec<String> {
    let Ok(s) = serde_json::from_slice::<Signpost>(item.value()) else {
        return vec![];
    };
    s.nodes
        .into_iter()
        .filter(|u| u.starts_with("https://") || u.starts_with("http://127.0.0.1:"))
        .filter(|u| u.len() <= 200)
        .take(20)
        .collect()
}

pub async fn publish(
    dht: &mainline::async_dht::AsyncDht,
    k: &SigningKey,
    nodes: Vec<String>,
) -> Result<()> {
    dht.put_mutable(item(k, nodes)?, None)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

pub async fn read(dht: &mainline::async_dht::AsyncDht, key_hex: &str) -> Result<Vec<String>> {
    let key: [u8; 32] = hex::decode(key_hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("a signpost key is 32 bytes of hex"))?;
    Ok(dht
        .get_mutable_most_recent(&key, Some(SIGNPOST_SALT))
        .await
        .map(|i| parse(&i))
        .unwrap_or_default())
}

/// Every hour: read the signposts we were given (their nodes become extra
/// peers), and publish our own if the host turned it on.
pub fn spawn(srv: Shared) {
    let (on, keys) = (srv.config.signpost, srv.config.signpost_keys.clone());
    if !on && keys.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let dht = match Dht::client() {
            Ok(d) => d.as_async(),
            Err(e) => {
                crate::report!("signpost: couldn't start the DHT client: {e}");
                return;
            }
        };
        loop {
            let mut found = vec![];
            for k in &keys {
                match read(&dht, k).await {
                    Ok(n) => found.extend(n),
                    Err(e) => crate::report!("signpost {k}: {e:#}"),
                }
            }
            if !found.is_empty() {
                found.sort();
                found.dedup();
                let s2 = srv.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    s2.with_store(|s| s.meta_set("signpost_peers", &serde_json::to_string(&found)?))
                })
                .await;
                let _ = dht::refresh(&srv).await;
            }
            if on && !srv.hidden() {
                let s2 = srv.clone();
                let r =
                    tokio::task::spawn_blocking(move || -> Result<(SigningKey, Vec<String>)> {
                        s2.with_store(|s| {
                            let k = signing_key(&dht::company_key(s)?)?;
                            let mut nodes =
                                vec![s2.config.public_url.trim_end_matches('/').to_string()];
                            nodes.retain(|u| !u.is_empty());
                            nodes.extend(dht::good_contacts(s, 5)?);
                            Ok((k, nodes))
                        })
                    })
                    .await;
                if let Ok(Ok((k, nodes))) = r {
                    if let Err(e) = publish(&dht, &k, nodes).await {
                        crate::report!("signpost: couldn't publish: {e:#}");
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
    });
}

/// The signpost key to give others, if the server has a company key.
pub fn key_for(s: &blastfurnace_engine::Store) -> Result<String> {
    Ok(public_hex(&signing_key(
        &dht::company_key(s).context("no company key")?,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_and_read_on_a_private_testnet() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // A private network on this machine only: nothing reaches the public DHT.
            let net = mainline::Testnet::builder(10).build().unwrap();
            let lo = std::net::Ipv4Addr::LOCALHOST;
            let a = Dht::builder()
                .bootstrap(&net.bootstrap)
                .bind_address(lo)
                .build()
                .unwrap()
                .as_async();
            let b = Dht::builder()
                .bootstrap(&net.bootstrap)
                .bind_address(lo)
                .build()
                .unwrap()
                .as_async();
            let company = blastfurnace_proto::DeviceKey::generate();
            let k = signing_key(&company).unwrap();
            assert_eq!(public_hex(&k), public_hex(&signing_key(&company).unwrap()));
            publish(
                &a,
                &k,
                vec![
                    "https://blastfurnace.example.com".into(),
                    "ftp://nope".into(),
                ],
            )
            .await
            .unwrap();
            let got = read(&b, &public_hex(&k)).await.unwrap();
            assert_eq!(got, vec!["https://blastfurnace.example.com".to_string()]);
            // Someone else's key finds nothing.
            let other = signing_key(&blastfurnace_proto::DeviceKey::generate()).unwrap();
            assert!(read(&b, &public_hex(&other)).await.unwrap().is_empty());
        });
    }
}
