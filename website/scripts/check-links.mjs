// Lightweight internal link check over the built static output.
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const websiteRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const dist = path.join(websiteRoot, 'dist');

function walk(dir) {
  return readdirSync(dir).flatMap((entry) => {
    const full = path.join(dir, entry);
    return statSync(full).isDirectory() ? walk(full) : [full];
  });
}

function resolves(urlPath) {
  const clean = decodeURIComponent(urlPath.split('#')[0].split('?')[0]);
  if (!clean || clean === '/') return existsSync(path.join(dist, 'index.html'));
  const candidate = path.join(dist, clean.replace(/^\//, ''));
  if (existsSync(candidate) && statSync(candidate).isFile()) return true;
  if (existsSync(path.join(candidate, 'index.html'))) return true;
  if (existsSync(`${candidate}.html`)) return true;
  return false;
}

const broken = [];
for (const file of walk(dist).filter((name) => name.endsWith('.html'))) {
  const html = readFileSync(file, 'utf8');
  for (const match of html.matchAll(/(?:href|src)="([^"]+)"/g)) {
    const target = match[1];
    if (!target.startsWith('/') || target.startsWith('//')) continue;
    if (target.startsWith('/_astro/') || target.startsWith('/pagefind/')) continue;
    if (!resolves(target)) {
      broken.push(`${path.relative(dist, file)} -> ${target}`);
    }
  }
}
if (broken.length) {
  console.error(`check-links: ${broken.length} broken internal link(s):`);
  for (const line of [...new Set(broken)].slice(0, 50)) console.error(`  ${line}`);
  process.exit(1);
}
console.log('check-links: all internal links resolve');
