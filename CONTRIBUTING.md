# Contributing to aspi-k

Thanks for wanting to help. aspi-k is a native terminal emulator in Rust + GPUI, and
it needs all the help it can get.

**Read [`ARCHITECTURE.md`](ARCHITECTURE.md) first.** It contains the binding rules
(R1–R5) and the decision log; PRs that violate them are closed kindly. Scope —
including what is explicitly *not* being built — is in [`ROADMAP.md`](ROADMAP.md).

## Before you write code

- **Open an issue first for anything larger than a ~30-line fix.** A PR that arrives
  unannounced and rewrites a subsystem is likely to be closed, however good. This
  protects your time.
- **Pick from the board.** Issues labelled
  [`good first issue`](https://github.com/aspi-k/aspi-k/labels/good%20first%20issue)
  are scoped and de-risked. `area/vt`, `area/render`, `area/input` are the big three.
- **Don't add dependencies casually.** Every new crate must survive
  `cargo deny check licenses` and be justified in the PR description. The license
  allowlist is deliberately narrow.

## Setup

```bash
# Rust toolchain (see rust-toolchain.toml)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup component add rustfmt clippy

# Dev tooling
cargo install cargo-deny cargo-audit git-cliff

# Build and run (dev runner keeps a separate config/session from an installed app)
scripts/dev.sh
# or: ASPI_CONFIG="$HOME/.config/aspi-k-dev/config.toml" cargo run -p aspi-k

# The checks CI runs
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

> **GPU requirement.** GPUI needs Metal on macOS and Vulkan (or a working XWayland)
> on Linux. Headless CI runs `vt`-only tests; `view` tests need a display.

## Website

The public site at [aspi-k.com](https://aspi-k.com) lives in [`website/`](website/)
(Astro + Starlight, deployed as a Cloudflare Workers static-assets site; Pages
remains an alternative). The root Markdown docs are the source of truth;
`website/scripts/sync-docs.mjs` imports them at build time.

```bash
npm --prefix website ci
npm --prefix website run dev     # local preview
npm --prefix website run build   # sync docs + build + internal link check
```

See [`website/README.md`](website/README.md) for the Cloudflare Workers Builds
and Email Routing setup.

## House rules

1. **`vt` and `pty` must never depend on GPUI**, directly or transitively. This is
   enforced in review and, where possible, in `deny.toml`. The whole point is that
   the terminal core is headless-testable.
2. **Every source file starts with** `// SPDX-License-Identifier: AGPL-3.0-or-later`.
   The SPDX header check runs in CI.
3. **No `unsafe` in `vt` or `pty`.** Both crates carry `#![forbid(unsafe_code)]`.
   `view` may use `unsafe` only with a `// SAFETY:` comment and reviewer sign-off.
4. **Formatting and lints are CI gates:** `cargo fmt --all --check` and
   `cargo clippy --workspace --all-targets --locked -- -D warnings`.
5. **Tests are required** for behavioural changes: unit and snapshot-style
   assertions in `vt` for parsing/modes/OSC, unit tests for the split tree, config,
   themes and session formats, and a manual check in `vim`, `tmux`, and `htop` for
   anything touching the emulator.
6. **Performance claims need a measurement.** Use
   `cargo run --release -p aspi-k-vt --example bench` and `ASPI_STATS=1`; see
   [`docs/PERFORMANCE.md`](docs/PERFORMANCE.md) for the full methodology and
   [`docs/QUALITY.md`](docs/QUALITY.md) for the robustness/install smoke matrix.

## Releasing

Releases are built by [cargo-dist](https://axodotdev.github.io/cargo-dist/) from a
pushed tag:

```bash
# 1. Make sure main is green and the workspace version is the release version.
# 2. Tag and push.
git tag v0.5.0
git push origin v0.5.0
```

The `Release` workflow builds Linux x86_64, macOS arm64/x86_64 and Windows
x86_64 builds, installers, checksums, and the GitHub Release; the `Release
packages` workflow adds `.deb`, `.AppImage` and `.dmg` assets. `dist-workspace.toml` is the
source of truth for the workflow — after editing it run:

```bash
dist generate
dist plan
dist build --artifacts=local   # smoke-test packaging on this host
```

macOS code signing is off until the `CODESIGN_CERTIFICATE`,
`CODESIGN_CERTIFICATE_PASSWORD` and `CODESIGN_IDENTITY` repository secrets exist;
then set `macos-sign = true` in `dist-workspace.toml` and regenerate.
cargo-dist codesigns the binary only; notarisation is handled by the
`Release packages` workflow (`.github/workflows/packaging.yml`), which builds
`.deb`, `.AppImage` and `.dmg` assets from the published release and notarises
the DMGs when `APPLE_ID`, `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD` secrets are
configured (`xcrun notarytool submit ... --wait` + `xcrun stapler staple`).

Local packaging helpers (no extra Rust deps):

```bash
packaging/build-deb.sh <binary> <version> [outdir]
APPIMAGETOOL=/path/to/appimagetool ARCH=x86_64 packaging/build-appimage.sh <binary> <version> [outdir]
# on macOS:
packaging/build-dmg.sh <binary> <version> [outdir]
```

`install-updater = false` in `dist-workspace.toml` is intentional: aspi-k ships
its own in-app updater (`--check-updates`, Settings → General → About, automatic
24h startup check, verified tarball download and user-local fallback).

## Commit messages

[Conventional Commits](https://www.conventionalcommits.org/) — the changelog is
generated from them with `git-cliff`.

```
feat(vt): add OSC 133 prompt marks
fix(view): repaint selection after scrollback trim
perf(view): cache shaped lines per dirty row
docs: correct CLA link
```

Scopes in use: `vt`, `pty`, `view`, `app`, `split`, `session`, `config`, `themes`,
`ssh`, `docs`, `ci`, `deps`.

## Pull requests

- Branch from `main`, one logical change per PR.
- Fill in the PR template. Link the issue (`Closes #123`).
- **Sign the CLA.** A bot will comment on your first PR with a one-line link to
  [`CLA.md`](CLA.md). It takes one click and covers all your future PRs. PRs without
  a signed CLA cannot be merged — no exceptions, including for maintainers.
- Expect review comments; drive-by nitpicks are normal here.
- **Squash merge only.** A maintainer merges; contributors do not merge their own
  PRs.
- Disclose substantial AI-generated code in the PR description. It's allowed, but
  you are responsible for it and it must be understandable and tested.

## Reporting bugs

Use the issue templates. For a rendering or emulation bug, **attach the raw byte
stream** if you can capture it (`script -q out.log` on Linux/macOS) — it turns a
mystery into a snapshot test.

Security issues: **do not open an issue.** See [`SECURITY.md`](SECURITY.md).

## Licensing of contributions

Contributions are accepted under the terms of [`CLA.md`](CLA.md), which grants the
project owner the right to relicense — enabling dual licensing. Inbound code is
outbound under AGPL-3.0-or-later. Do not paste code from projects you cannot license
this way; note that Zed's `terminal`/`terminal_view` crates are GPL-3.0 and must not
be copied into this repository (reading them for ideas is fine).
