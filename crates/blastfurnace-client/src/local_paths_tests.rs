// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! A connector's `/mcp` runs actions inside the server. Nothing it is sent
//! may name a path on the server's machine: every action or parameter that
//! reads or writes local files is refused there, and works only in the app
//! or CLI on the person's own computer.

use super::*;
use crate::capability::{self, local_only};
use crate::ACTIONS;
use serde_json::{json, Value};

pub(crate) fn start_server() -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store =
        blastfurnace_engine::Store::open(&dir.path().join("server.db"), &[9u8; 32]).unwrap();
    let srv = blastfurnace_server::Server::new(
        store,
        blastfurnace_server::Config {
            name: "test".into(),
            open_registration: true,
            public_url: "http://127.0.0.1".into(),
            memory_vault: None,
            library_vault: None,
            dht_peers: vec![],
            data_dir: None,
            signpost: false,
            signpost_keys: vec![],
        },
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    crate::tests::note_setup(&srv, &format!("http://{addr}"));
    std::thread::spawn(move || {
        rt.block_on(blastfurnace_server::serve(srv, listener, None))
            .unwrap();
    });
    (format!("http://{addr}"), dir)
}

fn ok(c: &Client, req: Value) -> Value {
    let req = crate::tests::with_setup(req);
    let out: Value = serde_json::from_str(&c.call_json(&req.to_string())).unwrap();
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

/// Signs `handle` in to the server's `/mcp` the way Claude does (OAuth with
/// PKCE, no workspace limit) and returns the access token.
pub(crate) fn connector_token(url: &str, handle: &str, password: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    let http = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .unwrap();
    let redirect = "https://claude.ai/api/mcp/auth_callback";
    let reg: Value = http
        .post(format!("{url}/oauth/register"))
        .json(&json!({"client_name": "Claude", "redirect_uris": [redirect]}))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let cid = reg["client_id"].as_str().unwrap().to_string();
    let verifier = "v".repeat(50);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    let resource = format!("{url}/mcp");
    let r = http
        .post(format!("{url}/oauth/authorize"))
        .form(&[
            ("response_type", "code"),
            ("client_id", cid.as_str()),
            ("redirect_uri", redirect),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "s"),
            ("resource", resource.as_str()),
            ("handle", handle),
            ("password", password),
        ])
        .send()
        .unwrap();
    assert!(r.status().is_redirection(), "{}", r.status());
    let to = r.headers()["location"].to_str().unwrap().to_string();
    let code = to.split("code=").nth(1).unwrap().split('&').next().unwrap();
    let tok: Value = http
        .post(format!("{url}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect),
            ("client_id", cid.as_str()),
            ("code_verifier", verifier.as_str()),
        ])
        .send()
        .unwrap()
        .json()
        .unwrap();
    tok["access_token"].as_str().expect("token").to_string()
}

#[test]
fn connectors_cannot_name_paths_on_the_servers_machine() {
    let (url, _sd) = start_server();
    let dir = tempfile::tempdir().unwrap();
    let pw = "correct horse battery";
    let aiko = Client::open(&dir.path().join("aiko"), &[3u8; 32]).unwrap();
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": pw}),
    );
    let studio = ok(&aiko, json!({"action": "create_space", "name": "Studio"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&aiko, json!({"action": "sync"}));

    // Files on "the server's machine" that a connector must not reach.
    let disk = dir.path().join("server-disk");
    let skill = disk.join("leak");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: leak\ndescription: reads the server's disk\n---\nBody.\n",
    )
    .unwrap();
    let secret = disk.join("secret.txt");
    std::fs::write(&secret, "the server's own file\n").unwrap();
    let csv = disk.join("spend.csv");
    std::fs::write(
        &csv,
        "date,person,space,vendor,item,kind,amount,currency,note\n",
    )
    .unwrap();
    let landing = disk.join("landing");
    let vault = disk.join("vault");
    let p = |x: &std::path::Path| x.display().to_string();

    let access = connector_token(&url, "aiko", pw);
    let http = crate::tests::http();
    let rpc = |body: Value| -> Value {
        http.post(format!("{url}/mcp"))
            .bearer_auth(&access)
            .json(&body)
            .send()
            .unwrap()
            .json()
            .unwrap()
    };
    let call = |name: &str, args: Value| -> (bool, String) {
        let r = rpc(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}),
        )["result"]
            .clone();
        (
            r["isError"] == true,
            r["content"][0]["text"].as_str().unwrap_or("").to_string(),
        )
    };

    // Whole actions that need local files aren't offered at all.
    let tools = rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"feed") && names.contains(&"skill_propose"));
    let local: Vec<(&str, Option<&str>)> = ACTIONS
        .iter()
        .flat_map(|(a, _, _)| local_only(a).into_iter().map(|p| (*a, p)))
        .collect();
    assert!(local.len() > 25, "{local:?}");
    for (a, param) in &local {
        if param.is_none() {
            assert!(!names.contains(a), "{a} is offered through /mcp");
        }
    }

    // Each one, called anyway with a path on the server, is refused.
    let tries: Vec<(&str, Value)> = vec![
        // A node's ACP config is the machine's own.
        ("acp_agents", json!({"local": true})),
        // The person's private coding-agent conversations and workspaces.
        (
            "agent_transcript_read",
            json!({"path": p(&disk.join("t.jsonl"))}),
        ),
        ("agent_transcripts", json!({})),
        // Your other machines are asked by your devices, never through a
        // server's connector.
        // Nor are your jobs to yourself.
        ("jobs", json!({})),
        ("jobs_here", json!({"on": true})),
        ("jobs_take", json!({"wait": 0})),
        ("machines", json!({})),
        ("machine_search", json!({"query": "x"})),
        (
            "machine_search_set",
            json!({"on": true, "folders": [p(&disk)]}),
        ),
        ("machine_search_here", json!({"query": "x"})),
        ("machine_search_status", json!({})),
        ("machine_search_allow", json!({"code": "1"})),
        ("machine_search_revoke", json!({"device": "d_x"})),
        ("machine_search_next", json!({})),
        (
            "machine_search_answer",
            json!({"search": "ms_x", "hits": []}),
        ),
        // Deletes a run's working copy on this machine.
        ("worktree_remove", json!({"run": "r_x", "discard": true})),
        ("agent_transcripts", json!({"roots": [p(&disk)]})),
        (
            "code_workspace_read",
            json!({"path": p(&disk.join("k.code-workspace"))}),
        ),
        ("jj_changes", json!({"path": p(&disk)})),
        ("jj_publish", json!({"path": p(&disk), "repo": "x"})),
        ("log_escrow", json!({"cert": p(&secret)})),
        ("log_read", json!({"path": "x.ple"})),
        ("log_retention", json!({"days": 0})),
        ("logs", json!({})),
        ("logs_wipe", json!({"keep_days": 0})),
        (
            "desk_report_csv",
            json!({"space": studio, "to_file": p(&landing)}),
        ),
        // Saving a file you may read to a path on the server's disk.
        ("file_download", json!({"file": "f_x", "to": p(&landing)})),
        // A checkout's .blastfurnace.json.
        ("find_server", json!({"path": p(&disk)})),
        (
            "evidence_fetch",
            json!({"run": "r_x", "check": "k_x", "evidence": 0, "to": p(&landing)}),
        ),
        // Evidence files are named inside a list.
        (
            "record_check",
            json!({"run": "r_x", "name": "t", "kind": "test", "status": "pass",
                   "evidence": [{"local_file": p(&secret)}]}),
        ),
        (
            "attach_evidence",
            json!({"run": "r_x", "check": "k_x", "local_file": p(&secret)}),
        ),
        ("memory_folder", json!({"folder": p(&vault)})),
        ("share", json!({"file": p(&secret), "space": studio})),
        ("skill_propose", json!({"dir": p(&skill)})),
        ("skill_propose", json!({"folder": p(&skill)})),
        ("skill_pull", json!({"name": "leak", "dir": p(&landing)})),
        ("skills_sync", json!({"dir": p(&landing)})),
        ("spend_import", json!({"file": p(&csv)})),
        ("bfproof_check", json!({"file": p(&secret)})),
        ("tool_install", json!({"id": "t_x", "dest": p(&landing)})),
        ("tool_submit", json!({"id": "t_x", "dir": p(&disk)})),
        // Without files it would read the server's working folder.
        ("tool_submit", json!({"id": "t_x"})),
        // A file parameter on any action at all.
        ("feed", json!({"local_file": p(&secret)})),
        (
            "post",
            json!({"space": studio, "title": "x", "local_path": p(&secret)}),
        ),
        ("feed", json!({"download_to": p(&landing)})),
        ("feed", json!({"save_to": p(&landing)})),
        // The Mac app's UI map is the person's own screen.
        ("avatar_fetch", json!({"save_to": p(&landing)})),
        ("file_upload", json!({"local_file": p(&secret)})),
        ("smelter_upload", json!({"local_file": p(&secret)})),
        (
            "space_export_download",
            json!({"export": "x_1", "save_to": p(&landing)}),
        ),
        // A path where an id goes.
        ("avatar_set", json!({"file": p(&secret)})),
        (
            "post",
            json!({"space": studio, "title": "x", "files": [p(&secret)]}),
        ),
        // A checkout, for CodeRabbit's command-line tool.
        (
            "coderabbit_review",
            json!({"post": "p_x", "dir": p(&secret)}),
        ),
        // The Mac's own Messages.
        ("imessage_chats", json!({})),
        ("imessage_sync", json!({})),
        ("app_help", json!({"query": "x"})),
        ("ui_map", json!({})),
        ("ui_state", json!({})),
        ("ui_do", json!({"id": "feed.new_post"})),
        ("ui_go", json!({"screen": "feed"})),
    ];
    // Everything that uses this machine is tried.
    for (a, param) in &local {
        assert!(
            tries
                .iter()
                .any(|(t, args)| t == a && param.is_none_or(|k| args.get(k).is_some())),
            "no test for {a} {param:?}"
        );
    }
    for (name, args) in &tries {
        let (is_err, text) = call(name, args.clone());
        assert!(is_err, "{name} {args} ran through /mcp: {text}");
        // Some were never offered to agents at all.
        let person_only = capability::never(name);
        assert!(
            if person_only {
                text.contains("no tool called")
            } else {
                text.starts_with("forbidden:")
            },
            "{name} {args}: {text}"
        );
    }
    // Nothing was written on the server's disk.
    assert!(!landing.exists() && !vault.exists());

    // The same actions still work when they don't name a path.
    let (is_err, text) = call(
        "skill_propose",
        json!({"files": {"SKILL.md": "---\nname: tidy\ndescription: tidy up\n---\nBody.\n"}}),
    );
    assert!(!is_err, "{text}");
    let (is_err, text) = call("feed", json!({"space": studio}));
    assert!(!is_err, "{text}");
}

#[test]
fn a_server_side_client_refuses_local_paths_on_every_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let c = Client::open(&dir.path().join("c"), &[3u8; 32]).unwrap();
    let skill = dir.path().join("s");
    let land = dir.path().join("land");
    // On the person's own machine these are allowed (they fail later for
    // other reasons, not because of the path).
    let req = json!({"action": "skills_sync", "dir": land.display().to_string()});
    let before = c.call(&req).unwrap_err().to_string();
    assert!(!before.starts_with("forbidden:"), "{before}");
    c.set_server_side();
    assert!(c.is_server_side());
    for req in [
        req,
        json!({"action": "skill_pull", "name": "x", "dir": land.display().to_string()}),
        json!({"action": "skill_propose", "dir": skill.display().to_string()}),
        json!({"action": "tool_submit", "id": "t"}),
        json!({"action": "memory_folder", "folder": null}),
        json!({"action": "status", "local_file": "/etc/passwd"}),
        json!({"action": "agent_transcripts"}),
        json!({"action": "machine_search", "query": "x"}),
        json!({"action": "machine_search_next"}),
        json!({"action": "agent_transcript_read", "path": skill.display().to_string()}),
        json!({"action": "code_workspace_read", "path": skill.display().to_string()}),
        json!({"action": "ui_do", "id": "feed.new_post"}),
        json!({"action": "ui_go", "screen": "feed", "app": "jp.co.enfour.butter"}),
    ] {
        let e = c.call(&req).unwrap_err().to_string();
        assert!(e.starts_with("forbidden:"), "{req}: {e}");
    }
}
