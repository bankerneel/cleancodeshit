import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { extname, join } from 'node:path';

const types = {
  '.html': 'text/html; charset=utf-8', '.css': 'text/css', '.js': 'text/javascript', '.woff2': 'font/woff2',
  '.svg': 'image/svg+xml', '.png': 'image/png', '.webp': 'image/webp', '.ico': 'image/x-icon',
};
export async function serve(root) {
  const server = createServer(async (request, response) => {
    let path = new URL(request.url, 'http://x/').pathname;
    if (path.endsWith('/')) path += 'index.html';
    const file = join(root, path);
    if (path.includes('..') || !existsSync(file)) return response.writeHead(404).end();
    response.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' });
    response.end(await readFile(file));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { origin: 'http://127.0.0.1:' + server.address().port, close: () => { server.close(); server.closeAllConnections(); } };
}
export function emit(name, base64) {
  console.log('FILE_BEGIN ' + name + ' ' + base64.length);
  for (let i = 0; i < base64.length; i += 8000) console.log('FILE_DATA ' + base64.slice(i, i + 8000));
  console.log('FILE_END ' + name);
}
export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
