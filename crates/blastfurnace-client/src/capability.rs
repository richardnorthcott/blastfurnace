// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception

//! What each action can do, and what an MCP connection may do with it.
//!
//! Every entry of [`crate::ACTIONS`] names its capabilities, so an action
//! can't be added without saying what it can do: leaving them out doesn't
//! compile, an empty list fails the constant check below, and `dispatch`
//! refuses an action that has no entry. Each capability has one default for
//! MCP ([`Cap::permission`]):
//!
//! - **Scoped**: offered, within the spaces the connection covers.
//! - **Grant**: offered only on a connection a person gave it to.
//! - **Denied**: not offered. A person may still open the ones about this
//!   computer's files to an agent on their own computer
//!   ([`Cap::local_grant`]); a server never does, and no one can open the
//!   rest.
//!
//! An action with several capabilities needs all of them. A parameter that
//! adds a capability is listed in [`PARAMS`].

use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::Value;

/// An action: name, what it takes and does, what it can do.
pub type Action = (&'static str, &'static str, &'static [Cap]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Cap {
    /// Posts, threads, people, tasks, runs, files and settings a member sees.
    #[serde(rename = "read")]
    ReadMessages,
    /// Posts, comments, reactions, events, polls, joining a space.
    #[serde(rename = "publish")]
    PublishMessages,
    /// An agent's own runs: their state, steps, checks and evidence.
    #[serde(rename = "report_work")]
    ReportWork,
    /// Memory notes and Library documents.
    #[serde(rename = "notes")]
    WriteNotes,
    /// The person's own read marks, follows, mutes, reminders and folders.
    #[serde(rename = "own_settings")]
    OwnSettings,
    /// Tasks, sprints, goals, lists, logged time, tickets' fields.
    #[serde(rename = "tasks")]
    ModifyTasks,
    /// Pull requests, stacks, changes, merge queues and releases.
    #[serde(rename = "read_code")]
    ReadSourceCode,
    /// Merging, reviewing, closing, queueing, releasing.
    #[serde(rename = "change_code")]
    ChangeSourceCode,
    /// Starting, steering or accepting agent runs, sandboxes, workflows.
    #[serde(rename = "agents")]
    StartAgents,
    /// Mail to customers, and changes in other companies' tools.
    #[serde(rename = "outside")]
    ActOutside,
    /// Members, roles, moderation, forms, connections, imports, budgets.
    #[serde(rename = "manage_space")]
    ManageSpace,
    /// Files on the machine the client runs on.
    #[serde(rename = "read_files")]
    ReadLocalFiles,
    #[serde(rename = "write_files")]
    WriteLocalFiles,
    /// The Mac app's screens and controls, as the person at it.
    #[serde(rename = "control_app")]
    ControlApp,
    /// The Mac app's own help text, the same for everyone who has the app.
    #[serde(rename = "app_help")]
    ReadAppHelp,
    /// Letting this machine run programs for others.
    #[serde(rename = "commands")]
    ExecuteCommands,
    /// Tokens, keys, secrets, sign-in links, the second lock.
    #[serde(rename = "credentials")]
    ManageCredentials,
    /// The server's settings, logs, keys and administrators.
    #[serde(rename = "administrators")]
    ManageAdministrators,
    /// Signing in and out, devices, invitations, who the person is.
    #[serde(rename = "account")]
    ManageAccount,
    /// Answers only a person gives, such as an agent's permission request.
    #[serde(rename = "person")]
    PersonsDecision,
}

/// What an MCP connection may do with a capability unless told otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Scoped,
    Grant,
    Denied,
}

impl Cap {
    pub const ALL: &'static [Cap] = &[
        Cap::ReadMessages,
        Cap::PublishMessages,
        Cap::ReportWork,
        Cap::WriteNotes,
        Cap::OwnSettings,
        Cap::ModifyTasks,
        Cap::ReadSourceCode,
        Cap::ChangeSourceCode,
        Cap::StartAgents,
        Cap::ActOutside,
        Cap::ManageSpace,
        Cap::ReadLocalFiles,
        Cap::WriteLocalFiles,
        Cap::ControlApp,
        Cap::ReadAppHelp,
        Cap::ExecuteCommands,
        Cap::ManageCredentials,
        Cap::ManageAdministrators,
        Cap::ManageAccount,
        Cap::PersonsDecision,
    ];

    // No `_` arm in any of these: a new capability doesn't compile until it
    // has a permission, a name and words for a person.

    pub const fn permission(self) -> Permission {
        match self {
            Cap::ReadMessages
            | Cap::PublishMessages
            | Cap::ReportWork
            | Cap::WriteNotes
            | Cap::OwnSettings
            | Cap::ReadAppHelp => Permission::Scoped,
            Cap::ModifyTasks
            | Cap::ReadSourceCode
            | Cap::ChangeSourceCode
            | Cap::StartAgents
            | Cap::ActOutside
            | Cap::ManageSpace => Permission::Grant,
            Cap::ReadLocalFiles
            | Cap::WriteLocalFiles
            | Cap::ControlApp
            | Cap::ExecuteCommands
            | Cap::ManageCredentials
            | Cap::ManageAdministrators
            | Cap::ManageAccount
            | Cap::PersonsDecision => Permission::Denied,
        }
    }

    /// Uses the machine the client runs on. A client inside a server never
    /// may, whoever asks.
    pub const fn local(self) -> bool {
        matches!(
            self,
            Cap::ReadLocalFiles | Cap::WriteLocalFiles | Cap::ControlApp | Cap::ReadAppHelp
        )
    }

    /// Denied, but a person may open it to an agent on their own computer.
    pub const fn local_grant(self) -> bool {
        self.local() && matches!(self.permission(), Permission::Denied)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Cap::ReadMessages => "read",
            Cap::PublishMessages => "publish",
            Cap::ReportWork => "report_work",
            Cap::WriteNotes => "notes",
            Cap::OwnSettings => "own_settings",
            Cap::ModifyTasks => "tasks",
            Cap::ReadSourceCode => "read_code",
            Cap::ChangeSourceCode => "change_code",
            Cap::StartAgents => "agents",
            Cap::ActOutside => "outside",
            Cap::ManageSpace => "manage_space",
            Cap::ReadLocalFiles => "read_files",
            Cap::WriteLocalFiles => "write_files",
            Cap::ControlApp => "control_app",
            Cap::ReadAppHelp => "app_help",
            Cap::ExecuteCommands => "commands",
            Cap::ManageCredentials => "credentials",
            Cap::ManageAdministrators => "administrators",
            Cap::ManageAccount => "account",
            Cap::PersonsDecision => "person",
        }
    }

    /// What a person reads when they decide.
    pub const fn words(self) -> &'static str {
        match self {
            Cap::ReadMessages => "Read posts, threads, people, tasks, runs and files",
            Cap::PublishMessages => "Post, comment and react",
            Cap::ReportWork => "Report on its own agent runs",
            Cap::WriteNotes => "Write memory notes and Library documents",
            Cap::OwnSettings => "Change your own read marks, follows, mutes and reminders",
            Cap::ModifyTasks => "Change tasks, sprints, goals, lists and logged time",
            Cap::ReadSourceCode => "Read pull requests, code changes and releases",
            Cap::ChangeSourceCode => "Merge, review, close and release code",
            Cap::StartAgents => "Start and steer agent runs, sandboxes and workflows",
            Cap::ActOutside => "Send mail to customers and change things in other connected tools",
            Cap::ManageSpace => {
                "Manage spaces: members, roles, moderation, forms, connections and budgets"
            }
            Cap::ReadLocalFiles => "Read files on this computer",
            Cap::WriteLocalFiles => "Write files on this computer",
            Cap::ControlApp => "See and press the controls of the app on this computer",
            Cap::ReadAppHelp => "Read the help of the app on this computer",
            Cap::ExecuteCommands => "Let this computer run programs for others",
            Cap::ManageCredentials => "Create, read or change tokens, keys and passwords",
            Cap::ManageAdministrators => "Change the server's settings, keys and administrators",
            Cap::ManageAccount => "Sign in or out, change devices and invite people",
            Cap::PersonsDecision => "Answer in a person's place",
        }
    }

    pub fn from_name(name: &str) -> Option<Cap> {
        Cap::ALL.iter().copied().find(|c| c.name() == name)
    }
}

/// Parameters that make an action do more than its entry says: the action,
/// the parameter, and what giving it adds.
pub const PARAMS: &[(&str, &str, Cap)] = &[
    ("acp_agents", "local", Cap::ReadLocalFiles),
    ("agent_start", "commission", Cap::PersonsDecision),
    ("avatar_fetch", "save_to", Cap::WriteLocalFiles),
    ("bfproof_check", "file", Cap::ReadLocalFiles),
    ("desk_report_csv", "to_file", Cap::WriteLocalFiles),
    ("find_server", "path", Cap::ReadLocalFiles),
    ("share", "file", Cap::ReadLocalFiles),
    ("skill_propose", "dir", Cap::ReadLocalFiles),
    ("skill_propose", "folder", Cap::ReadLocalFiles),
    ("smelter_import", "key", Cap::ManageCredentials),
    ("smelter_import", "token", Cap::ManageCredentials),
    ("smelter_preview", "key", Cap::ManageCredentials),
    ("smelter_preview", "token", Cap::ManageCredentials),
    ("spend_import", "file", Cap::ReadLocalFiles),
    ("tool_submit", "dir", Cap::ReadLocalFiles),
];

/// Parameters that name a local file in any action, present or future.
pub const LOCAL_KEYS: &[(&str, Cap)] = &[
    ("local_file", Cap::ReadLocalFiles),
    ("local_path", Cap::ReadLocalFiles),
    ("download_to", Cap::WriteLocalFiles),
    ("save_to", Cap::WriteLocalFiles),
];

/// Actions whose `file` is an id the server or an outside store made, never
/// a path.
const FILE_IS_AN_ID: &[&str] = &["file_info", "file_url", "files_attach"];

const _: () = {
    // Run by the compiler: an action whose capabilities are left empty
    // stops the build.
    let mut i = 0;
    while i < crate::ACTIONS.len() {
        assert!(
            !crate::ACTIONS[i].2.is_empty(),
            "an action in ACTIONS has no capabilities"
        );
        i += 1;
    }
    let mut i = 0;
    while i < Cap::ALL.len() {
        assert!(Cap::ALL[i] as usize == i, "Cap::ALL is out of order");
        i += 1;
    }
    assert!(
        Cap::ALL.len() == Cap::PersonsDecision as usize + 1,
        "Cap::ALL leaves one out"
    );
};

/// An action's capabilities; empty when there is no such action.
pub fn of(action: &str) -> &'static [Cap] {
    crate::ACTIONS
        .iter()
        .find(|(a, _, _)| *a == action)
        .map_or(&[], |(_, _, caps)| caps)
}

/// What about `action` uses the machine it runs on: all of it (`None`), or
/// the parameters that do.
pub fn local_only(action: &str) -> Vec<Option<&'static str>> {
    if of(action).iter().any(|c| c.local()) {
        return vec![None];
    }
    PARAMS
        .iter()
        .filter(|(a, _, c)| *a == action && c.local())
        .map(|(_, p, _)| Some(*p))
        .collect()
}

/// Never offered over MCP, whatever a person grants.
pub fn never(action: &str) -> bool {
    of(action)
        .iter()
        .any(|c| c.permission() == Permission::Denied && !c.local_grant())
}

/// Everything this request would do, its parameters included.
pub fn of_request(action: &str, r: &Value) -> Vec<(Cap, Option<String>)> {
    let has = |v: &Value, k: &str| v.get(k).is_some_and(|x| !x.is_null());
    let mut out: Vec<(Cap, Option<String>)> = of(action).iter().map(|c| (*c, None)).collect();
    for (a, p, c) in PARAMS {
        if *a == action && has(r, p) {
            out.push((*c, Some(p.to_string())));
        }
    }
    // Evidence is a list of objects (or one), each naming files of its own.
    let evidence = match r.get("evidence") {
        Some(Value::Array(a)) => a.as_slice(),
        Some(v) => std::slice::from_ref(v),
        None => &[],
    };
    for v in std::iter::once(r).chain(evidence) {
        for (k, c) in LOCAL_KEYS {
            if has(v, k) {
                out.push((*c, Some(k.to_string())));
            }
        }
    }
    // Without files, tool_submit reads the working folder.
    if action == "tool_submit" && !has(r, "files") {
        out.push((Cap::ReadLocalFiles, None));
    }
    if !FILE_IS_AN_ID.contains(&action) {
        for k in ["file", "files", "poster"] {
            if names_a_path(r.get(k)) || evidence.iter().any(|e| names_a_path(e.get(k))) {
                out.push((Cap::ReadLocalFiles, Some(k.to_string())));
            }
        }
    }
    out
}

/// A file given as text that isn't an id (`f_…`) is a path.
fn names_a_path(v: Option<&Value>) -> bool {
    let path = |s: &str| {
        !s.split_once('_').is_some_and(|(kind, id)| {
            !kind.is_empty()
                && kind.len() <= 3
                && kind.bytes().all(|b| b.is_ascii_lowercase())
                && !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    };
    match v {
        Some(Value::String(s)) => path(s),
        Some(Value::Array(a)) => a.iter().any(|x| x.as_str().is_some_and(path)),
        _ => false,
    }
}

/// What a person opened to one MCP connection beyond the scoped defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants(Vec<Cap>);

impl Grants {
    /// Everything a person can grant: on their own computer, or (`false`)
    /// to a connector the server runs.
    pub fn grantable(on_own_computer: bool) -> impl Iterator<Item = Cap> {
        Cap::ALL.iter().copied().filter(move |c| {
            c.permission() == Permission::Grant || (on_own_computer && c.local_grant())
        })
    }

    pub fn all(on_own_computer: bool) -> Grants {
        Grants(Self::grantable(on_own_computer).collect())
    }

    /// Reads names such as `tasks,read_code`; refuses what can't be granted.
    pub fn parse<'a>(
        names: impl IntoIterator<Item = &'a str>,
        on_own_computer: bool,
    ) -> Result<Grants> {
        let mut out = vec![];
        for n in names.into_iter().map(str::trim).filter(|n| !n.is_empty()) {
            let ok =
                Cap::from_name(n).filter(|c| Self::grantable(on_own_computer).any(|g| g == *c));
            let Some(c) = ok else {
                let can: Vec<&str> = Self::grantable(on_own_computer).map(Cap::name).collect();
                bail!(
                    "invalid: {n:?} can't be granted; choose from {}",
                    can.join(", ")
                );
            };
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out.sort();
        Ok(Grants(out))
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.0.iter().map(|c| c.name()).collect()
    }

    pub fn has(&self, c: Cap) -> bool {
        self.0.contains(&c)
    }

    /// Whether the connection may use `c`.
    pub fn allow(&self, c: Cap) -> bool {
        c.permission() == Permission::Scoped || self.has(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ACTIONS;
    use serde_json::json;

    /// The defaults the security review asked for.
    #[test]
    fn mcp_defaults() {
        use Permission::*;
        for (c, p) in [
            (Cap::ReadMessages, Scoped),
            (Cap::PublishMessages, Scoped),
            (Cap::ReadAppHelp, Scoped),
            (Cap::ReadSourceCode, Grant),
            (Cap::ModifyTasks, Grant),
            (Cap::ReadLocalFiles, Denied),
            (Cap::WriteLocalFiles, Denied),
            (Cap::ExecuteCommands, Denied),
            (Cap::ManageCredentials, Denied),
            (Cap::ManageAdministrators, Denied),
        ] {
            assert_eq!(c.permission(), p, "{c:?}");
        }
        for c in Cap::ALL {
            assert_eq!(json!(c), c.name());
            assert_eq!(Cap::from_name(c.name()), Some(*c));
        }
    }

    #[test]
    fn grants_stop_at_what_a_person_may_give() {
        let g = Grants::parse(["tasks", " read_code", "tasks", ""], false).unwrap();
        assert_eq!(g.names(), ["tasks", "read_code"]);
        assert!(g.allow(Cap::ReadMessages) && g.allow(Cap::ModifyTasks));
        assert!(!g.allow(Cap::ChangeSourceCode));
        // This computer's files: only on this computer.
        assert!(Grants::parse(["read_files"], false).is_err());
        assert!(Grants::parse(["read_files"], true).is_ok());
        for never in [
            "commands",
            "credentials",
            "administrators",
            "account",
            "person",
            "x",
        ] {
            assert!(Grants::parse([never], true).is_err(), "{never}");
        }
    }

    #[test]
    fn each_action_is_classified_once_and_params_are_real() {
        let mut seen = std::collections::BTreeSet::new();
        for (a, _, caps) in ACTIONS {
            assert!(seen.insert(*a), "{a} is in ACTIONS twice");
            let unique: std::collections::BTreeSet<_> = caps.iter().collect();
            assert_eq!(unique.len(), caps.len(), "{a} names a capability twice");
        }
        for (a, _, _) in PARAMS {
            assert!(seen.contains(a), "PARAMS names {a}, which isn't an action");
        }
    }

    /// A parameter named like a path or a secret must be declared, so a new
    /// one fails here until someone decides. `FINE` lists the ones that only
    /// look like it.
    #[test]
    fn parameters_that_look_like_paths_or_secrets_are_declared() {
        const PATHS: &[&str] = &[
            "path",
            "file",
            "dir",
            "folder",
            "dest",
            "to_file",
            "roots",
            "local",
            "local_file",
            "local_path",
            "save_to",
            "download_to",
        ];
        const SECRETS: &[&str] = &[
            "password",
            "passcode",
            "phrase",
            "token",
            "secret",
            "key",
            "api_key",
            "client_secret",
            "bot_token",
            "app_token",
            "signing_secret",
            "turn_secret",
            "sfu_api_secret",
        ];
        const FINE: &[(&str, &str)] = &[
            // Documents in memory and the Library, not on a disk.
            ("memory_read", "path"),
            ("memory_write", "path"),
            ("memory_delete", "path"),
            ("library_read", "path"),
            ("library_write", "path"),
            ("library_delete", "path"),
            ("library_file", "path"),
            ("admin_log_read", "path"),
            // Ids; `of_request` refuses a path given in their place.
            ("avatar_set", "file"),
            ("attach", "file"),
            ("emoji_add", "file"),
            ("server_emoji_add", "file"),
            ("library_file", "file"),
            ("attach_evidence", "file"),
            ("smelter_preview", "file"),
            ("smelter_import", "file"),
            ("file_url", "file"),
            ("file_info", "file"),
            ("files_attach", "file"),
            ("doc_add", "file"),
            ("doc_version_add", "file"),
            // Incoming or outgoing.
            ("ai_borrow_requests", "dir"),
            // A task's key, such as ENG-12.
            ("task_find", "key"),
            // A folder in SharePoint, Google Drive and the like.
            ("files_connect", "folder"),
            ("files_choose", "folder"),
            ("files_browse", "folder"),
            // A folder on a space's Docs & Files.
            ("doc_add", "folder"),
            ("doc_edit", "folder"),
            ("docs", "folder"),
            // In its answer: where the server put a team's backup.
            ("hosting_list", "folder"),
            // In its answer: whether the AI runs on the server's own machine.
            ("translate_ai", "local"),
            ("set_translate_ai", "local"),
            ("translate_status", "local"),
            // A federation peer's or a hub's public key.
            ("federation_block", "key"),
            ("hub_report", "key"),
            ("find_server", "key"),
        ];
        let mut wrong = vec![];
        for (a, about, caps) in ACTIONS {
            for p in crate::mcp::param_names(about) {
                let p = p.as_str();
                let declared = |want: &dyn Fn(Cap) -> bool| {
                    caps.iter().any(|c| want(*c))
                        || PARAMS.iter().any(|(n, k, c)| n == a && *k == p && want(*c))
                        || LOCAL_KEYS.iter().any(|(k, c)| *k == p && want(*c))
                };
                let fine = FINE.contains(&(a, p));
                if PATHS.contains(&p) && !fine && !declared(&|c| c.local()) {
                    wrong.push(format!("{a}.{p}: a path on this machine?"));
                }
                if SECRETS.contains(&p)
                    && !fine
                    && !declared(&|c| c.permission() == Permission::Denied)
                {
                    wrong.push(format!("{a}.{p}: a secret?"));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "declare these in PARAMS or FINE: {wrong:#?}"
        );
    }

    #[test]
    fn a_request_is_judged_with_its_parameters() {
        let caps = |a: &str, r: Value| -> Vec<Cap> {
            of_request(a, &r).into_iter().map(|(c, _)| c).collect()
        };
        assert_eq!(caps("feed", json!({})), [Cap::ReadMessages]);
        assert!(caps("feed", json!({"save_to": "/x"})).contains(&Cap::WriteLocalFiles));
        assert!(caps("post", json!({"files": ["/etc/passwd"]})).contains(&Cap::ReadLocalFiles));
        assert!(!caps("post", json!({"files": ["f_01AB"]})).contains(&Cap::ReadLocalFiles));
        assert!(
            caps("run_check", json!({"evidence": [{"local_file": "a"}]}))
                .contains(&Cap::ReadLocalFiles)
        );
        assert!(caps("agent_start", json!({"commission": "c_1"})).contains(&Cap::PersonsDecision));
        assert!(caps("tool_submit", json!({"id": "t"})).contains(&Cap::ReadLocalFiles));
        assert!(of("no_such_action").is_empty());
    }
}
