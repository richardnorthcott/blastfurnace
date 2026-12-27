// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! The tests without the app: `PYROMETER_KEY=bfadm_… cargo run -p
//! pyrometer-core --example check -- https://server`. Exits 1 when one
//! fails, so a script can run it. PYROMETER_TOKEN turns the message test on.

use pyrometer_core::api::{parse_address, Api};
use pyrometer_core::checks::{run, MessageTest, Outcome};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let url = std::env::args().nth(1).unwrap_or_default();
    let url = parse_address(&url).map_err(anyhow::Error::msg)?;
    let api = Api::new(url, std::env::var("PYROMETER_KEY").ok())?;
    let msg = MessageTest {
        token: std::env::var("PYROMETER_TOKEN").ok(),
        post: std::env::var("PYROMETER_POST").ok(),
    };
    let r = run(&api, msg, |c| {
        println!("{:?}  {}: {} {}", c.outcome, c.label, c.value, c.detail)
    })
    .await;
    if let Some(p) = r.post {
        println!("message thread: {p}");
    }
    let failed = r.checks.iter().any(|c| c.outcome == Outcome::Fail);
    std::process::exit(i32::from(failed));
}
