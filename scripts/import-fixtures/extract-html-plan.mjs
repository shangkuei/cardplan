#!/usr/bin/env node
// Extract the cards of a plan page whose cards are hard-coded in its HTML,
// into structured JSON.
//
// Usage:
//   node scripts/import-fixtures/extract-html-plan.mjs [--check] [dir]
//
// dir defaults to fixtures/import/html-plan. Reads dir/index.html and
// dir/source.json; writes dir/cards.json. With --check, writes nothing and
// exits 1 if dir/cards.json differs from what would be written.
//
// The page's main script declares STATES, STATE_WORD, ITEMS, MILESTONES and
// DECISIONS as plain literals before any DOM code. Only that prefix is
// evaluated, in an empty vm context with no globals, so the snapshot's code
// never touches the host. The per-card prompts live in
// <script type="text/plain" id="prompt-X"> blocks and the shared opening
// text in <script type="text/plain" id="common-template">.

import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import vm from 'node:vm'

const args = process.argv.slice(2)
const check = args.includes('--check')
const dir = args.find((a) => !a.startsWith('--')) ?? 'fixtures/import/html-plan'

const html = readFileSync(join(dir, 'index.html'), 'utf8')
const source = JSON.parse(readFileSync(join(dir, 'source.json'), 'utf8'))

function fail(message) {
  console.error(`extract-html-plan: ${message}`)
  process.exit(2)
}

// Text blocks: <script type="text/plain" id="...">text</script>
const blocks = new Map()
const blockPattern = /<script type="text\/plain" id="([^"]+)">([\s\S]*?)<\/script>/g
for (const match of html.matchAll(blockPattern)) {
  if (blocks.has(match[1])) fail(`duplicate text block ${match[1]}`)
  blocks.set(match[1], match[2])
}
if (!blocks.has('common-template')) fail('no common-template block')

// The main script: the first <script> without attributes.
const main = /<script>([\s\S]*?)<\/script>/.exec(html)
if (!main) fail('no main script')
const end = main[1].indexOf('const state = {}')
if (end < 0) fail('main script has no "const state = {}" marker')
const declarations = main[1].slice(0, end)

const context = vm.createContext(Object.create(null))
const literals = vm.runInContext(
  `${declarations}\n;({ STATES, STATE_WORD, ITEMS, MILESTONES, DECISIONS })`,
  context,
  { timeout: 1000 },
)
// Round-trip through JSON so nothing from the vm context leaks out.
const { STATES, STATE_WORD, ITEMS, MILESTONES, DECISIONS } = JSON.parse(JSON.stringify(literals))

const items = ITEMS.map((item) => {
  const prompt = blocks.get(`prompt-${item.code}`)
  if (prompt === undefined) fail(`no prompt block for item ${item.code}`)
  return { ...item, prompt }
})
const used = new Set(['common-template', ...items.map((item) => `prompt-${item.code}`)])
const unused = [...blocks.keys()].filter((id) => !used.has(id))
if (unused.length) fail(`text blocks not tied to an item: ${unused.join(', ')}`)

const decisions = DECISIONS.map(([code, question, recommendation, owner]) => ({
  code,
  question,
  recommendation,
  owner,
}))

const output = {
  source,
  states: STATES,
  stateWords: STATE_WORD,
  commonTemplate: blocks.get('common-template'),
  items,
  milestones: MILESTONES,
  decisions,
}
const text = JSON.stringify(output, null, 2) + '\n'
const target = join(dir, 'cards.json')

if (check) {
  let current = ''
  try {
    current = readFileSync(target, 'utf8')
  } catch {
    // missing: falls through to the mismatch below
  }
  if (current !== text) {
    console.error(`extract-html-plan: ${target} is out of date; rerun without --check`)
    process.exit(1)
  }
  console.log(`extract-html-plan: ${target} is up to date (${items.length} items)`)
} else {
  writeFileSync(target, text)
  console.log(`extract-html-plan: wrote ${target} (${items.length} items, ${MILESTONES.length} milestones, ${decisions.length} decisions)`)
}
