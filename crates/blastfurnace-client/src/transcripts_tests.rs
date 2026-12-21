// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Reading coding-agent transcripts and code workspaces on the person's own
//! computer. Every fixture is made up here; no real transcript is read.

use super::*;
use serde_json::{json, Value};

fn client(dir: &tempfile::TempDir) -> Client {
    Client::open(&dir.path().join("lib"), &[5u8; 32]).unwrap()
}

fn ok(c: &Client, req: Value) -> Value {
    let out: Value = serde_json::from_str(&c.call_json(&req.to_string())).unwrap();
    assert_eq!(out["ok"], true, "{req} -> {out}");
    out["result"].clone()
}

fn err(c: &Client, req: Value) -> String {
    c.call(&req).unwrap_err().to_string()
}

fn lines(v: &[Value]) -> String {
    v.iter().map(|l| format!("{l}\n")).collect()
}

fn claude_fixture() -> String {
    let base = json!({"sessionId": "11111111-2222-3333-4444-555555555555", "cwd": "/work/kiln", "gitBranch": "main", "version": "2.0.0"});
    let ev = |extra: Value| {
        let mut v = base.clone();
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    let blob = "A".repeat(5000);
    let mut out = lines(&[
        json!({"type": "summary", "summary": "Speed up the kiln tests", "leafUuid": "u9"}),
        ev(json!({"type": "user", "timestamp": "2026-12-01T10:00:00Z",
            "message": {"role": "user", "content": "Why are the tests slow?<system-reminder>secret harness noise</system-reminder>"}})),
        ev(
            json!({"type": "assistant", "timestamp": "2026-12-01T10:00:05Z",
            "message": {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "private chain of thought"},
                {"type": "text", "text": "Let me look."},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}}
            ]}}),
        ),
        ev(json!({"type": "user", "timestamp": "2026-12-01T10:00:09Z",
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "x".repeat(2000)},
            {"type": "image", "source": {"type": "base64", "data": blob}}
        ]}})),
        ev(
            json!({"type": "user", "isMeta": true, "timestamp": "2026-12-01T10:00:10Z",
            "message": {"role": "user", "content": "<local-command-caveat>meta</local-command-caveat>"}}),
        ),
        ev(json!({"type": "system", "timestamp": "2026-12-01T10:00:11Z", "content": "hook ran"})),
        ev(json!({"type": "file-history-snapshot", "snapshot": {}})),
    ]);
    out.push_str("{ this line is broken\n");
    out.push_str(&lines(&[ev(
        json!({"type": "assistant", "timestamp": "2026-12-01T10:01:00Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "The build cache was cold."}]}}),
    )]));
    out
}

fn codex_fixture() -> String {
    lines(&[
        json!({"timestamp": "2026-12-02T09:00:00.000Z", "type": "session_meta", "payload": {
            "id": "0199aaaa-bbbb-cccc-dddd-eeeeffff0000", "timestamp": "2026-12-02T09:00:00.000Z",
            "cwd": "/work/bellows", "originator": "codex_cli_rs", "cli_version": "0.120.0",
            "instructions": "be helpful", "git": {"commit_hash": "abc", "branch": "fix/flaky", "repository_url": "git@example.com:o/r.git"}}}),
        json!({"timestamp": "2026-12-02T09:00:01Z", "type": "response_item", "payload": {
            "type": "message", "role": "developer", "content": [{"type": "input_text", "text": "<permissions instructions>…"}]}}),
        json!({"timestamp": "2026-12-02T09:00:01Z", "type": "response_item", "payload": {
            "type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>cwd</environment_context>"}]}}),
        json!({"timestamp": "2026-12-02T09:00:02Z", "type": "response_item", "payload": {
            "type": "message", "role": "user", "content": [{"type": "input_text", "text": "Fix the flaky test"}]}}),
        json!({"timestamp": "2026-12-02T09:00:02Z", "type": "event_msg", "payload": {
            "type": "user_message", "message": "Fix the flaky test", "images": []}}),
        json!({"timestamp": "2026-12-02T09:00:03Z", "type": "turn_context", "payload": {"cwd": "/work/bellows", "model": "m"}}),
        json!({"timestamp": "2026-12-02T09:00:04Z", "type": "response_item", "payload": {
            "type": "reasoning", "summary": [{"type": "summary_text", "text": "thinking"}], "encrypted_content": "zzz"}}),
        json!({"timestamp": "2026-12-02T09:00:05Z", "type": "response_item", "payload": {
            "type": "function_call", "name": "shell", "arguments": "{\"command\":[\"ls\"]}", "call_id": "c1"}}),
        json!({"timestamp": "2026-12-02T09:00:06Z", "type": "response_item", "payload": {
            "type": "function_call_output", "call_id": "c1", "output": "{\"output\":\"Cargo.toml\\nsrc\\n\",\"metadata\":{\"exit_code\":0}}"}}),
        json!({"timestamp": "2026-12-02T09:00:07Z", "type": "event_msg", "payload": {"type": "token_count", "info": null}}),
        json!({"timestamp": "2026-12-02T09:00:08Z", "type": "response_item", "payload": {
            "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Fixed: the test raced the clock."}]}}),
        json!({"timestamp": "2026-12-02T09:00:09Z", "type": "something_new", "payload": {}}),
    ])
}

#[test]
fn reads_a_claude_code_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir);
    let proj = dir.path().join(".claude/projects/-work-kiln");
    std::fs::create_dir_all(&proj).unwrap();
    let f = proj.join("11111111-2222-3333-4444-555555555555.jsonl");
    std::fs::write(&f, claude_fixture()).unwrap();
    let v = ok(&c, json!({"action": "agent_transcript_read", "path": f}));
    assert_eq!(v["source"], "claude_code");
    assert_eq!(v["session"], "11111111-2222-3333-4444-555555555555");
    assert_eq!(v["cwd"], "/work/kiln");
    assert_eq!(v["branch"], "main");
    assert_eq!(v["title"], "Speed up the kiln tests");
    assert_eq!(v["started_at"], 1_796_119_200_000i64);
    assert_eq!(v["lines"], 9);
    assert_eq!(v["skipped"], 1);
    assert_eq!(v["done"], true);
    let m = v["messages"].as_array().unwrap();
    let roles: Vec<&str> = m.iter().map(|x| x["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "tool", "tool", "assistant"]);
    assert_eq!(m[0]["text"], "Why are the tests slow?");
    assert_eq!(m[0]["line"], 2);
    assert_eq!(m[0]["at"], 1_796_119_200_000i64);
    assert_eq!(m[2]["text"], "tool: Bash");
    // Tool output is a short excerpt; images and thinking are gone.
    assert!(m[3]["text"].as_str().unwrap().chars().count() <= 501);
    let all = v.to_string();
    assert!(!all.contains("private chain of thought"));
    assert!(!all.contains("harness noise"));
    assert!(!all.contains("AAAAAAAA"));
    assert!(!all.contains("hook ran") && !all.contains("meta"));

    // Incrementally: after line 3, then a little at a time.
    let v = ok(
        &c,
        json!({"action": "agent_transcript_read", "path": f, "after_line": 3}),
    );
    assert_eq!(v["messages"].as_array().unwrap().len(), 2);
    assert_eq!(v["title"], "Speed up the kiln tests");
    let v = ok(
        &c,
        json!({"action": "agent_transcript_read", "path": f, "max_messages": 2}),
    );
    // Line 3 holds two messages; only line 2's fits whole.
    assert_eq!(v["done"], false);
    assert_eq!(v["lines"], 2);
    assert_eq!(v["messages"].as_array().unwrap().len(), 1);
    let mut after = 0;
    let mut seen = vec![];
    for _ in 0..20 {
        let v = ok(
            &c,
            json!({"action": "agent_transcript_read", "path": f, "after_line": after, "max_messages": 2}),
        );
        seen.extend(v["messages"].as_array().unwrap().iter().cloned());
        after = v["lines"].as_u64().unwrap();
        if v["done"] == true {
            break;
        }
    }
    assert_eq!(seen.len(), 5, "{seen:?}");
}

#[test]
fn reads_codex_rollouts_plain_and_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir);
    let day = dir.path().join(".codex/sessions/2026/12/02");
    std::fs::create_dir_all(&day).unwrap();
    let plain = day.join("rollout-2026-12-02T09-00-00-0199aaaa.jsonl");
    std::fs::write(&plain, codex_fixture()).unwrap();
    let zst = day.join("rollout-2026-12-02T10-00-00-0199bbbb.jsonl.zst");
    std::fs::write(
        &zst,
        zstd::stream::encode_all(codex_fixture().as_bytes(), 3).unwrap(),
    )
    .unwrap();
    for f in [&plain, &zst] {
        let v = ok(&c, json!({"action": "agent_transcript_read", "path": f}));
        assert_eq!(v["source"], "codex", "{f:?}");
        assert_eq!(v["session"], "0199aaaa-bbbb-cccc-dddd-eeeeffff0000");
        assert_eq!(v["cwd"], "/work/bellows");
        assert_eq!(v["branch"], "fix/flaky");
        assert_eq!(v["started_at"], 1_796_202_000_000i64);
        assert_eq!(v["lines"], 12);
        assert_eq!(v["done"], true);
        let m = v["messages"].as_array().unwrap();
        let got: Vec<(&str, &str)> = m
            .iter()
            .map(|x| (x["role"].as_str().unwrap(), x["text"].as_str().unwrap()))
            .collect();
        // The user's turn once (not twice), no instructions or reasoning.
        assert_eq!(
            got,
            [
                ("user", "Fix the flaky test"),
                ("tool", "tool: shell"),
                ("tool", "Cargo.toml\nsrc"),
                ("assistant", "Fixed: the test raced the clock."),
            ]
        );
    }
}

#[test]
fn refuses_what_isnt_a_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir);
    let read = |p: &std::path::Path| err(&c, json!({"action": "agent_transcript_read", "path": p}));
    // Relative paths, folders, other kinds of file.
    let e = err(
        &c,
        json!({"action": "agent_transcript_read", "path": "x.jsonl"}),
    );
    assert!(e.starts_with("invalid:"), "{e}");
    let folder = dir.path().join("folder.jsonl");
    std::fs::create_dir_all(&folder).unwrap();
    assert!(read(&folder).contains("not a regular file"));
    let other = dir.path().join("notes.txt");
    std::fs::write(&other, "{}").unwrap();
    assert!(read(&other).contains(".jsonl"));
    // A .jsonl that's something else entirely.
    let junk = dir.path().join("junk.jsonl");
    std::fs::write(&junk, "{\"hello\": 1}\nnot json\n").unwrap();
    assert!(read(&junk).contains("not a Claude Code or Codex transcript"));
    // A link to a file that isn't a transcript is judged by what it points to.
    #[cfg(unix)]
    {
        let link = dir.path().join("sneaky.jsonl");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(read(&link).contains(".jsonl"));
    }
    // A zstd stream that isn't one.
    let bad = dir.path().join("rollout-bad.jsonl.zst");
    std::fs::write(&bad, b"not zstd at all").unwrap();
    assert!(read(&bad).starts_with("invalid:"));
}

#[test]
fn lists_transcripts_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir);
    let claude = dir.path().join(".claude/projects");
    let codex = dir.path().join(".codex/sessions");
    std::fs::create_dir_all(claude.join("-work-kiln")).unwrap();
    std::fs::create_dir_all(codex.join("2026/12/02")).unwrap();
    let old = claude.join("-work-kiln/a.jsonl");
    std::fs::write(&old, claude_fixture()).unwrap();
    let new = codex.join("2026/12/02/rollout-x.jsonl.zst");
    std::fs::write(&new, b"").unwrap();
    std::fs::write(claude.join("-work-kiln/notes.md"), "no").unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(past)
        .unwrap();
    // A link out of the roots is not followed.
    #[cfg(unix)]
    {
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("leak.jsonl"), "{}").unwrap();
        std::os::unix::fs::symlink(&outside, claude.join("linked")).unwrap();
    }
    let v = ok(
        &c,
        json!({"action": "agent_transcripts", "roots": [claude, codex]}),
    );
    let t = v["transcripts"].as_array().unwrap();
    assert_eq!(t.len(), 2, "{v}");
    assert_eq!(t[0]["path"], new.display().to_string());
    assert_eq!(t[0]["source"], "codex");
    assert_eq!(t[1]["source"], "claude_code");
    assert_eq!(t[1]["size"], claude_fixture().len());
    assert_eq!(v["truncated"], false);
    let since = t[0]["modified"].as_i64().unwrap() - 60_000;
    let v = ok(
        &c,
        json!({"action": "agent_transcripts", "roots": [claude, codex], "since": since}),
    );
    assert_eq!(v["transcripts"].as_array().unwrap().len(), 1);
    let e = err(
        &c,
        json!({"action": "agent_transcripts", "roots": ["relative"]}),
    );
    assert!(e.starts_with("invalid:"), "{e}");
}

#[test]
fn reads_code_workspaces_and_t3_projects() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir);
    let ws_dir = dir.path().join("work/kiln");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let ws = ws_dir.join("kiln.code-workspace");
    std::fs::write(
        &ws,
        r#"// The kiln workspace
{
    /* folders, some relative */
    "folders": [
        { "path": "." },
        { "path": "../bellows", "name": "Bellows", },
        { "path": "/opt/shared" },
        { "uri": "file:///Users/someone/My%20Code" },
        { "uri": "vscode-remote://ssh-remote+box/srv/app", "name": "Box" },
    ],
    "settings": {
        "editor.tabSize": 4, // trailing comment
        "url": "http://example.com/not-a-comment",
        "files.exclude": { "target": true, },
    },
}
"#,
    )
    .unwrap();
    let v = ok(&c, json!({"action": "code_workspace_read", "path": ws}));
    let base = ws_dir.display().to_string();
    assert_eq!(v["kind"], "vscode");
    assert_eq!(
        v["folders"],
        json!([
            {"path": base},
            {"path": dir.path().join("work/bellows").display().to_string(), "name": "Bellows"},
            {"path": "/opt/shared"},
            {"path": "/Users/someone/My Code"},
            {"path": null, "uri": "vscode-remote://ssh-remote+box/srv/app", "name": "Box"},
        ])
    );
    assert_eq!(
        v["settings_keys"],
        json!(["editor.tabSize", "files.exclude", "url"])
    );

    let t3 = ws_dir.join("t3.json");
    std::fs::write(
        &t3,
        r#"{"$schema": "https://t3.codes/schema/t3.json", "defaultThreadEnvMode": "worktree",
            "scripts": [{"name": "Test", "command": "cargo test"}]}"#,
    )
    .unwrap();
    let v = ok(&c, json!({"action": "code_workspace_read", "path": t3}));
    assert_eq!(v["kind"], "t3code");
    assert_eq!(v["folders"], json!([{"path": base}]));
    assert_eq!(
        v["settings_keys"],
        json!(["defaultThreadEnvMode", "scripts"])
    );
    assert_eq!(v["scripts"], json!(["Test"]));

    let other = ws_dir.join("package.json");
    std::fs::write(&other, "{}").unwrap();
    let e = err(&c, json!({"action": "code_workspace_read", "path": other}));
    assert!(e.starts_with("invalid:"), "{e}");
    let broken = ws_dir.join("broken.code-workspace");
    std::fs::write(&broken, "{ \"folders\": [ ").unwrap();
    let e = err(&c, json!({"action": "code_workspace_read", "path": broken}));
    assert!(e.starts_with("invalid:"), "{e}");
}

#[test]
fn jsonc_keeps_strings_whole() {
    let j = transcripts::jsonc_to_json(r#"{"a": "// not, a comment ]", /* c */ "b": [1, 2,], }"#);
    let v: Value = serde_json::from_str(&j).unwrap();
    assert_eq!(v, json!({"a": "// not, a comment ]", "b": [1, 2]}));
}

#[test]
fn never_offered_to_agents_over_local_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let c = client(&dir);
    let f = dir.path().join("t.jsonl");
    std::fs::write(&f, claude_fixture()).unwrap();
    let names: Vec<String> = crate::mcp::tools()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    for (name, args) in [
        ("agent_transcript_read", json!({"path": f})),
        ("agent_transcripts", json!({"roots": [dir.path()]})),
        ("code_workspace_read", json!({"path": f})),
    ] {
        assert!(!names.iter().any(|n| n == name), "{name} offered over MCP");
        let out = crate::mcp::handle(
            &c,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}),
            &crate::mcp::Access {
            grants: crate::capability::Grants::all(true),
            ..Default::default()
        },
        )
        .unwrap();
        assert_eq!(out["result"]["isError"], true, "{out}");
        assert!(out["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no tool called"));
    }
    // The web client has no such request at all.
    let e = blastfurnace_wasm::call(
        &json!({"fn": "agent_transcript_read", "path": f.display().to_string()}),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("unknown fn"), "{e}");
}
