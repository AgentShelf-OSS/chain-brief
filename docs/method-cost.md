# Review methods after a change

Run from the repository root. Use `--worktree` for uncommitted changes and new files, or choose a committed head.

```sh
chain-brief cost --base HEAD --worktree --method-impact
chain-brief cost --base main --head feature --method-impact --json
```

For a threshold fix in `Prices.total`, the loop count might stay the same. The method still appears under `changedSymbols`. Each row gives the old and new declaration, structural indicators, verdict and reasons. An absent side is null for a new or deleted method. The indicators describe code structure. Measure elapsed time separately.

`untouchedTwins` lists scored pairs from the existing function matcher. Each entry gives a file, line, name and structural similarity percentage. Review the other implementation before deciding whether the same edit belongs there. A close match can be intentional. Similarity supplies no call or coverage evidence.

The comparison starts at the Git merge base. It uses zero-context Git hunks, Git rename detection and the script declaration index for JS, JSX, TS, TSX, MJS and CJS. An edit outside a body or a pure file move leaves that body unchanged. Git can pair identical deleted files with a rename in more than one way. A change to a declaration identity can appear as removal and addition. Nested edits can touch an enclosing body too. Very compact syntax and unsupported declarations can escape the lexical reader.

Use `--only paths.txt` to display a subset of repository-relative paths, one per line. The comparison still excludes every identified edit from suggested peers. Configured cost exclusions and the function matcher's token threshold apply. The committed mode reads source from Git at the requested revision. Both modes use the current project settings.

`comparisonPasses` is zero when no surviving selected method changed and one otherwise. `incomplete` flags read failures, unavailable measures or limited pair output. See `unread` for failed change inputs. Files over one million bytes are skipped. The command stops if the diff exceeds 16 MiB, more than 4,096 scripts changed or the report exceeds 10,000 symbols. A missing suggestion never proves there is no similar code.

Ordinary file briefs, hooks and default cost reports do not request this comparison.
