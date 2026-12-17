# Slack and Discord: what Blastfurnace has

This page lists everyday Slack and Discord messaging features and says what
does the same job in Blastfurnace: the feature (and its action names), or
"missing". It was written by checking the code, not only the docs. It's for
teams deciding whether they can move, and for us, to see what's left.

**Status** is **yes** (there now), **new** (added with this page), **in
progress** (being built now) or **missing**. Actions are the client actions
(`blastfurnace help` lists them). Features are the names a server lists in
`/.well-known/blastfurnace`.

## How the two map

| Slack | Discord | Blastfurnace |
| --- | --- | --- |
| Workspace | Server (guild) | A server: one Blastfurnace host, many spaces |
| Channel | Text channel | A space (`create_space`); `open` ones can be joined, `closed` and `secret` ones are invite-only |
| Message | Message | A post (`post`): a title and a body. Short messages get a title from their first line |
| Thread | Thread, reply | Comments on the post (`comment`), which can nest (`parent`) |
| — | Category | No folders of spaces yet (missing); the Smelter puts a Discord category in a space's name when two channels share one |
| — | Forum channel | A space whose posts are the topics; public ones are The Forecourt (`forecourt`) |
| DM, group DM | DM, group DM | A `dm` space: `dm {handles}` finds or makes it |

## Messaging

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Direct messages | yes | `create_space kind: dm`; `dm {handles: [ken]}` finds the one you have or makes it |
| Group direct messages | **new** | `dm {handles: [ken, mia]}`: exactly these people; made once, found after |
| Channels | yes | Spaces: `create_space`, `joinable`, `join`, `leave`, `add_member` |
| Threads | yes | Comments on posts, nested (`comment`, `tree`); a comment can become a post of its own (`branch`) |
| Replies (quote reply) | yes | `comment {parent}`; Discord replies import as comments in the same thread |
| Edit and delete | yes | `edit_post`, `edit_comment`, `delete` (erased on every replica) |
| Message edit history | yes | `versions {target}` |
| Reactions | yes | `react` |
| Formatting, code blocks | yes | Markdown; fenced code is searchable on its own (`find kind:code`), and `share` sends lines of a file |
| Mentions of a person | yes | `@handle`; shows in Needs you (`lanes`) and reaches you off the app (the Bellows, Tuyeres) |
| `@here`, `@channel`, `@everyone` | **new** | Mention every member of the space; shows in Needs you as "mentioned @everyone". No one can take those handles |
| User groups (`@design`) | **new** | `usergroup {handle, members}`, `usergroups`, `usergroup_delete`; mentioning `@design` reaches its members in that space. Feature `usergroups` |
| Pins | **new** | `pin {target}`, `pins {space}`: posts and comments, shown to the space. Feature `pins` |
| Saved items, bookmarks | **new** | `save {target, note?}`, `saved`; only you see them. Feature `saved` |
| Scheduled messages | **new** | `schedule {space, title, … | post, body; at | in_minutes}`, `scheduled`, `schedule_cancel`. Your device signs it now; the server sends it then. Feature `scheduled` |
| Reminders | yes | `remind` (at a time, repeating, if no one replies, until resolved, when a build finishes), `nudge` |
| Link previews (unfurls) | **new** | `unfurl {url, space?}`: Open Graph and oEmbed, fetched safely by the server (see SECURITY.md); never in encrypted spaces. Feature `unfurl` |
| File previews | yes | Attachments (`files.attachments`) keep type, size and image dimensions; apps preview them |
| Message forwarding, share message | **new** | `forward {target, space | post, note?}`: quoted, with a `forwarded` card saying who wrote it and where |
| Message links | yes | Every post and comment has an id; `blastfurnace://` links open it (cards.links) |
| Translation | missing | — (the server's AI, `ai_complete`, can be asked; no built-in button) |
| Polls | in progress | Being built with roles and events |
| Custom emoji, stickers | in progress | Being built with roles |
| Slash commands | in progress | Bot apps with their own slash commands are being built |

## Attention and presence

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Unread markers | yes | Unread counts per space (`spaces`), `mark_read`, `mark_unread`, `mark_space_read`, the same on every device (`readstate`) |
| Read receipts (who has seen it) | missing | Your own read state syncs; others' isn't shown. Delivery receipts exist for messaging channels (`delivery_receipts`) |
| Presence | **new** | `presence`: active, away or dnd, from when someone last used the server. Feature `status` |
| Custom status | **new** | `set_status {emoji, text, until | in_minutes}` |
| Do not disturb | **new** | `set_status {dnd_minutes}`: quiet like quiet hours until it ends |
| Notification schedule | yes | Quiet hours and time zone (`bellows_me`, `delivery_prefs`) |
| Keyword notifications | **new** | `set_keywords`, `keywords`: new posts and comments with them show in Needs you. Feature `keywords` |
| Mute a channel | missing | Snooze a thread (`snooze`) and turn a space's Bellows off (`bellows_set level: off`); no per-person mute of a whole space yet |
| Follow a thread | yes | `follow`, the Following lane |
| Notification digest | yes | The Bellows' daily digest, and mail digests (`stakeholder_digest`) |

## Search

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Search | yes | `find` (everything) and `search` (posts), on the device, in any language |
| `from:` | yes | `from:handle` (or `by:`) |
| `in:` | yes | `in:space-id` (or `space:`) |
| `before:`, `after:` | yes | `before:2026-12-01`, `after:2026-11-01` |
| `has:link`, `has:file`, `is:pinned` | missing | Kinds work (`kind:code`, `kind:task`, …); `has:` filters are a follow-up |

## Calls

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Huddles, voice and video channels | in progress | Being built. Meeting notes from other tools come in today (`meetings`) |
| Screen sharing | in progress | With voice |

## Working together

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Shared channels (Slack Connect) | yes | Federation (`federation_invite`): a space shared with another company's Blastfurnace, files and voice rooms included; Weld (`weld_*`): a space shared with another company's Slack |
| Workflows | yes | `workflows`, `workflow_save`, with triggers from forms, the Bellows and schedules; `workflow_simulate` |
| Canvases, docs | yes | The Library (`library_write`), with attachments |
| Lists | yes | `list_create`, `list_item` (table, list or board) |
| Forms | yes | `form_create` (internal or public) |
| Tasks | yes | `task`, `tasks`, goals, Gantt charts |
| Incoming webhooks | yes | Integration tokens (`integration_token_create`), space hooks (`space_hook_create`), forge webhooks |
| Outgoing webhooks, bots | yes | Integrations and agents (`agent_start`, MCP); bot apps with commands are in progress |
| Apps directory | in progress | Being built |

## Communities (Discord)

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Roles and permissions | yes, more in progress | Owner, admin, reviewer, member, guest, agent per space; custom roles are being built |
| AutoMod | in progress | The secret firewall checks every post today; moderation rules are being built |
| Events | in progress | The calendar (`calendar_add`) today; community events are being built |
| Server templates | **new** | `templates`, `create_from_template {template, name}`, `space_template {space}` (topic, kind, pinned posts and lists, no conversation) |
| Community discovery | in progress | Open spaces are listed on the server (`joinable`), servers by name (`find_server`) and in the Hub (`hub_publish`); community spaces and guest links are being built |
| Onboarding, rules screening | partial | The `community` template pins a Rules post; asking people to accept rules before posting is being built with community spaces |
| Forum channels | yes | Spaces of topic posts; public: The Forecourt (`forecourt`), with votes |
| Announcement channels | yes | Announcement posts (`type: announcement`) and space hooks; following another server's channel is federation |

## Data

| Feature | Status | Blastfurnace |
| --- | --- | --- |
| Import from Slack | yes | The Smelter: a workspace export (`smelter_preview`, `smelter_import`) |
| Import from Discord | **new** | The Smelter: DiscordChatExporter's JSON (`source: discord`); see PROTOCOL.md |
| Export your data | partial | Every device keeps a full encrypted replica; the Library and memory can be plain Markdown files; spend and Counter reports export CSV. A one-click export of a space is a follow-up |
| End-to-end encryption | yes | `create_space e2ee: true` (Slack and Discord have none) |
| Accessibility | partial | The apps use the platforms' own controls (VoiceOver, Dynamic Type); the actions are all text, so anything can drive them. No audit yet |

## Follow-ups

In order of everyday use:

1. Mute a space for yourself (and see muted spaces apart), like snoozing a
   thread.
2. `has:link`, `has:file`, `has:reaction`, `is:pinned`, `is:saved` and
   `in:#name` in `find`.
3. Read receipts: who in a direct message has read it.
4. Categories: folders of spaces, in the apps and the Smelter.
5. Export a space (posts, comments, files) as JSON and Markdown.
6. Translate a post with the server's AI, in one action.
7. The Discord data package: your own direct messages (`messages/c*/`).
8. Media from a Discord export as attachments (today they're listed by
   their path in the export; nothing is downloaded).
9. Saved items with a reminder time (today: `save`, then `remind`).
10. Scheduled messages in encrypted spaces (held on the device instead).
