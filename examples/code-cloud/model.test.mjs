import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { toModel, project } from './model.mjs'

const legacy = {
  schema: 1,
  path: 'store.ts',
  symbol: 'Store.save',
  line: 2,
  testCalls: 2,
  testFiles: 1,
  sourceCalls: 0,
  sourceFiles: 0,
  calls: [3, 6].map((line) => ({
    path: 'save.spec.ts',
    line,
    test: true,
    evidence: 'typed binding',
  })),
  fileReach: { files: 4, tests: 9 },
  skipped: [],
  unresolved: 1,
}

test('two sites in one test file stay separate from broad file reach', () => {
  const m = toModel(legacy)
  assert.deepEqual(
    m.testSites.map((s) => s.line),
    [3, 6],
  )
  assert.equal(m.testFiles, 1)
  assert.equal(m.fileReach.tests, 9)
  assert.equal(m.counts.tests, null, 'no test path count in legacy exports')
  assert.equal(m.coverage, 'unknown')
})

test('invalid input reports how to produce a method export', () => {
  for (const data of [null, { ...legacy, schema: 42 }, {}, { ...legacy, nodes: [{}] }]) {
    assert.throws(() => toModel(data), /brief.+--symbol.+--json/)
  }
})

const sample = () => JSON.parse(readFileSync(new URL('sample.json', import.meta.url)))

test('the CLI is authoritative through expansion, collapse and filtering', () => {
  const x = sample(),
    m = toModel(x)
  const folded = project(m, new Set(), new Set(['call']))
  assert.equal(folded.nodes.length, x.directCallers.length + 1)
  const open = project(m, new Set(m.nodes.keys()), new Set(['call']))
  assert.deepEqual(new Set(open.nodes.map((n) => n.id)), new Set(x.nodes.map((n) => n.id)))
  assert.equal(open.links.length, x.links.length)
  assert.equal(open.nodes.filter((n) => n.test).length, x.counts.tests)
  assert.ok(open.links.some((l) => l.reference === 'cycle'))
  assert.ok(open.links.some((l) => l.reference === 'shared'))
  for (const chain of x.testPaths) {
    assert.deepEqual(
      m.witness(chain.steps[0].id).map((n) => n.id),
      chain.steps.map((s) => s.id),
    )
    assert.deepEqual(
      m.witness(chain.steps[0].id).map((n) => n.line),
      chain.steps.map((s) => s.line),
    )
  }
  const fileOnly = project(m, new Set(), new Set(['import']))
  assert.ok(fileOnly.nodes.length > 1)
  assert.ok(fileOnly.links.every((link) => link.type === 'import'))
  assert.deepEqual(m.counts, x.counts)
  assert.equal(project(m, new Set(), new Set()).nodes.length, 1)
})

test('a shared leaf can still be reached under its second parent', () => {
  const x = sample()
  const edge = x.links.find((e) => e.reference === 'shared')
  const open = project(toModel(x), new Set([edge.to]), new Set(['call']))
  assert.ok(open.nodes.some((n) => n.id === edge.from))
})

test('similarity and uncertainty never create resolved edges', () => {
  const x = sample()
  const m = toModel({ ...x, untouchedTwins: [{ path: 'copy.js', line: 1, name: 'also', similarity: 92 }] })
  const extras = project(m, new Set(), new Set(['uncertain', 'similarity']))
  assert.ok(extras.links.some((l) => l.type === 'uncertain'))
  assert.ok(extras.links.some((l) => l.type === 'similarity'))
  assert.ok(!extras.links.some((l) => l.type === 'call'))
  assert.equal(m.counts.tests, x.counts.tests)
  assert.equal(m.nodes.size, x.nodes.length)
})

test('bounded projections report hidden nodes, with no invented test evidence', () => {
  const x = sample()
  const m = toModel({ ...x, truncated: true, reasons: ['depth'] })
  assert.equal(m.truncated, true)
  assert.equal(m.coverage, 'unknown')
  const visible = project(m, new Set(m.nodes.keys()), new Set(['call']), 2)
  assert.equal(visible.nodes.length, 2)
  assert.ok(visible.more)
  assert.equal(visible.links.length, 1)
  assert.throws(() => toModel({ ...x, links: [{ from: 'ghost', to: x.root }] }), /brief.+--symbol.+--json/)
})

test('a second cost export needs the same post-edit declaration identity', () => {
  const x = sample()
  const twin = { path: 'alternate.ts', line: 3, name: 'total', similarity: 95, relation: 'similarity' }
  const row = { afterSymbol: x.declaration, path: x.path, line: x.line, untouchedTwins: [twin] }
  const other = { ...row, afterSymbol: { ...x.declaration, id: 'different' } }
  const report = (entries) => ({ schema: 1, head: 'worktree', changedSymbols: entries })
  assert.throws(() => toModel(x, report([other])), /same method/)
  assert.throws(() => toModel(x, report([row, row])), /same method/)
  assert.throws(() => toModel(x, report([{ ...row, line: x.line + 1 }])), /same method/)
  const joined = toModel(x, report([row, other]))
  assert.equal(joined.annotations.filter((e) => e.type === 'similarity').length, 1)
  assert.deepEqual(joined.counts, x.counts)
})
