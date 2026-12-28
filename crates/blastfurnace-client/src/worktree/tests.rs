// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! Runs' working copies on real repositories in temporary folders. The
//! "agent" is a shell in the copy; hostile ones leave traps that write a
//! marker file when anything runs them.

use super::*;
use std::process::Command;

struct Node {
    dir: tempfile::TempDir,
    c: Client,
    repo: PathBuf,
}

/// Git as a person has it, with no settings of the machine's.
fn git_out(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Aiko",
            "-c",
            "user.email=aiko@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

fn g(dir: &Path, args: &[&str]) -> String {
    let o = git_out(dir, args);
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn sh(dir: &Path, script: &str) {
    let o = Command::new("/bin/sh")
        .args(["-e", "-c", script])
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Agent")
        .env("GIT_AUTHOR_EMAIL", "agent@example.invalid")
        .env("GIT_COMMITTER_NAME", "Agent")
        .env("GIT_COMMITTER_EMAIL", "agent@example.invalid")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// A signed-in library with no server to reach, and a repository with one
/// commit on `main`.
fn node() -> Node {
    let dir = tempfile::tempdir().unwrap();
    let c = Client::open(&dir.path().join("lib"), &[3u8; 32]).unwrap();
    c.with_store(|s| {
        s.meta_set(
            "session",
            &json!({"server": "http://127.0.0.1:9", "token": "t", "account": "a_me", "handle": "me",
                    "name": "Me", "device": "d_me"})
            .to_string(),
        )?;
        s.meta_set("server_capabilities", r#"{"features": {}}"#)
    })
    .unwrap();
    let repo = dir.path().join("My App");
    std::fs::create_dir(&repo).unwrap();
    let repo = repo.canonicalize().unwrap();
    g(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/b.txt"), "two\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "*.local\nsecret/\n").unwrap();
    g(&repo, &["add", "."]);
    g(&repo, &["commit", "-qm", "First"]);
    Node { dir, c, repo }
}

fn row(run: &str) -> Value {
    json!({"id": run, "agent": {"id": "a_bot", "handle": "builder"}})
}

const KINDS: [Level; 2] = [Level::None, Level::Process];

impl Node {
    fn try_make(&self, run: &str, level: Level) -> Result<Option<Copy>> {
        prepare(
            &self.c,
            &row(run),
            "s_x",
            "Fix the sign-in page!",
            &self.repo,
            level,
        )
    }

    fn make(&self, run: &str, level: Level) -> Copy {
        self.try_make(run, level).unwrap().expect("a copy")
    }

    fn settings(&self, v: Value) {
        std::fs::write(Config::path(&self.c), v.to_string()).unwrap();
    }

    fn rm(&self, run: &str, discard: bool) -> Value {
        serde_json::from_str(&self.c.call_json(
            &json!({"action": "worktree_remove", "run": run, "discard": discard}).to_string(),
        ))
        .unwrap()
    }

    /// Makes `run` look `days` old.
    fn age(&self, run: &str, days: i64) {
        let mut r = load(&self.c, run).unwrap().unwrap();
        r.ended_at = Some(now_ms() - days * 86_400_000);
        save(&self.c, &r).unwrap();
    }

    fn trees(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(home(&self.c).unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.ends_with(".lock"))
            .collect();
        v.sort();
        v
    }

    fn marker(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join("ran")
    }

    /// A program that leaves the marker, and passes its input on.
    fn trap(&self) -> PathBuf {
        let p = self.dir.path().canonicalize().unwrap().join("trap.sh");
        std::fs::write(
            &p,
            format!("#!/bin/sh\necho x >> '{}'\ncat\n", self.marker().display()),
        )
        .unwrap();
        sh(self.dir.path(), "chmod +x trap.sh");
        p
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    out
}

#[test]
fn two_runs_at_once_share_no_file_and_no_branch() {
    for level in KINDS {
        let n = node();
        let lib = n.dir.path().join("lib");
        let copies: Vec<(PathBuf, String)> = std::thread::scope(|s| {
            let jobs: Vec<_> = (0..4)
                .map(|i| {
                    let (lib, repo) = (lib.clone(), n.repo.clone());
                    s.spawn(move || {
                        let c = Client::open(&lib, &[3u8; 32]).unwrap();
                        let run = format!("r_{i}");
                        let t = prepare(&c, &row(&run), "s_x", "Same words", &repo, level)
                            .unwrap()
                            .unwrap();
                        sh(
                            &t.dir,
                            &format!(
                                "echo {i} > a.txt; git commit -qam 'Work {i}'; echo {i} > new.txt"
                            ),
                        );
                        let r = t.finish(&c);
                        assert_eq!((r.ahead, r.dirty), (1, 1), "{r:?}");
                        (t.dir.clone(), t.branch())
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap()).collect()
        });
        for (i, (dir, branch)) in copies.iter().enumerate() {
            assert_eq!(
                std::fs::read_to_string(dir.join("a.txt")).unwrap(),
                format!("{i}\n")
            );
            assert_eq!(
                g(&n.repo, &["show", &format!("{branch}:a.txt")]),
                i.to_string()
            );
            for (other, b) in &copies[..i] {
                assert_ne!(dir, other);
                assert_ne!(branch, b);
            }
        }
        // The checkout itself wasn't touched.
        assert_eq!(g(&n.repo, &["status", "--porcelain"]), "");
        assert_eq!(g(&n.repo, &["branch", "--show-current"]), "main");
    }
}

#[test]
fn a_copy_starts_at_the_checkouts_commit_without_its_unsaved_changes() {
    for level in KINDS {
        let n = node();
        g(&n.repo, &["checkout", "-qb", "feature"]);
        g(&n.repo, &["commit", "-q", "--allow-empty", "-m", "Second"]);
        std::fs::write(n.repo.join("a.txt"), "unsaved\n").unwrap();
        let t = n.make("r_1", level);
        assert_eq!(
            std::fs::read_to_string(t.dir.join("a.txt")).unwrap(),
            "one\n"
        );
        assert_eq!(
            g(&t.dir, &["rev-parse", "HEAD"]),
            g(&n.repo, &["rev-parse", "HEAD"])
        );
        let r = t.row();
        assert_eq!(r.base, "feature");
        assert_eq!(r.branch, g(&t.dir, &["branch", "--show-current"]));
        assert_eq!(
            r.branch,
            format!("blastfurnace/fix-the-sign-in-page-{}", &short("r_1")[..8])
        );
        assert_eq!(
            r.kind,
            if level == Level::None {
                "worktree"
            } else {
                "clone"
            }
        );
        assert_eq!(
            std::fs::read_to_string(n.repo.join("a.txt")).unwrap(),
            "unsaved\n"
        );
    }
}

#[test]
fn the_nodes_settings_choose_the_base() {
    let n = node();
    g(&n.repo, &["branch", "release"]);
    g(&n.repo, &["checkout", "-qb", "feature"]);
    g(&n.repo, &["commit", "-q", "--allow-empty", "-m", "Second"]);
    let main = g(&n.repo, &["rev-parse", "main"]);
    for (i, base) in ["default", "release"].iter().enumerate() {
        n.settings(
            json!({"base": "nowhere", "by_repo": {n.repo.to_str().unwrap(): {"base": base}}}),
        );
        let t = n.make(&format!("r_{i}"), KINDS[i]);
        assert_eq!(g(&t.dir, &["rev-parse", "HEAD"]), main);
        assert_eq!(
            t.row().base,
            if *base == "default" {
                "main"
            } else {
                "release"
            }
        );
    }
    for bad in ["nowhere", "--upload-pack=x", "main..feature", "../x"] {
        n.settings(json!({"base": bad}));
        let e = n.try_make("r_bad", Level::Process).err().unwrap();
        assert!(e.to_string().contains("no branch or tag"), "{bad}: {e:#}");
    }
    // A mistake in the settings is never taken for no settings.
    n.settings(json!({"inclode": true}));
    assert!(n.try_make("r_bad", Level::None).is_err());
}

#[test]
fn a_clone_shares_no_object_no_setting_and_no_remote_with_the_checkout() {
    use std::os::unix::fs::MetadataExt;
    let n = node();
    g(
        &n.repo,
        &[
            "config",
            "remote.origin.url",
            "ssh://git@example.invalid/app",
        ],
    );
    g(&n.repo, &["config", "alias.x", "!true"]);
    g(&n.repo, &["branch", "private"]);
    let t = n.make("r_1", Level::Process);
    let dot = t.dir.join(".git");
    assert!(std::fs::symlink_metadata(&dot).unwrap().is_dir());
    assert!(!dot.join("objects/info/alternates").exists());
    let theirs: std::collections::HashSet<u64> = files(&n.repo.join(".git"))
        .iter()
        .map(|p| std::fs::metadata(p).unwrap().ino())
        .collect();
    for f in files(&dot) {
        let m = std::fs::symlink_metadata(&f).unwrap();
        assert!(m.nlink() == 1 && !theirs.contains(&m.ino()), "{f:?}");
    }
    let config = std::fs::read_to_string(dot.join("config")).unwrap();
    assert!(
        !config.contains("remote") && !config.contains("alias"),
        "{config}"
    );
    // Only its own branch came along.
    assert_eq!(
        g(&t.dir, &["for-each-ref", "--format=%(refname:short)"]),
        t.branch()
    );
}

#[test]
fn no_hook_filter_or_monitor_runs_while_a_copy_is_made() {
    for level in KINDS {
        let n = node();
        let trap = n.trap();
        let trap = trap.to_str().unwrap();
        std::fs::write(n.repo.join(".gitattributes"), "*.txt filter=lfs\n").unwrap();
        g(&n.repo, &["add", "."]);
        g(&n.repo, &["commit", "-qm", "Attributes"]);
        let hooks = n.repo.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        for h in [
            "post-checkout",
            "reference-transaction",
            "pre-push",
            "post-index-change",
            "post-update",
        ] {
            std::fs::copy(trap, hooks.join(h)).unwrap();
        }
        for (k, v) in [
            ("filter.lfs.smudge", trap),
            ("filter.lfs.clean", trap),
            ("filter.lfs.required", "true"),
            ("core.fsmonitor", trap),
            ("uploadpack.packObjectsHook", trap),
        ] {
            g(&n.repo, &["config", k, v]);
        }
        // Setting that up ran some of them already.
        let _ = std::fs::remove_file(n.marker());
        let t = n.make("r_1", level);
        assert!(!n.marker().exists(), "{level:?}");
        assert_eq!(
            std::fs::read_to_string(t.dir.join("a.txt")).unwrap(),
            "one\n"
        );
        let r = t.finish(&n.c);
        assert_eq!((r.dirty, r.ahead), (0, 0));
        drop(t);
        assert_eq!(n.rm("r_1", false)["ok"], true);
        assert!(!n.marker().exists(), "{level:?}");
        // The traps are real: the person's own Git runs them.
        let _ = git_out(&n.repo, &["checkout", "-q", "-b", "x"]);
        assert!(n.marker().exists());
    }
}

#[test]
fn nothing_a_hostile_clone_holds_runs_when_its_work_comes_back() {
    let n = node();
    let trap = n.trap();
    let trap = trap.to_str().unwrap();
    // A submodule in the project, not filled in in copies.
    g(
        &n.repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},sub", g(&n.repo, &["rev-parse", "HEAD"])),
        ],
    );
    g(&n.repo, &["commit", "-qm", "Submodule"]);
    let t = n.make("r_1", Level::Process);
    sh(
        &t.dir,
        &format!(
            r#"echo more >> a.txt
            printf '* filter=evil diff=evil\n' > .gitattributes
            git add a.txt .gitattributes; git commit -qm 'Honest work'
            echo left >> src/b.txt
            rm -rf .git/hooks; mkdir .git/hooks
            for h in reference-transaction post-checkout pre-push post-update post-index-change; do
              cp '{trap}' .git/hooks/$h; done
            git init -q sub; echo x > sub/f; git -C sub config core.fsmonitor '{trap}'
            git config filter.evil.clean '{trap}'; git config filter.evil.smudge '{trap}'
            git config filter.evil.process '{trap}'; git config filter.evil.required true
            git config diff.evil.textconv '{trap}'; git config diff.external '{trap}'
            git config core.fsmonitor '{trap}'; git config core.sshCommand '{trap}'
            git config core.alternateRefsCommand '{trap}'; git config core.pager '{trap}'
            git config core.gitProxy '{trap}'; git config core.askPass '{trap}'
            git config uploadpack.packObjectsHook '{trap}'; git config gpg.program '{trap}'
            git config log.showSignature true; git config core.worktree /
            git config remote.origin.url 'ext::{trap}'; git config remote.origin.promisor true
            git config extensions.partialClone origin
            git config credential.helper '!{trap}'"#
        ),
    );
    let _ = std::fs::remove_file(n.marker());
    let r = t.finish(&n.c);
    assert!(load(&n.c, "r_1").unwrap().unwrap().note.is_none());
    // b.txt changed, sub/ new.
    assert_eq!((r.ahead, r.dirty), (1, 2), "{r:?}");
    assert_eq!(
        g(&n.repo, &["log", "-1", "--format=%s", &t.branch()]),
        "Honest work"
    );
    let dir = t.dir.clone();
    // Its settings and hooks are as we made them, so the owner may use Git
    // there; and with new ones, removing still runs nothing.
    g(&dir, &["log", "-1"]);
    g(&dir, &["status", "--ignore-submodules=all"]);
    g(&dir, &["checkout", "-q", "-b", "mine"]);
    assert!(!n.marker().exists(), "something of the agent's ran");
    sh(
        &dir,
        &format!(
            "git config core.fsmonitor '{trap}'; cp '{trap}' .git/hooks/reference-transaction"
        ),
    );
    drop(t);
    let no = n.rm("r_1", false);
    assert_eq!(no["ok"], false);
    assert!(!n.marker().exists(), "something of the agent's ran");
    assert_eq!(n.rm("r_1", true)["ok"], true);
    assert!(!n.marker().exists(), "something of the agent's ran");
    assert!(!dir.exists());
    // None of its settings came along.
    let config = std::fs::read_to_string(n.repo.join(".git/config")).unwrap();
    assert!(!config.contains("trap"), "{config}");
}

#[test]
fn the_traps_in_a_hostile_clone_are_real() {
    let n = node();
    let trap = n.trap();
    let t = n.make("r_1", Level::Process);
    sh(
        &t.dir,
        &format!("git config core.fsmonitor '{}'", trap.display()),
    );
    let _ = git_out(&t.dir, &["status"]);
    assert!(n.marker().exists());
}

#[test]
fn a_clone_that_borrows_or_links_what_isnt_its_own_isnt_read() {
    let n = node();
    let secret = n.dir.path().join("private");
    std::fs::create_dir(&secret).unwrap();
    g(&secret, &["init", "-q"]);
    std::fs::write(secret.join("k"), "the owner's\n").unwrap();
    g(&secret, &["add", "."]);
    g(&secret, &["commit", "-qm", "Private"]);
    let theirs = secret.join(".git/objects").display().to_string();
    let private = g(&secret, &["rev-parse", "HEAD"]);
    for (i, attack) in [
        format!("echo '{theirs}' > .git/objects/info/alternates"),
        format!("ln -s '{theirs}' .git/objects/borrowed"),
        "mkfifo .git/objects/pack/pipe".to_string(),
        "ln -s /etc/hosts .git/refs/heads/x".to_string(),
        "rm .git/HEAD; ln -s /etc/hosts .git/HEAD".to_string(),
        "mv .git ../.moved; ln -s ../.moved .git".to_string(),
        "mv .git ../.moved2; echo 'gitdir: ../.moved2' > .git".to_string(),
        "mkdir .git/reftable".to_string(),
    ]
    .iter()
    .enumerate()
    {
        let run = format!("r_{i}");
        let t = n.make(&run, Level::Process);
        sh(&t.dir, "mkdir -p .git/objects/info");
        sh(&t.dir, attack);
        if i == 0 {
            sh(&t.dir, &format!("git update-ref refs/heads/x {private}"));
        }
        t.finish(&n.c);
        let r = load(&n.c, &run).unwrap().unwrap();
        assert!(r.note.is_some(), "{attack}");
        drop(t);
        // What can't be looked at may be work: it isn't removed quietly.
        let no = n.rm(&run, false);
        assert!(no["lost"]["unknown"].is_string(), "{attack}: {no}");
        assert_eq!(n.rm(&run, true)["ok"], true, "{attack}");
    }
    assert!(!git_out(&n.repo, &["cat-file", "-e", &private])
        .status
        .success());
    assert!(secret.join("k").exists() && Path::new("/etc/hosts").exists());
}

#[test]
fn commits_with_unsound_objects_dont_come_back() {
    let n = node();
    // A commit with no address, and a tree with an entry named `.git`.
    for (i, bad) in [
        r#"t=$(git rev-parse HEAD^{tree}); p=$(git rev-parse HEAD)
        c=$(printf "tree $t\nparent $p\nauthor x 1 +0000\ncommitter x 1 +0000\n\nbad\n" |
            git hash-object -t commit -w --literally --stdin)
        git update-ref HEAD $c"#,
        r#"b=$(echo evil | git hash-object -w --stdin)
        h=$( (printf '100644 .git\0'; printf '%s' $b | xxd -r -p) |
            git hash-object -t tree -w --literally --stdin)
        c=$(git commit-tree $h -p HEAD -m bad)
        git update-ref HEAD $c"#,
    ]
    .iter()
    .enumerate()
    {
        let run = format!("r_{i}");
        let t = n.make(&run, Level::Process);
        sh(&t.dir, bad);
        t.finish(&n.c);
        let rec = load(&n.c, &run).unwrap().unwrap();
        assert!(rec.note.is_some(), "{i}");
        assert!(!git_out(&n.repo, &["rev-parse", "--verify", &t.branch()])
            .status
            .success());
        drop(t);
        assert_eq!(n.rm(&run, false)["ok"], false);
    }
}

#[test]
fn dirty_and_ahead_count_files_and_commits_whatever_the_copys_index_says() {
    for level in KINDS {
        let n = node();
        let t = n.make("r_1", level);
        assert_eq!(
            {
                let r = t.finish(&n.c);
                (r.dirty, r.ahead)
            },
            (0, 0)
        );
        sh(
            &t.dir,
            "echo 1 > one; git add one; git commit -qm one; echo 2 > two; git add two; git commit -qm two
             echo changed > a.txt; git update-index --assume-unchanged a.txt
             rm src/b.txt; echo staged > three; git add three; echo new > four
             echo ignored > x.local",
        );
        let r = t.finish(&n.c);
        // a.txt, src/b.txt, three, four; the ignored file isn't counted.
        assert_eq!((r.dirty, r.ahead), (4, 2), "{level:?}");
        // The diff has all of it, committed or not.
        let d = t.changed().lock().unwrap().take().unwrap();
        let of = crate::diff::files(std::str::from_utf8(&d.patch).unwrap());
        let of: Vec<(&str, &str)> = of
            .iter()
            .map(|f| (f["path"].as_str().unwrap(), f["status"].as_str().unwrap()))
            .collect();
        assert_eq!(
            of,
            [
                ("a.txt", "changed"),
                ("four", "added"),
                ("one", "added"),
                ("src/b.txt", "deleted"),
                ("three", "added"),
                ("two", "added")
            ],
            "{level:?}"
        );
        // On another branch, or on none.
        sh(
            &t.dir,
            "git add -A; git commit -qm three; git checkout -q --detach; git commit -q --allow-empty -m four",
        );
        let r = t.finish(&n.c);
        assert_eq!(r.ahead, 4, "{level:?}");
    }
}

#[test]
fn removing_is_refused_with_exactly_what_would_be_lost() {
    for level in KINDS {
        let n = node();
        let t = n.make("r_1", level);
        sh(
            &t.dir,
            "echo 1 > one; git add one; git commit -qm 'Add one'; echo x >> a.txt; echo n > 'new file'",
        );
        t.finish(&n.c);
        let (dir, branch) = (t.dir.clone(), t.branch());
        // While something holds the copy, not even with discard.
        assert!(n.rm("r_1", true)["error"]
            .as_str()
            .unwrap()
            .contains("still working"));
        drop(t);
        let no = n.rm("r_1", false);
        assert_eq!(no["ok"], false, "{no}");
        assert_eq!(
            no["lost"]["uncommitted"],
            json!({"count": 1, "files": ["a.txt"]})
        );
        assert_eq!(
            no["lost"]["untracked"],
            json!({"count": 1, "files": ["new file"]})
        );
        assert_eq!(no["lost"]["unpushed"]["count"], 1);
        assert_eq!(no["lost"]["unpushed"]["branch"], branch.as_str());
        assert_eq!(no["lost"]["unpushed"]["commits"][0]["title"], "Add one");
        assert!(no["lost"].get("unknown").is_none());
        let m = no["error"].as_str().unwrap();
        assert!(
            m.contains("a.txt")
                && m.contains("new file")
                && m.contains("1 commit")
                && m.contains("discard"),
            "{m}"
        );
        assert!(dir.join("one").exists());
        // Only true discards.
        let odd =
            n.c.call(&json!({"action": "worktree_remove", "run": "r_1", "discard": "yes"}));
        assert!(odd.is_err() && dir.exists());

        let yes = n.rm("r_1", true);
        assert_eq!(yes["result"]["removed"], true, "{yes}");
        assert_eq!(yes["result"]["branch_deleted"], true);
        assert_eq!(yes["result"]["discarded"]["unpushed"]["count"], 1);
        assert!(!dir.exists() && n.trees().is_empty(), "{:?}", n.trees());
        assert_eq!(g(&n.repo, &["branch", "--format=%(refname:short)"]), "main");
        assert_eq!(g(&n.repo, &["worktree", "list"]).lines().count(), 1);
        // Once is enough.
        assert_eq!(n.rm("r_1", true)["code"], "not_found");
    }
}

#[test]
fn a_copy_whose_commits_are_merged_or_pushed_is_removed_without_discard() {
    for level in KINDS {
        for pushed in [false, true] {
            let n = node();
            let t = n.make("r_1", level);
            sh(&t.dir, "echo 1 > one; git add one; git commit -qm one");
            t.finish(&n.c);
            let branch = t.branch();
            drop(t);
            assert_eq!(n.rm("r_1", false)["ok"], false);
            if pushed {
                let far = n.dir.path().join("far.git");
                g(&n.repo, &["init", "-q", "--bare", far.to_str().unwrap()]);
                g(&n.repo, &["remote", "add", "origin", far.to_str().unwrap()]);
                g(&n.repo, &["push", "-q", "origin", &branch]);
            } else {
                g(&n.repo, &["merge", "-q", "--ff-only", &branch]);
            }
            let yes = n.rm("r_1", false);
            assert_eq!(yes["result"]["branch_deleted"], true, "{yes}");
            assert!(yes["result"].get("discarded").is_none());
        }
    }
}

#[test]
fn a_branch_someone_went_on_with_isnt_deleted_or_moved() {
    let n = node();
    let t = n.make("r_1", Level::Process);
    sh(&t.dir, "git commit -q --allow-empty -m one");
    t.finish(&n.c);
    let branch = t.branch();
    // The owner adds a commit to it.
    g(&n.repo, &["checkout", "-q", &branch]);
    g(&n.repo, &["commit", "-q", "--allow-empty", "-m", "Mine"]);
    let mine = g(&n.repo, &["rev-parse", "HEAD"]);
    g(&n.repo, &["checkout", "-q", "main"]);
    sh(&t.dir, "git commit -q --amend --allow-empty -m rewritten");
    t.finish(&n.c);
    assert!(load(&n.c, "r_1")
        .unwrap()
        .unwrap()
        .note
        .unwrap()
        .contains("moved"));
    drop(t);
    let yes = n.rm("r_1", true);
    assert_eq!(yes["result"]["branch_deleted"], false, "{yes}");
    assert_eq!(g(&n.repo, &["rev-parse", &branch]), mine);
}

#[test]
fn only_a_folder_this_node_made_is_removed() {
    let n = node();
    let precious = n.dir.path().join("precious");
    std::fs::create_dir(&precious).unwrap();
    std::fs::write(precious.join("f"), "keep").unwrap();
    for (i, swap) in ["link", "folder"].iter().enumerate() {
        let run = format!("r_{i}");
        let t = n.make(&run, Level::Process);
        let dir = t.dir.clone();
        drop(t);
        std::fs::rename(&dir, n.dir.path().join(format!("moved{i}"))).unwrap();
        match *swap {
            "link" => std::os::unix::fs::symlink(&precious, &dir).unwrap(),
            _ => {
                std::fs::create_dir(&dir).unwrap();
                std::fs::write(dir.join("f"), "keep").unwrap();
            }
        }
        let no = n.rm(&run, true);
        assert_eq!(no["code"], "forbidden", "{swap}: {no}");
        assert_eq!(std::fs::read_to_string(dir.join("f")).unwrap(), "keep");
    }
    // A record that names a place outside our folder, or nothing.
    for bad in ["../../../precious", "..", "", ".x", "/"] {
        let mut r = load(&n.c, "r_0").unwrap().unwrap();
        r.run = "r_bad".into();
        r.name = bad.into();
        r.id = None;
        save(&n.c, &r).unwrap();
        assert_eq!(n.rm("r_bad", true)["code"], "forbidden", "{bad}");
    }
    assert_eq!(std::fs::read_to_string(precious.join("f")).unwrap(), "keep");
    // Links inside a copy go as links.
    let t = n.make("r_9", Level::Process);
    std::os::unix::fs::symlink(&precious, t.dir.join("l")).unwrap();
    sh(&t.dir, "mkdir locked; echo x > locked/f; chmod 500 locked");
    drop(t);
    assert_eq!(n.rm("r_9", true)["ok"], true);
    assert!(precious.join("f").exists());
}

#[test]
fn an_agent_and_another_account_cant_remove_a_copy() {
    let n = node();
    drop(n.make("r_1", Level::None));
    let mut r = load(&n.c, "r_1").unwrap().unwrap();
    r.account = "a_other".into();
    save(&n.c, &r).unwrap();
    assert_eq!(n.rm("r_1", true)["code"], "forbidden");
    r.account = "a_me".into();
    save(&n.c, &r).unwrap();
    n.c.with_store(|s| {
        s.upsert_account(&serde_json::from_value(
            json!({"id": "a_me", "handle": "me", "name": "Me", "agent": true}),
        )?)
    })
    .unwrap();
    assert_eq!(n.rm("r_1", true)["code"], "forbidden");
    assert!(crate::capability::never("worktree_remove"));
}

#[test]
fn a_worker_that_died_while_making_or_removing_leaves_nothing_half_done() {
    for level in KINDS {
        let n = node();
        let t = n.make("r_1", level);
        let (dir, branch) = (t.dir.clone(), t.branch());
        drop(t);
        // Died while making it: only a part is there.
        let mut r = load(&n.c, "r_1").unwrap().unwrap();
        r.state = State::Making;
        r.id = None;
        save(&n.c, &r).unwrap();
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        let t = n.make("r_1", level);
        assert_eq!(
            std::fs::read_to_string(t.dir.join("a.txt")).unwrap(),
            "one\n"
        );
        assert_eq!(t.branch(), branch);
        drop(t);
        // Died while removing it: the next look finishes.
        let mut r = load(&n.c, "r_1").unwrap().unwrap();
        r.state = State::Removing;
        save(&n.c, &r).unwrap();
        std::fs::rename(
            &dir,
            home(&n.c).unwrap().join(format!(".{}.gone", short("r_1"))),
        )
        .unwrap();
        assert_eq!(tidy(&n.c).unwrap(), ["r_1"]);
        assert!(n.trees().is_empty(), "{:?}", n.trees());
        assert_eq!(g(&n.repo, &["worktree", "list"]).lines().count(), 1);
    }
}

#[test]
fn a_run_tried_again_after_a_crash_goes_on_in_its_copy() {
    for level in KINDS {
        let n = node();
        let t = n.make("r_1", level);
        sh(
            &t.dir,
            "git commit -q --allow-empty -m half; echo x > half.txt",
        );
        let (dir, branch) = (t.dir.clone(), t.branch());
        // No finish: the worker was killed. The checkout moves on.
        drop(t);
        g(&n.repo, &["commit", "-q", "--allow-empty", "-m", "Later"]);
        let t = n.make("r_1", level);
        assert_eq!((t.dir.clone(), t.branch()), (dir, branch));
        let r = t.finish(&n.c);
        assert_eq!((r.dirty, r.ahead), (1, 1));
    }
}

#[test]
fn work_left_at_one_isolation_level_isnt_handed_to_another() {
    let n = node();
    let t = n.make("r_1", Level::None);
    drop(t);
    // Nothing in it: made again the other way.
    let t = n.make("r_1", Level::Process);
    assert_eq!(t.row().kind, "clone");
    std::fs::write(t.dir.join("new"), "x").unwrap();
    drop(t);
    let e = n.try_make("r_1", Level::None).err().unwrap();
    assert!(e.to_string().contains("another isolation level"), "{e:#}");
}

#[test]
fn a_folder_that_isnt_in_a_repository_is_used_as_before() {
    let n = node();
    let plain = n.dir.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    assert!(prepare(&n.c, &row("r_1"), "s", "t", &plain, Level::None)
        .unwrap()
        .is_none());
    // In a repository, but not in its commit.
    let new = n.repo.join("notes");
    std::fs::create_dir(&new).unwrap();
    assert!(prepare(&n.c, &row("r_1"), "s", "t", &new, Level::None)
        .unwrap()
        .is_none());
    assert!(n.trees().is_empty());
    // A folder of the repository: the same one in the copy.
    for (i, level) in KINDS.iter().enumerate() {
        let t = prepare(
            &n.c,
            &row(&format!("r_{i}")),
            "s",
            "t",
            &n.repo.join("src"),
            *level,
        )
        .unwrap()
        .unwrap();
        assert!(t.dir.ends_with("src") && t.dir.join("b.txt").exists());
    }
    // A repository with no commit has nothing to copy: refused, not shared.
    let empty = n.dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    g(&empty, &["init", "-q"]);
    let e = prepare(&n.c, &row("r_e"), "s", "t", &empty, Level::None)
        .err()
        .unwrap();
    assert!(e.to_string().contains("no commits yet"), "{e:#}");
}

#[test]
fn a_shallow_checkout_and_a_linked_worktree_can_be_copied() {
    let n = node();
    for i in 0..3 {
        g(
            &n.repo,
            &["commit", "-q", "--allow-empty", "-m", &i.to_string()],
        );
    }
    let shallow = n.dir.path().join("shallow");
    let from = format!("file://{}", n.repo.display());
    g(
        &n.repo,
        &["clone", "-q", "--depth=1", &from, shallow.to_str().unwrap()],
    );
    let wt = n.dir.path().join("wt");
    g(&n.repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    for (i, (repo, level)) in [&shallow, &wt]
        .iter()
        .flat_map(|r| KINDS.map(|k| (r.to_path_buf(), k)))
        .enumerate()
    {
        let run = format!("r_{i}");
        let t = prepare(&n.c, &row(&run), "s", "t", &repo, level)
            .unwrap()
            .unwrap();
        sh(&t.dir, "echo 1 > one; git add one; git commit -qm one");
        let r = t.finish(&n.c);
        assert_eq!((r.dirty, r.ahead), (0, 1), "{repo:?} {level:?}");
        assert!(load(&n.c, &run).unwrap().unwrap().note.is_none());
        assert_eq!(g(&repo, &["log", "-1", "--format=%s", &t.branch()]), "one");
    }
}

// ---- .worktreeinclude ----

/// Commits `list` as `.worktreeinclude`.
fn list(n: &Node, text: &str) {
    std::fs::write(n.repo.join(include::FILE), text).unwrap();
    g(&n.repo, &["add", include::FILE]);
    g(&n.repo, &["commit", "-qm", "List"]);
}

#[test]
fn worktreeinclude_does_nothing_until_the_nodes_owner_turns_it_on() {
    let n = node();
    std::fs::write(n.repo.join("env.local"), "KEY").unwrap();
    list(&n, "env.local\n");
    let t = n.make("r_1", Level::Process);
    assert!(!t.dir.join("env.local").exists());
    assert!(load(&n.c, "r_1").unwrap().unwrap().include.is_none());
    // On for another checkout isn't on for this one.
    n.settings(json!({"by_repo": {"/elsewhere": {"include": true}}}));
    assert!(!n.make("r_2", Level::None).dir.join("env.local").exists());
    n.settings(json!({"include": true}));
    for (i, level) in KINDS.iter().enumerate() {
        let run = format!("r_on{i}");
        let t = n.make(&run, *level);
        assert_eq!(
            std::fs::read_to_string(t.dir.join("env.local")).unwrap(),
            "KEY"
        );
        // It's ignored in the copy too, so it isn't work to lose.
        assert_eq!(t.finish(&n.c).dirty, 0);
        drop(t);
        assert_eq!(n.rm(&run, false)["ok"], true);
    }
}

#[test]
fn worktreeinclude_is_read_from_the_base_commit_only() {
    let n = node();
    std::fs::write(n.repo.join("a.local"), "a").unwrap();
    std::fs::write(n.repo.join("b.local"), "b").unwrap();
    list(&n, "a.local\n");
    std::fs::write(n.repo.join(include::FILE), "b.local\n").unwrap();
    n.settings(json!({"include": true}));
    let t = n.make("r_1", Level::None);
    assert!(t.dir.join("a.local").exists() && !t.dir.join("b.local").exists());
}

#[test]
fn worktreeinclude_refuses_what_could_reach_further_and_says_so() {
    let n = node();
    let out = n.dir.path().canonicalize().unwrap().join("outside.local");
    std::fs::write(&out, "private").unwrap();
    let r = |p: &str| n.repo.join(p);
    std::fs::create_dir_all(r("dir.local")).unwrap();
    std::fs::write(r("dir.local/f"), "x").unwrap();
    std::fs::write(r("ok.local"), "fine").unwrap();
    std::fs::write(r("plain"), "not ignored").unwrap();
    std::fs::write(r("big.local"), vec![b'x'; (include::MAX_FILE + 1) as usize]).unwrap();
    std::os::unix::fs::symlink(&out, r("link.local")).unwrap();
    std::os::unix::fs::symlink(n.dir.path(), r("up.local")).unwrap();
    sh(&n.repo, "mkfifo pipe.local");
    // In the commit, a link where the list wants a folder.
    std::fs::create_dir_all(r("secret")).unwrap();
    std::fs::write(r("secret/f"), "s").unwrap();
    let blob = {
        std::fs::write(n.dir.path().join("t"), n.dir.path().to_str().unwrap()).unwrap();
        g(
            &n.repo,
            &[
                "hash-object",
                "-w",
                n.dir.path().join("t").to_str().unwrap(),
            ],
        )
    };
    g(
        &n.repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},secret"),
        ],
    );
    let want = [
        ("/etc/hosts", "absolute"),
        (out.to_str().unwrap(), "absolute"),
        ("../outside.local", ".."),
        ("src/../../outside.local", ".."),
        ("link.local", "link"),
        ("up.local/outside.local", "link"),
        ("pipe.local", "ordinary"),
        ("dir.local", "folder"),
        ("dir.local/", "folder"),
        ("big.local", "larger"),
        ("plain", "ignore"),
        ("a.txt", "ignore"),
        ("*.local", "not there"),
        ("nothing.local", "not there"),
        (".git/config", "Git's own"),
        ("x/.GIT/config", "Git's own"),
        (".git\u{200c}/config", "Git's own"),
        ("./ok.local", "plain"),
        ("~/x", "plain"),
        ("secret/f", "link"),
    ];
    let text: String = want.iter().map(|(p, _)| format!("{p}\n")).collect();
    std::fs::write(
        r(include::FILE),
        format!("# files\n\n{text}  ok.local  \nok.local\n"),
    )
    .unwrap();
    g(&n.repo, &["add", include::FILE]);
    g(&n.repo, &["commit", "-qm", "List"]);
    n.settings(json!({"include": true}));
    for (i, level) in KINDS.iter().enumerate() {
        let run = format!("r_{i}");
        let t = n.make(&run, *level);
        let got = load(&n.c, &run).unwrap().unwrap().include.unwrap();
        assert_eq!(got.copied, ["ok.local"]);
        for (p, why) in want {
            let s = got
                .skipped
                .iter()
                .find(|s| s.path == p)
                .unwrap_or_else(|| panic!("{p} isn't reported: {got:?}"));
            assert!(s.reason.contains(why), "{p}: {}", s.reason);
        }
        assert_eq!(got.skipped.len(), want.len() + 1, "{got:?}");
        assert!(!t.dir.join("link.local").exists());
    }
    // Nothing was written through the link.
    assert!(!n.dir.path().join("f").exists());
}

#[test]
fn worktreeinclude_has_limits_on_count_and_size() {
    let n = node();
    let mb = vec![b'x'; include::MAX_FILE as usize];
    let mut text = String::new();
    for i in 0..(include::MAX_FILES + 5) {
        let p = format!("f{i}.local");
        std::fs::write(n.repo.join(&p), if i < 12 { &mb[..] } else { b"" }).unwrap();
        text.push_str(&format!("{p}\n"));
    }
    list(&n, &text);
    n.settings(json!({"include": true}));
    let _t = n.make("r_1", Level::Process);
    let got = load(&n.c, "r_1").unwrap().unwrap().include.unwrap();
    // Two past 10 MB in all, five past the hundredth.
    assert_eq!(got.copied.len(), include::MAX_FILES - 2);
    assert!(got.skipped.iter().any(|s| s.reason.contains("first 100")));
    assert_eq!(
        got.skipped
            .iter()
            .filter(|s| s.reason.contains("in all"))
            .count(),
        2
    );
    // A list that is a link in the commit isn't followed.
    sh(&n.repo, "rm .worktreeinclude; ln -s f0.local .worktreeinclude; git add .worktreeinclude; git commit -qm l");
    let _t = n.make("r_2", Level::Process);
    let got = load(&n.c, "r_2").unwrap().unwrap().include.unwrap();
    assert!(got.copied.is_empty() && got.skipped.len() == 1, "{got:?}");
}

// ---- The setup command ----

fn plain_sh(program: &str, args: &[String]) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}

#[test]
fn the_setup_command_comes_from_the_nodes_settings_and_runs_once() {
    let n = node();
    // A repository's own file of the same name is nothing to us.
    std::fs::write(
        n.repo.join("worktrees.json"),
        r#"{"setup": {"command": "touch from-repo"}}"#,
    )
    .unwrap();
    g(&n.repo, &["add", "."]);
    g(&n.repo, &["commit", "-qm", "x"]);
    let t = n.make("r_0", Level::None);
    assert!(t.set_up(&n.c, plain_sh).unwrap().is_none());
    n.settings(json!({"setup": {"command": "echo ready; echo x >> count.local"}}));
    let t = n.make("r_1", Level::None);
    assert_eq!(t.set_up(&n.c, plain_sh).unwrap().unwrap(), "ready\n");
    assert!(t.set_up(&n.c, plain_sh).unwrap().is_none());
    drop(t);
    let t = n.make("r_1", Level::None);
    assert!(t.set_up(&n.c, plain_sh).unwrap().is_none());
    assert_eq!(
        std::fs::read_to_string(t.dir.join("count.local")).unwrap(),
        "x\n"
    );
    assert!(!t.dir.join("from-repo").exists());
}

#[test]
fn a_setup_command_that_fails_or_runs_on_stops_the_run_and_is_tried_again() {
    let n = node();
    n.settings(json!({"setup": {"command": "echo why >&2; exit 3"}}));
    let t = n.make("r_1", Level::None);
    let e = t.set_up(&n.c, plain_sh).unwrap_err().to_string();
    assert!(e.contains("exit 3") && !e.contains("why"), "{e}");
    let left = n.dir.path().join("late");
    n.settings(json!({"setup": {
        "command": format!("(sleep 3; touch '{}') & sleep 30", left.display()), "timeout_secs": 1}}));
    let since = std::time::Instant::now();
    let e = t.set_up(&n.c, plain_sh).unwrap_err().to_string();
    assert!(e.contains("limit of 1 second"), "{e}");
    assert!(since.elapsed() < Duration::from_secs(20));
    std::thread::sleep(Duration::from_secs(4));
    assert!(!left.exists(), "what it started went on");
    n.settings(json!({"setup": {"command": "true"}}));
    assert!(t.set_up(&n.c, plain_sh).unwrap().is_some());
    for bad in [
        json!({"setup": {"command": " "}}),
        json!({"setup": {"command": "x", "timeout_secs": 0}}),
    ] {
        n.settings(bad);
        assert!(Config::load(&n.c).is_err());
    }
}

// ---- Tidying ----

#[test]
fn tidying_waits_for_the_set_time_and_never_loses_work() {
    let n = node();
    for (run, work) in [
        ("r_empty", ""),
        ("r_young", ""),
        ("r_file", "echo x > new"),
        ("r_commit", "git commit -q --allow-empty -m w"),
    ] {
        for level in KINDS {
            let run = format!("{run}{}", level as u8);
            let t = n.make(&run, level);
            if !work.is_empty() {
                // Each run's own commit: two alike, made in the same second,
                // would be one commit, kept by the other run's branch.
                sh(
                    &t.dir,
                    &work.replace("-m w", &format!("-m 'work of {run}'")),
                );
            }
            t.finish(&n.c);
            drop(t);
            n.age(&run, if run.contains("young") { 6 } else { 8 });
        }
    }
    // Not unless the owner set a time.
    assert!(tidy(&n.c).unwrap().is_empty());
    n.settings(json!({"tidy_after_days": 7}));
    // Nor while something works in it.
    let held = n.make("r_empty0", Level::None);
    n.age("r_empty0", 8);
    let first = tidy(&n.c).unwrap();
    assert_eq!(first.len(), 1, "{first:?}");
    drop(held);
    assert_eq!(tidy(&n.c).unwrap(), ["r_empty0"]);
    assert_eq!(n.trees().len(), 6);
    assert!(tidy(&n.c).unwrap().is_empty());
}

// ---- With the run's isolation ----

#[test]
fn an_isolated_run_commits_in_its_clone_and_cant_reach_the_checkout() {
    if !Path::new(crate::isolation::macos::SANDBOX_EXEC).exists() {
        eprintln!("no sandbox-exec here; skipped");
        return;
    }
    let n = node();
    drop(n.make("r_1", Level::Process));
    // The run has to be known here for `enter`.
    n.c.with_store(|s| {
        for (id, agent) in [("a_me", false), ("a_bot", true)] {
            s.upsert_account(&serde_json::from_value(
                json!({"id": id, "handle": id.trim_start_matches("a_"), "name": id, "agent": agent}),
            )?)?;
        }
        s.conn().execute(
            "INSERT INTO runs(id, post, space, agent, state, steps, requested_by, created_at, updated_at, seq)
             VALUES ('r_1', 'p_1', 's_x', 'a_bot', 'done', '[]', 'a_me', 0, 0, 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let place = match enter(&n.c, "r_1", "/bin/sh").unwrap() {
        Ok(p) => p,
        Err(why) => panic!("{why}"),
    };
    assert_eq!(place.iso.enforced.isolation.level, "process");
    // Its place keeps the copy.
    assert!(n.rm("r_1", true)["error"]
        .as_str()
        .unwrap()
        .contains("still working"));
    let script = format!(
        "echo 1 > one && git add one && git commit -qm Isolated && echo committed; \
         (echo x > '{r}/.git/hooks/post-checkout') 2>/dev/null || echo no-hook; \
         (cat '{r}/a.txt') 2>/dev/null || echo no-read; \
         (echo x > .git/hooks/post-checkout) 2>/dev/null || echo own-hook-refused; \
         (rm -rf .git/hooks || mv .git/hooks h) 2>/dev/null || echo own-hooks-stay; \
         (echo x >> .git/config) 2>/dev/null || echo own-config-refused; \
         git config core.fsmonitor /bin/x 2>/dev/null || echo git-config-refused; \
         (ln .git/config linked && echo '#x' >> linked) 2>/dev/null || echo no-hard-link; rm -f linked; \
         (echo ../x > .git/commondir) 2>/dev/null || echo no-commondir; \
         (echo x > .git/config.worktree) 2>/dev/null || echo no-worktree-config; \
         mv .git moved 2>/dev/null || echo git-stays; \
         git checkout -q -b other && git tag t && git checkout -q - && git stash list && git gc -q && echo git-works",
        r = n.repo.display()
    );
    let out = place
        .iso
        .command("/bin/sh", &["-c".into(), script])
        .current_dir(&place.dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    for want in [
        "committed",
        "no-hook",
        "no-read",
        "own-hook-refused",
        "own-hooks-stay",
        "own-config-refused",
        "git-config-refused",
        "no-hard-link",
        "no-commondir",
        "no-worktree-config",
        "git-stays",
        "git-works",
    ] {
        assert!(
            text.contains(want),
            "{want}: {text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let r = place.copy.finish(&n.c);
    assert_eq!((r.dirty, r.ahead), (0, 1));
    assert_eq!(
        g(&n.repo, &["log", "-1", "--format=%an %s", &r.branch]),
        "builder Isolated"
    );
    let home = place.iso.home.clone();
    assert!(home.exists());
    drop(place);
    assert!(!home.exists());
    assert_eq!(n.rm("r_1", true)["ok"], true);
    assert!(enter(&n.c, "r_1", "/bin/sh").is_err());
}

#[test]
fn a_name_from_a_title_is_short_plain_ascii() {
    for (t, want) in [
        ("Fix the sign-in page!", "fix-the-sign-in-page"),
        ("../../etc; rm -rf $HOME", "etc-rm-rf-home"),
        ("サインインを直す", ""),
        ("--upload-pack=x", "upload-pack-x"),
        ("a.lock", "a-lock"),
    ] {
        assert_eq!(slug(t, 40), want);
    }
    assert!(slug(&"x ".repeat(500), 40).len() <= 40);
}

/// Two runs that made the very same commit (same parent, words and second)
/// share it: tidying may take the first copy, since the other run's branch
/// keeps it, but never the last one, and the commit stays on a branch.
#[test]
fn a_commit_two_runs_share_outlives_tidying_both() {
    let n = node();
    for level in KINDS {
        let run = format!("r_same{}", level as u8);
        let t = n.make(&run, level);
        sh(
            &t.dir,
            "GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z \
             git commit -q --allow-empty -m shared",
        );
        t.finish(&n.c);
        drop(t);
        n.age(&run, 8);
    }
    n.settings(json!({"tidy_after_days": 7}));
    let first = tidy(&n.c).unwrap();
    assert!(first.len() <= 1, "{first:?}");
    assert!(tidy(&n.c).unwrap().len() + first.len() <= 1);
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(&n.repo)
        .args(["log", "--all", "--format=%s"])
        .output()
        .unwrap();
    let all = String::from_utf8_lossy(&o.stdout);
    assert!(all.lines().any(|l| l == "shared"), "{all}");
}
