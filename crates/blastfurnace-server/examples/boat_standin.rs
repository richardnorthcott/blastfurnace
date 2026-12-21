// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Plays Boat (and a small Gitea repository, `team/app`) for sandboxes on
//! this machine (debug builds), to try them without a Boat account:
//!
//! ```bash
//! cargo run -p blastfurnace-server --example boat_standin -- 9200
//! ```
//!
//! It isolates nothing: "sandboxes" are folders under the temporary
//! folder, and their commands run as you. Use it with a debug server only.

#[cfg(debug_assertions)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use blastfurnace_server::sandboxes::standin;
    let port: u16 = std::env::args().nth(1).unwrap_or("9200".into()).parse()?;
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("Boat stand-in on http://127.0.0.1:{port} (it isolates nothing: commands run as you)");
    println!("connect it as a server admin, in the app or with the CLI:");
    println!(
        "  blastfurnace sandbox_connect provider=boat api_key={} base=http://127.0.0.1:{port}/api/v1 'limits={{\"usd_month\":5}}' allow_ai_key=true",
        standin::KEY
    );
    println!("a repository to work on: forge gitea, repo {}, repo_url http://127.0.0.1:{port}/{}, token {}",
        standin::REPO, standin::REPO, standin::FORGE_TOKEN);
    println!("the server's AI must be anthropic or openai with a key (any text: the stand-in's agent is a script)");
    standin::serve(l).await
}

#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("boat_standin runs in debug builds only");
}
