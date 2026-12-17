//! Bounded content cache for declaration token indices only. Import resolution,
//! test classification and receiver evidence are always computed afresh.
use super::index::{Kind, Record};
use super::Syntax;
use crate::lang::{script::Script, Language};
use crate::twin_tokens::hash;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const FORMAT: u32 = 5;
const MAX_BYTES: usize = 64 * 1024;
const SLOTS: u64 = 1024;
static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct Cache {
    folder: PathBuf,
    #[cfg(test)]
    misses: AtomicUsize,
}

impl Cache {
    pub(crate) fn new(git_dir: &Path) -> Self {
        Self {
            folder: git_dir.join("chain-brief/symbols"),
            #[cfg(test)]
            misses: AtomicUsize::new(0),
        }
    }

    pub(super) fn records(&self, raw: &str, syntax: &Syntax<'_>) -> Vec<Record> {
        // All four dialects share this parser. No Config setting affects
        // declarations. Include the reader version and fixed parsing profile.
        let mut digest = DefaultHasher::new();
        (FORMAT, Script.version(), "script-lexical", raw).hash(&mut digest);
        let key = digest.finish();
        let path = self.folder.join((key % SLOTS).to_string());
        if let Some(records) = load(&path, key, syntax) {
            return records;
        }
        #[cfg(test)]
        self.misses.fetch_add(1, Ordering::Relaxed);
        let records = syntax.declarations();
        // Direct mapping bounds the cache to 64 MiB. A slot collision evicts
        // an old entry. The full key is checked before accepting any hit.
        if 16 + records.len() * 24 <= MAX_BYTES {
            let mut bytes = key.to_le_bytes().to_vec();
            for r in &records {
                for field in [r.kind as usize, r.name, r.body, r.end, r.owner, r.ordinal] {
                    bytes.extend_from_slice(&(field as u32).to_le_bytes());
                }
            }
            bytes.extend_from_slice(&hash(&bytes).to_le_bytes());
            if fs::create_dir_all(&self.folder).is_ok() {
                let tmp = self
                    .folder
                    .join(format!(".{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
                if let Ok(mut file) = fs::File::create_new(&tmp) {
                    let written = file.write_all(&bytes).is_ok();
                    drop(file);
                    if !written || fs::rename(&tmp, path).is_err() {
                        let _ = fs::remove_file(tmp);
                    }
                }
            }
        }
        records
    }
}

fn load(path: &Path, key: u64, syntax: &Syntax<'_>) -> Option<Vec<Record>> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_BYTES || bytes.len() < 16 || !bytes.starts_with(&key.to_le_bytes()) {
        return None;
    }
    let (data, checksum) = bytes.split_at(bytes.len() - 8);
    if hash(data).to_le_bytes() != checksum {
        return None;
    }
    let mut rows = data[8..].chunks_exact(24);
    if !rows.remainder().is_empty() {
        return None;
    }
    let mut records = Vec::<Record>::with_capacity(rows.len());
    for row in &mut rows {
        let mut fields = row.chunks_exact(4).map(|x| u32::from_le_bytes(x.try_into().unwrap()) as usize);
        let kind = *Kind::ALL.get(fields.next()?)?;
        let r = Record {
            kind,
            name: fields.next()?,
            body: fields.next()?,
            end: fields.next()?,
            owner: fields.next()?,
            ordinal: fields.next()?,
        };
        if r.name == 0
            || r.name >= r.body
            || r.body > r.end
            || r.end >= syntax.t.len()
            || r.owner > records.len()
            || r.ordinal == 0
            || records.last().is_some_and(|prev| prev.name >= r.name)
        {
            return None;
        }
        records.push(r);
    }
    Some(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_reads_reuse_declarations_even_across_equal_sources() {
        let folder = std::env::temp_dir().join(format!("chain-brief-index-{}", std::process::id()));
        let cache = Cache::new(&folder);
        let text = "function make() { @x class S { static load(){} save(x: string): void; save(x: any) {} save(){} } const read = x => x; }";
        let cold = Syntax::parse(text, text, &cache).unwrap();
        let warm = Syntax::parse(text, text, &cache).unwrap();
        assert_eq!(cache.misses.load(Ordering::Relaxed), 1);
        assert_eq!(cold.records, warm.records);
        assert_eq!(
            warm.records.iter().map(|r| r.kind).collect::<Vec<_>>(),
            [
                Kind::Function,
                Kind::Class,
                Kind::Static,
                Kind::Signature,
                Kind::Method,
                Kind::Method,
                Kind::Arrow
            ]
        );
        assert_eq!(warm.records[5].ordinal, 2);
        assert_eq!(warm.records[6].owner, 1);
        assert!(warm.instance("S", "save").is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
