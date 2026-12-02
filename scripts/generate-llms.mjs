import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { generateLlmsFull } from './llms-content.mjs';
import { cliVersion } from './site-version.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const cli = readFileSync(join(root, 'cleancodeshit'), 'utf8');
  generateLlmsFull(root, cliVersion(cli));
  console.log('Generated site/llms-full.txt.');
}
