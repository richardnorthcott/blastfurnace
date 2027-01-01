// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `blastfurnace-server`: run and administer a Blastfurnace server.

use anyhow::{bail, ensure, Context, Result};
use blastfurnace_engine::Store;
use blastfurnace_server::{backup, db, keys, Config, Server};
use clap::{Parser, Subcommand};
use std::io::BufRead;
use std::path::PathBuf;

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
    /// Where the database key is kept: data (db.key in the data folder, the
    /// default), file:/path, keychain, systemd[:name], aws-kms:, gcp-kms: or
    /// azure-kms:<key id>@/path/to/wrapped-key. BLASTFURNACE_DB_KEY may hold
    /// the key itself (64 hex digits).
    #[arg(long, env = "BLASTFURNACE_DB_KEY_PLACE", global = true)]
    db_key: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

/// Which server: its data folder and where its key is.
struct At {
    data: PathBuf,
    db_key: Option<String>,
}

#[derive(Subcommand)]
// Parsed once at start; Serve's size doesn't matter.
#[allow(clippy::large_enum_variant)]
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
        /// Hide the server: it isn't announced or listed anywhere (local
        /// network, discovery table, hub, public lists), so people need its
        /// address or an invite. An admin can also turn this on in Settings.
        #[arg(long)]
        hidden: bool,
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
        /// Also serve HTTPS here (say 0.0.0.0:443, to open the server to the
        /// web), with --tls-cert/--tls-key, while --listen stays as it is.
        #[arg(long)]
        https_listen: Option<String>,
        /// Serve on this machine's Tailscale network with Tailscale's HTTPS
        /// certificate: auto (when Tailscale is connected and HTTPS
        /// certificates are on), on (fail if it can't) or off.
        #[arg(long, default_value = "auto")]
        tailscale: String,
        /// Port for the Tailscale listener (default: the --listen port).
        #[arg(long)]
        tailscale_port: Option<u16>,
        /// Don't announce the server on the local network (Bonjour, mDNS).
        #[arg(long)]
        no_bonjour: bool,
        /// Run as a Flux node beside this Buzz relay (wss://…, or ws:// on
        /// this machine): channels whose admins add the furnace's key
        /// become spaces. "off" stops a node set earlier.
        #[arg(long, env = "BLASTFURNACE_FLUX_NODE")]
        flux_node: Option<String>,
        /// The largest video (MP4, QuickTime, WebM) an upload may be, in MB
        /// (default: the "video_limit_mb" setting, else 500). Uploads stream
        /// to disk, so this costs disk, not memory.
        #[arg(long, env = "BLASTFURNACE_VIDEO_LIMIT_MB")]
        video_limit_mb: Option<i64>,
        /// Get and renew a web certificate for this name from Let's Encrypt
        /// by itself (repeat for more names, up to 10), served on
        /// --https-listen (port 443 must reach this server). Needs
        /// --acme-agree-tos; not with --tls-cert or behind a proxy.
        #[arg(long)]
        acme_domain: Vec<String>,
        /// A contact address for the certificate authority.
        #[arg(long)]
        acme_email: Option<String>,
        /// Accept the certificate authority's terms (for Let's Encrypt, its
        /// subscriber agreement: https://letsencrypt.org/repository/).
        #[arg(long)]
        acme_agree_tos: bool,
        /// Let's Encrypt's staging server, for trying it out (its
        /// certificates aren't trusted by browsers).
        #[arg(long)]
        acme_staging: bool,
        /// Another ACME certificate authority's directory URL.
        #[arg(long)]
        acme_directory: Option<String>,
        /// A PEM root to trust for that authority's own HTTPS (a test CA).
        #[arg(long)]
        acme_root: Option<PathBuf>,
        /// Run as one of several teams of another server, which starts it
        /// this way and holds its input and output.
        #[arg(long, hide = true)]
        hosted: bool,
        /// The team's name until its admins choose another.
        #[arg(long, hide = true)]
        first_name: Option<String>,
    },
    /// Set where important threads are anchored, or anchor the waiting ones now.
    /// The command gets BLASTFURNACE_ANCHOR_HEX (the 45 bytes to write) and prints a
    /// transaction id; for BCH, a wallet's OP_RETURN payment; for Algorand, a
    /// payment to itself with the bytes as its note. The check command also gets
    /// BLASTFURNACE_ANCHOR_TXID and prints the evidence that it is in a block.
    Anchor {
        /// The chain's name: bch (default), btc, algorand…
        #[arg(long)]
        chain: Option<String>,
        /// mainnet (default), testnet…
        #[arg(long)]
        network: Option<String>,
        /// The program that writes the root on chain.
        #[arg(long)]
        command: Option<String>,
        /// The program that prints the evidence a transaction is in a block.
        #[arg(long)]
        check_command: Option<String>,
        /// Minutes between anchors.
        #[arg(long)]
        every: Option<u64>,
        /// Confirmations after which an anchor is final (default: 6 on BCH, 1 on Algorand).
        #[arg(long)]
        finality: Option<u32>,
        /// Write to a second chain as well: on or off.
        #[arg(long)]
        multi_chain: Option<String>,
        /// The second chain's name (algorand unless set).
        #[arg(long)]
        second_chain: Option<String>,
        #[arg(long)]
        second_network: Option<String>,
        #[arg(long)]
        second_command: Option<String>,
        #[arg(long)]
        second_check_command: Option<String>,
        #[arg(long)]
        second_every: Option<u64>,
        /// A transaction link with {txid}, for chains without a built-in one.
        #[arg(long)]
        explorer: Option<String>,
        /// Batch the waiting threads and run the command now.
        #[arg(long)]
        now: bool,
        /// A publication flagged after an unclear send: send it again, or,
        /// with --txid, take the transaction id you found.
        #[arg(long)]
        resolve: Option<String>,
        #[arg(long)]
        txid: Option<String>,
        /// Algorand without a program: an algod node's address (as
        /// https://testnet-api.4160.nodely.dev), for the Algorand
        /// destination (main or second). BLASTFURNACE_ALGOD_TOKEN is sent
        /// if set.
        #[arg(long)]
        algod: Option<String>,
        /// The file holding the Algorand account's key.
        #[arg(long)]
        algorand_key_file: Option<String>,
        /// Make a new Algorand account key in this file (0600) and print its
        /// address, to fund before anchoring.
        #[arg(long)]
        algorand_new_key: Option<std::path::PathBuf>,
        /// Mark one of the server's past keys (a key id) revoked in its
        /// identity record.
        #[arg(long)]
        revoke_key: Option<String>,
        #[arg(long, default_value = "compromised")]
        reason: String,
    },
    /// The server's encrypted logs: list, read one, add a FrontierStack
    /// escrow holder, or set how many days they're kept.
    Logs {
        /// Read one log (a name from the list); the read is audited.
        #[arg(long)]
        read: Option<String>,
        /// An escrow certificate (JSON file).
        #[arg(long)]
        escrow: Option<PathBuf>,
        /// Days to keep logs (1 to 3650); older ones are shredded now.
        #[arg(long)]
        retention: Option<i64>,
    },
    /// Manage accounts.
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
    /// Server admins: make the first one (finishing setup) or another.
    Admin {
        #[command(subcommand)]
        cmd: AdminCmd,
    },
    /// A new setup token while the server has no admin (single use, 24
    /// hours), printed and written to setup-token in the data folder.
    SetupToken {
        /// How many days it works (1 to 30).
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(i64).range(1..=30))]
        days: i64,
    },
    /// Make a one-time invite code (valid 7 days).
    Invite,
    /// Check the audit log's hash chain.
    AuditVerify,
    /// Where the database key is kept, and moving it out of the data folder.
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
    /// Make, check and restore backups, encrypted with a key of their own.
    Backup {
        #[command(subcommand)]
        cmd: BackupCmd,
    },
    /// Settings an admin saved from an app: list them, or put one back to
    /// its default while the server is stopped (one that stops it from
    /// working, say). Takes effect at the next start.
    Settings {
        #[command(subcommand)]
        cmd: SettingsCmd,
    },
    /// Make an admin key for a supervisor on this machine (Syrup's agent,
    /// say). It reaches /v1/admin/ only, acting as the admin you name, and
    /// is printed once.
    AdminKey {
        /// Who holds it.
        #[arg(long)]
        name: String,
        /// The admin it acts as (handle); default: the first admin.
        #[arg(long)]
        admin: Option<String>,
        /// Days until it ends (default: the server's automation lifetime,
        /// 90; at most its maximum, 180). Rotate it before then.
        #[arg(long)]
        days: Option<i64>,
    },
    /// The server's own AI (separate from each app's). When set, the server
    /// answers Apprentice runs placed on it, in spaces @furnace belongs to.
    Ai {
        /// off; claude-code or codex (your subscriptions, no key); custom
        /// (an AI on this machine by --port, or any OpenAI-compatible server
        /// by --endpoint); or an API-key provider:
        /// openai, anthropic, google, xai, deepseek, openrouter, mistral, groq, …
        /// (`GET /v1/ai/providers` lists all 30, in FrontierStack's order).
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// For custom: base URL, e.g. http://localhost:11434/v1. For an
        /// API-key provider: another address of its own (a region).
        #[arg(long)]
        endpoint: Option<String>,
        /// For custom: an AI on this machine by its port alone (11434 for
        /// Ollama, 1234 for LM Studio), in place of --endpoint.
        #[arg(long)]
        port: Option<u16>,
        /// For custom: true when what answers there passes prompts on to a
        /// service on the internet (a proxy for a subscription), so spaces
        /// that allow only models on this machine don't use it.
        #[arg(long)]
        relays: Option<bool>,
        /// Read a new API key from BLASTFURNACE_AI_KEY or the first line of stdin.
        #[arg(long)]
        key: bool,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Say where the key is, and which key it is (never the key itself).
    Where,
    /// Put the key somewhere else, open the database with it from there,
    /// then remove db.key.
    Move {
        /// The new place, written as for --db-key.
        #[arg(long)]
        to: String,
        /// Give the database a new key too. Stop the server first.
        #[arg(long)]
        new_key: bool,
    },
}

#[derive(Subcommand)]
enum SettingsCmd {
    /// The saved settings, one per line.
    List,
    /// Forget a saved setting, so its default (or the flag given at start)
    /// is used again.
    Reset {
        /// The setting's key, as `list` shows it (https_listen, say).
        key: String,
    },
}

fn settings_cmd(at: &At, cmd: SettingsCmd) -> Result<()> {
    let store = open(at)?;
    let mut saved = blastfurnace_server::admin::saved(&store);
    match cmd {
        SettingsCmd::List => {
            for (k, v) in &saved {
                println!("{k} = {v}");
            }
        }
        SettingsCmd::Reset { key } => {
            if saved.remove(&key).is_none() {
                println!("{key} isn't saved; nothing to do");
                return Ok(());
            }
            store.meta_set(
                "admin_settings",
                &serde_json::Value::Object(saved).to_string(),
            )?;
            db::audit(&store, "cli", "setting_restored", &key)?;
            println!("{key} is back to its default; it applies when the server next starts");
        }
    }
    Ok(())
}

#[derive(Subcommand)]
enum BackupCmd {
    /// Make a backup key and keep it at a place, written as for --db-key.
    NewKey {
        #[arg(long, env = "BLASTFURNACE_BACKUP_KEY_PLACE")]
        key: String,
    },
    /// Write a backup into a new folder. The server can go on running.
    Make {
        #[arg(long)]
        to: PathBuf,
        /// Where the backup key is.
        #[arg(long, env = "BLASTFURNACE_BACKUP_KEY_PLACE")]
        key: String,
        /// Allow a backup key kept in a file on the same disk.
        #[arg(long)]
        same_disk: bool,
    },
    /// Check that a backup can be restored: every file, event and signature.
    Verify {
        folder: PathBuf,
        #[arg(long, env = "BLASTFURNACE_BACKUP_KEY_PLACE")]
        key: String,
    },
    /// Restore a backup into --data, which must be empty.
    Restore {
        folder: PathBuf,
        #[arg(long, env = "BLASTFURNACE_BACKUP_KEY_PLACE")]
        key: String,
    },
}

#[derive(Subcommand)]
enum AdminCmd {
    /// Make a server admin account. The password is read from
    /// BLASTFURNACE_PASSWORD or the first line of stdin. On a new server
    /// this finishes setup: listeners that waited start.
    Create {
        #[arg(long)]
        handle: String,
        #[arg(long, default_value = "")]
        name: String,
    },
    /// Make an existing account a server admin.
    Grant {
        #[arg(long)]
        handle: String,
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

fn open(at: &At) -> Result<Store> {
    let s = keys::open(&at.data, at.db_key.as_deref())?;
    db::migrate(&s)?;
    Ok(s)
}

/// Runs `blastfurnace-server key …`.
fn key(at: &At, cmd: KeyCmd) -> Result<()> {
    match cmd {
        KeyCmd::Where => {
            let p = keys::place(&at.data, at.db_key.as_deref())?;
            let k = keys::read(keys::For::Server(&at.data), &p)?;
            println!("{p} (key {})", keys::fingerprint(&k));
            if p.inside(&at.data, &at.data) {
                eprintln!("The key is in the data folder: whoever copies the folder can read the database. Move it with `key move --to …`.");
            }
        }
        KeyCmd::Move { to, new_key } => {
            let to = keys::Place::parse(&to)?;
            let m = keys::move_key(&at.data, at.db_key.as_deref(), &to, new_key)?;
            println!(
                "The key is at {} now, and the database opens with it.",
                m.to
            );
            if m.from != keys::Place::Data {
                eprintln!("The old one is still at {}: remove it yourself.", m.from);
            }
            if !m.new_key {
                eprintln!("It is the same key as before, so a copy of the old one still opens the database. --new-key changes it.");
            }
            if at.db_key.is_some() {
                eprintln!("Start the server with --db-key {} from now on, or without --db-key: the data folder notes the place.", m.to);
            }
        }
    }
    Ok(())
}

/// Runs `blastfurnace-server backup …`.
fn backup_cmd(at: &At, cmd: BackupCmd) -> Result<()> {
    let day = |ms: i64| blastfurnace_proto::time::minute_utc(ms).unwrap_or_default();
    let told = |c: &backup::Checked| {
        format!(
            "made {} UTC: {} files, {} events, {} attachments, {} audit entries",
            day(c.made_at),
            c.files,
            c.events,
            c.attachments,
            c.audit_entries
        )
    };
    match cmd {
        BackupCmd::NewKey { key } => {
            let p = keys::Place::parse(&key)?;
            ensure!(
                keys::read(keys::For::Backup, &p).is_err(),
                "there is a backup key at {p} already"
            );
            let k = keys::new_key();
            keys::write(keys::For::Backup, &p, &k)?;
            println!("New backup key {} at {p}.", keys::fingerprint(&k));
            eprintln!("Keep a copy somewhere safe: without it no backup can be read.");
        }
        BackupCmd::Make { to, key, same_disk } => {
            let p = keys::Place::parse(&key)?;
            let m = backup::make(&at.data, at.db_key.as_deref(), &to, &p, same_disk)?;
            println!("{}", m.folder.display());
            eprintln!(
                "{} files, {}. Check it with `backup verify`.",
                m.files,
                blastfurnace_server::admin::human(m.bytes)
            );
        }
        BackupCmd::Verify { folder, key } => {
            let k = keys::read(keys::For::Backup, &keys::Place::parse(&key)?)?;
            let c = backup::verify(&folder, &k)?;
            println!("The backup can be restored: {}.", told(&c));
            // On the server's own machine, so its dashboard knows.
            if at.data.join(keys::DB).exists() {
                match open(at).and_then(|s| backup::note_checked(&s, &c)) {
                    Ok(()) => {}
                    Err(e) => eprintln!("Couldn't note that on the server: {e:#}"),
                }
            }
        }
        BackupCmd::Restore { folder, key } => {
            let k = keys::read(keys::For::Backup, &keys::Place::parse(&key)?)?;
            let p = keys::place(&at.data, at.db_key.as_deref())?;
            let c = backup::restore(&folder, &k, &at.data, &p)?;
            println!("Restored into {}: {}.", at.data.display(), told(&c));
            eprintln!("The server's key is at {p}. Don't run this copy and the old server at the same time.");
        }
    }
    Ok(())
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
    let at = At {
        data: cli.data.clone(),
        db_key: cli.db_key.clone(),
    };
    match cli.cmd {
        Cmd::Key { cmd } => key(&at, cmd),
        Cmd::Backup { cmd } => backup_cmd(&at, cmd),
        Cmd::Settings { cmd } => settings_cmd(&at, cmd),
        Cmd::Serve {
            listen,
            tls_cert,
            tls_key,
            pq_only,
            open_registration,
            hidden,
            public_url,
            name,
            insecure_http,
            memory_vault,
            library_vault,
            dht_peer,
            signpost,
            signpost_key,
            https_listen,
            tailscale,
            tailscale_port,
            no_bonjour,
            flux_node,
            video_limit_mb,
            acme_domain,
            acme_email,
            acme_agree_tos,
            acme_staging,
            acme_directory,
            acme_root,
            hosted,
            first_name,
        } => {
            if hosted {
                blastfurnace_server::hosting::set_hosted();
            }
            let acme = if acme_domain.is_empty() {
                ensure!(
                    acme_directory.is_none()
                        && acme_root.is_none()
                        && !acme_staging
                        && acme_email.is_none(),
                    "the --acme-… options need --acme-domain"
                );
                None
            } else {
                ensure!(
                    acme_agree_tos,
                    "--acme-domain needs --acme-agree-tos: read the certificate authority's terms first ({})",
                    blastfurnace_server::acme::LETS_ENCRYPT_TERMS
                );
                ensure!(
                    tls_cert.is_none() && tls_key.is_none(),
                    "--acme-domain gets its own certificate: leave out --tls-cert and --tls-key"
                );
                ensure!(
                    !insecure_http,
                    "--acme-domain isn't for a server behind a proxy (--insecure-http): the proxy keeps the certificate"
                );
                ensure!(
                    https_listen.is_some(),
                    "--acme-domain needs --https-listen (say 0.0.0.0:443): the certificate authority checks the names there"
                );
                let c = blastfurnace_server::acme::Config {
                    domains: acme_domain
                        .iter()
                        .map(|d| d.trim().to_ascii_lowercase())
                        .collect(),
                    email: acme_email,
                    directory: acme_directory.unwrap_or_else(|| {
                        if acme_staging {
                            blastfurnace_server::acme::LETS_ENCRYPT_STAGING
                        } else {
                            blastfurnace_server::acme::LETS_ENCRYPT
                        }
                        .into()
                    }),
                    root: acme_root,
                };
                c.check()?;
                Some(c)
            };
            // Settings an admin saved from an app; a flag given here wins.
            let saved = {
                let store = open(&at)?;
                let mut saved = blastfurnace_server::admin::saved(&store);
                if let (Some(n), false) = (first_name, saved.contains_key("name")) {
                    saved.insert("name".into(), n.into());
                    store.meta_set(
                        "admin_settings",
                        &serde_json::Value::Object(saved.clone()).to_string(),
                    )?;
                }
                if hosted {
                    // A backup of a server of its own may bring settings that
                    // are this host's to decide.
                    for k in blastfurnace_server::hosting::LOCKED {
                        saved.remove(*k);
                    }
                }
                saved
            };
            let text = |k: &str| {
                saved
                    .get(k)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .filter(|v| !v.is_empty())
            };
            let flag = |k: &str| saved.get(k).and_then(|v| v.as_bool());
            // Which saved settings a flag given here overrides.
            let mut flagged: Vec<&str> = vec![];
            for (on, k) in [
                (name != "Blastfurnace", "name"),
                (public_url.is_some(), "public_url"),
                (open_registration, "registration"),
                (hidden, "hidden"),
                (tailscale != "auto", "tailscale"),
                (tailscale_port.is_some(), "tailscale_port"),
                (no_bonjour, "bonjour"),
                (https_listen.is_some(), "https_listen"),
                (pq_only, "pq_only"),
                (signpost, "signpost"),
                (!dht_peer.is_empty(), "dht_peers"),
                (video_limit_mb.is_some(), "video_limit_mb"),
            ] {
                if on {
                    flagged.push(k);
                }
            }
            blastfurnace_server::admin::set_flags(&flagged);
            if let Some(mb) = video_limit_mb {
                anyhow::ensure!((1..=16_384).contains(&mb), "--video-limit-mb is 1 to 16384");
                blastfurnace_server::admin::set_video_limit_flag(mb);
            }
            let name = if name == "Blastfurnace" {
                text("name").unwrap_or(name)
            } else {
                name
            };
            let public_url = public_url.or_else(|| text("public_url"));
            let set_url = public_url.clone();
            let open_registration =
                open_registration || text("registration").as_deref() == Some("open");
            let tailscale = if tailscale == "auto" {
                text("tailscale").unwrap_or(tailscale)
            } else {
                tailscale
            };
            let tailscale_port = tailscale_port.or_else(|| {
                saved
                    .get("tailscale_port")
                    .and_then(|v| v.as_u64())
                    .and_then(|p| u16::try_from(p).ok())
            });
            let no_bonjour = no_bonjour || flag("bonjour") == Some(false);
            // Given at start, or saved on the admin page (`saved_https`): a
            // saved one never stops the server from starting.
            let saved_https = https_listen.is_none() && text("https_listen").is_some();
            let https_listen = https_listen.or_else(|| text("https_listen"));
            let pq_only = pq_only || flag("pq_only") == Some(true);
            let signpost = signpost || flag("signpost") == Some(true);
            let dht_peer = if dht_peer.is_empty() {
                text("dht_peers")
                    .map(|v| {
                        v.split(',')
                            .map(|p| p.trim().to_string())
                            .filter(|p| !p.is_empty())
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                dht_peer
            };
            blastfurnace_server::admin::set_status(
                "startup",
                serde_json::json!({"tailscale": tailscale, "tailscale_port": tailscale_port, "bonjour": !no_bonjour, "https_listen": https_listen.clone().unwrap_or_default(), "pq_only": pq_only}),
            );
            let addr: std::net::SocketAddr =
                listen.parse().context("--listen must be address:port")?;
            let tls_dir = cli.data.join("tls");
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
            let mut cert_tls = match (&tls_cert, &tls_key) {
                (Some(c), Some(k)) => Some(blastfurnace_server::tls::config(c, k, pq_only)?),
                (None, None) => None,
                _ => bail!("give both --tls-cert and --tls-key"),
            };
            // With --https-listen the certificate goes there and --listen
            // keeps plain HTTP; without it, --listen itself uses it.
            let https_addr: Option<std::net::SocketAddr> = match &https_listen {
                Some(a) if saved_https => {
                    match https_usable(a, cert_tls.is_some() || acme.is_some()) {
                        Ok(a) => Some(a),
                        Err(why) => {
                            blastfurnace_server::report!(
                            "Not serving on https://{a} (Settings ▸ Also serve HTTPS at): {why}"
                        );
                            None
                        }
                    }
                }
                Some(a) => {
                    ensure!(
                        cert_tls.is_some() || acme.is_some(),
                        "--https-listen needs --tls-cert and --tls-key, or --acme-domain"
                    );
                    Some(a.parse().context("--https-listen must be address:port")?)
                }
                None => None,
            };
            let tls = if https_addr.is_some() {
                None
            } else {
                cert_tls.clone()
            };
            if tls.is_none() && !addr.ip().is_loopback() && !insecure_http {
                bail!("refusing plain HTTP on {addr}: give --tls-cert/--tls-key, or --insecure-http behind a TLS proxy");
            }
            let scheme = if tls.is_some() { "https" } else { "http" };

            // Tailscale: HTTPS on the tailnet address with Tailscale's certificate.
            let ts_port = tailscale_port.unwrap_or(addr.port());
            ensure!(
                matches!(tailscale.as_str(), "auto" | "on" | "off"),
                "--tailscale is auto, on or off"
            );
            let ts_options = blastfurnace_server::tailscale::Options {
                port: ts_port,
                dir: tls_dir.clone(),
                pq_only,
            };
            let ts_wanted = tailscale == "on";
            let ts = if tailscale == "off" {
                None
            } else if addr.ip().is_unspecified() && addr.port() == ts_port {
                let e = format!(
                    "--listen {addr} already covers the Tailscale address; give --tailscale-port"
                );
                ensure!(!ts_wanted, "--tailscale on: {e}");
                blastfurnace_server::report!("Not serving on Tailscale: {e}");
                None
            } else {
                let r = blastfurnace_server::tailscale::ready(&ts_options);
                if let (Err(w), true) = (&r, ts_wanted) {
                    bail!("--tailscale on: {}", w.detail);
                }
                Some(r)
            };
            if ts.is_none() {
                blastfurnace_server::admin::set_status(
                    "tailscale",
                    serde_json::json!({"on": false, "detail": "off"}),
                );
            }
            // The name on the tailnet, or the last one while Tailscale is
            // still starting (a machine that just booted).
            let ts_name = match &ts {
                Some(Ok(r)) => Some(r.node.dns.clone()),
                Some(Err(w)) if matches!(w.state, "not_connected" | "failed") => {
                    let store = open(&at)?;
                    blastfurnace_server::tailscale::last_name(&store)
                }
                _ => None,
            };
            // Only an address that can be opened: one that can't is never
            // the public URL, nor announced on the network.
            let https_opens = https_addr.filter(|a| match can_bind(*a) {
                Ok(()) => true,
                Err(e) => {
                    blastfurnace_server::report!("Not serving on https://{a}: {e}");
                    false
                }
            });
            let public_url = public_url.unwrap_or_else(|| match (&https_opens, &ts_name) {
                (Some(a), _) => format!("https://{a}"),
                (None, Some(dns)) => blastfurnace_server::tailscale::url(dns, ts_port),
                _ => format!("{scheme}://{addr}"),
            });
            let store = open(&at)?;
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
            if hidden {
                srv.set_hidden(true);
            }
            // The other teams here, each a server of its own.
            if !hosted {
                use blastfurnace_server::hosting;
                srv.set_hosting(hosting::Teams::load(
                    &cli.data,
                    hosting::Plan {
                        listen: addr,
                        insecure_http,
                        cert: tls_cert.clone().zip(tls_key.clone()),
                        https: https_opens,
                        acme: acme.as_ref().map(|c| hosting::Acme {
                            email: c.email.clone(),
                            directory: Some(c.directory.clone()),
                            root: c.root.clone(),
                        }),
                        tailscale: tailscale.clone(),
                        pq_only,
                        bonjour: !no_bonjour,
                        public_url: set_url.clone(),
                    },
                    &srv.config.public_url,
                    keys::place(&at.data, at.db_key.as_deref())?,
                )?);
            }
            // The certificate kept, or a stand-in until the authority's arrives.
            let acme_live = match &acme {
                Some(c) => {
                    let live = blastfurnace_server::tls::Reloading::new(
                        srv.with_store(|s| blastfurnace_server::acme::initial(s, c))?,
                    );
                    cert_tls = Some(blastfurnace_server::tls::config_acme(
                        live.clone(),
                        pq_only,
                    )?);
                    Some(live)
                }
                None => None,
            };
            if let Some(r) = flux_node {
                let r = Some(r.as_str()).filter(|r| *r != "off");
                if let Some(n) = blastfurnace_server::flux::set_node(&srv, r)? {
                    blastfurnace_server::report!("Flux node beside {n}");
                }
            }
            more_files();
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()?;
            let pq = if pq_only {
                ", post-quantum TLS only"
            } else {
                ", post-quantum TLS preferred"
            };
            let certs: Vec<String> = tls_cert.iter().map(|p| p.display().to_string()).collect();
            blastfurnace_server::admin::set_status("certs", serde_json::json!(certs));
            blastfurnace_server::setup::announce(&srv)?;
            // Whoever made a hosted team decided that it opens; only its
            // first admin's link registers.
            let pending = srv.setup_needed() && !hosted;
            rt.block_on(async move {
                use blastfurnace_server::report;
                if hosted {
                    blastfurnace_server::hosting::follow_host(srv.clone());
                } else {
                    srv.start_hosting();
                }
                if let (Some(c), Some(live)) = (acme, acme_live) {
                    report!(
                        "Web certificate for {} from {}, renewed by itself",
                        c.domains.join(", "),
                        c.directory
                    );
                    blastfurnace_server::acme::spawn(srv.clone(), c, live);
                }
                // Until setup is done (`setup`) only loopback listens: a
                // --listen elsewhere waits behind a loopback stand-in on its
                // port, and --https-listen, Tailscale and Bonjour wait too.
                let mut now = vec![];
                let mut stand_in = vec![];
                let mut wait_listen = None;
                if pending && !addr.ip().is_loopback() {
                    let local = std::net::SocketAddr::new(
                        if addr.is_ipv6() {
                            std::net::Ipv6Addr::LOCALHOST.into()
                        } else {
                            std::net::Ipv4Addr::LOCALHOST.into()
                        },
                        addr.port(),
                    );
                    stand_in.push((tokio::net::TcpListener::bind(local).await?, tls.clone()));
                    report!(
                        "setup: on {scheme}://{local} only until setup is done; then on {scheme}://{addr} (public URL {public_url})"
                    );
                    wait_listen = Some(addr);
                } else {
                    now.push((tokio::net::TcpListener::bind(addr).await?, tls.clone()));
                    report!(
                        "Blastfurnace server on {scheme}://{addr} (public URL {public_url}){}",
                        if tls.is_some() { pq } else { "" }
                    );
                }
                if pending && (https_addr.is_some() || ts.is_some() || !no_bonjour) {
                    report!("setup: Tailscale, --https-listen and Bonjour wait until setup is done; no restart needed");
                }
                let s2 = srv.clone();
                let later = async move {
                    let mut out: Vec<blastfurnace_server::Listener> = vec![];
                    let mut shown = vec![format!("{scheme}://{addr}")];
                    if let Some(a) = wait_listen {
                        // The stand-in lets go of the port as setup ends.
                        let mut tries = 0;
                        loop {
                            match tokio::net::TcpListener::bind(a).await {
                                Ok(l) => {
                                    out.push((l, tls.clone()));
                                    report!("Blastfurnace server on {scheme}://{a} (public URL {public_url})");
                                    break;
                                }
                                Err(e) if tries < 50 => {
                                    tries += 1;
                                    let _ = e;
                                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                                }
                                Err(e) => {
                                    report!("Not serving on {a}: {e}");
                                    break;
                                }
                            }
                        }
                    }
                    if let (Some(a), Some(cfg)) = (https_opens, cert_tls) {
                        match tokio::net::TcpListener::bind(a).await {
                            Ok(l) => {
                                if let (true, Ok(at), Some(name)) =
                                    (hosted, l.local_addr(), host_name(&public_url))
                                {
                                    blastfurnace_server::tls::set_behind(at, &name);
                                }
                                out.push((l, Some(cfg)));
                                report!("Also on https://{a}{pq}");
                                shown.push(format!("https://{a}"));
                            }
                            Err(e) => report!("Not serving on https://{a}: {e}"),
                        }
                    }
                    blastfurnace_server::admin::set_status("listeners", serde_json::json!(shown));
                    match ts {
                        Some(first) => blastfurnace_server::tailscale::spawn(
                            s2.clone(),
                            ts_options,
                            first,
                            ts_wanted,
                        ),
                        None => s2.set_tailnet(blastfurnace_server::reach::Tailnet {
                            state: "off".into(),
                            ..Default::default()
                        }),
                    }
                    // Announce on the local network, on the port of the public URL.
                    if no_bonjour {
                        blastfurnace_server::admin::set_status("bonjour", serde_json::json!({"on": false, "detail": "off"}));
                    } else {
                        let port = public_url
                            .rsplit_once(':')
                            .and_then(|(_, p)| p.trim_end_matches('/').parse::<u16>().ok())
                            .unwrap_or(if public_url.starts_with("https://") {
                                443
                            } else {
                                80
                            });
                        let company: String = s2
                            .with_store(|s| blastfurnace_server::dht::company_id(s))
                            .unwrap_or_default();
                        blastfurnace_server::bonjour::spawn(s2.clone(), public_url, company, port);
                    }
                    out
                };
                if pending {
                    blastfurnace_server::serve_staged(srv, now, stand_in, Some(Box::pin(later))).await
                } else {
                    now.extend(later.await);
                    blastfurnace_server::serve_all(srv, now).await
                }
            })
        }
        Cmd::User { cmd } => {
            let store = open(&at)?;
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
                    if admin {
                        blastfurnace_server::setup::finish(&store, Some(&cli.data))?;
                    }
                    println!("{}", serde_json::to_string_pretty(&a)?);
                }
                UserCmd::Password { handle } => {
                    let a = blastfurnace_server::hidden::by_own_handle(&store, &handle)?
                        .context("no such account")?;
                    db::set_password(&store, &a.id, &read_password()?)?;
                    db::audit(&store, "cli", "password_set", &a.handle)?;
                    println!("Password changed; {} is signed out everywhere.", a.handle);
                }
                UserCmd::Maester { handle, off } => {
                    let a = blastfurnace_server::hidden::by_own_handle(&store, &handle)?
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
                    let hidden = blastfurnace_server::hidden::ids(&store)?;
                    for a in store.accounts()? {
                        let a = blastfurnace_server::hidden::own(&store, &a.id)?.unwrap_or(a);
                        println!(
                            "{}\t@{}\t{}{}{}",
                            a.id,
                            a.handle,
                            a.name,
                            if a.agent { "\t(agent)" } else { "" },
                            if hidden.contains(&a.id) {
                                "\t(hidden)"
                            } else {
                                ""
                            }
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
            let store = open(&at)?;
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
            network,
            command,
            check_command,
            every,
            finality,
            multi_chain,
            second_chain,
            second_network,
            second_command,
            second_check_command,
            second_every,
            explorer,
            now,
            resolve,
            txid,
            revoke_key,
            reason,
            algod,
            algorand_key_file,
            algorand_new_key,
        } => {
            if let Some(p) = algorand_new_key {
                let addr = blastfurnace_server::algorand::new_key(&p)?;
                println!("{addr}");
                eprintln!(
                    "Fund this address, then: anchor --algod URL --algorand-key-file {}",
                    p.display()
                );
                return Ok(());
            }
            let store = open(&at)?;
            if let Some(r) = resolve {
                blastfurnace_server::anchor::resolve(&store, &r, txid.as_deref())?;
                db::audit(&store, "cli", "anchor_resolved", &r)?;
                println!(
                    "{r}: {}",
                    if txid.is_some() {
                        "transaction id recorded"
                    } else {
                        "will be sent again"
                    }
                );
                return Ok(());
            }
            if let Some(k) = revoke_key {
                blastfurnace_server::federation::revoke_key(&store, &k, &reason)?;
                db::audit(&store, "cli", "server_key_revoked", &k)?;
                println!("{k} revoked");
                return Ok(());
            }
            let mut c = blastfurnace_server::anchor::config(&store)?;
            if let Some(x) = chain {
                c.chain = x;
            }
            if let Some(x) = network {
                c.network = x;
            }
            if let Some(x) = check_command {
                c.check_command = x;
            }
            if let Some(x) = finality {
                c.finality = x;
            }
            if let Some(x) = multi_chain {
                c.multi_chain = matches!(x.as_str(), "on" | "true" | "yes" | "1");
            }
            let mut second = c
                .second
                .clone()
                .unwrap_or_else(blastfurnace_server::anchor::algorand);
            let touched = second_chain.is_some()
                || second_network.is_some()
                || second_command.is_some()
                || second_check_command.is_some()
                || second_every.is_some();
            if let Some(x) = second_chain {
                second.chain = x;
            }
            if let Some(x) = second_network {
                second.network = x;
            }
            if let Some(x) = second_command {
                second.command = x;
            }
            if let Some(x) = second_check_command {
                second.check_command = x;
            }
            if let Some(x) = second_every {
                second.every_minutes = x;
            }
            let touched = touched
                || ((algod.is_some() || algorand_key_file.is_some()) && c.chain != "algorand");
            if c.chain == "algorand" {
                if let Some(x) = &algod {
                    c.algod = x.clone();
                }
                if let Some(x) = &algorand_key_file {
                    c.key_file = x.clone();
                }
            } else {
                if let Some(x) = &algod {
                    second.algod = x.clone();
                }
                if let Some(x) = &algorand_key_file {
                    second.key_file = x.clone();
                }
            }
            if touched {
                c.second = Some(second);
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
                let made = blastfurnace_server::anchor::tick(&srv, true)?;
                if made.is_empty() {
                    println!("nothing new to anchor");
                }
                for m in made {
                    println!("anchor {m}");
                }
            }
            Ok(())
        }
        Cmd::Admin { cmd } => {
            let store = open(&at)?;
            let a = match cmd {
                AdminCmd::Create { handle, name } => {
                    let pw = read_password()?;
                    let a = db::create_account(&store, &handle, &name, Some(&pw), true, false)?;
                    db::audit(&store, "cli", "admin_created", &a.handle)?;
                    a
                }
                AdminCmd::Grant { handle } => {
                    let a = blastfurnace_server::hidden::by_own_handle(
                        &store,
                        handle.trim_start_matches('@'),
                    )?
                    .context("no such account")?;
                    ensure!(!a.agent, "an agent can't be a server admin");
                    ensure!(
                        !blastfurnace_server::areas::limited(&store, &a.id)?,
                        "@{} is limited to certain areas; give them full access first",
                        a.handle
                    );
                    store
                        .conn()
                        .execute("UPDATE srv_accounts SET admin = 1 WHERE id = ?1", [&a.id])?;
                    db::audit(&store, "cli", "admin_granted", &a.handle)?;
                    a
                }
            };
            blastfurnace_server::setup::finish(&store, Some(&cli.data))?;
            println!(
                "@{} is a server admin. A running server finishes setup within seconds.",
                a.handle
            );
            Ok(())
        }
        Cmd::SetupToken { days } => {
            let store = open(&at)?;
            ensure!(
                blastfurnace_server::setup::needed(&store)?,
                "this server has an admin already; setup is done"
            );
            let t = blastfurnace_server::setup::issue_for(
                &store,
                blastfurnace_proto::now_ms(),
                days * blastfurnace_server::sessions::DAY,
            )?;
            let f = blastfurnace_server::setup::write_file(&cli.data, &t)?;
            db::audit(&store, "cli", "setup_token_issued", "")?;
            eprintln!(
                "Also written to {} (single use, {} hours).",
                f.display(),
                days * 24
            );
            println!("{t}");
            Ok(())
        }
        Cmd::Invite => {
            let store = open(&at)?;
            let code = db::create_invite(&store, "cli", 7)?;
            db::audit(&store, "cli", "invite_created", "")?;
            println!("{code}");
            Ok(())
        }
        Cmd::Ai {
            provider,
            model,
            endpoint,
            port,
            relays,
            key,
        } => {
            let store = open(&at)?;
            if provider.is_some()
                || model.is_some()
                || endpoint.is_some()
                || port.is_some()
                || relays.is_some()
                || key
            {
                let mut cfg = blastfurnace_server::ai::get(&store)?;
                if let Some(p) = provider {
                    // Another provider starts from its own address.
                    if p != cfg.provider {
                        cfg.endpoint.clear();
                        cfg.relays = false;
                    }
                    cfg.provider = p;
                }
                if let Some(r) = relays {
                    cfg.relays = r;
                } else if port.is_some() {
                    eprintln!(
                        "note: this counts as a model on this machine; if it passes prompts on to the internet, add --relays true"
                    );
                }
                if let Some(m) = model {
                    cfg.model = m;
                }
                if let Some(e) = endpoint {
                    cfg.endpoint = e;
                }
                if let Some(p) = port {
                    cfg.endpoint.clear();
                    cfg.port = Some(p);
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
            let store = open(&at)?;
            println!("Audit log intact: {} entries.", db::verify_audit(&store)?);
            Ok(())
        }
        Cmd::AdminKey { name, admin, days } => {
            let store = open(&at)?;
            blastfurnace_server::db::migrate(&store)?;
            let account: String = match admin {
                Some(h) => {
                    blastfurnace_server::hidden::by_own_handle(&store, h.trim_start_matches('@'))?
                        .map(|a| a.id)
                        .context("no such account")?
                }
                None => store
                    .conn()
                    .query_row(
                        "SELECT id FROM srv_accounts WHERE admin = 1 ORDER BY created_at LIMIT 1",
                        [],
                        |r| r.get(0),
                    )
                    .context("no server admin yet")?,
            };
            blastfurnace_server::sessions::load(&store);
            let expires = days.map(|d| {
                blastfurnace_proto::now_ms() + d.clamp(1, 365) * blastfurnace_server::sessions::DAY
            });
            let k = blastfurnace_server::admin::create_key(&store, &account, &name, expires)?;
            eprintln!(
                "Ends {} (ms since 1970); rotate it before then (POST /v1/admin/keys/{}/rotate).",
                k["expires_at"],
                k["id"].as_str().unwrap_or("")
            );
            println!("{}", k["key"].as_str().unwrap_or(""));
            Ok(())
        }
    }
}

/// Each connection is an open file, and the usual limit (256 on macOS,
/// 1,024 on Linux) is soon reached: asks for as many as the listener takes
/// ([`blastfurnace_server::tls`]) and room for the database and files.
/// A saved `https_listen`, if it can be served: an address, and a
/// certificate given at start (or ACME).
fn https_usable(a: &str, has_cert: bool) -> std::result::Result<std::net::SocketAddr, String> {
    let addr: std::net::SocketAddr = a.parse().map_err(|_| "it isn't address:port".to_string())?;
    if !has_cert {
        return Err(
            "no certificate was given at start (--tls-cert and --tls-key, or --acme-domain)".into(),
        );
    }
    Ok(addr)
}

/// Whether this server may listen on `a` now: a port below 1024 without
/// the right to, or one another program has, can't.
fn can_bind(a: std::net::SocketAddr) -> std::io::Result<()> {
    std::net::TcpListener::bind(a).map(drop)
}

/// The name in a web address.
fn host_name(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?']).next()?;
    Some(host.split(':').next()?.to_string())
}

fn more_files() {
    #[cfg(unix)]
    // SAFETY: both calls only read and write the struct they're given.
    unsafe {
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 && l.rlim_cur < 8192 {
            l.rlim_cur = l.rlim_max.min(8192);
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}

#[cfg(test)]
mod listen_tests {
    use super::{can_bind, https_usable};

    #[test]
    fn a_saved_https_address_without_a_certificate_is_skipped() {
        assert!(https_usable("0.0.0.0:443", false)
            .unwrap_err()
            .contains("no certificate"));
        assert!(https_usable("not an address", true).is_err());
        assert_eq!(https_usable("127.0.0.1:8443", true).unwrap().port(), 8443);
    }

    #[test]
    fn an_address_in_use_is_not_offered() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = held.local_addr().unwrap();
        assert!(can_bind(a).is_err());
        drop(held);
        assert!(can_bind(a).is_ok());
    }
}
