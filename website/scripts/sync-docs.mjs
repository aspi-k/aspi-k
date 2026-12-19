// Copy the repository's canonical Markdown docs into Starlight pages.
// The generated files are gitignored; edit the root files, not the copies.
import { existsSync, statSync } from 'node:fs';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const websiteRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = path.resolve(websiteRoot, '..');
const outDir = path.join(websiteRoot, 'src/content/docs');
const ghEdit = 'https://github.com/aspi-k/aspi-k/edit/main/';
const ghBlob = 'https://github.com/aspi-k/aspi-k/blob/main/';
const ghTree = 'https://github.com/aspi-k/aspi-k/tree/main/';

const routeByBase = {
  'README.md': '/',
  'FEATURES.md': '/features/',
  'COMPARISON.md': '/comparison/',
  'CONFIGURATION.md': '/configuration/',
  'PERFORMANCE.md': '/performance/',
  'QUALITY.md': '/quality/',
  'PLATFORM.md': '/platform/',
  'ARCHITECTURE.md': '/architecture/',
  'ROADMAP.md': '/roadmap/',
  'CHANGELOG.md': '/changelog/',
};

const pages = [
  {
    slug: 'features',
    source: 'docs/FEATURES.md',
    title: 'Features & protocols',
    description: 'Complete feature and protocol reference for aspi-k: terminal core, shell integration, persistence, remote profiles and more.',
  },
  {
    slug: 'comparison',
    source: 'docs/COMPARISON.md',
    title: 'Comparison',
    description: 'How aspi-k compares with Alacritty, kitty, WezTerm, Ghostty, iTerm2, Windows Terminal, Konsole, Tabby and other terminals.',
  },
  {
    slug: 'configuration',
    source: 'docs/CONFIGURATION.md',
    title: 'Configuration',
    description: 'config.toml reference, key bindings, files, shell integration and CLI/IPC flags for aspi-k.',
  },
  {
    slug: 'performance',
    source: 'docs/PERFORMANCE.md',
    title: 'Performance',
    description: 'Headless benchmarks, idle RAM/CPU methodology and v0.2.1 measurements for aspi-k.',
  },
  {
    slug: 'quality',
    source: 'docs/QUALITY.md',
    title: 'Quality & testing',
    description: 'Test suite coverage, conformance checks, smoke matrix and release verification for aspi-k.',
  },
  {
    slug: 'platform',
    source: 'docs/PLATFORM.md',
    title: 'Platform & packaging',
    description: 'Linux and macOS behavior, packaging, desktop integration and update behavior for aspi-k.',
  },
  {
    slug: 'architecture',
    source: 'ARCHITECTURE.md',
    title: 'Architecture',
    description: 'Crate boundaries, invariants and decision log for aspi-k.',
  },
  {
    slug: 'roadmap',
    source: 'ROADMAP.md',
    title: 'Roadmap',
    description: 'Completed milestones, roadmap, scope and explicit non-goals for aspi-k.',
  },
  {
    slug: 'changelog',
    source: 'CHANGELOG.md',
    title: 'Changelog',
    description: 'Per-release history and technical change list for aspi-k.',
  },
];

function rewriteLinks(body, source) {
  const sourceDir = path.dirname(path.join(repoRoot, source));
  return body.replace(/\]\(([^)\s]+)(\s+"[^"]*")?\)/g, (match, target, title = '') => {
    if (/^(https?:|mailto:|#|data:)/.test(target)) return match;
    const [rawPath, hash] = target.split('#');
    const cleanPath = rawPath.replace(/^\.?\//, '');
    const base = path.basename(cleanPath);
    if (routeByBase[base]) {
      return `](${routeByBase[base]}${hash ? `#${hash}` : ''}${title})`;
    }
    let candidate = path.resolve(sourceDir, rawPath);
    if (!existsSync(candidate)) {
      candidate = path.resolve(repoRoot, rawPath);
    }
    if (existsSync(candidate)) {
      const rel = path.relative(repoRoot, candidate).replaceAll('\\', '/');
      const url = statSync(candidate).isDirectory() ? `${ghTree}${rel}` : `${ghBlob}${rel}`;
      return `](${url}${hash ? `#${hash}` : ''}${title})`;
    }
    console.warn(`sync-docs: unresolved link ${target} in ${source}`);
    return match;
  });
}

function frontmatter(page) {
  const desc = page.description.replaceAll('"', '\\"');
  return `---\ntitle: "${page.title}"\ndescription: "${desc}"\neditUrl: "${ghEdit}${page.source}"\n---\n\n`;
}

await mkdir(outDir, { recursive: true });
for (const page of pages) {
  const raw = await readFile(path.join(repoRoot, page.source), 'utf8');
  const body = raw.replace(/^# .+\r?\n(?:\r?\n)?/, '');
  const output = frontmatter(page) + rewriteLinks(body, page.source);
  await writeFile(path.join(outDir, `${page.slug}.md`), output, 'utf8');
}
console.log(`sync-docs: synced ${pages.length} pages from repository docs`);
