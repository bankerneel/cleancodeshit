// Generates one stock .cmd shim fixture with a real cmd-shim generator.
//
// Usage:
//   node generate.mjs --kind npm|pnpm --generator <installed package dir>
//     --node-path <value|-> --work <work dir> --out <output .cmd path>
//     [--program <name>]
//
// The fake target is <work>/node_modules/tool/bin/tool.js and the shim is
// <work>/bin/tool, so the relative target in the generated .cmd is always
// "..\node_modules\tool\bin\tool.js". For the npm generators the NODE_PATH
// case puts the value in the target shebang, as npm packages do; for the
// pnpm generator it is passed as the nodePath option, as pnpm does. A "-"
// node path means the plain case. cmd-shim 2.0.0 has no environment
// variable support in its shebang parsing, so callers do not generate a
// NODE_PATH case for it.
//
// With --program the target is the native program
// <work>/node_modules/<name>/<name>.exe and the shim is <work>/<name>, as npm
// writes it for a global package such as pnpm 12.

import { createRequire } from 'node:module'
import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

function arg(name) {
  const at = process.argv.indexOf(name)
  if (at < 0 || at + 1 >= process.argv.length) {
    throw new Error(`missing ${name}`)
  }
  return process.argv[at + 1]
}

const kind = arg('--kind')
const generatorDir = path.resolve(arg('--generator'))
const workDir = path.resolve(arg('--work'))
const nodePathArg = arg('--node-path')
const outPath = path.resolve(arg('--out'))
const nodePath = nodePathArg === '-' ? null : nodePathArg
const program = process.argv.includes('--program') ? arg('--program') : null

const targetDir = program === null
  ? path.join(workDir, 'node_modules', 'tool', 'bin')
  : path.join(workDir, 'node_modules', program)
const from = path.join(targetDir, program === null ? 'tool.js' : `${program}.exe`)
const to = program === null ? path.join(workDir, 'bin', 'tool') : path.join(workDir, program)
fs.mkdirSync(targetDir, { recursive: true })
fs.mkdirSync(path.dirname(to), { recursive: true })

let shebang = '#!/usr/bin/env node\n'
if (kind === 'npm' && nodePath !== null) {
  shebang = `#!/usr/bin/env NODE_PATH=${nodePath} node\n`
}
if (program === null) {
  fs.writeFileSync(from, `${shebang}console.log('tool')\n`, 'utf8')
} else {
  fs.writeFileSync(from, 'MZ not a real program', 'utf8')
}

if (kind === 'npm') {
  // cmd-shim 9.x and 4.x return a promise and ignore a callback argument,
  // while 2.x is callback-only. Support both shapes in one loader.
  const require = createRequire(path.join(generatorDir, 'package.json'))
  const cmdShim = require(generatorDir)
  await new Promise((resolve, reject) => {
    const returned = cmdShim(from, to, (error) => {
      if (error) {
        reject(error)
      } else {
        resolve()
      }
    })
    if (returned && typeof returned.then === 'function') {
      returned.then(resolve, reject)
    }
  })
} else if (kind === 'pnpm') {
  const entry = path.join(generatorDir, 'index.js')
  const mod = await import(pathToFileURL(entry).href)
  const opts = { createPwshFile: false }
  if (nodePath !== null) {
    opts.nodePath = nodePath
  }
  // @zkochan/cmd-shim 9.x is ESM with a named `cmdShim` export; 7.0.0 is
  // CommonJS whose module.exports is the function itself.
  const cmdShim = mod.cmdShim ?? mod.default?.cmdShim ?? mod.default
  await cmdShim(from, to, opts)
} else {
  throw new Error(`unknown kind ${kind}`)
}

fs.mkdirSync(path.dirname(outPath), { recursive: true })
fs.copyFileSync(`${to}.cmd`, outPath)
