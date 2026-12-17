# Git Flow for Chain Brief

Use `development` to integrate work and `main` for releases. GitLab merge requests carry changes into both branches. The table describes the intended routing once the shared integration branch exists. Creating a local branch does not change GitLab defaults or existing merge requests.

| Branch | Start from | Merge request target |
| --- | --- | --- |
| `feature/<topic>` | `development` | `development` |
| `fix/<issue>-<topic>` | `development` | `development` |
| `release/<version>` | `development` | `main`, then bring release fixes back to `development` |
| `hotfix/<version>` | `main` | `main`, then bring the fix back to `development` and any active release branch |

## Start a change

Start with a clean working tree. Check the shared base before creating a new branch. Standard Git commands work without the Git Flow extension.

```sh
git fetch origin
git switch --no-track -c feature/example origin/development
```

When working entirely locally, use `development` as the base in place of `origin/development`. An existing feature branch that already contains the current integration tip can continue as it is.

## Integrate and release

- Keep each change on its topic branch. Resolve any integration conflicts there, preserving changes from both sides.
- Use the checks in the project README on the combined code. If a reader version changed, warm up its cache again before comparing steady-state performance.
- Open the merge request against the target above. Avoid direct pushes to either shared branch and local finish commands that bypass review.
- Cut a release branch from the tested integration commit. After the release merge, tag the resulting commit on `main` as `v<version>`. Bring release fixes back through a merge request so the next release includes them.

## Publish to GitHub

Development happens on GitLab. GitHub gets a copy of each release, one way. Both hold the same files for a release, down to the Git tree ID, which is a checksum of every file name and its contents.

```text
GitLab (private)                                      GitHub (public)

merge request ──> development ──> main ──> tag vX.Y.Z
      │                │           │          │
      └── public-check runs on every one ─────┤
          (stops on private details)          │
                                              ▼
                                   publish-github (manual)
                                              │
                          1. check the files again
                          2. compare past releases ◄──── main and tags
                          3. push one commit and tag ──> main, vX.Y.Z
                          4. compare the result ◄─────── same tree ID
```

- **`public-check`** stops on private links, work email addresses, access tokens, home folder paths, private commit IDs in Markdown and files it cannot read. It names the file and line. Fix the source, since nothing is rewritten on the way out.
- **`publish-github`** appears on protected `vX.Y.Z` tags and waits for a person to start it. It adds one commit per release under a shared name, so private commits, authors and messages stay on GitLab. Running it again for a published tag changes nothing.

Set up once:

| Where | Setting | Value |
| --- | --- | --- |
| GitHub, repository **Settings → Deploy keys** | New key with **Allow write access** | The public half of a new SSH key pair |
| GitLab, project **Settings → CI/CD → Variables** | `GITHUB_DEPLOY_KEY`, type **File**, **Protect variable** on | The private half, ending with a line break |
| GitLab, project **Settings → Repository → Protected tags** | `v*` | Maintainers can create |

Create the GitHub repository empty, without a README or licence file.

### When publishing stops because GitHub changed

Someone merged, pushed or tagged on GitHub directly. Compare both sides from a GitLab clone:

```sh
git fetch origin --tags
python3 release/github.py parity --remote git@github.com:AgentShelf-OSS/chain-brief.git
```

Bring the change into GitLab as a merge request first. It reaches GitHub with the next release. Then delete any tag the message names, and set GitHub `main` back to its last release. This discards commits made on GitHub, so check that the merge request holds them. Replace `v1.2.3` with the last release:

```sh
git push --force git@github.com:AgentShelf-OSS/chain-brief.git \
  'refs/github/tags/v1.2.3^{commit}:refs/heads/main'
```
