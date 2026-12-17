//! Immutable input for a committed comparison. Only regular, size-checked
//! sources reach the batch reader. Never consult working files for these paths.
use super::{Config, Repo, FILE_MAX};
use crate::lang::{script::Script, Language};
use crate::scan::Listed;
use std::collections::BTreeMap;

pub(crate) struct Revision<'a> {
    commit: &'a str,
    files: BTreeMap<String, Option<String>>,
}

impl<'a> Revision<'a> {
    pub(crate) fn open(repo: &Repo, config: &Config, commit: &'a str) -> Result<Self, String> {
        let entries = repo
            .list(&["ls-tree", "-rlz", commit])
            .ok_or("git ls-tree failed")?;
        let mut files = BTreeMap::new();
        for entry in entries {
            let (meta, path) = entry.split_once('\t').ok_or("bad Git tree entry")?;
            if !Script.accepts(path) || !config.measurable(path) {
                continue;
            }
            let fields: Vec<_> = meta.split_whitespace().collect();
            if let ["100644" | "100755", "blob", oid, size] = fields.as_slice() {
                let readable = size.parse::<u64>().is_ok_and(|n| n <= FILE_MAX);
                files.insert(path.into(), readable.then(|| oid.to_string()));
            }
        }
        Ok(Self { commit, files })
    }

    pub(super) fn listed(&self) -> Vec<Listed> {
        self.files
            .iter()
            .map(|(path, blob)| Listed {
                path: path.clone(),
                blob: blob.clone(),
            })
            .collect()
    }

    pub(crate) fn read(&self, repo: &Repo, paths: &[&str]) -> Vec<Option<Vec<u8>>> {
        // Callers provide short batches to limit the bytes held concurrently.
        let eligible = |path: &str| self.files.get(path).is_some_and(Option::is_some);
        let requests: Vec<_> = paths
            .iter()
            .copied()
            .filter(|p| eligible(p))
            .map(|p| (self.commit, p))
            .collect();
        let mut blobs = repo.blobs(&requests).into_iter();
        paths
            .iter()
            .map(|p| {
                if eligible(p) {
                    blobs.next().flatten()
                } else {
                    None
                }
            })
            .collect()
    }
}
