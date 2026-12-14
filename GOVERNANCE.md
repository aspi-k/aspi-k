# Governance

aspi-k uses a **Benevolent Dictator For Life (BDFL)** model, deliberately. The
project is open to contribution but not open to governance capture.

## Roles

| Role | Who | Powers |
|---|---|---|
| **Owner / BDFL** | Gaurav Singh ([@grabbysingh](https://github.com/grabbysingh)) | Final say on everything: roadmap, releases, licensing, trademarks, merges, appointments |
| **Maintainer** | Appointed by the Owner | Triage, review, and merge PRs; close issues; release duties. No authority over licensing or trademarks |
| **Contributor** | Anyone with a signed CLA | Submit PRs and issues |

## Decision making

1. **Lazy consensus.** Most decisions are made in an issue with no explicit
   objection and no vote.
2. **Disagreement escalates to the Owner**, whose decision is final and is recorded
   in the decision log in `ARCHITECTURE.md`. Disagreement is not a veto.
3. **Roadmap control.** The Owner sets direction. Large unsolicited features may be
   declined regardless of quality — see `CONTRIBUTING.md`.
4. **Architecture rules** in `ARCHITECTURE.md` §3 (notably R1: `vt` and `pty` must
   not depend on GPUI) are binding on all PRs unless that document is amended.

## Maintainer appointment and removal

The Owner may appoint or remove maintainers at any time, with or without cause.
Maintainers are expected to be responsive and to follow this document. Inactivity
for 6 months may result in removal from the maintainer list (contributions remain
credited).

## What the community cannot decide

By design, the following are reserved to the Owner and cannot be changed by
consensus, vote, or maintainer majority:

- **Licensing**, including dual licensing and commercial licenses.
- **The CLA.**
- **Trademarks** — the name, logo, and branding.
- **The commercial roadmap** and any closed-source or paid components.
- **Transfer of the project** to another entity.

## Forking

The AGPL-3.0-or-later permits forks. Forks are welcome, and forks that publish their
source are fully permitted. Forks **must** rename and rebrand — see `TRADEMARK.md`.
The official channels remain this repository and the `aspi-k` organization.

## Money

Donations, sponsorships, and commercial license revenue are received by the Owner
and are not subject to community allocation. There is currently no foundation and no
plan to create one. Any future change would be announced with 90 days' notice.

## Amendments

The Owner may amend this document. Material changes are announced in a pinned issue
and take effect immediately unless stated otherwise.

---

*Last updated: 2026-12-14*
