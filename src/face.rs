//! What the three faces share: open a repository, load its settings, scan it,
//! and answer `brief` and `cost`. The CLI, the MCP server and the hook each
//! only translate their own input and output around these.

use std::collections::HashSet;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::path::Path;

use crate::brief::{brief, Brief};
use crate::config::{Config, CONFIG_FILE};
use crate::cost::{report, Head, Report};
use crate::git::Repo;
use crate::graph::Graph;
use crate::scan::{self, Stats};

pub struct Session {
    pub repo: Repo,
    pub config: Config,
    pub graph: Graph,
    pub stats: Stats,
}

impl Session {
    /// Open the repository that holds `folder` and bring its import graph up to date.
    pub fn open(folder: &Path) -> Result<Session, String> {
        let repo = Repo::open(folder)?;
        let config = scan::config(&repo)?;
        let (graph, stats) = scan::scan(&repo, &config)?;
        Ok(Session { repo, config, graph, stats })
    }

    /// The brief for paths as a caller typed them: absolute, or relative to `cwd`.
    pub fn brief(&self, cwd: &Path, paths: &[String]) -> Brief {
        let relative: Vec<String> = paths.iter().map(|path| self.repo.relative(cwd, path)).collect();
        brief(&self.repo, &self.graph, &self.config, &relative)
    }

    pub fn cost(&self, base: &str, head: Head, only: Option<&HashSet<String>>) -> Result<Report, String> {
        report(&self.repo, &self.graph, &self.config, base, head, only)
    }
}

/// One stdio server retains at most one graph. Never retain file bodies or
/// tool answers. The caller still reads the current code and history.
#[derive(Default)]
pub(crate) struct SessionCache {
    last: Option<(Snapshot, Session)>,
    hashes: RandomState,
}

struct Snapshot {
    head: String,
    files: Vec<scan::Listed>,
    working: u64,
}

// Limit both retained memory and the additional validation work on dirty
// checkouts. If a snapshot is too large the ordinary scanner still works.
const MAX_PATHS: usize = 100_000;
const MAX_PATH_BYTES: usize = 8_000_000;
const MAX_EDGES: usize = 500_000;
const MAX_DIRTY_FILES: usize = 512;

impl SessionCache {
    /// Include the config even if ignored, and hash working bytes for every
    /// path without a reliable Git blob ID (including untracked manifests).
    fn working(&self, repo: &Repo, files: &[scan::Listed], config: Option<&[u8]>) -> Option<u64> {
        let mut hash = self.hashes.build_hasher();
        config.hash(&mut hash);
        let mut remaining = scan::SCAN_SIZE_MAX;
        for (i, file) in files.iter().filter(|file| file.blob.is_none()).enumerate() {
            if i == MAX_DIRTY_FILES {
                return None;
            }
            let bytes = repo.read(&file.path, remaining)?;
            remaining = remaining.checked_sub(bytes.len() as u64)?;
            bytes.hash(&mut hash);
        }
        Some(hash.finish())
    }

    pub(crate) fn with_session<T>(&mut self, folder: &Path, use_session: impl FnOnce(&Session) -> T) -> Result<T, String> {
        let previous = self.last.take();
        let (repo, head) = Repo::discover(folder, true)?;
        let config_bytes = repo.read(CONFIG_FILE, 1_000_000);
        let files = scan::listing(&repo)?;
        let key = head.and_then(|head| {
            if files.len() > MAX_PATHS || files.iter().map(|file| file.path.len()).sum::<usize>() > MAX_PATH_BYTES {
                return None;
            }
            Some((head, self.working(&repo, &files, config_bytes.as_deref())?))
        });
        if let Some((old, cached)) = previous {
            if cached.repo.root == repo.root && cached.repo.git_dir == repo.git_dir
                && key.as_ref().is_some_and(|(head, working)| old.head == *head && old.working == *working)
                && old.files == files
            {
                let result = use_session(&cached);
                self.last = Some((old, cached));
                return Ok(result);
            }
        }

        let config = scan::parse_config(config_bytes.as_deref())?;
        let (graph, stats) = scan::scan_listed(&repo, &config, &files)?;
        let fresh = Session { repo, config, graph, stats };
        // A dirty input that changed during linking cannot validate that graph.
        let keep = key.filter(|(_, working)| {
            fresh.stats.skipped == 0 && fresh.stats.edges <= MAX_EDGES
                && self.working(&fresh.repo, &files, config_bytes.as_deref()) == Some(*working)
        });
        let result = use_session(&fresh);
        if let Some((head, working)) = keep {
            self.last = Some((Snapshot { head, files, working }, fresh));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn cache_reuses_dirty_inputs_and_releases_stale_sessions() {
        let dir = std::env::temp_dir().join(format!("chain-brief-cache-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .current_dir(&dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
                .args(args).status().unwrap().success());
        };
        git(&["init", "-q"]);
        let mut cache = SessionCache::default();
        let check = |cache: &mut SessionCache| cache.with_session(&dir, |s| s.stats.read).unwrap();
        fs::write(dir.join("a.ts"), "export const a = 1;").unwrap();
        assert_eq!(check(&mut cache), 1);
        assert!(cache.last.is_none(), "unborn HEAD is not reusable");
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        fs::write(dir.join("b.ts"), "import './a';").unwrap();
        check(&mut cache);
        // An unchanged request must return this exact session, even with untracked files.
        cache.last.as_mut().unwrap().1.stats.read = usize::MAX;
        assert_eq!(check(&mut cache), usize::MAX);
        git(&["commit", "--allow-empty", "-qm", "change HEAD only"]);
        assert_eq!(check(&mut cache), 1);
        fs::write(dir.join(CONFIG_FILE), "bad config").unwrap();
        assert!(cache.with_session(&dir, |_| ()).is_err());
        assert!(cache.last.is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
