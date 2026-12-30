# Pyrometer

Watches your Blastfurnace servers and tests them. A pyrometer is the gauge
that reads a furnace's heat from outside. (Working name.)

- **All servers at once.** Health, alerts, answer time and free disk side by
  side, and which servers run an older version than the others.
- **Alerts while the window is closed.** Pyrometer stays in the menu bar or
  tray and notifies you when a server goes down, comes back, or reports
  something new that needs attention. Each alert is told once.
- **Tests on demand.** Connection, encryption (including post-quantum key
  exchange), certificate, sign-in, the server's own health checks, speed,
  and a message written and read back. The report can be copied.
- **The log and the settings** of each server. On servers that offer it (their
  feature list has `admin.upkeep`), a setting can go back to its default, and
  Pyrometer says when a new version is out, with the steps to update. Restart
  opens the server's own dashboard page, because the server asks a person for
  their password there and refuses an admin key.
- **Teams**, on a server that hosts several (`hosting`): each one's state,
  people, size and last backup, with New team, Back up, Pause and Restart.
  Pyrometer notifies when a team stops, turns critical or can't be backed up.
  A team's own health, log and settings need a key of its own.
- **People and what they may use** (`access.areas`): limit a member to chosen
  areas, such as support staff, and make invites that start limited. Giving
  access back, and removing a team, are for a person: Pyrometer opens the
  server's dashboard page at the right place.
- **What came with Blastfurnace 1.1.0**, on servers that have it: the server's
  own warning before anyone may sign up or the server is hidden, which teams
  and admins are hidden, the AI that translates (`translate` 2), the providers
  that carry texts from apps (`sms.send` 2), pausing someone's repeating
  messages (`scheduled.repeat`), and what people's apps need that the server
  is too old for. Older servers show none of it.
- **Sample servers**, to look around without one.

It is also a small example of an app on the public
[admin API](../../docs/protocol/admin.md).

## Use it

On the server's computer, make a key for Pyrometer:

```bash
blastfurnace-server admin-key --name Pyrometer
```

Then Add a server, with its `https://` address and the key. Admin keys end
(after 90 days unless you say otherwise); Pyrometer says when one stops
working, and Settings ▸ Replace the key takes the new one.

The message test is off until you give it an integration token with the
scopes `post`, `comment` and `read` for one workspace. It makes one thread
there and replies to it each time, so its messages stay in one place.
Every other test only reads.

Keys you type for a translation AI or a text provider go to the server, which
keeps them. Pyrometer doesn't, and the server never shows them again.

## How it is made

| Folder | |
| --- | --- |
| `core` | No window: the admin API (`api.rs`), what is worth a notification (`watch.rs`), the tests (`checks.rs`) |
| `app` | The Tauri shell: window, menu bar, notifications, secure store |
| `ui` | The screens: plain HTML, CSS and JavaScript, no build step. `samples.js` answers in place of the app in a plain browser |

It is a Cargo workspace of its own, so building the server never needs a
window toolkit.

Keys are kept in the Keychain, Windows Credential Manager or Secret
Service. The page never gets one back, and its content policy lets it reach
nothing but the app. Plain `http://` is refused except for a server on the
same computer, and redirects aren't followed.

```bash
cargo run -p pyrometer                 # needs Tauri's system packages on Linux
cargo test                             # the rules
BLASTFURNACE_SERVER_BIN=../../target/debug/blastfurnace-server cargo test   # and real throwaway servers
cargo install tauri-cli && cargo tauri build   # an app to install (run in app/)
```

To see only the screens, serve `ui` with any web server and open it.
`cargo run -p pyrometer-core --example check -- https://server` runs the
tests from a script.

Mac, Windows and Linux are the first targets. The code is laid out so the
iPhone, iPad and Android versions can use the same `core` and `ui`.
