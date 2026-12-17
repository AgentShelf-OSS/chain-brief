import { toModel, project } from './model.mjs'
import sample from './sample.json' with { type: 'json' }

const $ = (id) => document.getElementById(id)
const el = (tag, value, name) => {
  const e = document.createElement(tag)
  if (name) e.className = name
  if (value != null) e.textContent = value
  return e
}
const button = (label, click) => {
  const e = el('button', label)
  e.onclick = click
  return e
}
const colors = {
  root: 'lime',
  call: 'blue',
  indirect: 'violet',
  test: 'gold',
  uncertain: 'pink',
  import: 'violet',
  similarity: 'gold',
  site: 'blue',
}
const labels = {
  root: 'Target method',
  call: 'Direct call',
  indirect: 'Indirect call',
  test: 'Test block',
  uncertain: 'Uncertain',
  import: 'File import',
  similarity: 'Similarity',
  site: 'Direct site',
}
const leaves = {
  test: 'Test evidence',
  entry: 'Entry point',
  external: 'External boundary',
  unresolved: 'Unresolved receiver',
  'no-known-caller': 'No known caller',
  limit: 'Traversal limit',
}
const color = (k) => 'var(--' + colors[k] + ')'
const locationOf = (n) => n.path + (n.line ? ' · ' + n.line : '')
const nameOf = (n) => (n.test && n.testBlock !== false ? locationOf(n) : String(n.name))
const kindName = (n) => (n.test && n.testBlock !== true ? 'Test evidence' : labels[kind(n)])
const amount = (n, label) => n + ' ' + label + (n === 1 ? '' : 's')
const shortName = (n) => n.path.split('/').at(-1)
let model, graph, active, workspace, expanded, filters, history, zoom, windowLimit
const kind = (n) =>
  n.kind ?? (n.id === model.root ? 'root' : n.test ? 'test' : n.hops > 1 ? 'indirect' : 'call')
const children = (id) => (model.incoming.get(id) ?? []).filter((l) => l.reference !== 'cycle')
const branch = (id) => id !== model.root && children(id).length
const node = (id) => model.nodes.get(id) ?? model.extra.get(id)

function load(data, title, cost) {
  model = toModel(data, cost)
  workspace = title
  expanded = new Set()
  filters = new Set(['call', 'uncertain'])
  if (cost) filters.add('similarity')
  if (data === sample && $('view').clientWidth >= 800) {
    const first = data.directCallers.find((id) => branch(id))
    if (first) expanded.add(first)
  }
  history = []
  active = model.root
  zoom = 1
  windowLimit = 24
  $('alert').hidden = true
  $('method').replaceChildren(document.createTextNode(data.symbol), el('span', '()'))
  const c = model.counts
  $('totals').replaceChildren()
  for (const [value, label] of [
    [c.callers, 'callers'],
    [c.tests, 'test nodes'],
    [c.files, 'files'],
    [data.unresolved, 'uncertain'],
  ]) {
    const metric = el('span')
    metric.append(el('b', value ?? '—'), label)
    $('totals').append(metric)
  }
  const notes = []
  if (model.truncated)
    notes.push('Partial graph · ' + (data.reasons ?? []).join(', ') + ' · ' + (c.omitted ?? 0) + ' omitted')
  if (cost)
    notes.push(
      'Comparison attached · ' +
        (cost.incomplete ? 'partial results · ' : '') +
        'Verify both exports came from the same checkout.',
    )
  if (data.skipped?.length) notes.push(data.skipped.length + ' skipped files')
  if (model.legacy) notes.push('Direct sites only. Run a current method brief to see indirect paths.')
  if (!c.tests) notes.push('No confirmed test path in this export. Coverage remains unknown.')
  $('warning').hidden = !notes.length
  $('warning').textContent = notes.join('  ·  ')
  draw()
}

function navigate(id, remember = true) {
  if (remember && id !== active) history.push(active)
  active = id
  for (const hop of model.witness(id)) if (branch(hop.id)) expanded.add(hop.id)
  draw()
  const target = document.querySelector('.node.selected')
  target?.focus({ preventScroll: true })
  const box = target?.getBoundingClientRect()
  const view = $('view').getBoundingClientRect()
  if (
    box &&
    (box.left < view.left || box.right > view.right || box.top < view.top || box.bottom > view.bottom)
  ) {
    target.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  }
}
function goBack() {
  navigate(history.pop() ?? model.root, false)
}
$('back').onclick = goBack
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') goBack()
})
function syncVisibility() {
  document.body.classList.toggle('paused', document.hidden)
}
document.addEventListener('visibilitychange', syncVisibility)
syncVisibility()

function menu() {
  const root = node(model.root)
  const crumb = $('crumbs')
  crumb.replaceChildren()
  function add(label, id) {
    if (crumb.childElementCount) crumb.append(' / ')
    crumb.append(button(label, () => navigate(id)))
  }
  add(workspace, '@repo')
  add(root.path, '@file')
  add(root.name, root.id)
  if (model.nodes.has(active)) {
    for (const n of model.witness(active).slice(0, -1).reverse()) add(nameOf(n), n.id)
  } else if (model.extra.has(active)) add(nameOf(node(active)), active)
  $('back').disabled = !history.length && active === model.root
  $('filters').replaceChildren()
  for (const [key, label] of [
    ['call', 'Calls'],
    ['import', 'Imports'],
    ['uncertain', 'Uncertain'],
    ['similarity', 'Similar'],
  ]) {
    const option = button(label, () => {
      if (!filters.delete(key)) filters.add(key)
      draw()
      document.querySelector('[data-filter=' + key + ']').focus()
    })
    option.style.setProperty('--color', color(key))
    option.dataset.filter = key
    option.disabled =
      key === 'import'
        ? !model.imports.length
        : key !== 'call' && !model.annotations.some((e) => e.type === key)
    option.setAttribute('aria-pressed', filters.has(key))
    $('filters').append(option)
  }
}

function details() {
  const d = $('detail'),
    x = model.raw
  d.replaceChildren()
  d.scrollTop = 0
  const info = (value) => d.append(el('p', value))
  const action = (label, id) => d.append(button(label, () => navigate(id)))
  if (active === '@repo' || active === '@file') {
    const repo = active === '@repo'
    d.append(el('h2', repo ? workspace : x.path))
    info(repo ? 'Files represented in this method report' : 'Method in this export')
    if (repo) {
      const seen = new Set()
      for (const n of graph.nodes) {
        if (seen.has(n.path)) continue
        seen.add(n.path)
        action(n.path, n.id === model.root ? '@file' : n.id)
      }
    } else {
      action(x.symbol + ' · ' + x.line, model.root)
      info(
        'File reach · ' +
          amount(x.fileReach.files, 'source file') +
          ' and ' +
          amount(x.fileReach.tests, 'test file') +
          '.',
      )
      info((x.nearestFileTests ?? []).join(' · '))
    }
    return
  }
  const n = node(active),
    k = kind(n)
  d.style.setProperty('--color', color(k))
  d.append(
    el('label', kindName(n)),
    el('h2', n.test && n.testBlock !== false ? shortName(n) : n.name),
    el('small', locationOf(n)),
  )
  if (k === 'root') {
    info(
      amount(x.sourceCalls, 'direct source call') +
        ' · ' +
        amount(x.testCalls, 'direct test call') +
        ' in ' +
        amount(x.testFiles, 'test file') +
        '.',
    )
    if (x.counts?.testBlocks != null)
      info(
        'Test evidence · ' +
          amount(x.counts.testBlocks, 'test block') +
          ' and ' +
          amount(x.counts.otherTestNodes, 'other test-file node') +
          '.',
      )
    info(
      'File reach · ' +
        amount(x.fileReach.files, 'source file') +
        ' and ' +
        amount(x.fileReach.tests, 'test file') +
        '.',
    )
    if (x.limits) d.append(el('p', 'Limits · ' + x.limits.depth + ' hops / ' + x.limits.nodes + ' nodes'))
    if (n.leaf) info(leaves[n.leaf])
    else info('Select a caller to trace its path to the target.')
    if (model.cost && !model.annotations.some((a) => a.type === 'similarity'))
      info('No similar methods reported for this change.')
  } else if (k === 'import') {
    for (const i of model.imports.filter((l) => l.from === n.id))
      action('Imports ' + i.destination + ' · file evidence only', i.to)
  } else if (k === 'uncertain') {
    info(n.confidence + ' · ' + n.reason)
    info('Excluded from resolved paths.')
  } else if (k === 'similarity') {
    info(n.similarity + '% structural similarity. Review independently of the call graph.')
  } else if (k === 'site') {
    info(n.evidence)
  } else {
    info(
      n.hops +
        ' ' +
        (n.hops === 1 ? 'hop' : 'hops') +
        ' to target' +
        (leaves[n.leaf] ? ' · ' + leaves[n.leaf] : ''),
    )
    if (branch(active)) {
      d.append(
        button(expanded.has(active) ? 'Collapse branch' : 'Expand branch', () => {
          if (!expanded.delete(active)) expanded.add(active)
          draw()
        }),
      )
    }
    for (const step of model.witness(active)) {
      const e = step.edge
      const why = e ? ' → calls ' + node(e.to).name + ' · ' + e.confidence + ' · ' + e.evidence : ' · target'
      action(locationOf(step) + why, step.id)
    }
    for (const e of model.outgoing.get(active)) {
      if (e.reference !== 'tree')
        action(
          e.reference +
            ' · ' +
            locationOf(e) +
            ' → ' +
            node(e.to).name +
            ' · ' +
            e.confidence +
            ' · ' +
            e.evidence,
          e.to,
        )
    }
  }
}

// Split sibling subtrees between two banks. Allocate a full row per leaf,
// keeping siblings apart even with repeated paths, then center their parent.
function layout() {
  const cw = $('view').clientWidth,
    ch = $('view').clientHeight
  const pos = new Map(),
    root = model.root
  const row = 105,
    step = 158
  if (cw < 760 && zoom <= 1) {
    const items = graph.nodes.slice(1)
    const rows = Math.ceil(items.length / 2) + 1
    const w = Math.max(306, cw),
      h = Math.max(ch, rows * row + 62)
    pos.set(root, [w / 2, 52])
    items.forEach((n, i) =>
      pos.set(n.id, [w * (i % 2 ? 0.75 : 0.25), 52 + ((Math.floor(i / 2) + 1) * (h - 70)) / rows]),
    )
    return { pos, w, h }
  }
  const kids = new Map(graph.nodes.map((n) => [n.id, []]))
  for (const [from, to] of graph.parents) kids.get(to).push(from)
  const weights = new Map()
  for (const n of [...graph.nodes].reverse()) {
    weights.set(
      n.id,
      Math.max(
        1,
        kids.get(n.id).reduce((sum, id) => sum + weights.get(id), 0),
      ),
    )
  }
  let depth = 0
  const sides = [0, 0]
  function arrange(id, level, offset, side) {
    depth = Math.max(depth, level)
    pos.set(id, [level * (side ? 1 : -1), offset + weights.get(id) / 2, side])
    for (const child of kids.get(id)) {
      arrange(child, level + 1, offset, side)
      offset += weights.get(child)
    }
  }
  const bySize = kids.get(root).sort((a, b) => weights.get(b) - weights.get(a))
  for (const id of bySize) {
    const side = +(sides[0] > sides[1])
    arrange(id, 1, sides[side], side)
    sides[side] += weights.get(id)
  }
  const w = Math.max(cw, (depth * 2 + 1) * step) * zoom
  const h = Math.max(ch, Math.max(...sides) * row + 60) * zoom
  for (const [id, [x, y, side]] of pos) {
    pos.set(id, [w / 2 + (x * (w - 166)) / (2 * Math.max(1, depth)), ((h - 56) * y) / sides[side] + 6])
  }
  pos.set(root, [w / 2, h / 2 - 20])
  return { w, h, pos }
}

function svg(tag, attrs, container) {
  const e = document.createElementNS('http://www.w3.org/2000/svg', tag)
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v)
  container.append(e)
  return e
}

function renderMap() {
  const space = $('space')
  space.replaceChildren()
  const { w, h, pos } = layout()
  space.style.width = w + 'px'
  space.style.height = h + 'px'
  $('out').disabled = zoom <= 1
  $('in').disabled = zoom >= 2
  const scene = svg('svg', { width: w, height: h, 'aria-hidden': true }, space)
  const place = (id) => [pos.get(id)[0], pos.get(id)[1] - 27]
  const [cx, cy] = place(model.root)
  // Keep the selected method in view when a wide branch opens.
  if (active === model.root && w > $('view').clientWidth)
    $('view').scrollLeft = cx - $('view').clientWidth / 2
  for (const r of [72, 138, 204, 270, 336]) {
    svg(
      'circle',
      {
        cx,
        cy,
        r,
        fill: 'none',
        stroke: '#4797ac',
        opacity: 0.17,
        'stroke-dasharray': r % 4 ? '2 6' : '1 1',
      },
      scene,
    )
  }
  for (const link of graph.links) {
    const [x, y] = place(link.from),
      [a, b] = place(link.to)
    const cycle = link.reference === 'cycle',
      shared = link.reference === 'shared'
    const arc = cycle ? -90 : shared ? 68 : Math.sign(y - b) * Math.min(36, Math.abs(a - x) / 4)
    const d =
      link.from === link.to
        ? 'M' + x + ' ' + y + 'c-80 -56 80 -56 0 0'
        : 'M' +
          x +
          ' ' +
          y +
          ' Q' +
          ((x + a) / 2 + Math.sign(b - y) * Math.min(Math.abs(arc), 45)) +
          ' ' +
          ((y + b) / 2 + arc) +
          ' ' +
          a +
          ' ' +
          b
    const tone = cycle
      ? 'violet'
      : shared
        ? 'blue'
        : link.type !== 'call'
          ? colors[link.type]
          : node(link.from).test
            ? 'gold'
            : link.to === model.root
              ? 'blue'
              : 'violet'
    const stroke = 'var(--' + tone + ')'
    const dash =
      { import: '7 6', uncertain: '2 6', similarity: '8 4 2 4' }[link.type] ??
      (cycle ? '4 4' : shared ? '9 3' : link.to === model.root ? 'none' : '2 3')
    const draw = (width, opacity, attrs) =>
      svg('path', { d, stroke, fill: 'none', 'stroke-width': width, opacity, ...attrs }, scene)
    draw(8, 0.045)
    draw(1.6, 0.68, { 'stroke-dasharray': dash })
    if (link.type === 'call') {
      const p = draw(3, 0.95, { class: 'flow', pathLength: 100 })
      p.style.animationDelay = (-(x + y) % 3) + 's'
    }
  }
  for (const n of graph.nodes) {
    const k = kind(n),
      [x, y] = pos.get(n.id)
    const b = button('', () => {
      if (branch(n.id) && expanded.has(n.id) && n.id === active) {
        expanded.delete(n.id)
        draw()
        document.querySelector('.node.selected')?.focus()
      } else navigate(n.id)
    })
    b.className = 'node' + (n.id === active ? ' selected' : '')
    b.dataset.kind = k
    b.style.setProperty('--color', color(k))
    b.style.left = x + 'px'
    b.style.top = y + 'px'
    b.title = nameOf(n) + ' · ' + kindName(n) + ' · ' + locationOf(n)
    b.setAttribute('aria-label', b.title)
    const label = el('span', null, 'label')
    label.append(el('b', n.test && n.testBlock !== false ? shortName(n) : n.name))
    const refs = (model.outgoing.get(n.id) ?? []).map((e) => e.reference)
    const meta = n.test
      ? 'Test · L' + n.line
      : k === 'root'
        ? 'Target'
        : n.kind
          ? kindName(n)
          : shortName(n) + ':' + n.line
    label.append(el('small', meta))
    b.append(el('span', null, 'orb'), label)
    const badges = []
    if (refs.includes('cycle')) badges.push('↻')
    if (refs.includes('shared')) badges.push('⑂')
    if (branch(n.id)) badges.push(expanded.has(n.id) ? '−' : '+' + branch(n.id))
    if (badges.length) b.append(el('span', badges.join(' '), 'badge'))
    space.append(b)
  }
  $('usage').textContent =
    graph.nodes.length +
    ' / ' +
    (model.nodes.size + model.extra.size) +
    ' nodes' +
    (graph.more ? ' · capped' : '')
}

function draw() {
  graph = project(model, expanded, filters, windowLimit)
  if (!['@repo', '@file'].includes(active) && !graph.nodes.some((n) => n.id === active)) active = model.root
  menu()
  renderMap()
  details()
  $('list').replaceChildren()
  $('shown').textContent = graph.nodes.length
  for (const n of graph.nodes) {
    const k = kind(n)
    const b = button('', () => navigate(n.id))
    b.className = 'item' + (n.id === active ? ' selected' : '')
    b.style.setProperty('--color', color(k))
    b.append(
      el('i', k === 'test' ? '◆' : k === 'uncertain' ? '?' : k === 'import' ? '↗' : '●'),
      el('span', nameOf(n)),
      el('small', kindName(n)),
    )
    $('list').append(b)
  }
  if (graph.more)
    $('list').append(
      button('Show 24 more nodes', () => {
        windowLimit += 24
        draw()
      }),
    )
}
$('collapse').onclick = () => {
  expanded.clear()
  windowLimit = 24
  draw()
}
$('expand').onclick = () => {
  filters.add('call')
  expanded = new Set(model.nodes.keys())
  draw()
}
$('fit').onclick = () => {
  zoom = 1
  renderMap()
}
$('out').onclick = () => {
  zoom = Math.max(1, zoom - 0.25)
  renderMap()
}
$('in').onclick = () => {
  zoom = Math.min(2, zoom + 0.25)
  renderMap()
}
$('open').onclick = () => $('picker').click()
$('demo').onclick = () => load(sample, 'Sample shop')
$('picker').onchange = async (e) => {
  const file = e.target.files[0]
  if (!file) return
  e.target.value = ''
  try {
    if (file.size > 16 * 1024 * 1024)
      throw new Error('Choose an export under 16 MiB. Reduce --nodes if needed.')
    const data = JSON.parse(await file.text())
    if (Array.isArray(data?.changedSymbols)) load(model.raw, workspace, data)
    else load(data, 'Local repository')
  } catch (err) {
    $('alert').textContent =
      err instanceof SyntaxError ? 'Invalid JSON. Open a method brief exported with --json.' : err.message
    $('alert').hidden = false
  }
}
load(sample, 'Sample shop')
new ResizeObserver(renderMap).observe($('view'))
