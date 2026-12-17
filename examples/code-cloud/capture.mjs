// Capture only synthetic evidence. Run with a local binary as the first argument.
import { execFileSync } from 'node:child_process'
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { resolve, join } from 'node:path'
import assert from 'node:assert/strict'

const binary = process.argv[2] ? resolve(process.argv[2]) : 'chain-brief'
const cwd = mkdtempSync(join(tmpdir(), 'code-cloud-'))
const git = (...args) =>
  execFileSync(
    'git',
    [
      '-c',
      'core.hooksPath=/dev/null',
      '-c',
      'user.name=Demo',
      '-c',
      'user.email=demo@example.invalid',
      '-c',
      'commit.gpgSign=false',
      ...args,
    ],
    { cwd },
  )
const files = {
  'cart.ts': `export class Cart {
  total(items: number[]) {
    return items.reduce((sum, item) => sum + item, 0)
  }
}`,
  'shop.ts': `import { Cart } from './cart'

export function checkout() {
  const cart = new Cart()
  cart.total([])
  if (needsReview) recheck()
}
function recheck() {
  checkout()
}
export function preview() {
  return new Cart().total([])
}
export function receipt() {
  return new Cart().total([])
}`,
  'checkout.spec.ts': `import { checkout, preview } from './shop'
it('compares the quoted total', () => {
  checkout()
  preview()
})
it('rechecks a cart', () => checkout())`,
  'receipt.spec.ts': `import { receipt } from './shop'
it('sends the receipt', () => receipt())`,
  'cart.spec.ts': `import { Cart } from './cart'
it('can be empty', () => new Cart().total([]))`,
  'bridge.ts': `import { Cart } from './cart'
export function quote(gateway: unknown) {
  return gateway.total([])
}`,
}
try {
  git('init', '-q')
  for (const [name, body] of Object.entries(files)) writeFileSync(join(cwd, name), body + '\n')
  git('add', '.')
  git('commit', '-qm', 'Synthetic shop')
  const text = execFileSync(binary, ['brief', 'cart.ts', '--symbol', 'Cart.total', '--json'], {
    cwd,
    encoding: 'utf8',
  })
  const json = JSON.parse(text)
  assert.equal(json.symbol, 'Cart.total')
  assert.equal(json.counts.tests, 4)
  assert.ok(json.links.some((edge) => edge.reference === 'cycle'))
  assert.ok(json.links.some((edge) => edge.reference === 'shared'))
  writeFileSync(new URL('sample.json', import.meta.url), text)
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
