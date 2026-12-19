# aspi-k website

Static landing page and documentation for [aspi-k.com](https://aspi-k.com), built
with [Astro](https://astro.build/) + [Starlight](https://starlight.astro.build/)
and deployed to Cloudflare Pages.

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

## Cloudflare Pages setup

Connect the GitHub repository `aspi-k/aspi-k` as a Cloudflare Pages project:

| Setting | Value |
|---|---|
| Production branch | `main` |
| Framework preset | `Astro` |
| Root directory | `website` |
| Build command | `npm run build` |
| Build output directory | `dist` |
| Environment variable | `NODE_VERSION=22` |

Then add custom domains on the Pages project:

- `aspi-k.com` (canonical)
- `www.aspi-k.com`

Add a Cloudflare **Redirect Rule** sending `www.aspi-k.com/*` → `https://aspi-k.com/$1`
(301) so only the apex domain is indexed. Cloudflare issues HTTPS certificates
automatically once DNS is proxied through Cloudflare. Pushes to `main` deploy to
production; pull requests get preview deployments.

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

- `public/screenshot.png` — real v0.2.1 screenshot (4-pane workspace)
- `public/og.png` — 1200×630 OpenGraph/Twitter preview
- `public/favicon.png`, `public/logo.png`, `src/assets/logo.png` — app icon assets
- `public/robots.txt` — sitemap reference
- `public/.well-known/security.txt` — security contact (matches `SECURITY.md`)
- `public/_headers` — Cloudflare Pages security/cache headers
- `@astrojs/sitemap` — generates `sitemap-index.xml` at build time

## CI

`.github/workflows/ci.yml` has a `website build` job that runs `npm ci` and
`npm run build` on every PR/push, including the internal link checker.
