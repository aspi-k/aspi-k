## What and why

<!-- One paragraph. What changes, and what problem it solves. -->

Closes #

## How it was tested

<!-- Unit tests / snapshot tests / "ran vim, tmux, htop and checked X". Be specific. -->

- [ ] `cargo test --workspace`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `cargo fmt --all --check`
- [ ] Manual check in a real shell (describe what)

## Checklist

- [ ] New/changed files carry `// SPDX-License-Identifier: AGPL-3.0-or-later`
- [ ] No GPUI dependency added to `vt` or `pty` (rule R1, `ARCHITECTURE.md`)
- [ ] Public behaviour is documented
- [ ] Benchmarks included for anything touching the paint hot path
- [ ] I have signed the [CLA](../CLA.md)
- [ ] Commits follow Conventional Commits

## Screenshots / recordings

<!-- For anything visual. Drag files here. -->
