# aspi-k website

Static landing page and documentation for [aspi-k.com](https://aspi-k.com), built
with [Astro](https://astro.build/) + [Starlight](https://starlight.astro.build/)
and deployed as a Cloudflare Workers static-assets site (Pages remains an
alternative).

## Local development

Requires **Node.js 22+**.

```bash
cd website
npm ci
npm run dev       # http://localhost:4321
npm run build     # sync docs, build dist/, check internal links
npm run preview
```

`npm run build` runs `scripts/sync-docs.mjs` first. That script imports the
canonical Markdown from the repository root into Starlight pages with the
correct frontmatter and rewritten links:

- `docs/FEATURES.md` → `/features/`
- `docs/COMPARISON.md` → `/comparison/`
- `docs/CONFIGURATION.md` → `/configuration/`
- `docs/PERFORMANCE.md` → `/performance/`
- `docs/QUALITY.md` → `/quality/`
- `docs/PLATFORM.md` → `/platform/`
- `ARCHITECTURE.md` → `/architecture/`
- `ROADMAP.md` → `/roadmap/`
- `CHANGELOG.md` → `/changelog/`

Generated copies under `src/content/docs/` are gitignored — edit the root files,
never the generated ones. The landing page lives in
`src/content/docs/index.md`.

## Cloudflare deployment

### Workers Builds (current Cloudflare dashboard)

`website/wrangler.jsonc` configures an assets-only Worker named `aspi-k` serving
`./dist`. In **Workers & Pages → Create → Connect to Git** select
`aspi-k/aspi-k` and configure:

| Setting | Value |
|---|---|
| Project name | `aspi-k` |
| Build command | `npm run build` |
| Deploy command | `npx wrangler deploy` |
| Preview command | `npx wrangler versions upload` |
| Enable Preview builds | off (optional; requires a working preview command) |
| Protect with Cloudflare Access | off |
| Advanced settings → Root directory | `website` |
| Environment variable (if shown) | `NODE_VERSION=22` |

The **Root directory must be `website`** — the repo root has no `package.json`.
`npm ci` runs automatically during the Workers build using the Wrangler version
pinned in `website/package.json`.

After the first deploy, open the Worker → **Settings → Domains & Routes**:
- add custom domain `aspi-k.com` (canonical)
- add custom domain `www.aspi-k.com`
- add a Cloudflare **Redirect Rule** sending `www.aspi-k.com/*` →
  `https://aspi-k.com/$1` (301) so only the apex domain is indexed.

Cloudflare provisions HTTPS certificates automatically. Pushes to `main` deploy
to production; PRs/preview branches only get preview deployments when Preview
builds are enabled (the older `npx wrangler preview` command is open-beta and
failed for this assets-only Worker, so previews are disabled by default).

### Cloudflare Pages (alternative if Pages is available in your account)

If your account still exposes the older **Pages** flow, use the same repo:

| Setting | Value |
|---|---|
| Production branch | `main` |
| Framework preset | `Astro` |
| Root directory | `website` |
| Build command | `npm run build` |
| Build output directory | `dist` |
| Environment variable | `NODE_VERSION=22` |

Then add `aspi-k.com` and `www.aspi-k.com` under the Pages project's custom
domains and add the same `www` → apex Redirect Rule.

## Cloudflare Email Routing

In the Cloudflare dashboard for `aspi-k.com`, enable **Email → Email Routing**:

1. Add and verify your destination personal inbox.
2. Create custom addresses:
   - `hello@aspi-k.com` → your inbox
   - `security@aspi-k.com` → your inbox
3. Apply the suggested MX/SPF/DKIM DNS records.
4. Add a DMARC TXT record after testing (start with `v=DMARC1; p=none;`).
5. Send a test email to each address.

Cloudflare Email Routing forwards inbound mail only; outbound replies come from
your personal mail account unless you configure an SMTP/mail provider.

## Static assets and metadata

- `public/banner.png` — wide 4:1 brand banner (README header and social assets)
- `public/screenshot.png` — real 4-pane workspace screenshot (project tree, git log, git status/diff and branch panes)
- `public/og.png` — 1200×630 OpenGraph/Twitter preview (v0.5.0 banner + workspace)
- `public/favicon.png`, `public/logo.png`, `src/assets/logo.png` — app icon assets
- `public/robots.txt` — sitemap reference
- `public/.well-known/security.txt` — security contact (matches `SECURITY.md`)
- `public/_headers` — static-asset security/cache headers
- `@astrojs/sitemap` — generates `sitemap-index.xml` at build time

## CI

`.github/workflows/ci.yml` has a `website build` job that runs `npm ci` and
`npm run build` on every PR/push, including the internal link checker.
