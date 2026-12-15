<div align="center">

# aspi-k

**A GPU-accelerated terminal emulator in Rust, built on GPUI.**

Tabs · splits · profiles · SSH · serial · themes — without shipping a browser.

[![CI](https://github.com/aspi-k/aspi-k/actions/workflows/ci.yml/badge.svg)](https://github.com/aspi-k/aspi-k/actions/workflows/ci.yml)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)
[![Status: pre-alpha](https://img.shields.io/badge/status-pre--alpha-orange.svg)](#status)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](CONTRIBUTING.md)

</div>

---

> ## Status
>
> **Pre-alpha. There is no installable build yet.** The terminal core renders, the
> PTY works, and everything else is planned. Watch the repo, read
> [`ARCHITECTURE.md`](ARCHITECTURE.md), or pick up a
> [`good first issue`](https://github.com/aspi-k/aspi-k/labels/good%20first%20issue).
>
> Do not use this as your daily driver yet. Install
> [Alacritty](https://github.com/alacritty/alacritty),
> [WezTerm](https://wezterm.org), or [Tabby](https://tabby.sh) for now.

## Why

Tabby is excellent, and it is built on Electron. That costs ~200 MB of RAM before you
open a second tab, a 100 MB download, and a startup that you feel.

The alternative to Electron doesn't have to be a compromise: Rust for the process,
PTY, and emulation; GPUI (the renderer behind [Zed](https://zed.dev)) for GPU-painted
text; and a native binary that starts in milliseconds. That's the whole premise.

**What aspi-k aims to be:**

- **Fast.** 120 Hz-capable painting, no per-frame allocations, coalesced PTY redraws.
- **Correct.** A real VT emulator built on `alacritty_terminal`, with snapshot and
  OSC tests in CI; a headless `vttest`/`esctest` runner is planned before 1.0 —
  not "good enough for npm".
- **Batteries included.** Profiles, splits, themes, SSH, SFTP, serial — the things
  you install Tabby for in the first place.
- **Yours.** No account, no telemetry, no cloud dependency, config in a text file.

## Screenshots

<!-- TODO: replace with real captures with v0.1.0 -->

_Coming with v0.1.0. Local terminal use is feature-complete — tabs, splits, profiles,
themes, settings, session restore, OSC 8/133 — it is just not packaged yet._

## Install

Not yet. When it exists:

```bash
# macOS
brew install --cask aspi-k

# Linux
curl -fsSL https://aspi-k.com/install.sh | sh
```

## Roadmap

| Milestone | Status |
|---|---|
| Launch infra — legal, CLA, CI | ✅ |
| **M0** — GPUI window + PTY echo | ✅ |
| **M1** — grid renderer + VT core, 60 fps gate | ✅ |
| **M2** — tabs, keybindings, selection, search | ✅ |
| **M3** — profiles, themes, config, IME, OSC 133 | ✅ |
| **M4** — splits, palette, settings, session restore | ✅ |
| **M4b** — packaging + **v0.1.0** | 🚧 next |
| **M5** — SSH, SFTP, serial, quake mode | ⬜ |

Full detail, including what is explicitly *out* of scope: [`ARCHITECTURE.md`](ARCHITECTURE.md)
and [`ROADMAP.md`](ROADMAP.md).

## Architecture, in six lines

```
app  →  ui (tabs/splits)  →  view (GPUI Element)  →  vt (grid, no GPUI)  ←  pty
```

The `vt` crate is a headless, GPUI-free emulator: bytes in, grid out. That makes it
fuzzable, snapshot-testable, and benchmarkable in CI without a GPU — and it means the
hard part of this project is verifiable. See [`ARCHITECTURE.md`](ARCHITECTURE.md) for
the full diagram, the binding rules, and the four genuinely hard problems.

## Contributing

Very welcome, and the project is at the stage where contributions have maximum
leverage.

1. Read [`ARCHITECTURE.md`](ARCHITECTURE.md) — especially the binding rules.
2. Open an issue before writing anything large.
3. Sign the [CLA](CLA.md) — one click, required before merge.

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for setup, house rules, and the commit
convention. Security issues go to [`SECURITY.md`](SECURITY.md), never a public issue.

## License

**AGPL-3.0-or-later.** See [`LICENSE`](LICENSE).

### Why AGPL?

The goal is a real alternative to a closed-source-era Electron app, with the source
always available to the people who run it — including people who run a modified
version as a service. AGPL is the only mainstream license that guarantees that.

Practically, for you:

- **Using aspi-k yourself, at work, in a company:** no obligations. Go ahead.
- **Forking it, modifying it, shipping a fork:** fine, as long as the fork is
  AGPL-licensed and its source is published.
- **Embedding it in a closed product, or offering it as a closed SaaS:** not
  permitted without a commercial license.

Commercial licensing is available — that's what the [CLA](CLA.md) enables. Contact
**hello@aspi-k.com**.

Some crates are published under `MIT OR Apache-2.0` where they are genuinely
reusable; anything containing emulation or rendering logic is AGPL.

## Trademark

The **aspi-k** name and logo are trademarks of the project owner. The AGPL grants no
trademark rights: forks must be renamed and rebranded. See
[`TRADEMARK.md`](TRADEMARK.md).

## Not affiliated with

aspi-k is **not** affiliated with, endorsed by, or derived from
[Tabby](https://tabby.sh), [Alacritty](https://github.com/alacritty/alacritty),
[WezTerm](https://wezterm.org), [Ghostty](https://ghostty.org), or
[Zed Industries](https://zed.dev). Tabby's name and code belong to its authors. GPUI
is used under its Apache-2.0 license. Zed's own `terminal` crate is GPL-3.0 and no
code from it is used here.

---

<div align="center">
<sub>Built with Rust and too much coffee.</sub>
</div>
