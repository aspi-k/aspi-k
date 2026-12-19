import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import sitemap from '@astrojs/sitemap';

export default defineConfig({
  site: 'https://aspi-k.com',
  integrations: [
    starlight({
      title: 'aspi-k',
      description:
        'A GPU-accelerated terminal emulator in Rust, built on GPUI — with colored scrollback persistence, per-pane history, conda/venv restore, remote profiles and rootless updates.',
      logo: {
        src: './src/assets/logo.png',
        alt: 'aspi-k',
      },
      favicon: '/favicon.png',
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/aspi-k/aspi-k' },
        { icon: 'email', label: 'Email', href: 'mailto:hello@aspi-k.com' },
      ],
      customCss: ['./src/styles/custom.css'],
      sidebar: [
        {
          label: 'Using aspi-k',
          items: [
            { label: 'Features & protocols', slug: 'features' },
            { label: 'Comparison', slug: 'comparison' },
            { label: 'Configuration', slug: 'configuration' },
            { label: 'Performance', slug: 'performance' },
          ],
        },
        {
          label: 'Project',
          items: [
            { label: 'Quality & testing', slug: 'quality' },
            { label: 'Platform & packaging', slug: 'platform' },
            { label: 'Architecture', slug: 'architecture' },
            { label: 'Roadmap', slug: 'roadmap' },
            { label: 'Changelog', slug: 'changelog' },
          ],
        },
        {
          label: 'Community',
          items: [
            { label: 'GitHub repository', link: 'https://github.com/aspi-k/aspi-k' },
            { label: 'Releases', link: 'https://github.com/aspi-k/aspi-k/releases' },
            { label: 'Contributing', link: 'https://github.com/aspi-k/aspi-k/blob/main/CONTRIBUTING.md' },
          ],
        },
      ],
      head: [
        { tag: 'meta', attrs: { property: 'og:image', content: 'https://aspi-k.com/og.png' } },
        { tag: 'meta', attrs: { property: 'og:image:width', content: '1200' } },
        { tag: 'meta', attrs: { property: 'og:image:height', content: '630' } },
        { tag: 'meta', attrs: { property: 'og:image:alt', content: 'aspi-k — native GPU terminal in Rust' } },
        { tag: 'meta', attrs: { name: 'twitter:card', content: 'summary_large_image' } },
        { tag: 'meta', attrs: { name: 'twitter:image', content: 'https://aspi-k.com/og.png' } },
        { tag: 'meta', attrs: { name: 'theme-color', content: '#0b0f14' } },
        { tag: 'link', attrs: { rel: 'apple-touch-icon', href: '/logo.png' } },
      ],
    }),
    sitemap(),
  ],
});
