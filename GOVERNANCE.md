# Governance

Blastfurnace is led by Enfour, Inc., which holds its copyright and pays for
most of the work. This page says how decisions are made, so contributors
know what to expect.

## Roles

- **Contributors** are anyone who files an issue, reviews, writes docs or
  sends a change.
- **Maintainers** review and merge pull requests, triage issues and make
  releases. They are listed in [MAINTAINERS.md](MAINTAINERS.md).
- **The lead maintainer**, appointed by Enfour, has the final say when
  maintainers can't agree, and decides on releases.

A contributor who has made good contributions for some time can be invited
to become a maintainer by the existing maintainers. Maintainers who are
inactive for a year move to emeritus.

## How decisions are made

- Everyday changes: one maintainer's approval and passing checks. Changes
  to keys, signatures, storage, sign-in or TLS need two.
- Protocol changes (the event format, operations, the HTTP API): proposed
  in an issue labelled `protocol`, open for comment for at least two weeks,
  then decided by the maintainers. Old events must stay readable.
- Licence, governance and trademark matters: Enfour decides, after hearing
  from the community.

We look for agreement first and only fall back to the lead maintainer when
we can't reach it.

## Commercial licence

Enfour sells a commercial licence to the same code. Features of the
protocol are never held back for paying customers: anything a client needs
to work with a server is in this repository.

## Changes to this document

Proposed by pull request, decided by Enfour after at least two weeks of
public comment.
