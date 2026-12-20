// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Plays Microsoft for the Teams bridge on this machine (debug builds), to
//! try it without a Microsoft account:
//!
//! ```bash
//! cargo run -p blastfurnace-server --example teams_standin -- 9100 http://127.0.0.1:8787
//! ```

#[cfg(debug_assertions)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use blastfurnace_server::teams::standin;
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().unwrap_or("9100".into()).parse()?;
    let server = args.next().unwrap_or("http://127.0.0.1:8787".into());
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!(
        "teams_connect tenant={} client_id={} client_secret={} base=http://127.0.0.1:{port}",
        standin::TENANT,
        standin::CLIENT,
        standin::SECRET
    );
    println!("then say the app was added to the team:");
    println!(
        "curl -d '{{\"activity\":{{\"type\":\"installationUpdate\",\"action\":\"add\"}}}}' http://127.0.0.1:{port}/standin/deliver"
    );
    println!("and, once General is linked, write in it:");
    println!("curl -d '{{\"say\":\"Hello\"}}' http://127.0.0.1:{port}/standin/deliver");
    standin::serve(l, &server).await
}

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("teams_standin runs in debug builds only");
}
