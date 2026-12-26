# Local tooling

Coding-agent conversations, opening Blastfurnace from another app, and a Mac app's UI map.
Part of the [protocol reference](README.md).

## Opening Blastfurnace from another app (a client convention)

Not part of the server. Apps that handle `blastfurnace:` URLs agree on:

| URL | Opens |
|---|---|
| `blastfurnace://post/<p_…>` | the post (what the writes answer as `link`) |
| `blastfurnace://compose?space=<s_…>&title=…&body=…&type=…&server=…` | a new post, filled in, for the person to finish and send |
| `blastfurnace://run/<r_…>?check=<k_…>&evidence=<n>&t=<ms>` | a run's checks, at a check, its evidence `n` (from 0) and a moment `t` in a recording (each part optional; a review that sends work back writes these) |

Values are percent-encoded UTF-8; `server` names the server when the app
knows several. A compose link only ever makes a draft: nothing is posted
until the person sends it. The app shows which space it is for, ignores
unknown parameters, strips control and text-direction characters from the
title, and cuts the title at 300 characters and the body at 256 KiB
(saying so).

## Local tooling: a Mac app's UI map (`uimap/1`, a client convention)

Not part of the server, and no feature flag: it works only in the CLI and
the local `blastfurnace mcp grant=control_app` on the person's own Mac. A Mac app (Smithy,
`jp.co.enfour.smithy`, by default; Butter and others by bundle id) ships
`Contents/Resources/UIMap.json` and, while it runs, writes `ui-state.json`,
so an agent can act on the app by a control's id instead of walking the
accessibility tree. The app's own project owns the full format; the client
core reads only the fields below and ignores the rest.

```json
{"format": "uimap/1", "app": "jp.co.enfour.smithy", "version": "1.4",
 "screens": [{"id": "feed", "title": "Feed", "parent": null, "elements": [
   {"id": "feed.new_post", "role": "button", "label": "New Post",
    "label_ja": "新規投稿", "shortcut": "cmd+N", "platforms": ["macos"],
    "action": {"kind": "url", "name": "blastfurnace://compose"}},
   {"id": "smithy.card", "id_pattern": "smithy.card.{post}", "role": "row",
    "label": "Post card", "platforms": ["macos", "ios"],
    "action": {"kind": "mcp", "name": "mark_read", "params": {"post": "{post}"}}}]},
  {"id": "card-menu", "title": "Card", "parent": "feed",
   "presentation": "context-menu", "elements": []}]}
```

`format` must be `uimap/1` and `screens` an array; a screen's and an
element's `id` are the names agents use. An element with `id_pattern` is a
row template: `ui_do` accepts a concrete id that matches it, each
`{name}` standing for one run of letters, digits, `_` or `-`
(`smithy.card.p_42`), and fills those values into the action's `params`.
`action.kind` is the app's business, except `mcp`: `name` is a client
core action (with optional `params`), which `ui_do` reports so an agent
can call it directly next time. Maps that list `controls` instead of
`elements`, and `args` instead of `params`, are read too. The state file is

```json
{"format": "uimap/1", "app": "jp.co.enfour.smithy", "screen": "feed",
 "window": "main", "focus": "feed.new_post",
 "selection": {"space": "s_1", "post": "p_42"},
 "visible": ["feed.new_post", "smithy.card.p_42"],
 "enabled": {"feed.new_post": true}, "values": {},
 "updated_at": "2026-12-18T09:00:00Z"}
```

(`uistate/1`, an early name for the state format, is read too.)

| Action (CLI) | Does |
|---|---|
| `ui_map {app?}` (`blastfurnace ui map`) | `{app, path, map}` |
| `ui_state {app?}` (`blastfurnace ui state`) | `{app, path, state}` |
| `ui_do {id, app?}` (`blastfurnace ui do <id>`) | `{via: "url", url, app, screen, id, label?, matched?, action?, args?}` |
| `ui_go {screen, app?}` (`blastfurnace ui go <screen>`) | `{via: "url", url, app, screen}` |

The CLI takes `--app <bundle id>`. The app id must be reverse-DNS
(letters, digits and hyphens between dots). The bundle is the one
Spotlight finds (`mdfind 'kMDItemCFBundleIdentifier == "<id>"'`), else
`/Applications/Smithy.app` for Smithy, else any app in `/Applications` or
`~/Applications` whose Info.plist names the id; its `CFBundleIdentifier`
must match. The state is read from
`~/Library/Containers/<id>/Data/Library/Application Support/<Name>/ui-state.json`,
else `~/Library/Application Support/<Name>/ui-state.json` (`<Name>` is
`Smithy`, or another app's `CFBundleName`). Files over 4 MiB are refused.
`ui_do` and `ui_go` refuse ids and screens the map doesn't have, then run
`open -g -b <id> "blastfurnace://ui/do?id=<id>"` (or `ui/go?screen=`),
values percent-encoded, so the app does the rest (Smithy also answers
`smithy://ui/…`). Elsewhere than macOS
they answer `invalid: … only on macOS`; inside a server (connectors,
`/mcp`) they're `forbidden` and not listed.

## App help (`apphelp/1`)

`app_help {query?, topic?, screen?, lang?, limit?, app?}` answers how
something is done in a Mac app, from the help the app bundles, so an agent
can explain it and suggest what to open. The app ships
`Contents/Resources/Help.json`:

```json
{"format": "apphelp/1", "app": "jp.co.enfour.smithy", "version": "1.0.0",
 "categories": [{"id": "daily", "title": {"en": "Every Day", "ja": "毎日の使い方"}}],
 "topics": [{"id": "reduce-noise", "category": "daily",
   "title": {"en": "Reduce noise and notifications", "ja": "通知や雑音を減らす"},
   "summary": {"en": "…", "ja": "…"}, "body": {"en": "Markdown", "ja": "Markdown"},
   "keywords": ["mute", "通知"], "screens": ["smithy.noise"], "related": ["hearth"]}]}
```

`screens` are ids of screens or controls in the app's UI map: pass a
screen's to `ui_go` to show it (which needs `control_app`). A topic may also
have `requires` (the server feature it needs), `audience` (`admin`), and
`not_in` or `only_in` (an edition of the app). Unknown fields are ignored.

- `query`: a question or a few words, in English or Japanese; the best
  topics first (`limit`, 1 to 10, usually 3). With `screen` too, topics
  about that screen are preferred.
- `topic`: that topic. `screen`: the topics about it.
- None of them: `contents`, every topic's id, title and summary.

From a terminal: `blastfurnace ui help mute a thread`.

`lang` is `en` or `ja`; without it, a question in Japanese is answered in
Japanese and anything else in English. The app is found as for `ui_map`, and
the file may be at most 4 MiB. Its capability, `app_help`, is a default for
local agents. Elsewhere than macOS it answers `invalid: … only on macOS`;
inside a server it's `forbidden` and not listed.

## Coding-agent conversations and workspaces (`agent_transcripts`, `code_workspace`)

Client-core actions, local only: they read files on the person's own
computer so an app (Smithy on the Mac) can index their own Claude Code
and Codex conversations, search them, and link them to the code they work
on. Nothing is sent to a server. (Searching them from another machine of
yours is a separate choice, made at this one: [machines.search](agents.md#searching-your-other-machines-machinessearch).) Their capabilities are
`read_files` and `person`: a connector's client (inside a server) refuses them with
`forbidden:`, MCP never offers them to agents (`no tool called …`, also
over a local `blastfurnace mcp`), and the web client has no such request.
No op or route; the features only tell apps the client core has them.

`agent_transcript_read {path, after_line?, max_messages?}` reads one
transcript, an absolute path to a regular `.jsonl` or `.jsonl.zst` file
(links are resolved first and the target must be one too):

```json
{"action": "agent_transcript_read",
 "path": "/Users/aiko/.claude/projects/-Users-aiko-kiln/1b2c….jsonl",
 "after_line": 120, "max_messages": 500}
```

```json
{
  "source": "claude_code",
  "session": "1b2c…",
  "cwd": "/Users/aiko/kiln",
  "branch": "main",
  "started_at": 1796119200000,
  "title": "Speed up the kiln tests",
  "messages": [
    {"role": "user", "text": "Why are the tests slow?", "at": 1796119200000, "line": 121},
    {"role": "assistant", "text": "Let me look.", "at": 1796119205000, "line": 122},
    {"role": "tool", "text": "tool: Bash", "at": 1796119205000, "line": 122},
    {"role": "tool", "text": "running 214 tests…", "at": 1796119209000, "line": 123}
  ],
  "lines": 140,
  "skipped": 0,
  "done": true
}
```

- **Formats.** Claude Code: `~/.claude/projects/<folder>/<session>.jsonl`,
  one event a line (`type` `user`, `assistant`, `summary`, `system`, …,
  with `sessionId`, `cwd`, `gitBranch`, `timestamp`; `message.content` a
  string or blocks). Codex: `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`
  or `.jsonl.zst`, lines `{timestamp, type, payload}` (`session_meta` with
  `id`, `cwd`, `git.branch`, `timestamp`; `response_item` messages with
  `input_text`/`output_text`, `function_call`, `function_call_output`,
  `custom_tool_call`, `reasoning`; `event_msg` `user_message`). The source
  is told from the content, the path only a hint.
- **What is kept.** The person's text and the agent's text; a tool call as
  one line `tool: <name>`; a tool's output as at most 500 characters
  (role `tool`). Thinking and reasoning, images, base64 blobs, developer
  and system instructions, `isMeta` events, and `<system-reminder>`,
  `<local-command-caveat>`, `<environment_context>` and
  `<user_instructions>` blocks in the person's text are dropped. A Codex
  turn written both as a `response_item` and an `event_msg` comes once.
  Other text is cut at 64 KiB. `at` and `started_at` are milliseconds
  (null when a line has no time); `title` is Claude Code's summary.
- **Incremental reads.** `line` is the 1-based line a message came from.
  Only messages after `after_line` are answered (the header is still read
  for `session`, `cwd`, `branch`). `max_messages` defaults to 2000; when
  it cuts the read short, `done` is false and `lines` is the last line
  whose messages all came back, so the next call passes `after_line:
  lines` and loses nothing. Otherwise `lines` is every line read.
- **Tolerance and limits.** Unknown line types are passed over; lines that
  aren't JSON objects, or are over 32 MiB, are skipped and counted in
  `skipped`. A file is refused (`invalid:`) when it is over 512 MiB
  (decompressed: `.zst` is stream-decoded and stopped at the cap), isn't a
  regular file, or has no line either format recognises.

`agent_transcripts {roots?, since?}` lists transcript files so the app
needn't walk folders itself. Roots default to `~/.claude/projects` and
`~/.codex/sessions`; given ones must be absolute. Links are not followed,
folders are walked at most six deep, `since` (milliseconds) keeps files
modified then or later, and at most 5000 come back, newest first
(`truncated` says some were left out):

```json
{"action": "agent_transcripts", "since": 1796000000000}
```

```json
{"transcripts": [
  {"path": "/Users/aiko/.codex/sessions/2026/12/02/rollout-2026-12-02T09-00-00-0199….jsonl.zst",
   "source": "codex", "size": 48211, "modified": 1796202000000},
  {"path": "/Users/aiko/.claude/projects/-Users-aiko-kiln/1b2c….jsonl",
   "source": "claude_code", "size": 912334, "modified": 1796119900000}
 ],
 "truncated": false}
```

`code_workspace_read {path}` reads a `.code-workspace` file, the format
VS Code writes and T3 Code reads (it suggests a workspace's folders for a
project). It is JSONC: `//` and `/* */` comments and trailing commas are
allowed. Folders with `path` are resolved against the workspace file's
folder (lexically: they needn't exist here); `file://` URIs become paths;
remote ones (`vscode-remote://…`) come back with `path: null` and `uri`.
Only the names of `settings` are answered, never their values:

```json
{"action": "code_workspace_read", "path": "/Users/aiko/kiln/kiln.code-workspace"}
```

```json
{"kind": "vscode",
 "folders": [
   {"path": "/Users/aiko/kiln"},
   {"path": "/Users/aiko/bellows", "name": "Bellows"},
   {"path": null, "uri": "vscode-remote://ssh-remote+box/srv/app", "name": "Box"}
 ],
 "settings_keys": ["editor.tabSize", "files.exclude"]}
```

T3 Code has no workspace file of its own: a project is a folder it keeps
in its own database, with optional checked-in settings in `t3.json` at
the project's root. Given a `t3.json`, the answer is `kind: "t3code"`,
the folder it sits in, its top-level keys (without `$schema`) and its
scripts' names:

```json
{"kind": "t3code", "folders": [{"path": "/Users/aiko/kiln"}],
 "settings_keys": ["defaultThreadEnvMode", "scripts"], "scripts": ["Test"]}
```

