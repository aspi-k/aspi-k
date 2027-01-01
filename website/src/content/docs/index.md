---
title: Native GPU terminal in Rust
description: A GPU-accelerated terminal emulator in Rust, built on GPUI — with colored scrollback persistence, independent per-pane history, default-on conda/venv restore, auto-saved workspaces, review-based Cloud Sync, initial Windows support, remote profiles and rootless updates.
template: splash
editUrl: false
hero:
  title: aspi-k
  tagline: A GPU-accelerated terminal emulator in Rust, built on GPUI. Tabs, splits, remote profiles, persistent session state and modern protocols — without shipping a browser.
  actions:
    - text: Install aspi-k
      link: '#install'
      icon: download
      variant: primary
    - text: Feature reference
      link: /features/
      icon: open-book
    - text: GitHub
      link: https://github.com/aspi-k/aspi-k
      icon: github
---

<div class="hero-shot">
  <img src="/screenshot.png" alt="aspi-k running a four-pane workspace with a project tree, git log, git status and branch views">
</div>

<div class="stat-grid">
  <div class="stat-card"><strong>~36 MB</strong><span>installed footprint</span></div>
  <div class="stat-card"><strong>~110 MB</strong><span>idle RAM (1 pane)</span></div>
  <div class="stat-card"><strong>~0.3%</strong><span>idle CPU (1 core)</span></div>
  <div class="stat-card"><strong>326</strong><span>workspace tests</span></div>
</div>

<p class="stat-note">Latest measured release: Linux x86_64, GNOME Wayland, one idle shell pane (4 s warm-up + 10 s window). <a href="/performance/">Methodology &amp; benchmarks →</a></p>

<div class="note-card">
  <strong>New in v0.5.0:</strong> <strong>review-based Cloud Sync</strong> — startup, Pull and Push-conflict popups let you tick/untick Settings, workspace, tab and pane changes (deletions off by default), merge per-pane command history three-way, preserve local conda/venv state, and review or restore deleted items before closing. <a href="https://github.com/aspi-k/aspi-k/releases/tag/v0.5.0">Release notes</a> · <a href="/changelog/">Changelog</a>
</div>

## What makes aspi-k different

Built in by default — rare or absent as defaults in other terminals:

<div class="feature-grid">
  <div class="feature-card">
    <h3>State survives restarts</h3>
    <p>Restored panes bring back <strong>colored scrollback</strong>, independent <strong>per-pane up-arrow history</strong>, cwd and profiles — plus default-on <strong>conda/venv reactivation</strong> after the new prompt. Named workspaces auto-save their live state, per-pane history, scrollback and env.</p>
  </div>
  <div class="feature-card">
    <h3>Cloud Sync across devices</h3>
    <p>Sign in with GitHub once to auto-create a private backup repo. Startup and Pull review popups let you selectively apply workspace, tab, pane and settings changes while keeping local deletions under review, merging <strong>per-pane shell history</strong> three-way and detecting concurrent cloud changes before Push.</p>
  </div>
  <div class="feature-card">
    <h3>Rootless system updates</h3>
    <p>Package-managed <code>.deb</code> installs update a user-local copy at <code>~/.local/aspi-k</code> without sudo; the existing launcher automatically re-execs the newer binary.</p>
  </div>
  <div class="feature-card">
    <h3>Pointer-aware panes</h3>
    <p>Wheel/touchpad scrolling affects the pane under the cursor, not the focused pane. Nested split dividers drag with correct full-allocation math.</p>
  </div>
  <div class="feature-card">
    <h3>Integrated remote workspace</h3>
    <p>Shell, SSH (jump hosts, tunnel retry, connection tests, recursive transfers), serial and raw TCP profiles, plus the <code>buff</code> remote helper.</p>
  </div>
  <div class="feature-card">
    <h3>Modern terminal compatibility</h3>
    <p>Kitty keyboard protocol, emoji/ZWJ mode 2027, OSC 66 text sizing, OSC 133/1337/iTerm2 features, synchronized output, truecolor, hyperlinks and mouse protocols.</p>
  </div>
  <div class="feature-card">
    <h3>No Electron baseline</h3>
    <p>One native Rust binary with themes/importers, per-style fonts, symbol maps, minimum contrast, triggers, copy mode, link hints, settings UI and a command palette.</p>
  </div>
</div>

## Explore aspi-k

<div class="doc-grid">
  <a class="doc-card" href="/features/"><strong>Feature &amp; protocol reference</strong><span>Everything implemented today, plus known limitations and non-goals.</span></a>
  <a class="doc-card" href="/comparison/"><strong>Comparison</strong><span>Landscape, ranked feature map, capability matrix and RAM · CPU footprint.</span></a>
  <a class="doc-card" href="/configuration/"><strong>Configuration</strong><span>config.toml, keybindings, files, shell integration and CLI/IPC flags.</span></a>
  <a class="doc-card" href="/performance/"><strong>Performance</strong><span>Benchmarks, idle RAM/CPU methodology and measured numbers.</span></a>
  <a class="doc-card" href="/quality/"><strong>Quality &amp; testing</strong><span>Test suite coverage, conformance, smoke matrix and release verification.</span></a>
  <a class="doc-card" href="/changelog/"><strong>Changelog</strong><span>Per-release history and technical change list.</span></a>
</div>

<h2 id="install">Install</h2>

<div class="install-grid">
  <div class="install-card">
    <h3>Shell installer</h3>
    <p>Linux x86_64 · macOS x86_64 / arm64</p>
    <pre><code>curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/aspi-k/aspi-k/releases/latest/download/aspi-k-installer.sh | sh</code></pre>
  </div>
  <div class="install-card">
    <h3>Debian / Ubuntu</h3>
    <p>Download the latest <code>.deb</code> and <code>.sha256</code> from <a href="https://github.com/aspi-k/aspi-k/releases">Releases</a>:</p>
    <pre><code>sha256sum -c aspi-k_&lt;version&gt;_amd64.deb.sha256
sudo apt install ./aspi-k_&lt;version&gt;_amd64.deb</code></pre>
  </div>
  <div class="install-card">
    <h3>AppImage &amp; macOS DMG</h3>
    <p>Download <code>aspi-k-*-x86_64.AppImage</code> or the macOS DMG from <a href="https://github.com/aspi-k/aspi-k/releases">Releases</a>.</p>
    <pre><code>chmod +x aspi-k-*-x86_64.AppImage
./aspi-k-*-x86_64.AppImage</code></pre>
  </div>
  <div class="install-card">
    <h3>Windows x86_64</h3>
    <p>Download the portable <code>.zip</code> or PowerShell installer from <a href="https://github.com/aspi-k/aspi-k/releases">Releases</a>.</p>
    <pre><code>aspi-k-x86_64-pc-windows-msvc.zip</code></pre>
  </div>
  <div class="install-card">
    <h3>Build from source</h3>
    <p>Requires Rust 1.100.1 and GPUI/Vulkan/EGL system libraries.</p>
    <pre><code>cargo build --release -p aspi-k</code></pre>
  </div>
</div>

<div class="note-card">
  <strong>Updating <code>.deb</code> installs:</strong> in-app <strong>Check for updates</strong> / <strong>Install update</strong> verifies SHA-256 and updates a user-local copy at <code>~/.local/aspi-k</code> (no sudo); the existing desktop entry/launcher re-execs the newer binary automatically. v0.2.1 users can check from the command palette; v0.2.2+ also checks automatically every 24h and adds the Settings → General → About controls. Users coming from v0.2.0 should install v0.2.1+ manually once because 0.2.0's updater predates the fallback.
</div>

## How aspi-k compares

aspi-k sits between GPU minimalists and desktop suites: native GPU rendering and plain `config.toml`, plus desktop features and persistence in one binary without a JS plugin runtime.

| If you need… | Look at… |
|---|---|
| smallest single-window GPU renderer | Alacritty, foot, Rio |
| deep protocols, multiplexing or scripting | kitty, WezTerm, Ghostty |
| platform-native desktop defaults | Konsole, GNOME Terminal, Windows Terminal, iTerm2, Terminal.app |
| extensible IDE-like terminal with JS plugins | Tabby, Hyper |
| one native GPU terminal with built-in remote profiles, persistent state, modern protocols and rootless updates | **aspi-k** |

See the full ranked landscape, capability matrix, footprint column and standouts in the [comparison](/comparison/).

## Project

- [GitHub repository](https://github.com/aspi-k/aspi-k) — source, issues, releases
- [Roadmap](/roadmap/) — scope, completed milestones and non-goals
- [Architecture](/architecture/) — crate boundaries, invariants and decisions
- [Platform &amp; packaging](/platform/) — Linux/macOS details, packages and updates
- [Changelog](/changelog/) — release history
- [Contributing](https://github.com/aspi-k/aspi-k/blob/main/CONTRIBUTING.md) · [Security](https://github.com/aspi-k/aspi-k/blob/main/SECURITY.md) · [License](https://github.com/aspi-k/aspi-k/blob/main/LICENSE)

<p class="footer-note">AGPL-3.0-or-later · Built in Rust with GPUI and too much coffee.</p>
