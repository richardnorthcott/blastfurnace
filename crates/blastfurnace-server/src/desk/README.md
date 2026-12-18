# The Counter's parts (`desk/`)

**One job:** the pieces of The Counter (support desk) that grew past
`../desk.rs`: its mail, reports, SLAs, public SDK API and embeddable widget.
The desk itself (tickets, The Forecourt, routes) is in `../desk.rs`.

| File | What it holds |
| --- | --- |
| `inbox.rs` | Mail in and out for a desk, through project mail (`counter.mail`) |
| `report.rs` | Period reports: opened, closed, response times (`counter.reports`) |
| `sla.rs` | Response and resolution targets, breaches, nudges (`counter.sla`) |
| `sdk.rs`, `sdk.js` | Public API for customers' apps, with customer tokens (`counter.sdk`) |
| `widget.rs`, `widget.js` | The public page, the embeddable widget and its JS (`counter.widget`) |

**Read first:** [protocol reference: The Counter and The Forecourt](../../../../docs/protocol/counter.md#the-counter-and-the-forecourt-counter-forecourt-countermail-counterreports-countersdk-countersla-counterwidget),
then `docs/COUNTER-SDK.md` for the customer-facing API.

**Don't load:** the `.js` files unless you change the widget or SDK
script; they are served as-is.

**Tests:** unit tests at the bottom of each `.rs` file;
end to end in `crates/blastfurnace-client/src/tests_counter.rs`.
