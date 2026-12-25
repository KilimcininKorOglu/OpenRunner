// Records what the hashFiles script finds. Usage:
//   node probe.js <hashFiles/index.js> <cases.json> <results.json>
// Each case gets a new workspace with the files of its tree. In the patterns
// and the lines `<root>` stands for the workspace, `<ROOT>` for its upper
// case, `<root/>` for its form with slashes, `<rooted>` for it without the
// drive, and `<drive>` for the letter of the drive. The home directory is
// `sub` of the workspace. The `::debug::` lines of the script are left out.
'use strict'

const {spawnSync, execFileSync} = require('child_process')
const fs = require('fs')
const os = require('os')
const path = require('path')

const [script, casesFile, resultsFile] = process.argv.slice(2).map(x => path.resolve(x))

function makeEntry(root, name, value) {
  const target = path.join(root, name)
  if (name.endsWith('/')) {
    fs.mkdirSync(target, {recursive: true})
    return
  }
  fs.mkdirSync(path.dirname(target), {recursive: true})
  if (typeof value === 'string') {
    fs.writeFileSync(target, value)
  } else if (value.type === 'junction') {
    execFileSync('cmd', ['/c', 'mklink', '/J', target, path.join(root, value.link)])
  } else {
    fs.symlinkSync(path.join(root, value.link), target, value.type)
  }
}

function tokens(root) {
  const rooted = root.replace(/^[A-Za-z]:/, '')
  return [
    ['<root/>', root.replace(/\\/g, '/')],
    ['<root>', root],
    ['<ROOT>', root.toUpperCase()],
    ['<rooted>', rooted],
    ['<drive>', root[0]]
  ]
}

function fill(text, root) {
  return tokens(root).reduce((all, [token, value]) => all.split(token).join(value), text)
}

function mark(text, root) {
  return tokens(root)
    .filter(([token]) => token !== '<drive>')
    .reduce((all, [token, value]) => all.split(value).join(token), text)
}

function run(trees, item) {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'hash-')))
  const root = path.join(base, 'work')
  fs.mkdirSync(root)
  try {
    for (const [name, value] of Object.entries(trees[item.tree])) {
      makeEntry(root, name, value)
    }
    const env = {...process.env, patterns: item.patterns.map(x => fill(x, root)).join(os.EOL)}
    env.HOME = env.USERPROFILE = path.join(root, 'sub')
    if (item.follow) {
      env.followSymbolicLinks = 'true'
    }
    const ran = spawnSync(process.execPath, [script], {cwd: root, env, encoding: 'utf8'})
    const hash = /__OUTPUT__(.*)__OUTPUT__/.exec(ran.stderr)
    const lines = ran.stdout.split(/\r?\n/)
    const start = lines.findIndex(x => x.startsWith('Match Pattern: ')) + item.patterns.length
    const found = lines.slice(start).filter(x => x && !x.startsWith('::debug::'))
    return {
      ...item,
      lines: found.map(x => mark(x, root)),
      hash: hash ? hash[1] : null,
      exit: ran.status
    }
  } finally {
    fs.rmSync(base, {recursive: true, force: true})
  }
}

const {trees, cases} = JSON.parse(fs.readFileSync(casesFile, 'utf8'))
const results = cases.map(item => JSON.stringify(run(trees, item)))
fs.writeFileSync(resultsFile, `{"trees":${JSON.stringify(trees)},\n"cases":[\n${results.join(',\n')}\n]}\n`)
