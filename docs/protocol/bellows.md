# The Bellows, reminders and the team calendar

Server-side features that keep work moving: the Bellows' levels, nudges
and digest, reminders, the Slag list, and the team calendar. None of them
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
| `POST /v1/bellows/reminders` | `{text, at?, kind?, post?, comment?, for?: handle, every_minutes?, ref?}` | `{id}` (ids `rm_…`; `remind`, feature `reminders`) |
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

## The Slag list

What was cut from a project, and why: part of the Bellows, so it has no
feature of its own.

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/slag?space=` | | `[{id, space, space_name, post, title, reason, by, at}]` from the caller's spaces (`slag`) |
| `POST /v1/slag` | `{space, post?, title, reason}` | `{id}` (ids `sl_…`); members of the space; `title` and `reason` are required, and `post` must be in `space` (`slag_add`) |
| `DELETE /v1/slag/{id}` | | `{ok: true}` (`slag_remove`) |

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

| Method and path | Body or query | Answer |
| --- | --- | --- |
| `GET /v1/calendar?from=2026-12-14&days=14&space=` | `days` 1 to 366 | The events in the window, the team's and the brought-in calendars' (`calendar`) |
| `POST /v1/calendar/events` | `{title, start: "2026-12-14T09:00", end?, tz?: "Asia/Tokyo", all_day?, kind?: gathering\|guildhall\|council\|huddle\|event\|deadline, space?, location?, notes?}` | The event (`calendar_add`); it may not end before it starts |
| `DELETE /v1/calendar/events?id=` | | `{ok: true}` (`calendar_delete`) |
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
