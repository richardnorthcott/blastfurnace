# Running the server from an app

Health, settings, logs and admin keys.
Part of the [protocol reference](README.md).

## Running the server from an app (`admin.*`)

For server admins, shaped so an app can draw them without knowing each
item.

| Route | Feature | |
|---|---|---|
| `GET /v1/admin/health` | `admin.health` | `{status, checks: [{id, label, value, status: ok\|warning\|error\|off, detail?}]}` |
| `GET /v1/admin/settings` | `admin.settings` | `{settings: [{key, label, group, kind: bool\|text\|number\|choice\|secret, value, options?, help?, restart, flag?, min?, max?, step?}]}` (min/max/step on numbers) |
| `PUT /v1/admin/settings {values}` | `admin.settings` | `{restart_needed}` |
| `GET /v1/admin/logs?level&since&limit` | `admin.logs` | `[{at, level, target, message}]`, newest last |
| `GET /v1/admin/logs/segments[?path=]` | `admin.logs` | encrypted (PLE1) segments, or one opened (audited) |
| `GET`/`POST /v1/admin/keys`, `DELETE /v1/admin/keys/{id}` | `admin.keys` | admin keys |
| `GET /v1/admin/audit`, `GET`/`PUT /v1/admin/anchor` | | as before; the anchor command is only set on the server's machine |
| `GET`/`PUT /v1/admin/firewall`, `GET /v1/admin/ai/providers` | | the prompt firewall and the AI provider list, reachable with an admin key |

Settings marked `restart` are saved in the encrypted database and used at
the next start; a flag given on the command line still wins, and such a
setting comes with `"flag": true`. The Limits group (largest upload, sign-in
attempts per address per 5 minutes, AI answers per person per hour) and
the default digest hour are settings too; all but the upload limit apply
at once. The server's startup lines are in the admin log. An admin key
(`bfadm_…`, made with `create_admin_key` or `blastfurnace-server
admin-key --name …`) acts as the admin who made it, reaches `/v1/admin/`
only, can't make other keys, and stops when revoked or when that person
stops being an admin.

Client actions: `admin_health`, `admin_settings`, `set_admin_settings`,
`admin_logs`, `admin_log_segments`, `admin_log_read`, `admin_audit`,
`admin_anchor`, `set_admin_anchor`, `admin_keys`, `create_admin_key`,
`revoke_admin_key`.

