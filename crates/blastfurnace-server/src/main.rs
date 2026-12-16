// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `blastfurnace-server`: run and administer a Blastfurnace server.

use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_server::{db, Config, Server};
use clap::{Parser, Subcommand};
use rand::RngCore;
use std::io::BufRead;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "blastfurnace-server",
    version,
    about = "Blastfurnace server: spaces, posts, tasks and agents for software teams"
)]
struct Cli {
    /// Data folder (database and its key file).
    #[arg(long, env = "BLASTFURNACE_DATA", default_value = "blastfurnace-data")]
    data: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the server.
    Serve {
        #[arg(long, default_value = "127.0.0.1:8640")]
        listen: String,
        /// PEM certificate chain; with --tls-key, serve HTTPS.
        #[arg(long)]
        tls_cert: Option<PathBuf>,
        #[arg(long)]
        tls_key: Option<PathBuf>,
        /// Only accept TLS 1.3 clients that use post-quantum key exchange.
        #[arg(long)]
        pq_only: bool,
        /// Let anyone create an account (default: first account, then invites).
        #[arg(long)]
        open_registration: bool,
        /// Base URL people and forges reach this server at.
        #[arg(long)]
        public_url: Option<String>,
        #[arg(long, default_value = "Blastfurnace")]
        name: String,
        /// Allow plain HTTP on a non-loopback address (only behind a TLS proxy).
        #[arg(long)]
        insecure_http: bool,
        /// Keep the team's memory as plain Markdown files in this folder (an
        /// Obsidian vault, say). Without it, memory stays in the encrypted database.
        #[arg(long)]
        memory_vault: Option<PathBuf>,
        /// Keep the Library (specs, manuals, past jobs, logs) as plain Markdown
        /// files in this folder. Without it, the Library stays in the encrypted database.
        #[arg(long)]
        library_vault: Option<PathBuf>,
        /// A Blastfurnace node to join the discovery table through (repeat for more).
        /// Without any, this server still answers nodes that find it.
        #[arg(long)]
        dht_peer: Vec<String>,
        /// Publish a signpost to this server on BitTorrent's public DHT
        /// (BEP 44), so others can find Blastfurnace nodes through it. Off by
        /// default: it makes this server's address public.
        #[arg(long)]
        signpost: bool,
        /// A signpost key (hex) to find Blastfurnace nodes through (repeat for more).
        #[arg(long)]
        signpost_key: Vec<String>,
    },
    /// Set where important threads are anchored, or anchor the waiting ones now.
    /// The command gets BLASTFURNACE_ANCHOR_HEX (the 39 bytes to write) and prints a
    /// transaction id; for BCH, a wallet's OP_RETURN payment.
    Anchor {
        /// The chain's name: bch (default), btc, eth…
        #[arg(long)]
        chain: Option<String>,
        /// The program that writes the root on chain.
        #[arg(long)]
        command: Option<String>,
        /// Minutes between batches.
        #[arg(long)]
        every: Option<u64>,
        /// A transaction link with {txid}, for chains without a built-in one.
        #[arg(long)]
        explorer: Option<String>,
        /// Batch the waiting threads and run the command now.
        #[arg(long)]
        now: bool,
    },
    /// The server's encrypted logs: list, read one, add a FrontierStack
    /// escrow holder, or set how many days they're kept.
    Logs {
        #[arg(long)]
        read: Option<String>,
        /// An escrow certificate (JSON file).
        #[arg(long)]
        escrow: Option<PathBuf>,
        #[arg(long)]
        retention: Option<i64>,
    },
    /// Manage accounts.
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
    /// Make a one-time invite code (valid 7 days).
    Invite,
    /// Check the audit log's hash chain.
    AuditVerify,
    /// The server's own AI (separate from each app's). When set, the server
    /// answers Apprentice runs placed on it, in spaces @furnace belongs to.
    Ai {
        /// off, claude, or openai (any OpenAI-compatible server).
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// For openai: base URL, e.g. http://localhost:11434/v1
        #[arg(long)]
        endpoint: Option<String>,
        /// Read a new API key from BLASTFURNACE_AI_KEY or the first line of stdin.
        #[arg(long)]
        key: bool,
    },
}

#[derive(Subcommand)]
enum UserCmd {
    /// Add an account. The password is read from BLASTFURNACE_PASSWORD or the first line of stdin.
    Add {
        #[arg(long)]
        handle: String,
        #[arg(long, default_value = "")]
        name: String,
        #[arg(long)]
        admin: bool,
        #[arg(long)]
        agent: bool,
    },
    /// Set a new password (signs out every device).
    Password {
        #[arg(long)]
        handle: String,
    },
    /// List accounts.
    List,
    /// Make someone a Maester, who looks after the Library (or stop, with --off).
    Maester {
        #[arg(long)]
        handle: String,
        #[arg(long)]
        off: bool,
    },
}

/// The database key: BLASTFURNACE_DB_KEY (64 hex digits) or `db.key` in the data
/// folder, created with owner-only permissions on first run.
fn db_key(data: &Path) -> Result<zeroize::Zeroizing<[u8; 32]>> {
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    if let Ok(hexkey) = std::env::var("BLASTFURNACE_DB_KEY") {
        let v = hex::decode(hexkey.trim()).context("BLASTFURNACE_DB_KEY is not hex")?;
        ensure!(
            v.len() == 32,
            "BLASTFURNACE_DB_KEY must be 32 bytes (64 hex digits)"
        );
        key.copy_from_slice(&v);
        return Ok(key);
    }
    let path = data.join("db.key");
    if path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)?.permissions().mode();
            ensure!(
                mode & 0o077 == 0,
                "{} must be readable only by its owner (chmod 600)",
                path.display()
            );
        }
        let v = std::fs::read(&path)?;
        ensure!(v.len() == 32, "{} is damaged", path.display());
        key.copy_from_slice(&v);
    } else {
        std::fs::create_dir_all(data)?;
        rand::rngs::OsRng.fill_bytes(&mut key[..]);
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            f.write_all(&key[..])?;
        }
        #[cfg(not(unix))]
        std::fs::write(&path, &key[..])?;
        eprintln!(
            "Created a new database key at {}. Back it up: without it the data can't be read.",
            path.display()
        );
    }
    Ok(key)
}

fn open(data: &Path) -> Result<Store> {
    let key = db_key(data)?;
    let s = Store::open(&data.join("blastfurnace.db"), &key)?;
    db::migrate(&s)?;
    Ok(s)
}

fn read_password() -> Result<String> {
    if let Ok(p) = std::env::var("BLASTFURNACE_PASSWORD") {
        return Ok(p);
    }
    eprint!("Password: ");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Serve {
            listen,
            tls_cert,
            tls_key,
            pq_only,
            open_registration,
            public_url,
            name,
            insecure_http,
            memory_vault,
            library_vault,
            dht_peer,
            signpost,
            signpost_key,
        } => {
            let addr: std::net::SocketAddr =
                listen.parse().context("--listen must be address:port")?;
            if let Some(v) = &library_vault {
                std::fs::create_dir_all(v)?;
                eprintln!(
                    "The Library is plain Markdown in {} (not encrypted by Blastfurnace).",
                    v.display()
                );
            }
            if let Some(v) = &memory_vault {
                std::fs::create_dir_all(v)?;
                eprintln!(
                    "Team memory is plain Markdown in {} (not encrypted by Blastfurnace).",
                    v.display()
                );
            }
            let tls = match (&tls_cert, &tls_key) {
                (Some(c), Some(k)) => Some(blastfurnace_server::tls::config(c, k, pq_only)?),
                (None, None) => None,
                _ => bail!("give both --tls-cert and --tls-key"),
            };
            if tls.is_none() && !addr.ip().is_loopback() && !insecure_http {
                bail!("refusing plain HTTP on {addr}: give --tls-cert/--tls-key, or --insecure-http behind a TLS proxy");
            }
            let scheme = if tls.is_some() { "https" } else { "http" };
            let public_url = public_url.unwrap_or_else(|| format!("{scheme}://{addr}"));
            let store = open(&cli.data)?;
            let srv = Server::new(
                store,
                Config {
                    name,
                    open_registration,
                    public_url: public_url.clone(),
                    memory_vault,
                    library_vault,
                    dht_peers: dht_peer,
                    data_dir: Some(cli.data.clone()),
                    signpost,
                    signpost_keys: signpost_key,
                },
            )?;
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind(addr).await?;
                eprintln!(
                    "Blastfurnace server on {scheme}://{addr} (public URL {public_url}){}",
                    if tls.is_some() {
                        if pq_only {
                            ", post-quantum TLS only"
                        } else {
                            ", post-quantum TLS preferred"
                        }
                    } else {
                        ""
                    }
                );
                blastfurnace_server::serve(srv, listener, tls).await
            })
        }
        Cmd::User { cmd } => {
            let store = open(&cli.data)?;
            match cmd {
                UserCmd::Add {
                    handle,
                    name,
                    admin,
                    agent,
                } => {
                    let pw = read_password()?;
                    let a = db::create_account(&store, &handle, &name, Some(&pw), admin, agent)?;
                    db::audit(&store, "cli", "account_created", &a.handle)?;
                    println!("{}", serde_json::to_string_pretty(&a)?);
                }
                UserCmd::Password { handle } => {
                    let a = store
                        .account_by_handle(&handle)?
                        .context("no such account")?;
                    db::set_password(&store, &a.id, &read_password()?)?;
                    db::audit(&store, "cli", "password_set", &a.handle)?;
                    println!("Password changed; {} is signed out everywhere.", a.handle);
                }
                UserCmd::Maester { handle, off } => {
                    let a = store
                        .account_by_handle(&handle)?
                        .context("no such account")?;
                    blastfurnace_server::library::set_maester(&store, &a.id, !off)?;
                    db::audit(
                        &store,
                        "cli",
                        if off {
                            "maester_removed"
                        } else {
                            "maester_added"
                        },
                        &a.handle,
                    )?;
                    println!(
                        "@{} {} a Maester.",
                        a.handle,
                        if off { "is no longer" } else { "is now" }
                    );
                }
                UserCmd::List => {
                    for a in store.accounts()? {
                        println!(
                            "{}\t@{}\t{}{}",
                            a.id,
                            a.handle,
                            a.name,
                            if a.agent { "\t(agent)" } else { "" }
                        );
                    }
                }
            }
            Ok(())
        }
        Cmd::Logs {
            read,
            escrow,
            retention,
        } => {
            let store = open(&cli.data)?;
            if let Some(f) = escrow {
                let r =
                    blastfurnace_server::logs::add_escrow(&store, &std::fs::read_to_string(f)?)?;
                db::audit(&store, "cli", "log_escrow", &r.to_string())?;
                println!("{r}");
            }
            if let Some(d) = retention {
                anyhow::ensure!((1..=3650).contains(&d), "keep logs 1 to 3650 days");
                store.meta_set("log_retention_days", &d.to_string())?;
                println!(
                    "kept {d} days; shredded {}",
                    blastfurnace_server::logs::wipe(&cli.data, d)?
                );
            }
            match read {
                Some(p) => {
                    let bot = db::bot(&store)?;
                    db::audit(&store, "cli", "log_read", &p)?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&blastfurnace_server::logs::read(
                            &cli.data, &store, &bot.key, &p
                        )?)?
                    );
                }
                None => {
                    for p in blastfurnace_server::logs::list(&cli.data)? {
                        println!("{p}");
                    }
                }
            }
            Ok(())
        }
        Cmd::Anchor {
            chain,
            command,
            every,
            explorer,
            now,
        } => {
            let store = open(&cli.data)?;
            let mut c = blastfurnace_server::anchor::config(&store)?;
            if let Some(x) = chain {
                c.chain = x;
            }
            if let Some(x) = command {
                c.command = x;
            }
            if let Some(x) = every {
                c.every_minutes = x;
            }
            if let Some(x) = explorer {
                c.explorer = x;
            }
            blastfurnace_server::anchor::set_config(&store, &c)?;
            db::audit(
                &store,
                "cli",
                "anchor_config",
                &format!("chain {}", c.chain),
            )?;
            println!("{}", serde_json::to_string_pretty(&c)?);
            if now {
                let srv = blastfurnace_server::Server::new(
                    store,
                    blastfurnace_server::Config {
                        name: String::new(),
                        open_registration: false,
                        public_url: String::new(),
                        memory_vault: None,
                        library_vault: None,
                        dht_peers: vec![],
                        data_dir: Some(cli.data.clone()),
                        signpost: false,
                        signpost_keys: vec![],
                    },
                )?;
                let b = srv.with_store(|s| blastfurnace_server::anchor::batch(s))?;
                blastfurnace_server::anchor::send_waiting(&srv)?;
                println!(
                    "{}",
                    match b {
                        Some((id, _)) => format!("batch {id}"),
                        None => "nothing new to batch".into(),
                    }
                );
            }
            Ok(())
        }
        Cmd::Invite => {
            let store = open(&cli.data)?;
            let code = db::create_invite(&store, "cli", 7)?;
            db::audit(&store, "cli", "invite_created", "")?;
            println!("{code}");
            Ok(())
        }
        Cmd::Ai {
            provider,
            model,
            endpoint,
            key,
        } => {
            let store = open(&cli.data)?;
            if provider.is_some() || model.is_some() || endpoint.is_some() || key {
                let mut cfg = blastfurnace_server::ai::get(&store)?;
                if let Some(p) = provider {
                    cfg.provider = p;
                }
                if let Some(m) = model {
                    cfg.model = m;
                }
                if let Some(e) = endpoint {
                    cfg.endpoint = e;
                }
                let k = if key {
                    Some(match std::env::var("BLASTFURNACE_AI_KEY") {
                        Ok(k) => k,
                        Err(_) => {
                            let mut line = String::new();
                            std::io::stdin().read_line(&mut line)?;
                            line.trim().to_string()
                        }
                    })
                } else {
                    None
                };
                blastfurnace_server::ai::set(&store, "cli", &cfg, k.as_deref())?;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&blastfurnace_server::ai::public(&store)?)?
            );
            Ok(())
        }
        Cmd::AuditVerify => {
            let store = open(&cli.data)?;
            println!("Audit log intact: {} entries.", db::verify_audit(&store)?);
            Ok(())
        }
    }
}
