# Protocol (draft, v1)

The protocol is open: anyone may write a server or client for it. The
reference types are in `crates/blastfurnace-proto`.

This is the friendly reference. The normative specification, with exact
encodings, the rules every replica applies, and test vectors, is
[Blastfurnace Protocol 1.0 (draft)](../spec/blastfurnace-protocol-1.0.md);
`blastfurnace-conformance --server <url>` checks a server against it.

Each file below covers one area and keeps the headings (and anchors) it
had when this reference was one file, `docs/PROTOCOL.md`. Features the
spec doesn't specify yet are described here; the spec's §7.4 lists them.

<!-- generated:protocol-index begin -->
- [Running the server from an app](admin.md)
  - [Running the server from an app (`admin.*`)](admin.md#running-the-server-from-an-app-admin)
- [Agents, Forge Floor and ACP](agents.md)
  - [Forge Floor (`floor`)](agents.md#forge-floor-floor)
  - [Lending AI (`ai.lend`)](agents.md#lending-ai-ailend)
  - [ACP Apprentices (`acp`)](agents.md#acp-apprentices-acp)
  - [Works with T3 Code (`t3code`)](agents.md#works-with-t3-code-t3code)
  - [Team skills (`skills`)](agents.md#team-skills-skills)
- [The server's AI and MCP](ai-mcp.md)
  - [The server's AI (`ai.providers`, `ai.complete`)](ai-mcp.md#the-servers-ai-aiproviders-aicomplete)
  - [Connectors: the server as an MCP server (`mcp.remote`)](ai-mcp.md#connectors-the-server-as-an-mcp-server-mcpremote)
  - [Remote MCP servers (`mcp`)](ai-mcp.md#remote-mcp-servers-mcp)
- [Basics: events, operations, versions, HTTP and discovery](basics.md)
  - [Events](basics.md#events)
  - [Operations (`op.kind`)](basics.md#operations-opkind)
  - [Versions and capabilities](basics.md#versions-and-capabilities)
  - [HTTP API](basics.md#http-api)
  - [Profile pictures (`avatars`)](basics.md#profile-pictures-avatars)
  - [Discovery](basics.md#discovery)
  - [Anchoring](basics.md#anchoring)
- [Chat and posts](chat.md)
  - [Meeting notes (`meetings`)](chat.md#meeting-notes-meetings)
  - [File attachments (`files.attachments`)](chat.md#file-attachments-filesattachments)
  - [Everyday chat (`pins`, `saved`, `status`, `usergroups`, `keywords`, `scheduled`, `unfurl`)](chat.md#everyday-chat-pins-saved-status-usergroups-keywords-scheduled-unfurl)
  - [More everyday chat (`mute`, `folders`, `categories`, `receipts`, `translate`, `space_export`, `saved` 2, `scheduled` 2, `search` 2)](chat.md#more-everyday-chat-mute-folders-categories-receipts-translate-space_export-saved-2-scheduled-2-search-2)
- [Communities and bot apps](communities.md)
  - [Communities and bot apps (`community`, `community.directory`, `community.templates`, `apps`, `apps.commands`, `apps.queue`)](communities.md#communities-and-bot-apps-community-communitydirectory-communitytemplates-apps-appscommands-appsqueue)
- [The Counter and The Forecourt](counter.md)
  - [The Counter and The Forecourt (`counter`, `forecourt`, `counter.mail`, `counter.reports`, `counter.sdk`, `counter.sla`, `counter.widget`)](counter.md#the-counter-and-the-forecourt-counter-forecourt-countermail-counterreports-countersdk-countersla-counterwidget)
- [Encrypted spaces](e2ee.md)
  - [End-to-end encrypted spaces (`e2ee`)](e2ee.md#end-to-end-encrypted-spaces-e2ee)
- [Federation, Weld and the hub](federation.md)
  - [Federation (`federation`)](federation.md#federation-federation)
  - [Weld (`weld`)](federation.md#weld-weld)
  - [Hub (`hub`)](federation.md#hub-hub)
- [Flux: Buzz and Nostr](flux.md)
  - [Flux: Buzz and Nostr (`flux`)](flux.md#flux-buzz-and-nostr-flux)
- [Forge and pull requests](forge.md)
  - [Settling pull requests (`forge.merge`, `forge.review`)](forge.md#settling-pull-requests-forgemerge-forgereview)
  - [Stacks, the merge queue, swarms and releases (`forge.stacks`, `forge.queue`, `forge.swarms`, `forge.releases`)](forge.md#stacks-the-merge-queue-swarms-and-releases-forgestacks-forgequeue-forgeswarms-forgereleases)
  - [Radicle (`forge.radicle`)](forge.md#radicle-forgeradicle)
  - [Jujutsu changes (`changes`)](forge.md#jujutsu-changes-changes)
- [Integrations](integrations.md)
  - [Project tools (`tongs`)](integrations.md#project-tools-tongs)
  - [Slack (`slack`)](integrations.md#slack-slack)
  - [Messaging channels (`channels`, `channels.inbound`)](integrations.md#messaging-channels-channels-channelsinbound)
  - [Integrations (`integrations`, `rest.writes`, `space_hooks`)](integrations.md#integrations-integrations-restwrites-space_hooks)
- [Local tooling](local-tools.md)
  - [Opening Blastfurnace from another app (a client convention)](local-tools.md#opening-blastfurnace-from-another-app-a-client-convention)
  - [Local tooling: a Mac app's UI map (`uimap/1`, a client convention)](local-tools.md#local-tooling-a-mac-apps-ui-map-uimap1-a-client-convention)
  - [Coding-agent conversations and workspaces (`agent_transcripts`, `code_workspace`)](local-tools.md#coding-agent-conversations-and-workspaces-agent_transcripts-code_workspace)
- [Project mail](mail.md)
  - [Project mail (`mail`)](mail.md#project-mail-mail)
- [Roles and moderation](roles.md)
  - [Roles, moderation, auto-mod, emoji, polls and events (`roles`, `moderation`, `automod`, `emoji`, `polls`, `events.rsvp`)](roles.md#roles-moderation-auto-mod-emoji-polls-and-events-roles-moderation-automod-emoji-polls-eventsrsvp)
- [Importing history: the Smelter](smelter.md)
  - [Importing history: the Smelter (`smelter`)](smelter.md#importing-history-the-smelter-smelter)
- [Voice, video and stages](voice.md)
  - [Voice, video and stages (`voice`, `voice.sfu`, `voice.stage`)](voice.md#voice-video-and-stages-voice-voicesfu-voicestage)
- [Intake forms and workflows](workflows.md)
  - [Intake forms (`forms`)](workflows.md#intake-forms-forms)
  - [Workflow triggers and simulating (`workflows.bellows`, `workflows.forms`, `workflows.simulate`)](workflows.md#workflow-triggers-and-simulating-workflowsbellows-workflowsforms-workflowssimulate)
<!-- generated:protocol-index end -->
