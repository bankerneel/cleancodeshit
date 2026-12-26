import assert from 'node:assert/strict';
import { stripLeadingPtyEof, terminalHtml } from './render.mjs';

// Synthetic transcript only. The palette codes match the renderer colors.
const porcelain = '\x1b[38;2;243;245;248m';
const yellow = '\x1b[38;2;255;200;61m';
const reset = '\x1b[0m';
const crlf = '\r\n';

const banner = [
  `${porcelain} ██████╗${reset}`,
  `${porcelain}██╔════╝${reset}`,
  `${porcelain}██║     ${reset}`,
  `${porcelain}██║     ${reset}`,
  `${porcelain}╚██████╗${reset}`,
  `${yellow} ╚═════╝${reset}`,
];
const body = [
  '',
  `${porcelain}cleancodeshit 1.3.0${reset}`,
  `${yellow}Dry run: nothing was changed.${reset}`,
  `${porcelain}Press ^D to finish.${reset}`,
];
const ordinary = [...banner, ...body].join(crlf) + crlf;
const macosEcho = '^D' + crlf + ordinary;
const gluedEcho = '^D' + ordinary;

function visibleLines(raw) {
  return terminalHtml(stripLeadingPtyEof(raw)).split('\n').map((line) => line
    .replace(/<[^>]*>/g, '')
    .replaceAll('&amp;', '&')
    .replaceAll('&lt;', '<')
    .replaceAll('&gt;', '>'));
}

assert.equal(stripLeadingPtyEof(ordinary), ordinary, 'Ordinary output must be unchanged');
assert.equal(stripLeadingPtyEof(macosEcho), ordinary, 'The macOS PTY EOF prefix must be removed');
assert.equal(stripLeadingPtyEof(gluedEcho), ordinary, 'An attached PTY EOF prefix must be removed');

for (const [label, raw] of [['ordinary', ordinary], ['macOS echo', macosEcho], ['attached echo', gluedEcho]]) {
  const first = visibleLines(raw)[0];
  assert.equal(first.trim(), '██████╗', `${label}: first visible line must be the banner, got ${JSON.stringify(first)}`);
  assert(!first.includes('^D'), `${label}: first visible line must not be a PTY EOF echo`);
}

assert.equal(visibleLines(crlf + '  ' + ordinary)[0], '   ██████╗', 'The first line must keep its indent');

const rendered = terminalHtml(stripLeadingPtyEof(macosEcho));
assert.equal(rendered.split('^D').length - 1, 1, 'Only the body ^D should remain');
assert(rendered.indexOf('^D') > rendered.indexOf('██████'), 'The body ^D must stay after the banner');

console.log('Renderer transcript check passed: the banner is first for ordinary and macOS echo output, and body ^D is preserved.');
