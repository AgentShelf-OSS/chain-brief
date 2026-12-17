// The CLI owns call identity, shortest paths, classifications and totals.
// This adapter only prepares a display index. In particular it never matches names.
const fail = () => {
  throw new Error(
    'Unsupported export. Open a schema 1 method report from chain-brief brief FILE --symbol Class.method --json.',
  )
}
const text = (v) => typeof v === 'string' && v.length > 0
const count = (v) => Number.isSafeInteger(v) && v >= 0
const site = (v) => !!v && text(v.path) && count(v.line) && v.line > 0

export function toModel(x, cost) {
  if (
    x?.schema !== 1 ||
    !site(x) ||
    !text(x.symbol) ||
    !Array.isArray(x.calls) ||
    !x.calls.every(site) ||
    !count(x.testFiles) ||
    !count(x.fileReach?.tests)
  )
    fail()
  const legacy = x.nodes === undefined
  const root = legacy ? '@root' : x.root
  const nodes = new Map(),
    incoming = new Map(),
    outgoing = new Map(),
    links = []
  const add = (n) => {
    if (!text(n.id) || nodes.has(n.id)) fail()
    nodes.set(n.id, n)
    incoming.set(n.id, [])
    outgoing.set(n.id, [])
  }
  const connect = (e) => {
    if (!nodes.has(e.from) || !nodes.has(e.to)) fail()
    incoming.get(e.to).push(e)
    outgoing.get(e.from).push(e)
    links.push(e)
  }
  if (legacy) {
    add({ id: root, path: x.path, line: x.line, name: x.symbol, hops: 0 })
  } else {
    if (
      !Array.isArray(x.nodes) ||
      !Array.isArray(x.links) ||
      !count(x.counts?.tests) ||
      !count(x.counts?.callers) ||
      !count(x.counts?.files)
    )
      fail()
    for (const n of x.nodes) {
      if (!site(n) || !text(n.name) || !count(n.hops)) fail()
      add(n)
    }
    if (
      !nodes.has(root) ||
      nodes.has('@repo') ||
      nodes.has('@file') ||
      nodes.get(root).path !== x.path ||
      nodes.get(root).line !== x.line
    )
      fail()
    for (const e of x.links) {
      if (
        !site(e) ||
        e.type !== 'call' ||
        e.confidence !== 'resolved' ||
        !['tree', 'shared', 'cycle'].includes(e.reference)
      )
        fail()
      connect(e)
    }
  }
  const witness = (id) => {
    const seen = new Set(),
      path = []
    while (nodes.has(id) && !seen.has(id)) {
      seen.add(id)
      const n = nodes.get(id)
      const edge = outgoing.get(id).find((e) => e.reference === 'tree')
      path.push({ ...n, line: edge?.line ?? n.line, edge })
      if (!edge) break
      id = edge.to
    }
    return path
  }

  // File and candidate IDs occupy a separate display namespace.
  const extra = new Map()
  const side = (id, item) => {
    if (nodes.has(id)) fail()
    extra.set(id, { ...item, id })
    return id
  }
  const fileId = (path) =>
    path === x.path ? root : side('@file/' + path, { path, name: path, kind: 'import' })
  const imports = [],
    annotations = []
  for (const i of x.imports ?? []) {
    if (!text(i?.from) || !text(i.to)) fail()
    imports.push({ type: 'import', from: fileId(i.from), to: fileId(i.to), path: i.from, destination: i.to })
  }
  function note(type, items) {
    if (!Array.isArray(items)) fail()
    items.forEach((value, i) => {
      if (!site(value)) fail()
      const name = value.name || value.callerHint || value.path
      if (!text(name)) fail()
      const from = side('@' + type + '/' + i, { ...value, kind: type, name })
      annotations.push({ from, to: root, type, path: value.path, line: value.line })
    })
  }
  note('uncertain', x.uncertain ?? [])
  let twins = x.untouchedTwins ?? []
  if (cost) {
    if (cost.schema !== 1 || !Array.isArray(cost.changedSymbols)) fail()
    const matches = cost.changedSymbols.filter(
      (row) => row?.afterSymbol?.id === root && row.path === x.path && row.line === x.line,
    )
    if (matches.length !== 1)
      throw new Error(
        'Open a cost report for the same method, file and line. Regenerate both exports from the same checkout.',
      )
    twins = matches[0].untouchedTwins
  }
  if (!Array.isArray(twins) || twins.some((t) => !Number.isFinite(t?.similarity))) fail()
  note('similarity', twins)
  if (legacy) note('site', x.calls)
  return {
    root,
    nodes,
    links,
    incoming,
    outgoing,
    extra,
    imports,
    annotations,
    witness,
    legacy,
    cost,
    counts: legacy ? { callers: null, tests: null, files: null } : x.counts,
    testSites: x.calls.filter((c) => c.test),
    testFiles: x.testFiles,
    fileReach: x.fileReach,
    coverage: 'unknown',
    truncated: !!x.truncated,
    raw: x,
  }
}

// Expand only reachable branches. An alternate parent may expose a shared node
// even while its shortest-path parent is folded. Never recurse around a cycle.
export function project(m, expanded, filters, limit = 24) {
  const visible = new Map([[m.root, m.nodes.get(m.root)]])
  const parents = new Map(),
    links = []
  let more = false
  function reveal(e) {
    if (!visible.has(e.from)) {
      if (visible.size >= limit) {
        more = true
        return
      }
      visible.set(e.from, m.nodes.get(e.from) ?? m.extra.get(e.from))
      parents.set(e.from, e.to)
    }
    links.push(e)
  }
  if (filters.has('call')) {
    for (const id of visible.keys()) {
      if (id === m.root || expanded.has(id)) {
        for (const e of m.incoming.get(id)) reveal(e)
      }
    }
  }
  if (filters.has('import')) {
    // Breadth first avoids a dangling import when a file is beyond the viewport cap.
    const byFile = new Map()
    for (const e of m.imports) {
      if (!byFile.has(e.to)) byFile.set(e.to, [])
      byFile.get(e.to).push(e)
    }
    for (const id of visible.keys()) for (const e of byFile.get(id) ?? []) reveal(e)
  }
  for (const e of m.annotations) {
    if (filters.has(e.type === 'site' ? 'call' : e.type)) reveal(e)
  }
  return { nodes: [...visible.values()], links, parents, more }
}
