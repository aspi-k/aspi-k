# Security Policy

aspi-k executes arbitrary child processes and renders untrusted byte streams. We take
that seriously.

## Supported versions

| Version | Supported |
|---|---|
| `main` (pre-0.1) | ✅ security fixes only |
| 0.x releases | ✅ latest minor only |
| anything older | ❌ |

Pre-1.0, only the latest release receives fixes. There are no backports.

## Reporting a vulnerability

**Preferred: GitHub Private Vulnerability Reporting**
<https://github.com/aspi-k/aspi-k/security/advisories/new>

This creates a private advisory visible only to maintainers, and gives us a CVE
workflow.

**Alternative:** `security@aspi-k.com` (PGP key will be published at
<https://aspi-k.com/.well-known/security.txt> once the domain is live).

**Please do not open a public issue, PR, or discussion for a vulnerability.**

### What to include

- Affected version / commit
- Platform (OS, GPU backend, Wayland/X11/Metal)
- A minimal reproduction — ideally the **raw byte stream** that triggers it
  (`script -q poc.log` then attach `poc.log`)
- Impact (what an attacker gains) and any known mitigation

## Our commitments

| Stage | Target |
|---|---|
| Acknowledge report | 72 hours |
| Initial triage + severity assessment | 7 days |
| Fix or documented mitigation | 90 days |
| Credit in the advisory | by default, unless you ask otherwise |

If a 90-day fix is not achievable we will tell you why and agree a revised date,
rather than go silent.

## Scope — what counts

- **Escape-sequence handling:** OSC 52 clipboard writes, OSC 8 hyperlink spoofing
  (phishing via fake link text), title/working-directory injection, DCS payloads,
  buffer overreads in the parser.
- **Process execution:** argument injection when spawning shells or SSH, environment
  variable leaks, path/tilde expansion in profiles.
- **Config and data files:** unsafe deserialization, path traversal in theme/font
  loading, symlink attacks on config writes.
- **SSH (from P2):** host key verification bypass, known_hosts handling, private key
  file permissions, agent forwarding scope.
- **Update path:** signature verification of release artifacts.
- **Font handling:** memory-safety issues in glyph rasterization path.

## Out of scope

- Attacks requiring an attacker who already has local code execution as your user
  (they own the terminal anyway).
- Self-XSS: pasting a command you copied.
- Anything requiring physical access.
- Vulnerabilities in macOS/Linux/GPUI/`avt` that are not exploitable through aspi-k —
  report those upstream.
- Missing hardening with no demonstrated impact ("no CSP header" style reports).

## Bounties

There is no bug bounty. There may be stickers, credit, and gratitude.
