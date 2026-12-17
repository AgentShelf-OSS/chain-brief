const { chromium } = require(process.env.PLAYWRIGHT_CORE || 'playwright-core')
const assert = require('node:assert/strict'),
  fs = require('node:fs'),
  path = require('node:path')
const file = path.resolve(process.argv[2] || 'Code-Cloud.html')
assert.ok(fs.existsSync(file), 'build the offline page first')
;(async () => {
  const browser = await chromium.launch({
    executablePath: process.env.CHROMIUM,
    args: ['--disable-dev-shm-usage', '--disable-gpu'],
  })
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } })
    const errors = [],
      requests = []
    page.on('pageerror', (e) => errors.push(e.message))
    page.on('request', (r) => {
      if (!r.url().startsWith('file:')) requests.push(r.url())
    })
    page.setDefaultTimeout(1800)
    await page.context().setOffline(true)
    await page.goto('file://' + file)
    await page.waitForSelector('.node')
    await page.screenshot({ path: 'desktop.png', fullPage: true })
    const size = () => page.locator('.node').count()
    const get = async (q) => await page.locator(q).innerText()
    const upload = async (x) => {
      await page
        .locator('#picker')
        .setInputFiles({
          name: 'demo.json',
          mimeType: 'application/json',
          buffer: Buffer.from(JSON.stringify(x)),
        })
      await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))))
    }
    const data = JSON.parse(fs.readFileSync(path.join(__dirname, 'sample.json')))
    assert.ok((await get('#totals')).includes(String(data.counts.tests)))
    await page.locator('#expand').click()
    await page.waitForTimeout(40)
    const checkOverlap = async () =>
      assert.ok(
        await page.evaluate(() => {
          const boxes = [...document.querySelectorAll('.node')].map((n) => n.getBoundingClientRect())
          return boxes.every((r, i) =>
            boxes
              .slice(i + 1)
              .every((t) => t.x >= r.right || r.x >= t.right || t.y >= r.bottom || r.y >= t.bottom),
          )
        }),
        'node labels overlap',
      )
    await checkOverlap()
    await page.screenshot({ path: 'expanded.png', fullPage: true })
    const totals = await get('#totals')
    await page
      .getByRole('button', { name: /checkout.spec.ts.*6/ })
      .last()
      .focus()
    await page.keyboard.press('Enter')
    assert.match(await get('#detail'), /checkout.spec.ts/)
    assert.match(await get('#detail'), /cart.ts/)
    assert.match(await get('#detail'), /shop.ts/)
    await page.keyboard.press('Escape')
    await page.locator('#collapse').click()
    assert.ok((await size()) < data.nodes.length)
    await page.locator('button[data-filter=import]').click()
    await page.locator('button[data-filter=call]').click()
    assert.equal(await get('#totals'), totals)
    assert.ok(
      await page.evaluate(() => {
        Object.defineProperty(document, 'hidden', { value: true, configurable: true })
        document.dispatchEvent(new Event('visibilitychange'))
        const paused = [...document.querySelectorAll('.flow')].every(
          (el) => getComputedStyle(el).animationPlayState === 'paused',
        )
        delete document.hidden
        document.dispatchEvent(new Event('visibilitychange'))
        return paused
      }),
    )
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await page.setViewportSize({ width: 375, height: 812 })
    await page.locator('#demo').click()
    await page.screenshot({ path: 'mobile.png', fullPage: true })
    await checkOverlap()
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    assert.equal(
      await page.evaluate(() => document.getAnimations().filter((a) => a.playState === 'running').length),
      0,
    )
    await upload({ ...data, schema: 99 })
    assert.match(await get('#alert'), /--symbol/)
    await upload({
      ...data,
      symbol: '<img onerror="alert()" src=x>'.repeat(12),
      truncated: true,
      reasons: ['depth'],
    })
    assert.equal(await page.locator('img').count(), 0)
    assert.match(await get('#warning'), /depth/)
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    await upload({
      ...data,
      root: 'a',
      nodes: [{ id: 'a', path: 'cart.ts', name: 'Cart.total', line: 2, hops: 0 }],
      links: [],
      counts: { callers: 0, tests: 0, files: 1 },
      imports: [],
      uncertain: [],
      calls: [],
      sourceCalls: 0,
      testCalls: 0,
    })
    assert.match(await get('#warning'), /unknown/i)
    await upload(data)
    await upload({
      schema: 1,
      head: 'worktree',
      changedSymbols: [
        {
          afterSymbol: data.declaration,
          path: data.path,
          line: data.line,
          untouchedTwins: [{ name: 'other', line: 5, path: 'peer.ts', similarity: 91 }],
        },
      ],
    })
    await page.locator('#list button').filter({ hasText: 'other' }).click()
    assert.match(await get('#detail'), /91% structural similarity/)
    await page.setViewportSize({ width: 1440, height: 900 })
    const large = {
      ...data,
      symbol: 'Quality.check',
      nodes: [data.nodes[0]],
      links: [],
      imports: [],
      uncertain: [],
      counts: { callers: 4096, tests: 0, files: 2 },
    }
    for (let i = 1; i <= 4096; i++) {
      const id = 'n' + i
      large.nodes.push({ id, path: 'many.ts', line: i, name: 'worker' + i, hops: i === 1 ? 1 : 2 })
      large.links.push({
        from: id,
        to: i === 1 ? large.root : 'n1',
        path: 'many.ts',
        line: i,
        type: 'call',
        reference: 'tree',
        confidence: 'resolved',
        evidence: 'typed binding',
      })
    }
    const measurements = await page.evaluate(async (data) => {
      const frame = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))
      const picker = document.querySelector('#picker'),
        files = new DataTransfer()
      files.items.add(new File([JSON.stringify(data)], 'large.json', { type: 'application/json' }))
      picker.files = files.files
      const t = performance.now()
      picker.dispatchEvent(new Event('change'))
      do {
        await frame()
      } while (
        !document.querySelector('#totals').textContent.replaceAll(',', '').includes('4096') &&
        performance.now() - t < 3000
      )
      const open = performance.now() - t
      const before = document.querySelectorAll('.node').length
      const u = performance.now()
      document.querySelector('#expand').click()
      await frame()
      const expansion = performance.now() - u
      return {
        render_ms: open,
        expand_ms: expansion,
        before,
        after: document.querySelectorAll('.node').length,
      }
    }, large)
    assert.equal(measurements.before, 2)
    assert.ok(measurements.after > 2 && measurements.after <= 24)
    await checkOverlap()
    await page.locator('#collapse').click()
    assert.equal(await size(), 2)
    assert.deepEqual(errors, [])
    assert.deepEqual(requests, [])
    console.log(
      JSON.stringify(
        {
          browser: browser.version(),
          tests: data.counts.tests,
          callers: data.counts.callers,
          requests,
          errors,
          stress: { total: 4097, ...measurements },
          screenSizes: ['1440x900', '375x812'],
          keyboard: true,
          pausedWhenHidden: true,
          similarity: true,
          reducedMotion: true,
          partial: true,
          unknownCoverage: true,
          invalidSchema: true,
          markupAsText: true,
        },
        null,
        2,
      ),
    )
  } finally {
    await browser.close()
  }
})().catch((e) => {
  console.error(e)
  process.exit(1)
})
