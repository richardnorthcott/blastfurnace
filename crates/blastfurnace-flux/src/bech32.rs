// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bech32 (BIP-173), as NIP-19 uses it for `npub`, `nsec` and `note`.
//! Only the plain 32-byte forms are needed here, not the TLV ones.

use anyhow::{bail, ensure, Result};

const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const GEN: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];

fn polymod(values: &[u8]) -> u32 {
    let mut chk: u32 = 1;
    for v in values {
        let b = chk >> 25;
        chk = ((chk & 0x1ff_ffff) << 5) ^ u32::from(*v);
        for (i, g) in GEN.iter().enumerate() {
            if (b >> i) & 1 == 1 {
                chk ^= g;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut v: Vec<u8> = hrp.bytes().map(|b| b >> 5).collect();
    v.push(0);
    v.extend(hrp.bytes().map(|b| b & 31));
    v
}

fn convert(data: &[u8], from: u32, to: u32, pad: bool) -> Result<Vec<u8>> {
    let (mut acc, mut bits) = (0u32, 0u32);
    let maxv = (1u32 << to) - 1;
    let mut out = vec![];
    for &d in data {
        ensure!(u32::from(d) >> from == 0, "bech32: bad data");
        acc = (acc << from) | u32::from(d);
        bits += from;
        while bits >= to {
            bits -= to;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }
    if pad {
        if bits > 0 {
            out.push(((acc << (to - bits)) & maxv) as u8);
        }
    } else {
        ensure!(
            bits < from && (acc << (to - bits)) & maxv == 0,
            "bech32: bad padding"
        );
    }
    Ok(out)
}

/// Encodes bytes under a human-readable part, such as `npub`.
pub fn encode(hrp: &str, data: &[u8]) -> String {
    let five = convert(data, 8, 5, true).expect("8-bit data converts");
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(&five);
    values.extend_from_slice(&[0; 6]);
    let pm = polymod(&values) ^ 1;
    let mut s = String::with_capacity(hrp.len() + 1 + five.len() + 6);
    s.push_str(hrp);
    s.push('1');
    for d in five {
        s.push(CHARSET[d as usize] as char);
    }
    for i in 0..6 {
        s.push(CHARSET[((pm >> (5 * (5 - i))) & 31) as usize] as char);
    }
    s
}

/// Decodes a bech32 string into its human-readable part and bytes.
pub fn decode(s: &str) -> Result<(String, Vec<u8>)> {
    ensure!(s.len() <= 1000, "bech32: too long");
    let lower = s.to_ascii_lowercase();
    ensure!(
        s == lower || s == s.to_ascii_uppercase(),
        "bech32: mixed case"
    );
    let Some(pos) = lower.rfind('1') else {
        bail!("bech32: no separator");
    };
    ensure!(
        pos >= 1 && pos + 7 <= lower.len(),
        "bech32: bad separator position"
    );
    let hrp = &lower[..pos];
    ensure!(
        hrp.bytes().all(|b| (33..=126).contains(&b)),
        "bech32: bad prefix"
    );
    let mut data = vec![];
    for c in lower[pos + 1..].bytes() {
        let Some(v) = CHARSET.iter().position(|&x| x == c) else {
            bail!("bech32: bad character");
        };
        data.push(v as u8);
    }
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(&data);
    ensure!(polymod(&values) == 1, "bech32: bad checksum");
    let bytes = convert(&data[..data.len() - 6], 5, 8, false)?;
    Ok((hrp.to_string(), bytes))
}

/// A 32-byte value as `hrp1…`, from hex.
pub fn encode_hex(hrp: &str, hex32: &str) -> Result<String> {
    let b = hex::decode(hex32)?;
    ensure!(b.len() == 32, "{hrp}: needs 32 bytes");
    Ok(encode(hrp, &b))
}

/// The hex of a `hrp1…` 32-byte value.
pub fn decode_hex(hrp: &str, s: &str) -> Result<String> {
    let (h, b) = decode(s.trim())?;
    ensure!(h == hrp, "expected {hrp}1…, got {h}1…");
    ensure!(b.len() == 32, "{hrp}: needs 32 bytes");
    Ok(hex::encode(b))
}

/// A public key as hex, from either hex or `npub1…`.
pub fn pubkey_hex(s: &str) -> Result<String> {
    let s = s.trim().trim_start_matches("nostr:");
    if s.starts_with("npub1") {
        return decode_hex("npub", s);
    }
    ensure!(
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "a Nostr public key is 64 hex digits or npub1…"
    );
    Ok(s.to_ascii_lowercase())
}

pub fn npub(hex32: &str) -> String {
    encode_hex("npub", hex32).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nip19_vectors() {
        // The examples in NIP-19.
        let pk = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";
        let npub = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
        assert_eq!(encode_hex("npub", pk).unwrap(), npub);
        assert_eq!(decode_hex("npub", npub).unwrap(), pk);
        let sk = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
        let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
        assert_eq!(encode_hex("nsec", sk).unwrap(), nsec);
        assert_eq!(decode_hex("nsec", nsec).unwrap(), sk);
        assert_eq!(pubkey_hex(&format!("nostr:{npub}")).unwrap(), pk);
        // One character changed breaks the checksum; the wrong prefix is refused.
        let bad = npub.replace("zvjptg", "zvjpth");
        assert!(decode(&bad).is_err());
        assert!(decode_hex("nsec", npub).is_err());
        assert!(pubkey_hex("not a key").is_err());
    }
}
