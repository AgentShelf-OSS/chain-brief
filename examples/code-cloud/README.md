# Code Cloud

Explore one method at a time in a browser. From the Chain Brief checkout, build the portable page with Node.js 22 or newer.

```sh
node examples/code-cloud/build.mjs /tmp/Chain-Brief-Code-Cloud.html
```

Open the HTML file directly. The synthetic shop is bundled, so no server, internet connection, or package install is needed. For development, you can also serve the example directory with `python3 -m http.server 8787 --bind 127.0.0.1 --directory examples/code-cloud` and open the local address in a modern browser.

## Inspect your own method

From the project you want to analyze, save a method report. Adjust the file and symbol to your project.

```sh
chain-brief brief cart.ts --symbol Cart.total --json > /tmp/cart.json
chain-brief cost --base HEAD --worktree --method-impact --json > /tmp/changes.json
```

Use **Open JSON** to load the method report. Optionally open the cost report second. Use the same checkout for both reports. The adapter checks the post-edit declaration ID, path and line. Two independent snapshots may share all three, so the adapter cannot verify revision identity. The **Similar** filter indicates structural resemblance and suggests a review. It adds no callers.

- The breadcrumb moves between the repository, file, method and selected path. Tab to a node or list entry and press Enter to inspect it. Escape returns to the previous selection. Select a branch to expand it, then use **Collapse branch** in its details. **Collapse** closes every branch.
- Solid edges show direct calls. Dotted indirect paths lead through helpers. A shared reference folds another route to an existing node. A cycle closes a recursive route. A diamond indicates test evidence, which can include helpers in test files. Inspect each test file location to distinguish recognized test blocks. No tests run in this view. Coverage stays unknown.
- **Imports** shows links between files in the export. The file reach summary includes the broader import graph. **Uncertain** lists candidates without confirmed call evidence. The target remains visible when filters hide other relationships.
- Totals use CLI counts. The viewport count includes the target, callers, import files and optional annotations. Large maps initially show at most 24 nodes. Use the list to reveal more. Exports are limited to 16 MiB. Truncation, skipped files and missing call paths appear above the map. Legacy schema 1 exports without a tree show direct sites only.
- Graph motion pauses on hidden tabs and respects reduced-motion settings. The portable page reads exports locally. Treat exported paths as private.

## Reproduce and check

```sh
node examples/code-cloud/capture.mjs /absolute/path/to/chain-brief
node --test examples/code-cloud/model.test.mjs
node examples/code-cloud/build.mjs /tmp/Chain-Brief-Code-Cloud.html
# Optional browser smoke test with a local playwright-core and Chromium.
# Point PLAYWRIGHT_CORE at the installed module and CHROMIUM at the executable.
(cd /tmp && node /absolute/path/to/examples/code-cloud/browser.cjs Chain-Brief-Code-Cloud.html)
```

The capture uses a temporary synthetic Git repository and no project source. The browser check places screenshots in the working directory and reports timings for a 4,097-node synthetic input. These observations include a two-frame wait and depend on the browser and hardware. The adapter tests check shared and cyclic links, location evidence, immutable totals, and the direct-site fallback.
