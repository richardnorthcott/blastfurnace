// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Pull requests ranked by heat, end to end: a real server, a Gitea
//! webhook and 50 pull requests. (Cooling over days is tested in the
//! server's `forge_heat`, which takes the time as an argument.)

use crate::tests::{
    client, deliver, err, forge_pr, mock_pr_forge, ok, post_titled, pr_payload, start_server,
};
use serde_json::{json, Value};

const REPO: &str = "enfour/butter";

fn nums(v: &Value) -> Vec<i64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|p| p["number"].as_i64().unwrap())
        .collect()
}

#[test]
fn pull_requests_ranked_by_heat() {
    let (url, _sd) = start_server();
    let (forge, prs, _seen) = mock_pr_forge();
    let dir = tempfile::tempdir().unwrap();
    let aiko = client(&dir, "aiko");
    ok(
        &aiko,
        json!({"action": "register", "server": url, "handle": "aiko", "name": "Aiko", "password": "correct horse battery"}),
    );
    let space = ok(&aiko, json!({"action": "create_space", "name": "Butter"}))["space"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = ok(
        &aiko,
        json!({"action": "connect_forge", "space": space, "forge": "gitea", "repo_url": format!("{forge}/{REPO}")}),
    );
    let (hook_id, hook_url, secret) = (
        hook["id"].as_str().unwrap().to_string(),
        hook["url"].as_str().unwrap().to_string(),
        hook["secret"].as_str().unwrap().to_string(),
    );
    ok(
        &aiko,
        json!({"action": "forge_connection_token", "hook": hook_id, "token": "connection-token-1"}),
    );
    let send = |event: &str, body: Value| {
        assert_eq!(
            deliver(&url, &hook_url, Some(&secret), event, &body),
            200,
            "{event} {body}"
        );
    };
    for n in 1..=50 {
        send(
            "pull_request",
            pr_payload(REPO, n, &format!("sha{n}"), json!({})),
        );
    }
    prs.lock().unwrap()["10"] = forge_pr("open", "sha10", REPO, true);
    let mut comment_id = 1000;
    let mut forge_comment = |n: i64, who: &str| {
        comment_id += 1;
        json!({"action": "created", "issue": {"number": n, "pull_request": {}},
            "comment": {"id": comment_id, "body": format!("from {who}")},
            "repository": {"full_name": REPO}, "sender": {"login": who}})
    };
    let review = |n: i64, who: &str, state: &str| {
        json!({"action": "submitted", "pull_request": {"number": n},
            "review": {"body": "", "state": state},
            "repository": {"full_name": REPO}, "sender": {"login": who}})
    };
    let push = |n: i64, who: &str, sha: &str| {
        let mut p = pr_payload(REPO, n, sha, json!({}));
        p["action"] = json!("synchronize");
        p["sender"] = json!({"login": who});
        p
    };

    // PR 3 and PR 5 are busy: forge comments, reviews and a push from
    // several people.
    for n in [3, 5] {
        send("issue_comment", forge_comment(n, "mei"));
        send("issue_comment", forge_comment(n, "aiko"));
        send("pull_request_review_approved", review(n, "mei", "APPROVED"));
        send(
            "pull_request_review_comment",
            review(n, "sato", "COMMENTED"),
        );
        send("pull_request", push(n, "ken", &format!("sha{n}b")));
    }
    // PR 5 is then closed without merging, PR 7 merged.
    let mut closed = pr_payload(REPO, 5, "sha5b", json!({}));
    closed["action"] = json!("closed");
    send("pull_request", closed);
    let mut merged = pr_payload(REPO, 7, "sha7", json!({"merged": true}));
    merged["action"] = json!("closed");
    send("pull_request", merged);
    ok(&aiko, json!({"action": "sync"}));
    // And here: a comment and a reaction on PR 3.
    let post = |n: i64| post_titled(&aiko, &space, &format!("{REPO}#{n}: Change {n}"));
    ok(
        &aiko,
        json!({"action": "comment", "post": post(3), "body": "Looks close"}),
    );
    ok(
        &aiko,
        json!({"action": "react", "target": post(3), "emoji": "🔥"}),
    );
    // PR 10: one comment on the forge and an approval from Blastfurnace.
    send("issue_comment", forge_comment(10, "mei"));
    ok(
        &aiko,
        json!({"action": "forge_action", "post": post(10), "do": "review", "event": "approve"}),
    );
    // Last, a bot comments on PR 20, so it's the most recently active.
    let mut bot = forge_comment(20, "ci[bot]");
    bot["sender"]["type"] = json!("Bot");
    send("issue_comment", bot);
    ok(&aiko, json!({"action": "sync"}));

    // Every row carries heat, shaped as a post's.
    let all = ok(&aiko, json!({"action": "pull_requests", "limit": 200}));
    assert_eq!(all.as_array().unwrap().len(), 50);
    let row = |v: &Value, n: i64| {
        v.as_array()
            .unwrap()
            .iter()
            .find(|p| p["number"] == n)
            .unwrap()
            .clone()
    };
    // Forge: 2 + 2 + 3 + 2 + 2; opening 2; here: comment 2, reaction 1 = 16,
    // and four people (ken, mei, aiko, sato): + 6.
    assert_eq!(
        row(&all, 3)["heat"],
        json!({"score": 22, "level": "wildfire", "label": "Wildfire"})
    );
    // Opening 2, mei's comment 2, Aiko's approval 3; ken, mei, aiko: + 4.
    assert_eq!(
        row(&all, 10)["heat"],
        json!({"score": 11, "level": "flame", "label": "Flame"})
    );
    // A bot counts half: opening 2 + 1, and the bots are one person: + 2.
    assert_eq!(
        row(&all, 20)["heat"],
        json!({"score": 5, "level": "spark", "label": "Spark"})
    );
    // A quiet one is a spark from being opened.
    assert_eq!(
        row(&all, 30)["heat"],
        json!({"score": 2, "level": "spark", "label": "Spark"})
    );
    // Merged and closed cool to none, however busy they were.
    for n in [5, 7] {
        assert_eq!(
            row(&all, n)["heat"],
            json!({"score": 0, "level": "none", "label": ""}),
            "{n}"
        );
    }

    // The default order is unchanged: most recently active first.
    let at: Vec<i64> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["updated_at"].as_i64().unwrap())
        .collect();
    assert!(at.windows(2).all(|w| w[0] >= w[1]), "{at:?}");
    assert_eq!(all[0]["number"], 20);
    assert_eq!(
        ok(
            &aiko,
            json!({"action": "pull_requests", "sort": "updated", "limit": 200})
        ),
        all
    );

    // Hottest first, ties by most recent activity, no heat last.
    let hot = ok(
        &aiko,
        json!({"action": "pull_requests", "sort": "heat", "limit": 200}),
    );
    let order = nums(&hot);
    assert_eq!(order[..3], [3, 10, 20], "{order:?}");
    let scores: Vec<i64> = hot
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["heat"]["score"].as_i64().unwrap())
        .collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
    let sparks: Vec<i64> = hot.as_array().unwrap()[3..48]
        .iter()
        .map(|p| p["updated_at"].as_i64().unwrap())
        .collect();
    assert!(sparks.windows(2).all(|w| w[0] >= w[1]), "{sparks:?}");
    let mut last = order[48..].to_vec();
    last.sort();
    assert_eq!(last, [5, 7]);
    // The limit applies after ranking, and with the other filters.
    assert_eq!(
        nums(&ok(
            &aiko,
            json!({"action": "pull_requests", "sort": "heat", "limit": 2})
        )),
        [3, 10]
    );
    assert_eq!(
        nums(&ok(
            &aiko,
            json!({"action": "pull_requests", "sort": "heat", "state": "merged", "space": space})
        )),
        [7]
    );
    // An unknown sort is refused.
    let e = err(&aiko, json!({"action": "pull_requests", "sort": "hot"}));
    assert!(
        e["error"]
            .as_str()
            .unwrap()
            .contains("sort is updated, heat or priority"),
        "{e}"
    );
}
