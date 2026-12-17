// Produce a portable HTML file, including the sample. No bundler required.
import { readFileSync, writeFileSync } from 'node:fs'
const read = (file) => readFileSync(new URL(file, import.meta.url), 'utf8')
const sample = JSON.stringify(JSON.parse(read('sample.json'))).replaceAll('<', '\\u003c')
const js =
  read('model.mjs') + '\nconst sample = ' + sample + '\n' + read('viewer.mjs').replace(/^import .*$/gm, '')
const page = read('index.html')
  .replace('<link rel="stylesheet" href="style.css">', () => '<style>' + read('style.css') + '</style>')
  .replace(
    '<script type="module" src="viewer.mjs"></script>',
    () => '<script type="module">' + js + '</script>',
  )
writeFileSync(process.argv[2] ?? 'Code-Cloud.html', page)
