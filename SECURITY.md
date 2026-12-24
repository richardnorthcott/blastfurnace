# Security policy

Blastfurnace handles people's messages, keys and sign-ins, so we take
reports seriously and thank everyone who makes one.

## Reporting a vulnerability

**Please don't open a public issue, pull request or discussion.**

- Use the repository's private vulnerability reporting ("Report a
  vulnerability" under the Security tab), or
- email `support` at `enfour.com` (written this way to keep it from spam
  bots), with "Security" in the subject.

Tell us what you found, how to reproduce it, which version or commit, and
what an attacker could do with it. A proof of concept helps but isn't
required.

## What happens next

- We confirm we've received it within **3 working days** (Japan time).
- We tell you whether we can reproduce it, and how serious we think it is,
  within **10 working days**.
- We aim to release a fix within **90 days**, sooner for anything serious,
  and keep you told as we go.
- We agree a disclosure date with you. We publish an advisory with the fix
  and, if you want, credit you by name.

If you don't hear back in time, write again; mail does get lost.

## Supported versions

The latest minor version of each supported major version gets security
fixes, and so does `main`. 0.x releases no longer do: update to 1.x.

| Version | Supported |
| --- | --- |
| latest 1.x release | yes |
| 0.x | no |
| `main` | yes |
| older | no |

## Scope

In scope: everything in this repository: the protocol, cryptography and
signatures, the engine's permission rules, the server, the client core, the
CLI and the editor add-ons.

Out of scope: servers run by other people (report to them), Enfour's own
apps and services (write to the same address anyway and we'll route it),
denial of service by sheer volume, and social engineering.

## Safe harbour

We won't take legal action against anyone who acts in good faith under
this policy: who tests only against their own servers and accounts, avoids
harming other people's data and privacy, and gives us a reasonable time to
fix the problem before telling anyone else.

How the system is meant to be secure, and its known gaps, are in
[docs/SECURITY.md](docs/SECURITY.md).
