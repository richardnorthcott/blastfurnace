<!-- SPDX-FileCopyrightText: 2026 Enfour, Inc. -->
<!-- SPDX-License-Identifier: CC-BY-4.0 -->

# What Blastfurnace guarantees

Each promise here is one sentence you can check, with the code that keeps it
and the tests that fail if it stops being true. [SECURITY.md](SECURITY.md)
explains how each part works; this page is the list.

`scripts/check.sh` runs `scripts/guarantees-check.py`, which fails when a
test named here doesn't exist or is ignored, when a file named here is
gone, when an id is used twice, or when a promise has neither a test nor a
gap. It can't tell whether a test proves the whole promise: the **Gap**
column says what we know it doesn't.

A test shows that the code does this in the cases it tries. It isn't a
proof, and there has been no outside audit yet.

To add a promise, give it the next number in its group, name its test, and
say what the test leaves out. Keep an id when the words change; don't use
the id of a removed one again.

## Signatures and history

| Id | Promise | Kept by | Tests | Gap |
| --- | --- | --- | --- | --- |
| SIG-1 | An event a server marks as redacted is taken only with a genuine signed delete, and only for the very post or comment that delete names. | [apply.rs](../crates/blastfurnace-engine/src/apply.rs) | [`forged_redacted_entries_are_refused`](../crates/blastfurnace-engine/src/tests.rs) | |
| SIG-2 | An id already used in one space can't be used again in another to change or erase what it names. | [apply.rs](../crates/blastfurnace-engine/src/apply.rs) | [`an_id_from_another_space_cannot_be_used_again`](../crates/blastfurnace-engine/src/security_tests.rs), [`a_delete_erases_only_in_its_own_space`](../crates/blastfurnace-engine/src/security_tests.rs) | |
| SIG-3 | A proof package is checked without the server that made it, and a changed event in it is found. | [anchor.rs](../crates/blastfurnace-proto/src/anchor.rs) | [`a_thread_is_exported_and_checked_without_its_server`](../crates/blastfurnace-client/src/tests_bfproof.rs), [`a_bfproof_is_checked_without_its_server`](../crates/blastfurnace-proto/src/anchor.rs) | |
| SIG-4 | A request between servers that was changed, readdressed, sent as another server or is out of date is refused. | [httpsig.rs](../crates/blastfurnace-proto/src/httpsig.rs) | [`refuses_tampering_and_old_signatures`](../crates/blastfurnace-proto/src/httpsig.rs) | |

## Devices and signing in

| Id | Promise | Kept by | Tests | Gap |
| --- | --- | --- | --- | --- |
| DEV-1 | Only a device you already trust, or your recovery code, approves a new one in your device log; a password alone doesn't. | [devicelog.rs](../crates/blastfurnace-proto/src/devicelog.rs), [devicetrust.rs](../crates/blastfurnace-client/src/devicetrust.rs) | [`a_log_grows_only_by_trusted_keys`](../crates/blastfurnace-proto/src/devicelog.rs), [`device_logs_approve_only_what_a_trusted_device_signed`](../crates/blastfurnace-client/src/tests_devicelog.rs) | With no trusted device and no code left, the log can be started again after a wait, and others see that your keys changed. |
| DEV-2 | When a server swaps the key of a device being paired, the two numbers differ and the new device takes no session. | [pairing.rs](../crates/blastfurnace-proto/src/pairing.rs) | [`a_meddling_server_is_seen`](../crates/blastfurnace-client/src/tests_onboarding.rs) | When you type the code instead of scanning it, you have to compare the numbers. |
| DEV-3 | Holding someone's mailbox isn't enough to sign in as them. | [lib.rs](../crates/blastfurnace-server/src/lib.rs) | [`a_ticket_is_not_a_password`](../crates/blastfurnace-client/src/tests_onboarding.rs) | |
| DEV-4 | Every kind of session ends when idle and at its longest life. | [sessions.rs](../crates/blastfurnace-server/src/sessions.rs) | [`each_kind_ends_when_idle_and_at_its_absolute_limit`](../crates/blastfurnace-server/src/sessions.rs) | |

## Who may do what

| Id | Promise | Kept by | Tests | Gap |
| --- | --- | --- | --- | --- |
| ACL-1 | Nobody removes, times out or changes someone at or above their own role, and every replica refuses it even if the server let it through. The one exception is the server's own account, which takes out someone a server admin limited to areas (ACL-12). | [apply.rs](../crates/blastfurnace-engine/src/apply.rs) | [`hierarchy_limits_who_manages_whom`](../crates/blastfurnace-engine/src/roles_tests.rs) | |
| ACL-2 | An agent never reviews work, even if the server lets it. | [apply.rs](../crates/blastfurnace-engine/src/apply.rs) | [`an_agent_never_reviews_even_if_the_host_says_so`](../crates/blastfurnace-engine/src/commissions_tests.rs) | |
| ACL-3 | An admin key reaches the admin routes only, can't lengthen its own life, and changes neither isolation nor sandbox providers. | [admin.rs](../crates/blastfurnace-server/src/admin.rs) | [`admin_keys_stay_fenced_whatever_the_spacing`](../crates/blastfurnace-client/src/tests_security.rs), [`an_admin_key_changes_neither_isolation_nor_providers`](../crates/blastfurnace-client/src/tests_sandboxes.rs) | |
| ACL-4 | An integration token writes only in its spaces and scopes, and reaches only the routes made for it. | [integrations.rs](../crates/blastfurnace-server/src/integrations.rs) | [`token_paths`](../crates/blastfurnace-server/src/integrations.rs), [`a_subscribed_address_hears_signed_events_of_its_spaces_only`](../crates/blastfurnace-client/src/tests_integration_events.rs), [`a_token_that_asks_hears_each_event_once_and_only_while_a_member`](../crates/blastfurnace-client/src/tests_integration_events.rs), [`reference_server_passes_the_suite`](../crates/blastfurnace-conformance/tests/conformance.rs) | |
| ACL-5 | An assistant connected over MCP does what its person granted and no more, and some actions can't be granted. | [capability.rs](../crates/blastfurnace-client/src/capability.rs) | [`a_connector_does_more_only_while_its_grant_lasts`](../crates/blastfurnace-client/src/tests_connectors.rs), [`never_actions_stay_out_of_every_connection`](../crates/blastfurnace-client/src/tests_connectors.rs) | |
| ACL-6 | A workflow acts only while its owner still runs the space. | [workflow.rs](../crates/blastfurnace-server/src/workflow.rs) | [`workflows_act_only_for_an_owner_who_still_runs_the_space`](../crates/blastfurnace-client/src/tests.rs) | |
| ACL-7 | Search finds the words in a file only for members of its space. | [query.rs](../crates/blastfurnace-engine/src/query.rs) | [`text_in_files_is_found_only_by_the_spaces_members`](../crates/blastfurnace-client/src/tests_sharepoint.rs) | |
| ACL-8 | A sign-off counts only the people it asked, each for the exact words and files they signed; an edit asks them all again, and no agent or server can approve for them. | [signoffs.rs](../crates/blastfurnace-engine/src/signoffs.rs) | [`an_edit_starts_a_new_round_even_after_approval`](../crates/blastfurnace-engine/src/signoffs_tests.rs), [`any_one_artisan_or_master_smith_is_enough`](../crates/blastfurnace-engine/src/signoffs_tests.rs), [`signoffs_end_to_end`](../crates/blastfurnace-client/src/tests_signoffs.rs) | That a role or group was asked in full is checked by the host alone. What a post links to, such as a pull request's commits, isn't covered. |
| ACL-9 | A workflow merges a pull request, and standing work reaches outside its space, only after a person who runs the space says yes, once, to what was shown; a merge is for the commit they saw. | [standing.rs](../crates/blastfurnace-server/src/standing.rs) | [`a_step_waits_for_a_persons_yes_once`](../crates/blastfurnace-client/src/tests_standing.rs), [`the_pull_request_track_fixes_twice_and_asks_before_merging`](../crates/blastfurnace-client/src/forge_flow_tests.rs) | What an agent does on its own machine with its own access to a repository isn't covered; the repository's branch rules are. Workflows not marked as standing call web addresses without asking. |
| ACL-10 | Once a space admin stops a space's workflows, none starts or does another step, and the runs they asked for are stopped, also those under way. | [standing.rs](../crates/blastfurnace-server/src/standing.rs) | [`stopping_a_space_stops_every_workflow`](../crates/blastfurnace-client/src/tests_standing.rs) | An agent's machine hears of the stop on its next check; what it did before that stays done. A run that follows a T3 Code thread is stopped there. |
| ACL-11 | While tools are down, no agent writes, no run starts, goes on or ends, and no workflow acts, also after a restart; only a person who is a server admin lifts it. | [tools_down.rs](../crates/blastfurnace-engine/src/tools_down.rs), [tools_down.rs](../crates/blastfurnace-server/src/tools_down.rs) | [`tools_down_stops_all_automated_work_and_people_go_on`](../crates/blastfurnace-client/src/tests_tools_down.rs), [`tools_stay_down_after_a_restart_until_a_person_lifts_them`](../crates/blastfurnace-client/src/tests_tools_down.rs) | An agent's machine hears of the order on its next check; what it did before that, and what it can do elsewhere with its own access, isn't covered. A T3 Code turn is asked to stop there. |
| ACL-12 | An account limited to areas reaches nothing else on the server: requests and events nobody has opened for its areas are refused, no code path can add it to another space, and tokens that act for it stop. | [areas.rs](../crates/blastfurnace-server/src/areas.rs) | [`every_other_request_is_refused`](../crates/blastfurnace-client/src/tests_access.rs), [`support_staff_keep_their_areas_and_lose_the_rest`](../crates/blastfurnace-client/src/tests_access.rs), [`a_limit_ends_open_streams`](../crates/blastfurnace-client/src/tests_access.rs), [`every_request_names_its_area`](../crates/blastfurnace-server/src/areas.rs) | The names of the server's people stay visible to it, and an agent in one of its spaces answers with what the agent may read. A device that stays offline keeps what it had. |
| ACL-13 | A daily report goes out without its person only if they chose that themselves and the space allows it, and says so; their draft and the record behind it are shown to nobody else, and draw on no other space of theirs unless they add it. | [daily_reports](../crates/blastfurnace-server/src/daily_reports/mod.rs) | [`one_goes_out_by_itself_only_when_its_person_chose_that`](../crates/blastfurnace-server/src/daily_reports/tests.rs), [`an_admin_can_forbid_it_and_an_empty_day_isnt_sent`](../crates/blastfurnace-server/src/daily_reports/tests.rs), [`other_spaces_go_in_only_when_their_person_adds_them`](../crates/blastfurnace-server/src/daily_reports/tests.rs) | Whoever runs the server can read its database, and its AI log holds what the AI was sent. |
| ACL-14 | An answer goes to Basecamp only with its person's own sign-in there, and an answer there counts as someone's report only by that sign-in, never by a name. | [basecamp.rs](../crates/blastfurnace-server/src/daily_reports/basecamp.rs) | [`a_report_is_its_persons_own_answer_in_basecamp`](../crates/blastfurnace-server/src/daily_reports/tests.rs), [`an_answer_in_basecamp_is_the_report_of_who_signed_in`](../crates/blastfurnace-server/src/daily_reports/tests.rs) | Tested against a stand-in, not Basecamp itself. |
| ACL-15 | An account limited to areas is asked for a daily report, and drafts or reads one, only in a space its areas open; what a draft held from other spaces goes, and nothing of it is worded by the server's AI or written to Basecamp. | [daily_reports](../crates/blastfurnace-server/src/daily_reports/mod.rs), [areas.rs](../crates/blastfurnace-server/src/areas.rs) | [`a_limited_account_is_asked_nothing_outside_its_areas`](../crates/blastfurnace-server/src/daily_reports/tests.rs), [`a_limited_accounts_report_forgets_what_it_no_longer_reaches`](../crates/blastfurnace-server/src/daily_reports/tests.rs), [`a_limited_accounts_reports_stay_out_of_basecamp`](../crates/blastfurnace-server/src/daily_reports/tests.rs), [`support_staff_have_reports_only_in_their_own_desks`](../crates/blastfurnace-client/src/tests_daily_reports.rs) | What others in such a space write in their own reports is shown to everyone in it, also what they chose to add from elsewhere. |
| ACL-16 | While a server admin hides their account, the server gives the rest of the team neither its handle nor its name, and tells them that an admin isn't listed. | [hidden.rs](../crates/blastfurnace-server/src/hidden.rs) | [`the_team_no_longer_sees_a_hidden_admin`](../crates/blastfurnace-client/src/tests_hidden.rs), [`a_hidden_admin_can_be_reached_and_keeps_working`](../crates/blastfurnace-client/src/tests_hidden.rs), [`a_hidden_admin_stays_hidden_with_several_teams`](../crates/blastfurnace-server/tests/hosting.rs) | The account's id stays in the signed log. Names written, exported, mailed or notified before stay where they are, and the tests read the main routes, not every one. |

## Encryption

| Id | Promise | Kept by | Tests | Gap |
| --- | --- | --- | --- | --- |
| ENC-1 | The server can't read what is written in an end-to-end encrypted space. | [e2ee.rs](../crates/blastfurnace-client/src/e2ee.rs) | [`encrypted_space_end_to_end`](../crates/blastfurnace-client/src/tests_e2ee.rs) | It sees who writes, when and how much. A preview until its library is final. |
| ENC-2 | A device its owner's log doesn't approve gets no key to an encrypted space. | [e2ee.rs](../crates/blastfurnace-client/src/e2ee.rs) | [`only_devices_their_owners_approved_read_encrypted_spaces`](../crates/blastfurnace-client/src/tests_e2ee.rs) | |
| ENC-3 | In a high-security space, a device also needs an admin who verified its owner. | [e2ee.rs](../crates/blastfurnace-client/src/e2ee.rs) | [`high_security_spaces_admit_only_vouched_members`](../crates/blastfurnace-client/src/tests_e2ee.rs) | |
| ENC-4 | A hub that relays between servers can neither read nor readdress a message. | [hub.rs](../crates/blastfurnace-proto/src/hub.rs) | [`relay_messages_open_only_for_their_receiver`](../crates/blastfurnace-proto/src/hub.rs) | |
| ENC-5 | A changed or cut log file is shown as damaged or open, never as whole. | [seclog.rs](../crates/blastfurnace-proto/src/seclog.rs) | [`tampering_and_truncation_are_detected`](../crates/blastfurnace-proto/src/seclog.rs) | |
| ENC-6 | A backup needs a key that is neither the server's own nor kept beside it, and one that was changed isn't restored. | [backup.rs](../crates/blastfurnace-server/src/backup.rs) | [`the_backup_key_stays_apart`](../crates/blastfurnace-server/src/backup_tests.rs), [`a_backup_that_was_touched_is_refused`](../crates/blastfurnace-server/src/backup_tests.rs) | |

## Agents and the machines they run on

| Id | Promise | Kept by | Tests | Gap |
| --- | --- | --- | --- | --- |
| AGT-1 | A space can tighten the server's limits on an agent, never loosen them, and an agent never sets its own. | [policy.rs](../crates/blastfurnace-proto/src/policy.rs), [isolation.rs](../crates/blastfurnace-server/src/isolation.rs) | [`a_space_tightens_a_floor_but_never_loosens_it`](../crates/blastfurnace-proto/src/policy.rs), [`isolation_floors_policies_and_refusals`](../crates/blastfurnace-client/src/tests_sandboxes.rs) | |
| AGT-2 | A machine that can't read a run's limits, or can't keep them, refuses the run. | [isolation](../crates/blastfurnace-client/src/isolation/mod.rs) | [`a_policy_that_cant_be_read_refuses_the_run`](../crates/blastfurnace-client/src/tests_sandboxes.rs), [`isolation_floors_policies_and_refusals`](../crates/blastfurnace-client/src/tests_sandboxes.rs) | What a machine's sandbox can't limit is listed on each run, and nobody else checks what the machine says. |
| AGT-3 | An agent that must ask before a tool runs waits for a person who may allow it. | [run.rs](../crates/blastfurnace-client/src/acp/run.rs) | [`acp_runs_plan_tools_permissions_and_stop`](../crates/blastfurnace-client/src/tests_acp.rs) | Holds for agents that ask over ACP. A shell command an agent runs without asking is held only by its isolation. |
| AGT-4 | A terminal opens only on your own machine, for a device you allowed at that machine. | [terminal.rs](../crates/blastfurnace-client/src/terminal.rs) | [`terminals_open_on_your_own_machine_after_it_allows_you`](../crates/blastfurnace-client/src/tests_terminals.rs) | |
| AGT-5 | Your machines answer searches only from the folders you share, to devices you allowed there. | [machines.rs](../crates/blastfurnace-client/src/machines.rs) | [`your_machines_answer_what_they_share_and_nothing_else`](../crates/blastfurnace-client/src/tests_machines.rs), [`a_machine_the_device_log_doesnt_approve_isnt_asked`](../crates/blastfurnace-client/src/tests_machines.rs) | |
| AGT-6 | A machine starts a job you wrote to yourself only if a device of yours that your device log approves signed exactly that job for that machine, and starts it once. | [jobs.rs](../crates/blastfurnace-proto/src/jobs.rs), [jobs.rs](../crates/blastfurnace-client/src/jobs.rs) | [`a_job_starts_only_as_it_was_signed`](../crates/blastfurnace-proto/src/jobs.rs), [`a_machine_starts_only_what_its_owner_signed_for_it`](../crates/blastfurnace-client/src/tests_jobs.rs), [`a_job_waits_for_its_machine_and_starts_once`](../crates/blastfurnace-client/src/tests_jobs.rs) | A server can hold a job back, or still hand out one you deleted before it started. Without a device log, any signed-in device of yours counts. |

## Secrets agents ask for

| Id | Promise | Kept by | Tests | Gap |
| --- | --- | --- | --- | --- |
| SEC-1 | Only the person a run works for sees its request for a secret or answers it: no other member, space admin, agent, admin key, integration token or assistant. | [secrets.rs](../crates/blastfurnace-server/src/secrets.rs) | [`another_run_node_or_person_gets_nothing`](../crates/blastfurnace-client/src/tests_secrets.rs), [`a_run_works_for_the_person_whose_message_it_answers`](../crates/blastfurnace-engine/src/security_tests.rs), [`token_paths`](../crates/blastfurnace-server/src/integrations.rs) | |
| SEC-2 | A value opens only on the device that asked, for the name, run and time the person saw. | [secrets.rs](../crates/blastfurnace-proto/src/secrets.rs) | [`a_value_opens_only_for_the_request_it_answers`](../crates/blastfurnace-proto/src/secrets.rs) | |
| SEC-6 | A value with line breaks arrives byte for byte, as a file and as a variable. | [desk.rs](../crates/blastfurnace-client/src/secrets/desk.rs) | [`line_breaks_are_kept_exactly`](../crates/blastfurnace-client/src/tests_secrets.rs) | |
| SEC-3 | The value is in no post, step, patch, log, audit entry, search result, export or table of the server in readable form. | [scrub.rs](../crates/blastfurnace-client/src/secrets/scrub.rs) | [`a_secret_reaches_the_agent_and_nowhere_else`](../crates/blastfurnace-client/src/tests_secrets.rs), [`an_agent_with_no_worker_asks_from_its_own_device`](../crates/blastfurnace-client/src/tests_secrets.rs) | The agent can read the value. One that rewrites it (in reverse, a letter at a time) or sends it over the network itself gets it out. |
| SEC-4 | The value's file is gone when the run ends or is stopped, and when a worker that was killed starts again. | [desk.rs](../crates/blastfurnace-client/src/secrets/desk.rs) | [`the_file_goes_when_the_run_is_stopped_or_the_worker_was_killed`](../crates/blastfurnace-client/src/tests_secrets.rs) | After a crash it stays until the worker's next start. It is removed, not overwritten. Copies the agent made in its working folder stay there. |
| SEC-5 | A device added with only a password, to your account or to the agent's, can't get a secret from you. | [secrets](../crates/blastfurnace-client/src/secrets/mod.rs), [keys.rs](../crates/blastfurnace-client/src/keys.rs) | [`a_device_of_yours_that_you_havent_approved_gets_nothing`](../crates/blastfurnace-client/src/tests_secrets.rs), [`a_machine_its_owner_hasnt_approved_gets_nothing`](../crates/blastfurnace-client/src/tests_secrets.rs) | Needs a device log, which accounts made before it have to start. The first log your device sees of someone is taken as it is, so a server that was dishonest from the start isn't caught unless you compare fingerprints. |

## The network and files

| Id | Promise | Kept by | Tests | Gap |
| --- | --- | --- | --- | --- |
| NET-1 | A webhook goes to a private address only when the server's admin listed it. | [outbound.rs](../crates/blastfurnace-server/src/outbound.rs) | [`refuses_private_addresses_in_release`](../crates/blastfurnace-server/src/outbound.rs), [`lan_webhooks_go_only_where_the_admin_lists`](../crates/blastfurnace-server/src/outbound.rs) | |
| NET-2 | A delivery to a space hook counts once, however its signature is written. | [integrations.rs](../crates/blastfurnace-server/src/integrations.rs) | [`space_hook_replays_are_caught_in_any_spelling`](../crates/blastfurnace-client/src/tests_security.rs) | |
| NET-3 | A file that would run code when opened is saved only when asked for, and never as a program. | [attach.rs](../crates/blastfurnace-client/src/attach.rs) | [`a_post_can_be_a_file_and_scripts_dont_run`](../crates/blastfurnace-client/src/tests_security.rs) | |
| NET-4 | The dashboard shows no secret, address or message text. | [dashboard.rs](../crates/blastfurnace-server/src/dashboard.rs) | [`the_dashboard_has_no_secrets_or_content`](../crates/blastfurnace-client/src/tests_dashboard.rs) | |

## Not guaranteed

What you might expect and don't get, or not yet.

| Id | You might expect | Kept by | Tests | What is true |
| --- | --- | --- | --- | --- |
| NOT-1 | The server can't read ordinary spaces. | | | It can, to check rules and search. Use an end-to-end encrypted space when it mustn't. |
| NOT-2 | You find out when a server withholds an event. | | | A server can hold events back or delay them. Proof packages show what was there, not what was left out. |
| NOT-3 | The web client is safe from a server that was taken over. | | | It isn't: the page comes from the server. The apps don't have this exposure. |
| NOT-4 | A captured delivery of project mail can't be sent again. | | | It can: that webhook's signature has no time in it. Mail is matched by its Message-ID, so the same mail isn't posted twice. |
| NOT-5 | An agent can't misuse a secret you give it. | | | It can read it, and so can whoever runs that machine. Give a secret only to an agent and a machine you would trust with it, and one you can replace. |
| NOT-6 | Someone outside has checked all this. | | | There has been no outside audit yet. |
