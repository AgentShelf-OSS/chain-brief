![Chain-Brief — pixel graffiti in lime and cyan on a purple brick wall](art/chain-brief.svg)

# chain-brief

**See which tests depend on a file, where a change adds work, and which copies of a function might need the same fix.**

[Quick start](#quick-start) · [Commands](#commands) · [MCP setup](#any-harness-with-mcp) · [Languages](#languages)

One Rust binary runs as a CLI, an MCP server or an editor hook. It uses Git
and the Rust standard library. It reads tracked source files without running
the code, and leaves test selection to your test runner.

## Quick start

With Git and Rust installed, run these commands from the cloned repository.
The example asks which tests depend on the MCP implementation itself.

```sh
cargo install --locked --path . --root "$HOME/.local"
export PATH="$HOME/.local/bin:$PATH"
chain-brief version
chain-brief brief src/mcp.rs
```

To inspect another checkout, run the command from that checkout and pass
a path relative to its root.

> **Kepler check** — In **Settings → MCP servers**, select your agent and
> enable `chain-brief`. In a fresh session, ask the agent to call `brief`
> on a tracked file using MCP only. Look for the tool call in the conversation.
> The server advertises `brief`, `cost` and `twins`.

If the shell says `chain-brief not found`, run `command -v chain-brief`.
If it prints nothing, add the export above to your shell startup file and
open a new terminal. An MCP server registered with the full path to the
binary can work even when the shell cannot find the command.

## Choose your move

| Question | Command | When |
|---|---|---|
| Which calls point to one instance method? | `chain-brief brief PATH --symbol Class.method` | Before changing a TS/JS method |
| What does this file or folder touch? | `chain-brief brief PATH...` | Before a change |
| Which functions got costlier or cheaper? | `chain-brief cost --base REF` | After a change |
| Where is similar code already present? | `chain-brief twins [PATH...]` | Before copying logic or fixing only one copy |

```text
$ chain-brief brief api/src/stock/stock.service.ts
## Chain brief
...
### api/src/stock/stock.service.ts
- Reach: 1 file(s) import it, directly or through others (api 1); 1 test file(s) on that chain.
- Nearest tests: `api/src/stock/stock.service.spec.ts`.
- Already costly: `StockService.fetch` (line 3: nesting 1, 1 await(s) in a loop). Do not add work inside these loops without a reason.
- Usually changes with: `api/src/stock/stock.shape.ts` (3 of 4 commits). If the task does not name them, ask why.

$ chain-brief cost --base main
Chain cost: 1 function(s) costlier, 1 cheaper, 2 file(s) measured, 0 unread.
- degraded: api/depot.ts:2 Depot.fetch: iteration nesting 1 -> 2; awaits inside a loop 0 -> 1 [api, web]
- improved: api/depot.ts:11 Depot.weigh: iteration nesting 2 -> 1 [api, web]
```

## Shape

```text
                 +------------------------------------+
                 | core library (std only)            |
                 | scan       -> import graph         |
                 | graph + git log -> brief           |
                 | two versions    -> cost            |
                 | fingerprints    -> twins           |
                 | cache in the git folder,           |
                 |   keyed by git blob id             |
                 +-----------------+------------------+
                                   |
        +--------------------------+--------------------------+
        |                          |                          |
   CLI face                   MCP face                   hook face
   people, CI, make           stdio JSON-RPC server      reads a harness event on
   chain-brief brief ...      tools: brief, cost, twins  stdin, replies with the brief
                              chain-brief mcp            for the file being edited
                                                         chain-brief hook --harness X
```

### Which face to use

| Face | Who starts it | When it runs | Can the agent forget it? | Use it for |
|---|---|---|---|---|
| Hook | The harness | Around every file edit | No | Edits, as they happen |
| MCP | The agent | When the agent decides to ask | Yes | Planning, and cost after a change |
| CLI | A person, CI, or an agent with a shell | Any time | Yes | People, scripts, CI reports |

**Recommendation:** register the hook where the harness has one, and the MCP
server as well. The hook is the only face that does not depend on the model
remembering; MCP covers folders and whole-change cost, which no single edit
event carries.

## Terms

- **Import graph**: one node per code file, one edge from a file to each file it imports.
- **Reach**: the files that import a subject, directly or through other files, grouped by surface. The subject itself is not counted.
- **Surface**: a product part, taken from the path: the first folder, or the first two under a *surface prefix* (default `packages/`, `apps/`, `libs/`). A file at the repository root is `(root)`.
- **Hub**: a subject with 100 or more importing files (configurable).
- **Import cycle**: a group of files that import each other, found with Tarjan's strongly connected components algorithm.
- **Nearest tests**: the first test files met walking outward from the subject over importers, breadth first. At most 6 are shown.
- **Change coupling** ("usually changes with"): files that appear in the same commit as the subject 3 or more times, within the last 60 non-merge commits that touched it. Commits wider than 40 files are ignored.
- **Cost shape**: per function, three counts. It is a shape measure, **not big-O**.
  - *nesting* (`depth`): how deep iteration is nested. `for`, `while`, `do` and array callbacks (`map`, `filter`, `find`, `sort` ...) each add one; `includes` or `indexOf` inside a loop adds one more.
  - *await sites in a loop* (`await`, `seqAwait`): `await` counts await expressions inside loops. `seqAwait` counts the subset in statement loops such as `for`, `while` and `do`. Two expressions in opposite branches count as two sites even though only one executes per iteration.
  - *decision points* (`branches`): `if`, loops, `case`, `catch`, `&&`, `||`, `??`, ternaries.
- **Unread**: a file whose brackets do not balance after comments, strings and regular expressions are blanked. It is reported, never guessed.
- **Blob id**: git's hash of one file's content. The cache is keyed by it, so an unchanged file is never read twice.
- **MCP**: Model Context Protocol, the standard way a harness offers tools to a model.
- **Hook**: a program the harness runs around a tool call.

## Commands

```text
chain-brief scan  [--json | --edges]       build or refresh the cached import graph, print its size
chain-brief brief PATH... [--json]         reach, hub, cycle, nearest tests, costly functions, change coupling
chain-brief brief PATH --symbol Class.method [--depth N] [--nodes N] [--json]
chain-brief cost  --base REF [--head REF | --worktree] [--only FILE_LIST] [--method-impact] [--json]
chain-brief twins [PATH...] [--files | --functions] [--min PERCENT] [--json]
chain-brief mcp                            MCP server on standard input and output
chain-brief hook  --harness NAME           NAME: claude-code, codex
  --root DIR                               for every command: the repository to read
```

- Ordinary `brief` and `cost` refresh the graph themselves. `scan` only warms the cache or prints totals.
- A folder is one subject: one block, not one block per file.
- `cost` compares the merge base of `REF` and the head. The head is `HEAD`, a
  commit given with `--head`, or with `--worktree` the files on disk, including
  uncommitted and untracked ones.
- Default `cost` reports only functions whose numbers moved. It skips tests, fixtures,
  `.d.ts` files and migrations.
- [Method cost](docs/method-cost.md) explains `cost --method-impact`, which also shows edited methods and untouched copies for review.
- Text is the default. `--json` gives a versioned schema (`"schema": 1`).
- **Exit code 0** when it ran, whatever it found. **2** only when it could not run.

## Method queries

To inspect one TypeScript or JavaScript instance method, give its defining
file and class-qualified name. For example, in a project with a `Store` class
in `src/store.ts`, run

```sh
chain-brief brief src/store.ts --symbol Store.save --json
```

For the MCP `brief` tool use `{"paths":["src/store.ts"],"symbol":"Store.save"}`.
Add `"json":true` for the same JSON export as the CLI, returned as MCP text.
Open the export in [Code Cloud](examples/code-cloud/README.md) to explore it offline.
A failed symbol lookup returns an error. To request a file or folder brief,
omit `--symbol` and the traversal limits, or pass only `paths` and any `root`
to MCP. File briefs and automatic hooks skip method traversal.

The method JSON includes a `declaration` object. Its `id` combines the path,
lexical owners, kind, name and occurrence number. Inserting a blank line
above a unique method changes its location and leaves its ID intact. A file
rename changes the ID. The inclusive `startLine` and `endLine` run from the
method name to the closing brace. Lines start at one. `offset` is the byte
position of the method name, starting at zero. Duplicate class names or
multiple matching implementations produce an ambiguity error. Overload
signatures alone cannot establish an implementation.

Only explicit method queries use the declaration index. It stores token
positions and declaration metadata under `chain-brief/symbols` in the
worktree's Git directory. Equal source contents can share an entry across
paths. Queries still read current source, tokenize it and check call evidence
against the current graph, including uncommitted and untracked changes. Cache
hits skip declaration discovery. The cache holds up to 1,024 slots of 64 KiB
each. A larger entry stays uncached. Collisions evict a slot. Missing, damaged
or unwritable entries fall back to local analysis.

### Reading method evidence

`calls` contains resolved direct call sites, including distinct calls on the
same line. `sourceCalls` and `testCalls` use the containing file's classification.
The reader checks same-class `this`, explicit types, construction, named
relative imports, aliases and supported factory returns. `uncertain` gives
locations, reasons and confidence for other candidates. These include
unresolved receivers, mocks and unrelated methods with the same name.
Only resolved calls contribute to the caller tree. `fileReach` and
`nearestFileTests` remain available as broader import evidence.

Starting at `root`, follow `links` from callee (`to`) back to caller (`from`).
Each node identifies its declaration, a recognizable inline `it` or `test`
block, or a module-level call site. Inline blocks and module calls use
file and token position, so earlier edits can change their IDs. A node's
`via` points to a zero-based link index along its shortest route back to the
root. Alternate links mark shared callers or cycles. `imports` contains
file edges between visited files. `directCallers` and `indirectCallers` list
unique caller IDs. `testPaths` shows one shortest witness per reached test
node, direct calls first. Steps run from the call site to the definition.
The total `counts.tests` combines recognized inline blocks (`testBlocks`)
and other caller nodes in test files (`otherTestNodes`), including setup,
helpers and module-level calls. A block that reaches a helper in a test
file can therefore contribute two nodes. Check each node's `testBlock`
flag to distinguish them. Local bindings of `it` or `test` suppress that
inline runner name throughout the file. These are static candidates.
Helpers can be unused and tests can be disabled. Coverage remains unknown.
Chain Brief never executes or selects tests.

Terminal reasons include a test, a module entry, an exported boundary, an
unresolved target, no known caller, or a limit. An export can have consumers
outside the inspected code. `counts.files` includes the root file. `visited`
counts distinct nodes including the root, `pruned` counts callable declarations
in inspected syntax outside the displayed tree, and `reused` counts alternate
links. `omitted` counts observed links dropped by the tree limits. Unread
branches can contain additional unknown links.

Use `--depth 1` to see the immediate callers or `--nodes 50` for a smaller
tree. MCP accepts the integer fields `depth` and `nodes`. Defaults are
8 hops and 512 nodes including the root, with allowed ranges 1–32 and
1–2,048. `limits` also reports fixed budgets for secondary lookups.
Check `truncated`, `reasons` and `skipped` before interpreting a partial tree.
The direct site list is independent of the traversal limits.

Computed names, dynamic dispatch, shadowing, complex types, re-exports and
indirect callbacks can produce missed or incorrect links. Secondary traversal
follows supported instance methods and top-level functions or named arrows
through their own file and named relative imports. Unsupported syntax can
end a branch. Static methods and constructors cannot be selected as roots.

## Twins

`chain-brief twins [PATH...]` reports **function groups first, file groups
second**. Use `--functions` or `--files` to narrow the view. A path query asks
where that file or folder's logic also appears, not which unrelated pairs match.
Both compare only the same language; findings still exit 0.

A **function twin** is a body with substantial shared token fingerprints, not
proof of equivalent behavior. Bodies in the same file can be twins. A function
group lists `file:start-end`, structure/names scores, and whether the simple
function names match after stripping owner prefixes. Same-name groups rank
first. If one family also contains renamed copies, its same-name subgroups are
shown first and a mixed-name view follows; a member can appear in both views.
Connected groups can be transitive: not every two members necessarily match.
Source line ranges are inclusive and one-based. Pair and difference member
indices in JSON are zero-based; text labels members starting at 1.
File groups retain their original `"groups"` JSON key; `"functionGroups"` and
`"functionStats"` are additive keys in schema 1.

### Drifted same-name copies

`driftedFunctionGroups` is a separate, additive class: **same name in sibling
files, diverged**. Here “sibling” means a measured relationship, not neighboring
folders: the files share at least `twinsDriftMinShared` **other**, distinct
function correspondences at the configured normal `twinsMin` threshold.
The target method cannot establish its own sibling evidence. Names alone,
transitive group membership and duplicate views of one match are not proof.

Eligible same-named methods below that threshold are then shown even at 0%
structure, with their actual scores, supporting shared functions and sibling
strength. This says the files have shared-function evidence and these names
match; it does **not** prove that the diverged bodies implement the same rule.
`--min` changes ordinary match display, not the configured sibling-proof
threshold. Drifted groups are bounded and ranked by their supporting strength.
Path queries retain the full directly evidenced family: if two target bodies
still agree and a third has diverged, querying either agreeing copy does not
hide the other. Each added copy needs a directly checked divergent edge;
identical bodies alone do not establish sibling evidence. Files without enough
other eligible functions and exact-only target families need no sibling-pair work.
For a path, text orders normal same-name twins, drifted same-name copies, then
different-name twins. The compact `brief` line prioritizes drifted names so a
few common helpers cannot hide them.

| Class | Recorded evidence | What to inspect |
|---|---|---|
| Normal same-name twin | Body share meets the normal threshold; simple names agree | Every matching copy |
| Drifted same-name copy | Names agree; other normal matches establish sibling files; at least one directly supported target pair falls below the threshold | Actual differences and the supporting functions |
| Different-name twin | Body share meets the normal threshold; names differ | Renaming versus generic structural similarity |

**Recommendation:** keep these classes separate rather than lowering the global
threshold. It preserves the strong sibling evidence without presenting weak,
unrelated body matches as ordinary twins.

```text
source -> existing cost reader -> named starts + lexical body extents
          |                                  |
          +-> whole file tokens        function body tokens
                      \                 /
                       two fingerprint views -> groups -> factual differences
```

Each pair has two percentages; file pairs also have up to three shared spans:

- **Structure** blanks identifiers and literal values, preserving keywords and
  operators: useful for copy/rename/tweak.
- **Names** retains identifiers but blanks literal values: useful for telling a
  close lexical copy from two pieces of similarly shaped boilerplate.
- Both use **weighted Dice share**: `100 * 2 * shared / (A + B)`. Here `A` and `B`
  are retained fingerprint occurrence counts and `shared` sums the smaller count
  for each common hash. Repetition counts, not just distinct hashes. This is a
  fingerprint share, **not a percentage of matching source lines**. Empty
  retained evidence scores 0; eligible identical git blobs score 100 directly.
  Exact normalized function-body hashes similarly retain 100% matches even
  when common-hash suppression removes their individual fingerprints.
- The minimum (default 80%) applies to structure. A low names score is evidence
  to inspect, not a reason to hide renamed copies. Spans are overlapping matched
  structural token runs with original line numbers; they do not prove behavior.

For normal function pairs, “only structure meets 80%” means the names
score fell below the current structure threshold (`functionStats.structureMinimum`).
Changing `--min` changes that comparison. A renamed copy and two unrelated
switch statements can both produce this result. Compare the source before
applying a fix to both functions.

Function groups show at most five **difference lines**, without judging them:

- A call name is an identifier followed by a call delimiter, not a resolved
  target. Presence and absence list member numbers. A truncated/unsupported
  call set is never evidence of absence; affected comparisons are suppressed.
  Calls present in exactly one member **or absent in exactly one** rank ahead
  of differences shared by larger naming families. Ties favor isolated
  presence patterns over many calls that all vary together; no callee-name
  meaning is inferred.
- Same-named functions can show a different **parameter-name order** when the
  name sets in their common-length prefix match (leading `_` is ignored).
  This does not infer argument types or call-site correctness. Large groups
  group identical orders into variants with a `members` list; at most 16 variants
  are emitted. Unsupported/partial parameter lists are not compared.

`brief FILE` adds one `Same logic elsewhere` line, at most three names and
three locations each, when function matches are available. It remains a
structural observation, not a promise that every listed implementation behaves
the same way.

Winnowing hashes each K-token run, then retains the rightmost minimum hash in
each W-run window. Hashes are stable 64-bit FNV-1a token hashes combined with a
rolling polynomial. Comments, whitespace and import/using/include statements
do not count. A separate, profile-driven tokenizer avoids changing the seven
readers' existing import and cost behavior.

| Tokenizer choice | Benefit | Cost |
|---|---|---|
| **One profile-driven tokenizer (chosen)** | One bounded implementation, no changes to existing readers | Lexical approximation, not a compiler |
| Seven reader adapters | Could reuse individual syntax details | Seven interfaces and cleaner-specific behavior to maintain |

MCP offers `twins {paths?, min?, root?, files?, functions?}` with the same defaults;
`files: true` and `functions: true` are mutually exclusive view selectors.
There is no separate twins hook adapter.
Settings in `chain-brief.json` (unknown keys are errors):

| Key | Default (allowed range) | Why |
|---|---|---|
| `twinsK` | 15 (3–64) | Ignore tiny accidental token fragments |
| `twinsWindow` | 10 (1–128) | Sparse stable fingerprints; an unchanged 24-token run guarantees an anchor |
| `twinsMin` | 80 (1–100) | Start with substantial shared structure |
| `twinsMinTokens` | 40 (20–200000) | Exclude tiny files while retaining moderately sized data types |
| `twinsFunctionMinTokens` | 35 (20–200000) | A roughly ten-line method qualifies; a tiny getter normally does not |
| `twinsDriftMinShared` | 2 (1–512) | Other normal function correspondences needed to establish sibling evidence |
| `twinsBucketCap` | 50 (2–100) | Remove common boilerplate without suppressing six-copy families in small repositories |

Functions use `K=min(twinsK,9)` and `W=min(twinsWindow,5)` so a short added
guard does not erase as much of a method's evidence. The body minimum excludes
its signature. Commonness counts files in file view, functions in function view.
Exact normalized body families share work instead of generating all copy pairs.
Path filtering changes candidate discovery only, never score denominators.
File PATH queries can reject weak neighbors before constructing their full
profiles: with query weight `A` and weighted overlap `O`, a peer's retained
weight is at least `O`, so its share cannot exceed `200*O/(A+O)`. Survivors
still use globally eligible private fingerprints in their full denominator.
For multiple paths, a peer survives if any selected query can qualify; exact
git-blob copies are retained separately even when all their hashes are common.
In file-view statistics, `candidatePairs` counts retained structural-profile
pairs actually scored **after** query upper-bound pruning; rejected neighbors
are not full comparisons. `ignoredHashes` counts globally over-common hash
buckets among the structure/name hashes needed for scoring, not a total for
every hash in the repository. Consequently these work counters can decrease
without changing any qualifying pair or score.
`queryUpperBoundRejectedFiles` separately counts unselected peer files with
nonzero eligible overlap that fail every selected query's bound; it counts
files, not profile pairs. JSON `statsDefinitions` and the text summary state
these scopes explicitly.

The existing cost `skip` patterns apply, including tests, fixtures, declarations,
generated defaults and folders matching `*migrations*` (`backup-migrations/` too).

| Bound | File view | Function view |
|---|---|---|
| Source size / tokens | 1 MB / 200,000 | 1 MB / 200,000 raw and cumulative body tokens |
| Functions per file / repository | — | 512 / 200,000 |
| Fingerprints per view per unit | 8,192 | 8,192 |
| Unique-content fingerprint budget | 8,000,000 | 8,000,000 |
| Candidate work | 200,000 distinct profile pairs | 20,000,000 posting visits; 500,000 canonical comparisons |
| Detailed pairs / shared spans | 1,000 / 3 | 5,000 / full function extent |
| Metadata | — | 256 call names, 256 bytes/name; 64 parameters; 32 MB cached strings |
| Output | bounded file pair details | 20,000 member records, 8 MB metadata; true copy counts retained |
| Cache read | 256 MB | 512 MB |

Both views cap eligible files at 100,000 and use at most 16 read workers each.
No recursion depends on source depth. Named `limits` report the bound and the
number dropped. `omittedPairDetails` describes omitted pair evidence, not lost
group membership. Dense exact families use a spanning sample and count missing
pair details arithmetically. Function `outputTruncated` distinguishes bounded
display metadata from incomplete discovery. No absence differences are emitted
for groups whose member locations were truncated.
Whole-file extraction limits count the known measured function identities
(at least one when the exact lexical count is unavailable), not guessed bodies.

Caches live at `<git dir>/chain-brief/twins` and `function-twins`, keyed by
reader version, language/dialect, effective K/W, minimum tokens and git blob id.
JavaScript/TypeScript and C/C++ metadata have distinct cache dialects even when
their file contents are identical.
Identical blobs share entries. Dirty and untracked files are reread. Writes
are atomic and checksum failures invalidate the cache. Function entries contain
function names, line extents, lexical call/parameter names and fingerprints,
never source bodies.

The function cache has a lightweight catalog plus a content-addressed
`function-twins-data-<generation>` payload. The catalog carries names, extents,
globally filtered fingerprints and reason counters. Raw fingerprints are read
again when repository membership changes; calls and parameters are checked and
loaded only for displayed differences. Old-format catalogs are ignored and
rewritten, not interpreted as current data. Older payload generations currently
remain on disk; automatic garbage collection is not implemented.

```text
git inventory → catalog + global fingerprint eligibility → candidate bounds
                                                        → qualifying groups
                                                        → lazy call details
```

`candidatePairs`, `upperBoundRejected` and `fullComparisons` distinguish cheap
candidate work from full scoring. `catalogBytesRead`, `catalogProfilesDecoded`,
`profilePayloadBytesRead`/`profilePayloadRecordsRead`, and
`metadataBytesRead`/`metadataRecordsRead` expose cache work instead of implying
that zero source reads means zero input. A warm query still reads the catalog;
it need not decode all call metadata. Whole-file cache version 4 uses a hash
dictionary and bounded variable-length coordinate deltas; it does not change
the matching metric. When both views are requested, their independent index
work runs concurrently using standard-library threads.

**Extents:** the existing language cost reader must first accept the file.
The generic tokenizer then matches bodies to its named starts: paired braces,
Python logical suites/dedent, or Lua block endings. This avoids using the next
physical start line, which would split callbacks or include unrelated members.
Nested local functions/callbacks belong to their outer function, not another
copy. Computed/operator methods, C++ constructor initializers, compact record
constructors, non-script expression bodies, Python lambdas and Lua anonymous
assignment names can be omitted. Header lookahead stops at 4,096 tokens.
Unsupported complex headers/parameters yield no metadata rather than guesses.
Opaque interpolation that may execute a call also makes call metadata incomplete;
simple identifier interpolation does not. JavaScript comparisons are not treated
as TypeScript generic calls.

### Reader diagnostics

`unreadFiles` now means **the existing language shape reader returned unread**.
Older function indexes also put stricter extent-tokenizer failures in that
number; that made their totals incomparable with `cost`. The separate
`unreadReasons`, `extentReasons` and source-availability reasons expose these
states instead of silently treating all of them as bad source.

The function report lists up to ten unread paths in sorted order.
`functionStats.unreadPaths` contains the same examples, and
`omittedUnreadPaths` counts any remaining paths. Like `unreadFiles`, these
cover the repository inventory even when a path filters the matches.

For accepted script files, recovery uses the same cost cleaner/tokenizer when
the ordinary extent pass disagrees (for example, an apostrophe in JSX prose).
Recovered functions remain indexed; uncertain call/parameter facts are not
used to establish absence or order differences. Class identities are not
function bodies. Extent reason labels distinguish file counts from affected
function counts; measured identities, token-minimum exclusions and recovered
functions are counted separately.

`incompleteCallReasons` breaks down interpolation, generic-call uncertainty,
name/count caps and recovery. Reasons are nonexclusive: one function can have
more than one, so the sum may exceed `incompleteCallMetadata`. Ordinary
JavaScript template-expression calls can be read; complex templates, Python
f-strings and C# interpolation remain conservative when a safe call set cannot
be established. No unsupported expression is silently claimed complete.

Earlier dense synthetic benchmark: 10,000 files, 20,000 substantive functions, 400
families of 50 renamed copies (loops, branches and arithmetic, not just imports).
Both views enabled, JSON output included; no discovery or member/metadata
truncation. Pair details are deliberately bounded:

| Command | Cold index | Warm |
|---|---|---|
| `twins` | 1.09 s | 0.67 s |
| `twins PATH` | 0.86 s | 0.53 s |

Exact normalized-body compression avoids 490,000 redundant pair comparisons;
5,000 pair details are displayed and all 20,000 member locations are retained.
This measures dense exact-body families, not arbitrary approximate-match throughput.

The follow-up weak-overlap benchmark uses 15,000 distinct functions in 5,000
files, plus diagnostic and positive-control fixtures. Blocks recur in 30
functions, creating many weak candidates without enough overlap to qualify.
It uses K=9, window=5, minimum body size 35 and the normal 80% threshold.
Timing includes JSON output and both views, not just the function index.
The function matcher rejects insufficient weighted overlap before full scoring;
its existing 500,000-comparison and 20,000,000-posting safety limits are not
raised. The independent whole-file view still has its own 200,000-candidate
limit, which this adversarial fixture reaches; that limitation is not hidden
by the function-index improvements.

Same-host, same-corpus measurements (5,107 source files; two recovered functions
raise the indexed inventory from 15,104 to 15,106). Baseline warm times are one
saved run; final warm times are medians of five sequential runs:

| Both-view command | Before cold | After cold | Before warm | After warm |
|---|---:|---:|---:|---:|
| `twins` | 5.661 s | 4.514 s | 4.357 s | 3.009 s |
| `twins PATH` | 2.820 s | 3.260 s | 2.004 s | 0.523 s |

The warm PATH target of less than 0.5 s is **not consistently met**: samples
range from 0.435 to 0.593 s, with four of five above 0.5 s. Cold PATH also
regresses here; the warm improvement must not be read as a cold-run guarantee.

| Audited work / inventory | Before | After |
|---|---:|---:|
| Whole function full comparisons | 500,000; 3,977,219 dropped | 0; zero dropped |
| Function posting drops | 4,000,188 | 0 |
| Cheap weighted-overlap rejections, whole / PATH | Not separated | 2,932,790 / 1,339 |
| Function unread files | 3 (one shape-unread, two extent-only) | 1 shape-unread; two extent recoveries |
| Incomplete call sets | 101 ordinary interpolations | 2 recovery fallbacks; zero ordinary interpolations |
| Encoded whole-file cache | 117,268,448 bytes | 35,656,158 bytes |

Warm PATH reads 21,673,134 function-catalog bytes but no raw-profile payload or
call-metadata records, and rejects 1,208 peer files before full file profiles.
Neither function safety limit is reached. The whole-file view still drops
2,485,667 candidates at its existing 200,000 cap; PATH reaches no file limit.
These are synthetic measurements, not a claim about every repository.

**Limits:** this finds structural and lexical copies, not two independent
implementations of the same rule. Same-shaped logic can be a false positive;
names and spans help judge it. Sampling density can move a score across the
threshold even when a source-token share is slightly higher. Reordered code, boilerplate occurring in more
than the bucket cap, small types, unsupported literal syntax and safety caps
can hide copies. This generic tokenizer is not a parser; template/interpolation
text is treated conservatively. For small data shapes, the next step is a
separate declaration-level index with field/type signatures rather than
lowering the file threshold for every fragment.

## Use from an agent harness

### Claude Code (hook)

`.claude/settings.json` in the project, or `~/.claude/settings.json`:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Edit|Write", "hooks": [{ "type": "command", "command": "chain-brief hook --harness claude-code" }] }
    ],
    "PostToolUse": [
      { "matcher": "Edit|Write", "hooks": [{ "type": "command", "command": "chain-brief hook --harness claude-code" }] }
    ]
  }
}
```

### Codex CLI (hook)

`.codex/hooks.json` in the project. Codex asks you to review new hooks with `/hooks` before they run.

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "apply_patch", "hooks": [{ "type": "command", "command": "chain-brief hook --harness codex", "timeout": 30 }] }
    ],
    "PostToolUse": [
      { "matcher": "apply_patch", "hooks": [{ "type": "command", "command": "chain-brief hook --harness codex", "timeout": 30 }] }
    ]
  }
}
```

### What the hook does

```text
agent decides to edit file X
        |
harness runs:  chain-brief hook --harness NAME      (event JSON on stdin)
        |
        |  before the edit: the brief for X, once per file per session
        |  after the edit:  functions of X the edit made costlier than the
        |                   last commit, each finding once per session
        v
reply on stdout: {"hookSpecificOutput": {"hookEventName": ..., "additionalContext": "..."}}
        |
the model sees a few lines; the edit is never blocked
```

- It says nothing for files that are not code, files that do not exist yet, and tools that edit nothing.
- It always exits 0. If it cannot run, the reason goes to standard error and the edit proceeds.

### Any harness with MCP

Use the absolute path printed by `command -v chain-brief` as the command
if your agent has a different PATH. Pass `mcp` as the only argument.

Register `chain-brief mcp` as a stdio server. In a project's `.mcp.json`:

```json
{ "mcpServers": { "chain-brief": { "command": "chain-brief", "args": ["mcp"] } } }
```

Tools: `brief {paths, symbol?, root?}`, `cost {base, head?, root?}`, and `twins {paths?, min?, root?, files?, functions?}`. Without `head`,
`cost` compares with the files on disk, because an agent has usually not
committed yet.

### Harness support

| Harness | Hook | How context reaches the model | State |
|---|---|---|---|
| Claude Code | Command hook, `PreToolUse` / `PostToolUse` | `hookSpecificOutput.additionalContext` | Built from its hook reference; tested against events of that shape |
| Codex CLI | Command hook, same events | Same reply shape | Built; the path comes from the patch text in `tool_input.command`. Its docs give field tables, not a full example event |
| OpenCode | Optional local v2 server plugin | Appends advice after a successful read or edit | [Adapter example and checks](examples/opencode/) |
| T3 Code | None of its own; it runs Claude Code or Codex | Whether the wrapped agent's hooks fire is not documented | Not built. Use MCP, or try the wrapped agent's hook |
| Others | | | Use MCP or the CLI |

Sources: <https://code.claude.com/docs/en/hooks>, <https://developers.openai.com/codex/hooks>,
<https://opencode.ai/docs/en/plugins/>, <https://github.com/pingdotgg/t3code>.
No adapter has been run inside a live harness session yet.

## Settings

Optional `chain-brief.json` at the root of the scanned repository. Every key is
optional; comments are allowed. An unknown key is an error, so a typo cannot
silently do nothing.

```json
{
  "hubImporters": 100,
  "complexityStep": 10,
  "complexityRatio": 1.5,
  "surfacePrefixes": ["packages", "apps", "libs"],
  "tests": ["**/*.spec.*", "**/*.test.*"],
  "skip": ["**/*.spec.*", "**/*.test.*", "**/*.e2e-spec.*", "**/*.steps.*", "**/*.d.ts",
           "**/__tests__/**", "**/__mocks__/**", "**/test/**", "**/tests/**",
           "**/e2e/**", "**/fixtures/**", "**/migrations/**", "**/*migrations*/**"],
  "aliases": [{ "prefix": "~/", "target": "web/src", "within": "web" }]
}
```

| Key | Meaning | Default |
|---|---|---|
| `hubImporters` | Importing files at which a subject is called a hub | 100 |
| `complexityStep`, `complexityRatio` | Decision points count as costlier when they grow by at least the step **and** by at least the ratio | 10, 1.5 |
| `surfacePrefixes` | Top folders under which a surface is two path segments | `packages`, `apps`, `libs` |
| `tests` | Files counted and listed as tests | `*.spec.*`, `*.test.*` |
| `skip` | Files whose cost is not measured | tests, fixtures, declarations, migrations |
| `aliases` | Import prefixes no config file declares: `prefix` stands for folder `target`, for importers under `within` | none |

Patterns: `*` stays inside one path segment, `**` crosses segments, `**/` also
matches no folder, `?` is one character. The whole path must match.

## Languages

One reader per language, all hand-written, all in `src/lang/`. A reader finds
imports, decides which tracked file each import names, and measures function
shape. When a reader cannot tell which file an import names, it adds no edge:
a missing edge under-reports reach, a false edge sends an agent to the wrong
file.

| Language | Files | An edge comes from | Not seen |
|---|---|---|---|
| TypeScript, JavaScript (`script`) | `.ts .tsx .js .jsx .mjs .cjs` | `import`, `export from`, `require`, dynamic `import()`, mock targets; resolved by relative path, `tsconfig.json` paths, settings aliases, package names | `tsconfig` `extends`; `.mts`/`.cts` |
| Python | `.py` | `import a.b`, `from a import b`, relative imports; nearest folder first, then `src/` and the root; `x.py` before `x/__init__.py` | dynamic imports, changed search paths; `.pyi` |
| Rust | `.rs` | `mod x;` (with `#[path]`), `use` paths and groups, `extern crate`; crate roots from tracked `Cargo.toml` package names | macros, `cfg` conditions, re-export forwarding, renamed dependencies |
| C# | `.cs` | `using` a namespace plus a mention of a type declared in it; `using static`; aliases | project boundaries, fully qualified names with no `using`, nested-type imports |
| Java | `.java` | `import` of a type, static imports, wildcard and same-package types that the file mentions | build-module boundaries, Unicode escapes; a type name the file also declares itself is never linked |
| C and C++ | `.c .h .cpp .cc .cxx .hpp .hh .hxx .ipp .inl` | `#include "x"` and `#include <x>` that name a tracked file: same folder, parent folders, `include/` `inc/` `src/` roots, then a unique path ending | macro-built includes, `#if` conditions, C++20 modules |
| Lua | `.lua` | `require` in all its literal forms, `pcall(require, ...)`, `dofile`, `loadfile`; `x.lua` before `x/init.lua` | computed names, custom `package.path` |

Function shape means the same in every language: loop nesting (statement loops
plus the language's iteration callbacks or comprehensions), awaits inside a
loop where the language has them (TypeScript/JavaScript, Python, Rust, C#, C++ `co_await`),
and decision points.

Each reader states its own limits and bounds at the top of its file. To add a
language: write `src/lang/<name>.rs` implementing the `Language` trait from
`src/lang/mod.rs`, register it in `LANGUAGES` there, and add
`tests/lang_<name>.rs` with a synthetic repository. Nothing else changes.

Checked on real code (shallow copies, counts from `scan`):

| Repository | Files read | Import edges | Warm scan |
|---|---|---|---|
| llama.cpp | C/C++ 327, Python 75, script 36 | 1,015 | 0.04 s |
| gson | Java 271 | 1,374 | 0.04 s |
| Newtonsoft.Json | C# 951 | 3,771 | 0.18 s |
| LunarVim | Lua 76 | 155 | 0.02 s |
| a private Rust project | Rust 277 | 645 | 0.03 s |

These runs show the readers work on real code and stay fast. The edges were
not compared with a compiler's answer for these languages; only TypeScript and
JavaScript have a reference to compare with (below).

## How TypeScript and JavaScript imports are resolved

Pattern matching, not the TypeScript resolver. In order:

1. Relative imports (`./x`, `../x`).
2. `paths` and `baseUrl` of the nearest `tsconfig.json` or `jsconfig.json` above the importing file.
3. `aliases` from the settings file.
4. Package names from tracked `package.json` files (the package's `src/` folder when it has one). A name used by two packages resolves to neither.

Each candidate is tried as written, then with `.ts .tsx .js .jsx .mjs`, then as
a folder with `index.ts .tsx .js`. A `.js` import names the `.ts` file beside
it when there is one. `jest.mock`, `vi.mock`, `jest.requireActual` and
`vi.importActual` targets count as imports. Anything else (an installed
package, a file that is not code) is not an edge.

## What is read, and what is cached

- Files git tracks, plus files it would track (untracked, not ignored). Symlinks and submodules are skipped. No file outside the repository is read.
- For each file the cache holds only its import facts (module, type and namespace names; never code), under `<git folder>/chain-brief/facts`, keyed by language and blob id. Nothing is written to the working tree.
- Files changed in the working tree and untracked files are read on every run.
- The hook keeps one small file per session under `<git folder>/chain-brief/sessions/` so it does not repeat itself; these are removed after 7 days.
- Deleting `<git folder>/chain-brief/` is always safe.

## Limits

- No real parser, in any language. For TypeScript and JavaScript the import scan is a pattern match and the function finder reads
  indentation, which is right for formatted code (Prettier) and a best guess
  elsewhere. Files that do not balance are listed as unread.
- `tsconfig.json` `extends` is not followed. `.mts`/`.cts` files are not scanned.
- Imports inside comments and inside string or template text are not edges, in any language.
- Type-based readers (C#, Java) link by name, not by compiler binding. They refuse a name the file declares itself (a nested type, a generic parameter), a name declared in two files, and a qualified name they cannot pin to one type. That removes false edges and loses some real ones: on Newtonsoft.Json the C# reader keeps 3,771 edges where a looser rule found 5,282.
- Python: a bare `import x` inside a package is not linked to a sibling `x.py`; when two roots could supply `x`, there is no edge. Lua: a file that rebinds `require`, `dofile` or `loadfile` gets no edges through that name. Rust: `mod` and `use` inside macro bodies are not read, and a `use` group that would expand to more than four times its source size is dropped whole.
- A file with an unterminated comment or string, or with brackets of mismatched kinds, is unread, not measured. For TypeScript and JavaScript, the reader checks for open block comments and template literals but allows unmatched line quotes. It skips display text inside recognized JSX elements and fragments and keeps code inside `{…}`. Tag recognition is heuristic and can miss unusual syntax.
- `do … while` counts its condition inside the loop. In TypeScript and JavaScript only the braced form `do { … } while (…)` is seen: the reader cannot tell the word "do" in JSX text from the keyword.
- Function names longer than 1,024 bytes are cut there.
- The cost measure sees shape, not types: it cannot tell an array `find` from a
  database `find` unless a callback is passed.
- Reach is who *can* be affected by the import graph's reading, not who is.
- Bounds that keep hostile input from stalling a run: a callback's parameter
  list is looked for within 4,096 tokens; one line may spend 100,000 characters
  on regular-expression scans that find no closing slash; a `tsconfig.json`
  contributes at most 1,000 `paths` entries; files over 8 MB are not scanned
  and files over 1 MB are not measured. Real code does not reach these.
- The hook and the MCP `root` argument read whichever repository the given
  path is in. That is intended: the harness decides which files an agent may
  touch, and this tool only reads.

## Checked against the reference

This is a port of a Python reference (four scripts) that read TypeScript and
JavaScript only, so this comparison covers those two. On one private repository
of 12,865 tracked code files, same commit:

| Check | Reference | chain-brief | Result |
|---|---|---|---|
| Import edges | 51,750 | 51,732 | 19 fewer: every one was an import inside a comment or inside string text, which the reference counted (checked by hand). One extra from an untracked file, which chain-brief includes by design |
| Import cycles | 57, largest 53 | 57, largest 53 | Same |
| Function shapes, all files | 126,585 lines | 126,585 lines | Byte-identical |
| Unread files | 16 | 16 | Same files |
| `cost` over 400 commits | 241 functions, 903 files | 241 functions, 905 files | Same rows, same order; two more files measured because Python and Rust are now read; test counts one lower where a test file only named the file in string text |
| `brief`, 3 files and 1 folder | | | Identical text apart from one reworded phrase |

Deliberate differences from the reference:

- Imports inside comments and string text are not edges.
- Mismatched bracket kinds make a file unread; a scan in a `do { } while` condition counts inside the loop. Neither changed any number on this repository.
- No path rules for any particular repository are compiled in. The reference hard-coded two import aliases; here `tsconfig.json` `paths`/`baseUrl` gives the same edges.
- `brief` measures the files on disk, not the last commit, because an agent is usually mid-change.
- Untracked files are part of the graph.
- The graph is rebuilt from a cache on each run; there is no snapshot file to pass around.
- A file at the repository root has surface `(root)`, not its own file name.
- `brief` adds an `Unread` line; the reference dropped unreadable files silently.
- Default surface prefixes are `packages`, `apps`, `libs`.

Measured on that repository (16 threads):

| Run | Reference | chain-brief |
|---|---|---|
| Cold scan | 13.3 s | 0.41 s |
| Warm scan | 13.3 s (no cache) | 0.23 s |
| `brief`, one file, warm | | 0.30 s |
| Hook before an edit / after an edit | | 0.30 s / 0.40 s |
| `cost` over 903 changed files | | 1.5 s |

## Development

```text
cargo test                 unit tests and end-to-end tests on throwaway git repositories
cargo clippy --all-targets
git ls-files | cargo run --release --example shapes    every function's shape, for comparisons
python3 release/github.py check                        whether every committed file can be public
python3 -m unittest discover -s release                tests for the GitHub release script
```

All fixtures are synthetic code written for this project.

Adding a crate needs the project owner's approval by name.

## Open decisions

- Final name.
- Which languages to add next (Go, Kotlin, Swift, PHP, Ruby are not read).

## Licence

[Apache License 2.0](LICENSE).
