import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const title = '# Clean Code Shit: full documentation';
const repository = 'https://github.com/bankerneel/cleancodeshit/blob/main/';
const sourceNote = (version) => `> Generated from README.md and docs/items.md for version ${version}. Do not edit by hand.`;

function resolveLinks(markdown, source) {
  const base = new URL(source, repository);
  return markdown.trimEnd().replace(/\]\(([^)\s]+)\)/g, (link, destination) => {
    if (/^(?:[a-z][a-z\d+.-]*:|\/\/)/i.test(destination)) return link;
    return '](' + new URL(destination, base).href + ')';
  });
}

// The source documents cite older releases on purpose, so this generated file
// is checked against its sources rather than with the blanket site version check.
export function llmsFullContent(version, readme, items) {
  return [
    title, '', sourceNote(version), '',
    '## README.md', '', resolveLinks(readme, 'README.md'), '',
    '## docs/items.md', '', resolveLinks(items, 'docs/items.md'), '',
  ].join('\n');
}

function sources(root) {
  return [
    readFileSync(join(root, 'README.md'), 'utf8'),
    readFileSync(join(root, 'docs/items.md'), 'utf8'),
  ];
}

export function generateLlmsFull(root, version) {
  const content = llmsFullContent(version, ...sources(root));
  writeFileSync(join(root, 'site', 'llms-full.txt'), content);
  return content;
}

export function checkLlmsFull(root, version) {
  const actual = readFileSync(join(root, 'site', 'llms-full.txt'), 'utf8');
  assert.equal(actual.split('\n')[2], sourceNote(version), `site/llms-full.txt must be for version ${version}`);
  assert.equal(actual, llmsFullContent(version, ...sources(root)),
    'site/llms-full.txt is stale; run node scripts/generate-llms.mjs');
}
