# The Bellows, reminders and the team calendar

Server-side features that keep work moving: the Bellows' levels, nudges
and digest, reminders, the Slag list, daily reports, and the team calendar. None of them
changes the event format: their state is the server's, not signed team
data, and the server acts on them as @furnace (posts, comments,
@mentions and direct messages it signs like any bot). Times are
milliseconds since 1970 unless a field says otherwise. The client actions
named here are in `ACTIONS`; [docs/FEATURES.md](../FEATURES.md#the-bellows)
says what people see.

## The Bellows (`bellows`, `bellows.digest`, `bellows.when_build`, `reminders`)

Each space (project) and each **charge** (a post being driven) has a
level: `off`, `gentle`, `steady` or `full` (also `full blast`). Each
person has their own level, which caps how hard they are nudged, quiet
hours and a digest hour. Every 5 minutes the server looks for work going
cold (overdue tasks, tasks nobody has touched, charges with no tasks)
and nudges whoever can move it; every nudge has a `why`. Gentle nudges,
and anything in the person's quiet hours, go to the daily digest
(`bellows.digest`: one direct message from @furnace at the digest hour,
at most once a day, only when something is waiting); Steady and Full
blast ones are @mentions in the thread (`delivered: thread|digest`).
Heat is `hot` (activity in the last day), `warm` (3 days), `cooling`
(7 days) or `cold`.

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/bellows?space=` | | `{me, spaces: [{space, name, project, level, heat, last_activity, open_tasks}], charges: [{post, space, level, title, heat}], nudges: [{id, space, post, task, why, level, delivered, at, snoozed_until, not_me, done, reminder}], reminders: [{id, post, kind, at, every_minutes, text, for}]}` (`bellows`) |
| `PUT /v1/bellows/level` | `{space or post, level}` | `{target, level}`. A space's level: Artisans and space admins; a post's: also its author (`bellows_set`). Wakes `bellows_level` workflow triggers |
| `PUT /v1/bellows/me` | `{level?, quiet_start?: "HH:MM", quiet_end?, tz_offset?: minutes, digest_hour?: 0-23}` | `me`: `{level, quiet_start, quiet_end, tz_offset, digest_hour}` (`bellows_me`) |
| `POST /v1/bellows/nudges/{id}` | `{snooze_hours?, not_me?, done?}` | `{id}`; answers one of the caller's own nudges (anyone else's is `not found`) (`nudge`) |
| `POST /v1/bellows/reminders` | `{text, at?, kind?, post?, comment?, for?: handle, every_minutes?, ref?, repeat?}` | `{id}` (ids `rm_…`; `remind`, feature `reminders`; `repeat` from version 2) |
| `PUT /v1/bellows/reminders/{id}` | `{text?, at?, repeat?}` | `{ok: true}`: changes one you set (`remind_change`, `reminders` 2) |
| `DELETE /v1/bellows/reminders/{id}` | | `{ok: true}` (`remind_cancel`) |
| `POST /v1/bellows/tick` | | Runs a pass now and answers what it did; server admins only, for trying the Bellows out (`bellows_tick`) |

**Reminders.** `kind` is `at` (the default: once, at `at`), `repeat`
(every `every_minutes`, at least 15), `no_reply` (at `at`, only if
nobody else has replied on the post by then), `until_resolved` (every
`every_minutes` until the post is resolved) or `when_build`
(`bellows.when_build`: when the CI of a pull request's post turns green
or red; `ref` is the pull request, `owner/repo#12`, a branch or a commit,
at most 200 characters). Every kind but `at` and `repeat` needs `post`.
The text is under 500 characters; `at` may not be in the past. A
reminder `for` someone else goes on a post in a space they are in. A
reminder fires as an @mention in its thread (or a direct message from
@furnace without a post); a failing check fires `when_build` at once,
green waits for the whole check suite (GitHub), a passing status (Gitea)
or a finished pipeline (GitLab). With Tuyeres set up
([integrations.md](integrations.md#messaging-channels-channels-channelsinbound))
nudges, reminders and the digest also reach the person's messaging apps.

From `reminders` 2, `repeat` (with `kind: repeat`) is a calendar rule, the
same as for [repeating messages](chat.md#everyday-chat-pins-saved-status-usergroups-keywords-scheduled-unfurl):
"every weekday at 9:00 in Tokyo". A reminder comes at its minute, not at the
Bellows' next round. One with no post to go on is a direct message from
@furnace at that time, and one you set for yourself comes in your quiet
hours too, since you chose the time.

## The Slag list

What was cut from a project, and why: part of the Bellows, so it has no
feature of its own.

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/slag?space=` | | `[{id, space, space_name, post, title, reason, by, at}]` from the caller's spaces (`slag`) |
| `POST /v1/slag` | `{space, post?, title, reason}` | `{id}` (ids `sl_…`); members of the space; `title` and `reason` are required, and `post` must be in `space` (`slag_add`) |
| `DELETE /v1/slag/{id}` | | `{ok: true}` (`slag_remove`) |

## Daily reports (`daily_reports`)

A space asks its people on chosen days what they did, and drafts each
answer from what was recorded. At `ask_at`, in the space's time zone,
@furnace opens one post. A person's **report** is their own top-level
comment on it, or any comment of theirs there with a card of the kind
`daily_report`; it is signed by their device like any other. The space
needs @furnace in it and can't be an encrypted one, a direct message or
one another server hosts.

**The record.** A draft covers the time since the person's last report, at
most five days: tasks they finished or changed, runs agents did for them,
merges, sign-offs, what they posted, logged time, their open and stuck
tasks. It comes from this space, and from others of theirs only when they
add them (`include`). Encrypted spaces and direct messages are never read.
It holds no first or last time of day and no presence. The server's AI
words it when one is set and every space read allows it (its AI label);
otherwise, or when the AI fails (`problem`), the draft is a list.

**Who sees what.** The draft and its record (`facts`) are the person's
alone; no admin route gives them. Space admins see who has sent, who has
none and who is still to come; members see who has sent.

**Sent by itself.** Only for a person who chose it (`automatic`, off by
default), in a space whose admins allow it (`settings.automatic`, on by
default), and only when something was recorded. At `due_at` @furnace posts
it, mentioning the person, with a `daily_report` card that says how it was
made and that they may not have read it. The person can take it back, after
which that day's isn't sent again, or send their own, which replaces it.
Anyone else with a report still open at `due_at` gets one direct message.
While tools are down nothing is asked, drafted or sent.

**Accounts limited to areas** (`access.areas`, [admin.md](admin.md#accounts-limited-to-areas-accessareas)).
With `support` or `community` these requests work in the support desks and
communities the person is in, and nowhere else; with `calendar` alone they
are refused. Limiting someone ends what was open elsewhere: nothing more is
asked, reminded or sent there, and a draft that drew on a space they lost
is made again without it. Their drafts are lists, since the server's AI is
in no area (`ai.set` is false; `own_ai` may still be there), and Basecamp is
closed to them (`basecamp` is null, their sign-in rests).

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/daily-reports?space=` | | `{space, settings, ever_set, can_edit, ai: {set, allowed}, me: {asked, automatic, include, away_until}, today?: {day, post, asked_at, due_at, mine, people: [{person, state: waiting\|sent\|none, how?: person\|automatic\|basecamp, comment?}]}, basecamp: {connections, question?: {connection, id, title, project, url, error?}, me: {connected, name?, error?}}}` (`daily_reports`). Without `space`: the caller's own open ones, `[{space, space_name, day, post, due_at, ready, automatic}]` |
| `PUT /v1/daily-reports` | `{space, on?, days?: [mon…sun], ask_at?, due_at?: "HH:MM", time_zone?, who?: [handle], questions?, automatic?, language?}` | The same; space admins. What is left out keeps. Empty `who`: every person but guests; empty `questions`: the standard three; at most five (`daily_reports_set`) |
| `PUT /v1/daily-reports/me` | `{space, automatic?, include?: [space], away_until?: "YYYY-MM-DD" or ""}` | The same; the caller's own choices. `automatic: true` is refused from an admin key and from an integration (`daily_reports_me`) |
| `POST /v1/daily-reports/ask` | `{space}` | The same; space admins ask now, once a day (`daily_reports_ask`) |
| `GET /v1/daily-reports/draft?space=` | | The caller's own for the latest day: `{day, post, due_at, state, how, comment, questions, ready, draft, by_ai, model, problem, from, to, facts: [{id, kind: done\|agent\|talked\|time\|next\|stuck, what, title, post, space, said?, agent?}], left_out, card, own_ai?: {system, prompt}}` (`daily_report_draft`) |
| `POST /v1/daily-reports/draft` | `{space, leave_out?: [fact id]}` | The same, made again from the record as it is now, without the facts left out |
| `POST /v1/daily-reports/none` | `{space, none?}` | The same; none that day, or (`none: false`) one after all (`daily_report_none`) |
| `POST /v1/daily-reports/withdraw` | `{space, comment?}` | `{space, day, withdrawn}`; takes back one that went out by itself (`daily_report_withdraw`) |

An app sends a report as an ordinary comment (`daily_report_send`) with
`card`, keeping the card's field when AI wrote what is sent, and leaving
`fields` empty when the person wrote it. `own_ai` is there while no AI has
worded the draft and every space in it allows any AI: an app may put it to
the person's own AI, when they ask for that.

### Daily reports and Basecamp (`daily_reports.basecamp`)

A space connected to Basecamp ([integrations.md](integrations.md#basecamp-basecamp))
can tie its daily reports to one question of Basecamp's Automatic Check-ins,
so one answer serves both. Every five minutes while a day is open, and once
more when it is due, the server reads that day's answers.

- **From Basecamp.** Each answer is a comment by @furnace on the day's post,
  with a `basecamp_answer` card and its writer's name in the text; it follows
  changes and deletions there. When its writer is known, it is their report
  (`how: basecamp`).
- **To Basecamp.** A report of someone who signed in there is also their
  answer to the question for that day, within a minute, and is changed or put
  in the trash when the report is. An AI's part is said in the answer as it is
  on the card. When the person has answered there already, nothing is written.

Basecamp writes an answer in the name of whoever's token is used. So the
space's connection only reads, each person signs in themselves for their own
answers, and only that sign-in says who someone is there: names and addresses
are never matched. Another question, or none, ends every sign-in. An answer
sent from here and then changed in Basecamp isn't changed here, since the
report is signed by its person.

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/daily-reports/basecamp?space=` | | `[{connection, id, title, project, url, paused, days, hour, minute}]`, the questions to choose from; space admins (`daily_reports_basecamp`) |
| `PUT /v1/daily-reports/basecamp` | `{space, question?, connection?}` | As `GET /v1/daily-reports`; space admins. Without `question` it is untied (`daily_reports_basecamp_set`) |
| `POST /v1/daily-reports/basecamp/sign_in` | `{space, code?}` | `{sign_in}`, then with the code the browser shows `{status: "connected", name}`; the caller's own, in person (`daily_reports_basecamp_sign_in`) |
| `DELETE /v1/daily-reports/basecamp/sign_in?space=` | | `{ok: true}`; what was sent stays in Basecamp |

## The team calendar (`calendar`)

The team's own events, calendars brought in from outside (an iCalendar
link or a CalDAV collection), and a private iCalendar feed to subscribe
to from Apple, Google or Outlook Calendar. Community events with RSVPs
build on it ([roles.md](roles.md#community-events-and-rsvp-eventsrsvp)).

**Whose or what calendar (`calendar.subjects`).** A brought-in calendar
can say what it is of: `subject: {kind: person|room|vehicle|other, name,
account?}` (`account` names a teammate, for a person's). Rows of
`/v1/calendar/feeds` and events of `/v1/calendar` carry `subject` and
`private`. A **private** calendar (`private: true`) belongs to no space:
anyone may add one, such as a teammate's or an outside person's published
iCal link, and only whoever added it sees its events, finds them in
search or can remove it; the server's dashboard leaves it out.

**Events that repeat (`calendar.events`).** An event can come round again
(`repeat`), be for some people (`people`, account ids or handles; its rows
carry `mine`) and have a post to talk about it on (`post`). `repeat` is
`{every: day|week|month|year, interval?, days?, month_day?, week?, until?,
count?}`, at the event's own time in its own zone, so it stays at 9:00 when
the clocks change: weekdays are `{every: "week", days: ["mon", "tue",
"wed", "thu", "fri"]}`, the last Friday of a month `{every: "month",
week: -1, days: ["fri"]}`. A shorter month has a 31st on its last day. The
event must start on a day the rule has.

`GET /v1/calendar` and the subscription link list each time by itself, with
`id` as `<event>@<start>` and `event` the event's own id. With `only=true`
and the id of one time, `DELETE` leaves out that time and `PUT` makes it an
event of its own; without it, both are about the whole event. Community
events that repeat are listed the same way.

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/calendar?from=2026-12-14&days=14&space=` | `days` 1 to 366 | The events in the window, the team's and the brought-in calendars' (`calendar`) |
| `POST /v1/calendar/events` | `{title, start: "2026-12-14T09:00", end?, tz?: "Asia/Tokyo", all_day?, kind?: gathering\|guildhall\|council\|huddle\|event\|deadline, space?, location?, notes?, repeat?, people?, post?}` | The event (`calendar_add`); it may not end before it starts |
| `PUT /v1/calendar/events?id=&only=` | All of it, as for `POST` | `{id}` (`calendar_change`) |
| `DELETE /v1/calendar/events?id=&only=` | | `{ok: true}` (`calendar_delete`) |
| `GET /v1/calendar/feeds` | | The brought-in calendars, without passwords (`calendars`) |
| `POST /v1/calendar/feeds` | `{name, kind: ics\|caldav, url, username?, password?, space?, private?, subject?: {kind: person\|room\|vehicle\|other, name, account?}}` | Fetches it at once and answers it with `last_fetch` and `error`. Server admins (Master Smiths); for a space, also its owners and admins; anyone for a `private` one. `https://` (or `webcal://`); only a server admin may add an `http://` address or one on this machine or the local network (`calendar_connect`) |
| `DELETE /v1/calendar/feeds?id=` | | `{ok: true}` (`calendar_disconnect`) |
| `GET /v1/calendar/link` | | `{url, webcal}`: the caller's private feed link (`calendar_link`) |
| `GET /v1/calendar.ics?key=` | | `text/calendar`. The key in the link is the only credential, as calendar apps can't send a bearer token; a wrong key is 404 |
| `GET /v1/calendar/community/{id}` | | One community event, as `event {id}` answers it (`events.rsvp`) |
| `PUT /v1/calendar/community/{id}` | `{post}` | Links the post that announces the event, whose card's buttons RSVP; the event's maker or a space admin |

### Rooms, vehicles and bookings (`calendar.resources`, `calendar.bookings`, `calendar.free`)

Things people book: a meeting room, a car, a projector. A resource may
have its own iCal link elsewhere (a room's Google or Outlook calendar),
brought in as a calendar whose subject is the resource; its events count
as taken. A booking never overlaps another booking of the same resource
or an event of its own calendar. Times are wall-clock times in a zone
(`tz`, an IANA name; none is UTC), compared as instants, so 10:30 in
Tokyo clashes with 01:30 UTC.

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/calendar/resources?space=` | | `[{id, kind: room\|vehicle\|other, name, space, location, capacity, feed, bookable, ics_url}]` the caller can see (`resources`) |
| `POST /v1/calendar/resources` | `{id?, space?, kind, name, location?, capacity?, url?}` | Makes or changes one; `url` brings in its calendar (`""` takes it off). A space's owners and admins; server admins for one of no space (`resource_set`) |
| `DELETE /v1/calendar/resources/{id}` | | `{ok: true}`, with its bookings (`resource_remove`) |
| `GET /v1/calendar/resources/{id}/ics?key=` | | `text/calendar`: its bookings, for subscribing; a wrong key is 404 |
| `POST /v1/calendar/bookings` | `{resource, start: "2026-12-24T10:00", end, tz?, title, space?, people?: [account ids], post?}` | `{booking}` (`book`). 409 `{code: "conflict", clash: {start, end, tz, title}}` when it overlaps; at most 31 days |
| `GET /v1/calendar/bookings?resource=&from=&to=&tz=` | | Bookings the caller can see; the next 31 days by default (`bookings`) |
| `DELETE /v1/calendar/bookings/{id}` | | `{ok: true}`; whoever booked it, or the space's admins (`booking_cancel`) |
| `POST /v1/calendar/free` | `{people: [ids], resources?: [ids], from: "2026-12-24", to, minutes, hours?: {start: "09:00", end: "18:00", tz, weekdays?: [1-5]}}` | `{slots: [{start, end, tz, resources_free}], unknown: [{id, handle, name}]}` (`free_times`) |

Bookings appear in `/v1/calendar` as events with `kind: "booking"`,
`booking` and `resource {id, kind, name}`. **Free times** are every
quarter hour within working hours (Monday to Friday unless `weekdays`),
up to 100, when every person is free and, if resources were named, at
least one of them is. A person's busy times come from calendars whose
subject names their account (a private one only for whoever added it)
and bookings they made or are in. Someone with no calendar the caller can
see is listed in `unknown`, never counted free. Agents read these; they
book only when a person asks (`book` needs a person's decision).
