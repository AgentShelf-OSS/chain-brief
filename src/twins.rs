//! Similar files, not semantic equivalence. Stable token hashes are winnowed
//! (rightmost minimum in each sliding window); common fingerprints are removed.
//! No reader is changed: a separate profile-driven tokenizer supplies both views.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use crate::config::Config;
use crate::git::Repo;
use crate::json::Json;
use crate::lang::{self, LANGUAGES};
use crate::twin_tokens::{hash, tokenize_checked, Token};

const FILE_MAX: u64 = 1_000_000;
const PRINT_MAX: usize = 1_000;
const FILES_MAX: usize = 100_000;
const FINGERPRINT_MAX: usize = 8_192;
// Shared unique content only, across both views: at most 192 MB of in-memory
// Fingerprints (24 bytes each). The checked cache uses dictionary IDs and deltas.
const TOTAL_MAX: usize = 8_000_000;
const CANDIDATE_MAX: usize = 200_000;
const ANCHOR_MAX: usize = 32_768;
const CACHE_MAX: u64 = 256_000_000;
const CACHE_HEAD: &[u8] = b"chain-brief twins 4\n";
const TOKEN_VERSION: u32 = 3;
static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);

/// These tune matching, not whether the feature runs. Hard safety caps remain fixed.
#[derive(Clone, Debug)]
pub struct Settings {
    pub k: usize,
    pub window: usize,
    pub min: f64,
    pub min_tokens: usize,
    pub bucket_cap: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self { k: 15, window: 10, min: 80.0, min_tokens: 40, bucket_cap: 50 }
    }
}

pub fn percentage(number: f64) -> Result<f64, String> {
    if number.is_finite() && (1.0..=100.0).contains(&number) {
        Ok(number)
    } else {
        Err("twins minimum must be a percentage between 1 and 100".to_string())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Fingerprint {
    pub hash: u64,
    pub position: u32,
    pub line: u32,
    pub end: u32,
}

#[derive(Default)]
struct Index {
    tokens: usize,
    structure: Vec<Fingerprint>,
    names: Vec<Fingerprint>,
    limited: bool,
}

/// Rolling polynomial hashes avoid rehashing K tokens for every position.
/// A monotone queue implements winnowing in linear time, including equal hashes.
pub(crate) fn winnow(tokens: &[Token], k: usize, window: usize, names: bool) -> Option<Vec<Fingerprint>> {
    if tokens.len() < k || k == 0 || window == 0 {
        return Some(Vec::new());
    }
    const BASE: u64 = 0x100000001b3;
    let value = |at: usize| if names { tokens[at].names } else { tokens[at].structure };
    let mut power = 1u64;
    for _ in 1..k { power = power.wrapping_mul(BASE); }
    let mut rolling = 0u64;
    for at in 0..k { rolling = rolling.wrapping_mul(BASE).wrapping_add(value(at)); }
    let count = tokens.len() - k + 1;
    let width = window.min(count);
    let mut queue: VecDeque<(usize, u64)> = VecDeque::new();
    let mut last = None;
    let mut out = Vec::new();
    for at in 0..count {
        if at > 0 {
            rolling = rolling.wrapping_sub(value(at - 1).wrapping_mul(power)).wrapping_mul(BASE).wrapping_add(value(at + k - 1));
        }
        while queue.back().is_some_and(|&(_, hash)| hash >= rolling) { queue.pop_back(); }
        queue.push_back((at, rolling));
        while queue.front().is_some_and(|&(position, _)| position + width <= at) { queue.pop_front(); }
        if at + 1 < width { continue; }
        if let Some(&(position, hash)) = queue.front() {
            if last != Some(position) {
                out.push(Fingerprint { hash, position: position as u32, line: tokens[position].line, end: tokens[position + k - 1].line });
                if out.len() > FINGERPRINT_MAX { return None; }
                last = Some(position);
            }
        }
    }
    Some(out)
}

fn fingerprint(source: &str, language: &str, settings: &Settings) -> Index {
    let Some(tokens) = tokenize_checked(source, language) else {
        return Index { tokens: 200_001, limited: true, ..Index::default() };
    };
    if tokens.len() < settings.min_tokens { return Index::default(); }
    let (Some(structure), Some(names)) = (
        winnow(&tokens, settings.k, settings.window, false),
        winnow(&tokens, settings.k, settings.window, true),
    ) else { return Index { tokens: tokens.len(), limited: true, ..Index::default() } };
    Index { tokens: tokens.len(), structure, names, limited: false }
}

struct File {
    path: String,
    language: usize,
    blob: Option<String>,
    index: Arc<Index>,
    selected: bool,
}

#[derive(Default)]
pub struct Stats {
    pub read: usize,
    pub cached: usize,
    pub skipped: usize,
    pub ignored: usize,
    pub candidates: usize,
    pub query_upper_bound_rejected_files: usize,
    pub limited: bool,
    pub limits: Vec<Limit>,
    pub omitted_pair_details: usize,
}

pub struct Limit {
    pub bound: String,
    pub limit: usize,
    /// Units are named in `bound`: files, content indexes or candidate pairs.
    pub dropped: usize,
}

impl Stats {
    fn limit(&mut self, bound: &str, limit: usize, dropped: usize) {
        if dropped == 0 { return; }
        self.limited = true;
        if let Some(item) = self.limits.iter_mut().find(|item| item.bound == bound) {
            item.dropped += dropped;
        } else {
            self.limits.push(Limit { bound: bound.into(), limit, dropped });
        }
    }
}

/// Scores are weighted Dice shares of retained fingerprint occurrences.
/// Repeated occurrences count, so copying one repeated statement is not 100%.
#[derive(Clone)]
pub struct Pair {
    pub a: String,
    pub b: String,
    pub structure: f64,
    pub names: f64,
    pub identical: bool,
    pub spans: Vec<Span>,
}

#[derive(Clone)]
pub struct Span {
    pub a_start: u32,
    pub a_end: u32,
    pub b_start: u32,
    pub b_end: u32,
    pub tokens: usize,
}

pub struct Group {
    pub files: Vec<String>,
    pub pairs: Vec<Pair>,
}

pub struct Report {
    pub groups: Vec<Group>,
    pub stats: Stats,
    pub min: f64,
    pub missing: Vec<String>,
}

const DEFINITION: &str = "Scores: 100 * 2 * shared fingerprint occurrences / (A occurrences + B occurrences), after common hashes are removed. Structure blanks identifiers and literals; names keeps identifiers, blanks literals. Threshold applies to structure. Spans are structural token matches, not proof of equivalent behavior.";
const CANDIDATE_DEFINITION: &str = "Scored distinct structural profile pairs after query upper-bound pruning; excludes identical-blob shortcuts and exact retained-profile families. The existing candidate cap applies to these scored profile pairs; whole-repository runs have no query pruning.";
const IGNORED_DEFINITION: &str = "Over-common scoring hash buckets encountered by this run, summed across structure and names; not a repository-wide census.";
const QUERY_REJECTED_DEFINITION: &str = "Unselected peer files with nonzero eligible query overlap whose weighted upper bound fails every selected query; counts files, not profile pairs.";

impl Report {
    pub fn text(&self) -> String {
        let mut text = format!("## Twins\n\n{DEFINITION}\n\n");
        text.push_str(&format!("{} group(s), minimum {:.1}%; {} read, {} from cache, {} skipped; {} over-common scoring hash buckets.\n",
            self.groups.len(), self.min, self.stats.read, self.stats.cached, self.stats.skipped, self.stats.ignored));
        text.push_str(&format!("{} scored profile pairs after query upper-bound pruning; {} unselected peer files rejected by all query upper bounds (nonzero eligible overlap).\n",
            self.stats.candidates, self.stats.query_upper_bound_rejected_files));
        for item in &self.stats.limits {
            text.push_str(&format!("Bound reached: {} = {}; dropped {}. Group discovery is incomplete.\n", item.bound, item.limit, item.dropped));
        }
        if self.stats.omitted_pair_details > 0 {
            text.push_str(&format!("{} matching pair details omitted (top {} shown); this does not truncate group membership.\n", self.stats.omitted_pair_details, PRINT_MAX));
        }
        for path in &self.missing { text.push_str(&format!("- No comparable source: {}\n", Json::str(path).compact())); }
        for (number, group) in self.groups.iter().enumerate() {
            text.push_str(&format!("\n### Group {} ({} files)\n", number + 1, group.files.len()));
            for file in &group.files { text.push_str(&format!("- {}\n", Json::str(file).compact())); }
            for pair in &group.pairs {
                text.push_str(&format!("  {} <> {}: structure {:.1}%, names {:.1}%{}\n",
                    Json::str(&pair.a).compact(), Json::str(&pair.b).compact(), pair.structure, pair.names,
                    if pair.identical { " (identical blob)" } else { "" }));
                for span in &pair.spans {
                    text.push_str(&format!("    lines {}-{} <> {}-{} ({} matching tokens)\n", span.a_start, span.a_end, span.b_start, span.b_end, span.tokens));
                }
            }
        }
        text
    }

    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("schema", Json::num(1)),
            ("definition", Json::str(DEFINITION)),
            ("minimum", Json::num(self.min)),
            ("statsDefinitions", Json::obj(vec![
                ("candidatePairs", Json::str(CANDIDATE_DEFINITION)),
                ("ignoredHashes", Json::str(IGNORED_DEFINITION)),
                ("queryUpperBoundRejectedFiles", Json::str(QUERY_REJECTED_DEFINITION)),
            ])),
            ("stats", Json::obj(vec![
                ("read", Json::count(self.stats.read)), ("fromCache", Json::count(self.stats.cached)),
                ("skipped", Json::count(self.stats.skipped)), ("ignoredHashes", Json::count(self.stats.ignored)),
                ("candidatePairs", Json::count(self.stats.candidates)), ("limited", Json::Bool(self.stats.limited)),
                ("queryUpperBoundRejectedFiles", Json::count(self.stats.query_upper_bound_rejected_files)),
                ("limits", Json::Arr(self.stats.limits.iter().map(|item| Json::obj(vec![
                    ("bound", Json::str(&item.bound)), ("limit", Json::count(item.limit)),
                    ("dropped", Json::count(item.dropped)),
                ])).collect())),
                ("omittedPairDetails", Json::count(self.stats.omitted_pair_details)),
            ])),
            ("missing", Json::strings(&self.missing)),
            ("groups", Json::Arr(self.groups.iter().map(|group| Json::obj(vec![
                ("files", Json::strings(&group.files)),
                ("pairs", Json::Arr(group.pairs.iter().map(|pair| Json::obj(vec![
                    ("a", Json::str(&pair.a)), ("b", Json::str(&pair.b)),
                    ("structure", Json::num(pair.structure)), ("names", Json::num(pair.names)),
                    ("identicalBlob", Json::Bool(pair.identical)),
                    ("spans", Json::Arr(pair.spans.iter().map(|span| Json::obj(vec![
                        ("a", Json::Arr(vec![Json::num(span.a_start), Json::num(span.a_end)])),
                        ("b", Json::Arr(vec![Json::num(span.b_start), Json::num(span.b_end)])),
                        ("tokens", Json::count(span.tokens)),
                    ])).collect())),
                ])).collect())),
            ])).collect())),
        ])
    }
}

#[inline]
fn cache_take<'a>(bytes: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let value = bytes.get(..count)?;
    *bytes = &bytes[count..];
    Some(value)
}

#[inline]
fn cache_number(bytes: &mut &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(cache_take(bytes, 4)?.try_into().ok()?))
}

/// Canonical unsigned base-128 varints, at most five bytes. Reject overflow and
/// overlong encodings rather than letting malformed input wrap or consume on.
#[inline(always)]
fn cache_varint(bytes: &mut &[u8]) -> Option<u32> {
    let first = *cache_take(bytes, 1)?.first()?;
    // Position/line deltas and line spans usually fit in a single byte.
    if first < 128 { return Some(u32::from(first)); }
    let mut value = u32::from(first & 127);
    for shift in (7..35).step_by(7) {
        let byte = *cache_take(bytes, 1)?.first()?;
        if shift == 28 && byte > 15 { return None; }
        value |= u32::from(byte & 127) << shift;
        if byte < 128 {
            return (byte != 0).then_some(value);
        }
    }
    None
}

fn cache_push_varint(bytes: &mut Vec<u8>, mut value: u32) {
    while value >= 128 {
        bytes.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn cache_prints(bytes: &mut &[u8], dictionary: &[u64], tokens: usize, total: &mut usize) -> Option<Vec<Fingerprint>> {
    let count = cache_number(bytes)? as usize;
    *total = total.checked_add(count)?;
    // Every fingerprint needs at least four one-byte varints. Check before
    // allocating, including the shared bound across both views and all entries.
    if count > FINGERPRINT_MAX || *total > TOTAL_MAX || count.checked_mul(4)? > bytes.len() { return None; }
    let mut found = Vec::with_capacity(count);
    let (mut position, mut line) = (0u32, 0u32);
    for _ in 0..count {
        let hash = *dictionary.get(cache_varint(bytes)? as usize)?;
        position = position.checked_add(cache_varint(bytes)?)?;
        line = line.checked_add(cache_varint(bytes)?)?;
        let end = line.checked_add(cache_varint(bytes)?)?;
        if position > 200_000 || position as usize >= tokens || line == 0 || end > FILE_MAX as u32 + 1 { return None; }
        found.push(Fingerprint { hash, position, line, end });
    }
    Some(found)
}

/// V4: a sorted dictionary of unique stable hashes, then per-view sequences of
/// (hash ID, position delta, line delta, end-minus-line) unsigned varints.
/// Winnowing already emits monotone positions and lines; no matching data is lost.
/// A corrupt record invalidates the entire checked cache, never a partial prefix.
fn decode_cache(bytes: &[u8]) -> Option<HashMap<String, Arc<Index>>> {
    if bytes.len() as u64 > CACHE_MAX { return None; }
    let split = bytes.len().checked_sub(8)?;
    let expected = u64::from_le_bytes(bytes.get(split..)?.try_into().ok()?);
    let mut bytes = bytes.get(..split)?;
    if hash(bytes) != expected || cache_take(&mut bytes, CACHE_HEAD.len())? != CACHE_HEAD { return None; }
    let count = cache_number(&mut bytes)? as usize;
    if count > TOTAL_MAX || count.checked_mul(8)? > bytes.len() { return None; }
    let mut dictionary = Vec::with_capacity(count);
    for _ in 0..count {
        let value = u64::from_le_bytes(cache_take(&mut bytes, 8)?.try_into().ok()?);
        if dictionary.last().is_some_and(|last| *last >= value) { return None; }
        dictionary.push(value);
    }
    let mut found = HashMap::new();
    let mut total = 0usize;
    while !bytes.is_empty() {
        if found.len() >= FILES_MAX { return None; }
        let len = cache_number(&mut bytes)? as usize;
        if len > 256 { return None; }
        let key = std::str::from_utf8(cache_take(&mut bytes, len)?).ok()?.to_string();
        let tokens = cache_number(&mut bytes)? as usize;
        let limited = match cache_number(&mut bytes)? { 0 => false, 1 => true, _ => return None };
        if tokens > 200_002 || (tokens >= 200_001 && !limited) { return None; }
        let structure = cache_prints(&mut bytes, &dictionary, tokens, &mut total)?;
        let names = cache_prints(&mut bytes, &dictionary, tokens, &mut total)?;
        if found.insert(key, Arc::new(Index { tokens, structure, names, limited })).is_some() { return None; }
    }
    Some(found)
}

fn load_cache(repo: &Repo) -> HashMap<String, Arc<Index>> {
    let path = repo.git_dir.join("chain-brief/twins");
    if fs::symlink_metadata(&path).ok().is_none_or(|meta| !meta.is_file() || meta.len() > CACHE_MAX) { return HashMap::new(); }
    fs::read(path).ok().and_then(|bytes| decode_cache(&bytes)).unwrap_or_default()
}

fn encode_cache(entries: &BTreeMap<String, Arc<Index>>) -> Option<Vec<u8>> {
    if entries.len() > FILES_MAX { return None; }
    let mut total = 0usize;
    for (key, index) in entries {
        if key.len() > 256 || index.tokens > 200_002 || (index.tokens >= 200_001 && !index.limited)
            || index.structure.len() > FINGERPRINT_MAX || index.names.len() > FINGERPRINT_MAX { return None; }
        total = total.checked_add(index.structure.len())?.checked_add(index.names.len())?;
        if total > TOTAL_MAX { return None; }
    }
    let mut dictionary = Vec::with_capacity(total);
    for index in entries.values() {
        dictionary.extend(index.structure.iter().chain(&index.names).map(|fp| fp.hash));
    }
    dictionary.sort_unstable();
    dictionary.dedup();
    let mut bytes = CACHE_HEAD.to_vec();
    let number = |bytes: &mut Vec<u8>, n: usize| bytes.extend_from_slice(&(n as u32).to_le_bytes());
    number(&mut bytes, dictionary.len());
    for value in &dictionary { bytes.extend_from_slice(&value.to_le_bytes()); }
    for (key, index) in entries {
        number(&mut bytes, key.len());
        bytes.extend_from_slice(key.as_bytes());
        number(&mut bytes, index.tokens);
        number(&mut bytes, usize::from(index.limited));
        for prints in [&index.structure, &index.names] {
            number(&mut bytes, prints.len());
            let (mut position, mut line) = (0u32, 0u32);
            for fp in prints {
                if fp.position > 200_000 || fp.position as usize >= index.tokens || fp.line == 0 || fp.end > FILE_MAX as u32 + 1 { return None; }
                cache_push_varint(&mut bytes, dictionary.binary_search(&fp.hash).ok()? as u32);
                cache_push_varint(&mut bytes, fp.position.checked_sub(position)?);
                cache_push_varint(&mut bytes, fp.line.checked_sub(line)?);
                cache_push_varint(&mut bytes, fp.end.checked_sub(fp.line)?);
                (position, line) = (fp.position, fp.line);
            }
        }
        if bytes.len() as u64 + 8 > CACHE_MAX { return None; }
    }
    bytes.extend_from_slice(&hash(&bytes).to_le_bytes());
    Some(bytes)
}

fn store_cache(repo: &Repo, entries: &BTreeMap<String, Arc<Index>>) {
    let Some(bytes) = encode_cache(entries) else { return };
    let folder = repo.git_dir.join("chain-brief");
    let staged = folder.join(format!("twins.{}.{}", std::process::id(), NEXT_WRITE.fetch_add(1, Ordering::Relaxed)));
    if fs::create_dir_all(&folder).is_err() { return; }
    use std::io::Write;
    let Ok(mut file) = fs::OpenOptions::new().write(true).create_new(true).open(&staged) else { return };
    let written = file.write_all(&bytes).is_ok();
    drop(file);
    if !written || fs::rename(&staged, folder.join("twins")).is_err() { let _ = fs::remove_file(staged); }
}

struct Bucket {
    /// References to shared content groups, never expanded per-file memberships.
    groups: Vec<usize>,
    files: usize,
    last_group: usize,
}

struct Buckets {
    hashes: HashMap<(usize, u64), Bucket>,
    groups: Vec<Vec<usize>>,
}

/// Commonness counts paths but stores content-group references. Fifty paths
/// for one blob consume one membership per hash, not fifty. Across both views,
/// the stored membership count is bounded by the fingerprint budget itself.
#[cfg(test)]
fn buckets(files: &[File], names: bool, cap: usize) -> Buckets {
    filtered_buckets(files, names, cap, None)
}

/// Query runs retain postings only for hashes belonging to the query (or to
/// its candidates when collecting score denominators). Frequency still counts
/// every repository path, so query scores equal full-report scores.
fn filtered_buckets(files: &[File], names: bool, cap: usize, wanted: Option<&HashSet<(usize, u64)>>) -> Buckets {
    build_buckets(files, names, cap, wanted, wanted)
}

fn build_buckets(files: &[File], names: bool, cap: usize, wanted: Option<&HashSet<(usize, u64)>>,
    posted: Option<&HashSet<(usize, u64)>>) -> Buckets {
    if wanted.is_some_and(HashSet::is_empty) {
        return Buckets { hashes: HashMap::new(), groups: Vec::new() };
    }
    let blank = || Bucket { groups: Vec::new(), files: 0, last_group: usize::MAX };
    // With a query, the map itself is the wanted set. A single lookup both
    // filters hashes and finds their counter; stamps replace a per-file set.
    let mut buckets: HashMap<(usize, u64), Bucket> = wanted.map_or_else(HashMap::new,
        |wanted| wanted.iter().map(|&key| (key, blank())).collect());
    let post_all = posted.is_none() || wanted.zip(posted).is_some_and(|(a, b)| std::ptr::eq(a, b));
    let post_none = posted.is_some_and(HashSet::is_empty);
    let mut by_identity = HashMap::new();
    let mut groups: Vec<(&File, Vec<usize>)> = Vec::new();
    for (number, file) in files.iter().enumerate() {
        let next = groups.len();
        let group = *by_identity.entry((Arc::as_ptr(&file.index) as usize, file.language)).or_insert(next);
        if group == next { groups.push((file, Vec::new())); }
        groups[group].1.push(number);
    }
    for (group, (file, members)) in groups.iter().enumerate() {
        let prints = if names { &file.index.names } else { &file.index.structure };
        for fp in prints {
            let key = (file.language, fp.hash);
            let entry = if wanted.is_some() {
                let Some(entry) = buckets.get_mut(&key) else { continue };
                entry
            } else { buckets.entry(key).or_insert_with(&blank) };
            if entry.last_group == group { continue; }
            entry.last_group = group;
            entry.files = (entry.files + members.len()).min(cap + 1);
            if entry.files <= cap && (post_all || (!post_none && posted.is_some_and(|posted| posted.contains(&key)))) { entry.groups.push(group); }
            else { entry.groups = Vec::new(); }
        }
    }
    buckets.retain(|_, entry| entry.files > 0);
    Buckets { hashes: buckets, groups: groups.into_iter().map(|(_, members)| members).collect() }
}

/// A peer's full retained weight B is at least its weighted overlap O with a
/// query of weight A. Therefore Dice <= 200*O/(A+O), including private tails.
/// This is only an upper bound: survivors still receive the exact full score.
fn overlap_can_match(query_weight: usize, overlap: usize, min: f64) -> bool {
    overlap > 0 && 200.0 * overlap as f64 / (query_weight + overlap) as f64 + f64::EPSILON >= min
}

fn query_active(files: &[File], postings: &Buckets, cap: usize, min: f64, selected: &[bool]) -> (Vec<bool>, usize) {
    let queries = active_views(files, false, postings, cap, selected);
    let mut by_view = HashMap::new();
    let mut weights = Vec::new();
    let mut owners: HashMap<(usize, u64), Vec<(usize, usize)>> = HashMap::new();
    for (number, file) in files.iter().enumerate() {
        if !selected[number] || queries[number].is_empty() { continue; }
        let next = weights.len();
        let query = *by_view.entry((file.language, queries[number].clone())).or_insert(next);
        if query != next { continue; }
        weights.push(queries[number].iter().map(|item| item.1).sum::<usize>());
        for &(hash, count) in queries[number].iter() {
            owners.entry((file.language, hash)).or_default().push((query, count));
        }
    }
    let mut possible = vec![false; postings.groups.len()];
    for bucket in postings.hashes.values().filter(|bucket| bucket.files <= cap) {
        for &group in &bucket.groups { possible[group] = true; }
    }
    let mut active = selected.to_vec();
    let mut rejected_files = 0usize;
    let mut overlaps = vec![0usize; weights.len()];
    let mut stamps = vec![usize::MAX; weights.len()];
    let mut touched = Vec::new();
    let mut hashes = Vec::new();
    for (group, members) in postings.groups.iter().enumerate() {
        if !possible[group] || members.iter().all(|&file| selected[file]) { continue; }
        let file = &files[members[0]];
        hashes.clear();
        hashes.extend(file.index.structure.iter().filter(|fp| owners.contains_key(&(file.language, fp.hash))).map(|fp| fp.hash));
        hashes.sort_unstable();
        touched.clear();
        let mut at = 0;
        while at < hashes.len() {
            let hash = hashes[at];
            let start = at;
            while at < hashes.len() && hashes[at] == hash { at += 1; }
            for &(query, count) in &owners[&(file.language, hash)] {
                if stamps[query] != group {
                    stamps[query] = group;
                    overlaps[query] = 0;
                    touched.push(query);
                }
                overlaps[query] += count.min(at - start);
            }
        }
        if touched.iter().any(|&query| overlap_can_match(weights[query], overlaps[query], min)) {
            for &file in members { active[file] = true; }
        } else if !touched.is_empty() {
            rejected_files += members.iter().filter(|&&file| !selected[file]).count();
        }
    }
    (active, rejected_files)
}

fn wanted_hashes(files: &[File], active: &[bool], names: bool) -> HashSet<(usize, u64)> {
    files.iter().zip(active).filter(|(_, active)| **active).flat_map(|(file, _)| {
        let prints = if names { &file.index.names } else { &file.index.structure };
        prints.iter().map(move |fp| (file.language, fp.hash))
    }).collect()
}

fn counts(file: &File, names: bool, buckets: &Buckets, cap: usize) -> Vec<(u64, usize)> {
    let prints = if names { &file.index.names } else { &file.index.structure };
    let mut hashes: Vec<u64> = prints.iter().filter(|fp| buckets.hashes.get(&(file.language, fp.hash)).is_some_and(|bucket| bucket.files <= cap)).map(|fp| fp.hash).collect();
    hashes.sort_unstable();
    let mut out: Vec<(u64, usize)> = Vec::new();
    for hash in hashes {
        if let Some(last) = out.last_mut().filter(|last| last.0 == hash) { last.1 += 1; }
        else { out.push((hash, 1)); }
    }
    out
}

/// The derived score vectors share the same content identity as the index.
/// Otherwise fifty paths for one blob could multiply a bounded cache fiftyfold.
#[cfg(test)]
fn count_views(files: &[File], names: bool, buckets: &Buckets, cap: usize) -> Vec<Arc<Vec<(u64, usize)>>> {
    active_views(files, names, buckets, cap, &vec![true; files.len()])
}

fn active_views(files: &[File], names: bool, buckets: &Buckets, cap: usize, active: &[bool]) -> Vec<Arc<Vec<(u64, usize)>>> {
    let mut shared = HashMap::new();
    let empty = Arc::new(Vec::new());
    files.iter().zip(active).map(|(file, active)| {
        if !active { return empty.clone(); }
        shared.entry((Arc::as_ptr(&file.index) as usize, file.language))
            .or_insert_with(|| Arc::new(counts(file, names, buckets, cap))).clone()
    }).collect()
}

pub(crate) fn score(a: &[(u64, usize)], b: &[(u64, usize)]) -> f64 {
    let mut shared = 0;
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => { shared += a[i].1.min(b[j].1); i += 1; j += 1; }
        }
    }
    let denominator: usize = a.iter().chain(b).map(|item| item.1).sum();
    if denominator == 0 { 0.0 } else { 200.0 * shared as f64 / denominator as f64 }
}

/// Match anchors on equal token diagonals, merging overlapping K-token matches.
/// Each fingerprint can contribute at most one anchor (repeated hashes align in
/// occurrence order), avoiding the quadratic cross-product of repetitive input.
fn evidence(a: &File, b: &File, k: usize, allowed: &Buckets, cap: usize) -> Vec<Span> {
    let mut by_hash: HashMap<u64, VecDeque<&Fingerprint>> = HashMap::new();
    for fp in &b.index.structure {
        if allowed.hashes.get(&(b.language, fp.hash)).is_some_and(|items| items.files <= cap) {
            by_hash.entry(fp.hash).or_default().push_back(fp);
        }
    }
    let mut anchors = Vec::new();
    for left in &a.index.structure {
        if let Some(right) = by_hash.get_mut(&left.hash).and_then(VecDeque::pop_front) {
            anchors.push((i64::from(right.position) - i64::from(left.position), left, right));
            if anchors.len() >= ANCHOR_MAX { break; }
        }
    }
    anchors.sort_unstable_by_key(|(diagonal, left, _)| (*diagonal, left.position));
    let mut runs: Vec<(i64, u32, u32, Span)> = Vec::new();
    for (diagonal, left, right) in anchors {
        let end = left.position + k as u32;
        if let Some((_, _, last_end, span)) = runs.last_mut().filter(|(last, _, last_end, _)| *last == diagonal && left.position <= *last_end) {
            span.tokens += end.saturating_sub(*last_end) as usize;
            *last_end = (*last_end).max(end);
            span.a_end = span.a_end.max(left.end);
            span.b_end = span.b_end.max(right.end);
        } else {
            runs.push((diagonal, left.position, end, Span { a_start: left.line, a_end: left.end, b_start: right.line, b_end: right.end, tokens: k }));
        }
    }
    runs.sort_by_key(|(_, start, _, span)| (std::cmp::Reverse(span.tokens), *start));
    let mut kept: Vec<Span> = Vec::new();
    for (_, _, _, span) in runs {
        if kept.iter().any(|other| span.a_start <= other.a_end && other.a_start <= span.a_end) { continue; }
        kept.push(span);
        if kept.len() == 3 { break; }
    }
    kept
}

struct Union {
    parents: Vec<usize>,
    sizes: Vec<usize>,
}
impl Union {
    fn new(count: usize) -> Self { Self { parents: (0..count).collect(), sizes: vec![1; count] } }
    fn root(&mut self, mut at: usize) -> usize {
        while self.parents[at] != at {
            self.parents[at] = self.parents[self.parents[at]];
            at = self.parents[at];
        }
        at
    }
    fn join(&mut self, a: usize, b: usize) {
        let (mut a, mut b) = (self.root(a), self.root(b));
        if a == b { return; }
        if self.sizes[a] < self.sizes[b] { std::mem::swap(&mut a, &mut b); }
        self.parents[b] = a;
        self.sizes[a] += self.sizes[b];
    }
}

/// Build only the similarity index; never pay for import linking or cost shape.
/// Unchanged blobs share Arc-backed entries, including on the first run.
pub fn report(repo: &Repo, config: &Config, paths: &[String], minimum: Option<f64>) -> Result<Report, String> {
    let settings = &config.twins;
    let min = percentage(minimum.unwrap_or(settings.min))?;
    let listed = crate::scan::listing(repo)?;
    let cache = load_cache(repo);
    let mut stats = Stats::default();
    let mut files = Vec::new();
    let mut keys = Vec::new();
    let mut pending = Vec::new();
    let mut representative: HashMap<String, usize> = HashMap::new();
    let mut duplicates = Vec::new();
    let mut total = 0usize;
    let mut counted = HashSet::new();
    for listed in listed {
        if !config.measurable(&listed.path) { continue; }
        let Some(language) = lang::of(&listed.path) else { continue };
        if files.len() >= FILES_MAX { stats.limit("repository files", FILES_MAX, 1); stats.skipped += 1; continue; }
        let key = listed.blob.as_ref().map(|blob| format!("{}.{TOKEN_VERSION}.{}.{}.{}:{blob}", LANGUAGES[language].name(), settings.k, settings.window, settings.min_tokens));
        let mut index = Arc::new(Index::default());
        let number = files.len();
        if let Some(found) = key.as_ref().and_then(|key| cache.get(key)) {
            let count = found.structure.len() + found.names.len();
            if counted.contains(&key) || total + count <= TOTAL_MAX {
                if counted.insert(key.clone()) { total += count; }
                index = found.clone(); stats.cached += 1;
            } else { stats.limit("shared fingerprints (dropped content indexes)", TOTAL_MAX, 1); }
        } else if let Some(&first) = key.as_ref().and_then(|key| representative.get(key)) {
            duplicates.push((number, first));
        } else {
            pending.push(number);
            if let Some(key) = &key { representative.insert(key.clone(), number); }
        }
        let selected = paths.is_empty() || paths.iter().any(|path| listed.path == *path || lang::inside(&listed.path, path));
        files.push(File { path: listed.path, language, blob: listed.blob, index, selected });
        keys.push(key);
    }
    let workers = thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 16);
    let chunk = pending.len().div_ceil(workers).max(1);
    let used = AtomicUsize::new(total);
    let dropped = AtomicUsize::new(0);
    let fresh: Vec<(usize, Index)> = thread::scope(|scope| {
        let files = &files;
        let used = &used;
        let dropped = &dropped;
        let handles: Vec<_> = pending.chunks(chunk).map(|part| scope.spawn(move || part.iter().map(|&number| {
            let file = &files[number];
            let oversized = fs::symlink_metadata(repo.root.join(&file.path)).is_ok_and(|meta| meta.is_file() && meta.len() > FILE_MAX);
            let index = if oversized {
                // A sentinel distinguishable from token/fingerprint limits.
                Index { tokens: 200_002, limited: true, ..Index::default() }
            } else {
                repo.read(&file.path, FILE_MAX).and_then(|bytes| String::from_utf8(bytes).ok())
                    .map(|text| fingerprint(&text, LANGUAGES[file.language].name(), settings)).unwrap_or_default()
            };
            let count = index.structure.len() + index.names.len();
            if used.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(count).filter(|&sum| sum <= TOTAL_MAX)).is_err() {
                dropped.fetch_add(1, Ordering::Relaxed);
                (number, Index::default())
            } else { (number, index) }
        }).collect::<Vec<_>>())).collect();
        handles.into_iter().flat_map(|handle| handle.join().unwrap_or_default()).collect()
    });
    let changed = !fresh.is_empty();
    let budget_limited = dropped.load(Ordering::Relaxed) > 0 || stats.limited;
    stats.limit("shared fingerprints (dropped content indexes)", TOTAL_MAX, dropped.load(Ordering::Relaxed));
    for (number, index) in fresh {
        files[number].index = Arc::new(index);
        stats.read += 1;
    }
    for (number, first) in duplicates {
        files[number].index = files[first].index.clone();
        stats.cached += 1;
    }
    stats.skipped += files.iter().filter(|file| file.index.tokens == 0 || file.index.limited).count();
    for file in files.iter().filter(|file| file.index.limited) {
        match file.index.tokens {
            200_002 => stats.limit("source bytes per file (dropped files)", FILE_MAX as usize, 1),
            200_001 => stats.limit("tokens per file (dropped files)", 200_000, 1),
            _ => stats.limit("fingerprints per view per file (dropped files)", FINGERPRINT_MAX, 1),
        }
    }
    let mut entries = BTreeMap::new();
    for (file, key) in files.iter().zip(keys) {
        if let Some(key) = key { entries.entry(key).or_insert_with(|| file.index.clone()); }
    }
    if !budget_limited && (changed || entries.len() != cache.len()) { store_cache(repo, &entries); }
    let missing = paths.iter().filter(|path| !files.iter().any(|file| file.index.tokens > 0 && (file.path == **path || lang::inside(&file.path, path)))).cloned().collect();
    let groups = compare(&files, settings, min, &mut stats);
    Ok(Report { groups, stats, min, missing })
}

/// A lightweight rank is kept before materializing paths and line evidence.
/// Never retain more than PRINT_MAX pairs, even for a million-path clique.
#[derive(Clone, Copy)]
struct Detail { a: usize, b: usize, structure: f64, names: f64, identical: bool }

fn detail_order(a: &Detail, b: &Detail) -> std::cmp::Ordering {
    b.structure.total_cmp(&a.structure).then_with(|| b.names.total_cmp(&a.names))
        .then_with(|| (a.a, a.b).cmp(&(b.a, b.b)))
}

struct Details { top: Vec<Detail>, total: usize }
impl Details {
    fn new() -> Self { Self { top: Vec::new(), total: 0 } }
    fn add(&mut self, a: usize, b: usize, structure: f64, names: f64, identical: bool) {
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        let item = Detail { a, b, structure, names, identical };
        self.total += 1;
        let at = self.top.partition_point(|other| detail_order(other, &item).is_lt());
        if at < PRINT_MAX {
            self.top.insert(at, item);
            if self.top.len() > PRINT_MAX { self.top.pop(); }
        }
    }

    fn identical(&mut self, group: &[usize], files: &[File]) {
        let selected: Vec<_> = group.iter().copied().filter(|&file| files[file].selected).collect();
        let unselected = group.len() - selected.len();
        let pairs = group.len() * (group.len() - 1) / 2 - unselected * unselected.saturating_sub(1) / 2;
        let mut recorded = 0;
        'outer: for &a in group {
            let right = if files[a].selected { group } else { &selected };
            for &b in &right[right.partition_point(|&b| b <= a)..] {
                self.add(a, b, 100.0, 100.0, true);
                recorded += 1;
                // All omitted pairs rank below these lexicographic first pairs,
                // so they cannot enter the global top PRINT_MAX either.
                if recorded == PRINT_MAX { break 'outer; }
            }
        }
        self.total += pairs - recorded;
    }
}

/// Membership requires only a spanning star. Evidence is a separate operation:
/// each retained profile has at most bucket_cap (<=100) paths, because every
/// nonempty retained hash occurs in at most that many paths. Thus evidence
/// ranking has a small fixed per-profile bound, not an unbounded copy clique.
fn connect(left: &[usize], right: &[usize], structure: f64, files: &[File],
    names: &[Arc<Vec<(u64, usize)>>], union: &mut Union, details: &mut Details) {
    let Some(first) = left.iter().chain(right).copied().find(|&file| files[file].selected) else { return };
    for &other in left.iter().chain(right) { union.join(first, other); }
    let same = std::ptr::eq(left, right);
    for &a in left {
        for &b in right {
            if a == b || (same && a > b) || (!files[a].selected && !files[b].selected)
                || (files[a].blob.is_some() && files[a].blob == files[b].blob) { continue; }
            details.add(a, b, structure, score(&names[a], &names[b]), false);
        }
    }
}

fn compare(files: &[File], settings: &Settings, min: f64, stats: &mut Stats) -> Vec<Group> {
    let query = files.iter().any(|file| !file.selected);
    let selected: Vec<_> = files.iter().map(|file| file.selected).collect();
    let wanted = query.then(|| wanted_hashes(files, &selected, false));
    let postings = filtered_buckets(files, false, settings.bucket_cap, wanted.as_ref());
    // PATH candidates proved impossible by weighted overlap do not consume the
    // exact-comparison budget. The existing cap and deterministic ordering still
    // apply to surviving distinct structural profile pairs (whole runs unchanged).
    let active = if query {
        let (active, rejected_files) = query_active(files, &postings, settings.bucket_cap, min, &selected);
        stats.query_upper_bound_rejected_files = rejected_files;
        active
    } else { selected.clone() };
    // Candidate denominators include their non-query hashes too. Only their
    // hashes need global frequency counts; unrelated files need no count vector.
    let structure_buckets = if query && active != selected {
        build_buckets(files, false, settings.bucket_cap, Some(&wanted_hashes(files, &active, false)), wanted.as_ref())
    } else { postings };
    let structures = active_views(files, false, &structure_buckets, settings.bucket_cap, &active);
    let mut union = Union::new(files.len());
    let mut identical: BTreeMap<(usize, &str), Vec<usize>> = BTreeMap::new();
    for (number, file) in files.iter().enumerate() {
        if file.index.tokens > 0 {
            if let Some(blob) = file.blob.as_deref() { identical.entry((file.language, blob)).or_default().push(number); }
        }
    }
    let mut details = Details::new();
    for group in identical.values().filter(|group| group.len() > 1) {
        if !group.iter().any(|&number| files[number].selected) { continue; }
        let first = group.iter().copied().find(|&number| files[number].selected).unwrap_or(group[0]);
        for &other in group {
            if first == other { continue; }
            union.join(first, other);
        }
        details.identical(group, files);
    }

    // Equal retained structural multisets have exactly equal scores against
    // every other file. Collapse them before candidate generation, not after
    // visiting their quadratic number of pairs in every fingerprint bucket.
    let mut profiles: Vec<Vec<usize>> = Vec::new();
    let mut by_view = HashMap::new();
    let mut profile_of = vec![usize::MAX; files.len()];
    for (number, file) in files.iter().enumerate() {
        if !active[number] || structures[number].is_empty() { continue; }
        let next = profiles.len();
        let profile = *by_view.entry((file.language, structures[number].clone())).or_insert(next);
        if profile == next { profiles.push(Vec::new()); }
        profiles[profile].push(number);
        profile_of[number] = profile;
    }
    let selected_profiles: Vec<_> = profiles.iter().map(|group| group.iter().any(|&file| files[file].selected)).collect();
    let mut qualified = Vec::new();
    let mut name_profiles = vec![false; profiles.len()];
    for (profile, group) in profiles.iter().enumerate() {
        if selected_profiles[profile] && group.len() > 1 {
            qualified.push((profile, profile, 100.0));
            name_profiles[profile] = true;
        }
    }
    let mut stamps = vec![usize::MAX; profiles.len()];
    let mut dropped = 0;
    for (profile, group) in profiles.iter().enumerate() {
        if !selected_profiles[profile] { continue; }
        let first = group[0];
        let mut neighbors = Vec::new();
        for &(hash, _) in structures[first].iter() {
            let Some(bucket) = structure_buckets.hashes.get(&(files[first].language, hash)) else { continue };
            for &content in &bucket.groups {
                let other = profile_of[structure_buckets.groups[content][0]];
                if other == usize::MAX || other == profile || (selected_profiles[other] && other < profile) || stamps[other] == profile { continue; }
                stamps[other] = profile;
                neighbors.push(other);
            }
        }
        // Only this query profile's neighbors are sorted, never all repository
        // pairs. This also fixes which pairs survive a genuine candidate cap.
        neighbors.sort_unstable();
        for other in neighbors {
            if stats.candidates == CANDIDATE_MAX { dropped += 1; continue; }
            stats.candidates += 1;
            let structure = score(&structures[first], &structures[profiles[other][0]]);
            if structure + f64::EPSILON < min { continue; }
            qualified.push((profile, other, structure));
            name_profiles[profile] = true;
            name_profiles[other] = true;
        }
    }
    stats.limit("distinct structural profile candidate pairs (dropped pairs)", CANDIDATE_MAX, dropped);
    // Name scores cannot affect structural acceptance. Learn their global hash
    // frequencies only after exact structural qualification, but scan every
    // repository path so common hashes and private-tail denominators stay exact.
    let mut name_active = vec![false; files.len()];
    for (profile, group) in profiles.iter().enumerate() {
        if name_profiles[profile] { for &file in group { name_active[file] = true; } }
    }
    let name_buckets = build_buckets(files, true, settings.bucket_cap,
        query.then(|| wanted_hashes(files, &name_active, true)).as_ref(), Some(&HashSet::new()));
    // This is the number of common hashes encountered by the score work we
    // actually needed, not a repository-wide census; PATH pruning can reduce it.
    stats.ignored = structure_buckets.hashes.values().chain(name_buckets.hashes.values()).filter(|items| items.files > settings.bucket_cap).count();
    let names = active_views(files, true, &name_buckets, settings.bucket_cap, &name_active);
    for (left, right, structure) in qualified {
        connect(&profiles[left], &profiles[right], structure, files, &names, &mut union, &mut details);
    }
    stats.omitted_pair_details = details.total.saturating_sub(details.top.len());
    let mut grouped: BTreeMap<usize, Group> = BTreeMap::new();
    for (number, file) in files.iter().enumerate() {
        let root = union.root(number);
        if union.sizes[root] > 1 {
            grouped.entry(root).or_insert_with(|| Group { files: Vec::new(), pairs: Vec::new() }).files.push(file.path.clone());
        }
    }
    for detail in details.top {
        if let Some(group) = grouped.get_mut(&union.root(detail.a)) {
            group.pairs.push(make_pair(&files[detail.a], &files[detail.b], detail.structure, detail.names, detail.identical, settings, &structure_buckets));
        }
    }
    let mut groups: Vec<_> = grouped.into_values().collect();
    for group in &mut groups {
        group.pairs.sort_by(|a, b| b.structure.total_cmp(&a.structure).then_with(|| b.names.total_cmp(&a.names)).then_with(|| (&a.a, &a.b).cmp(&(&b.a, &b.b))));
    }
    groups.sort_by(|a, b| b.files.len().cmp(&a.files.len())
        .then_with(|| b.pairs.first().map_or(0.0, |p| p.structure).total_cmp(&a.pairs.first().map_or(0.0, |p| p.structure)))
        .then_with(|| a.files.cmp(&b.files)));
    groups
}

fn make_pair(a: &File, b: &File, structure: f64, names: f64, identical: bool, settings: &Settings, allowed: &Buckets) -> Pair {
    Pair { a: a.path.clone(), b: b.path.clone(), structure, names, identical,
        spans: evidence(a, b, settings.k, allowed, if identical { usize::MAX } else { settings.bucket_cap }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked_cache(mut body: Vec<u8>) -> Vec<u8> {
        body.extend_from_slice(&hash(&body).to_le_bytes());
        body
    }

    fn cache_record(dictionary: &[u64], prints: &[u8], count: u32) -> Vec<u8> {
        let mut bytes = CACHE_HEAD.to_vec();
        bytes.extend_from_slice(&(dictionary.len() as u32).to_le_bytes());
        for value in dictionary { bytes.extend_from_slice(&value.to_le_bytes()); }
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.push(b'x');
        bytes.extend_from_slice(&200_000u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes.extend_from_slice(prints);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes
    }

    #[test]
    fn compact_cache_roundtrips_both_views_repeated_hashes_and_large_deltas() {
        let mut entries = BTreeMap::new();
        let prints = vec![
            Fingerprint { hash: u64::MAX, position: 0, line: 1, end: 129 },
            Fingerprint { hash: 0, position: 128, line: 1, end: 1 },
            Fingerprint { hash: u64::MAX, position: 199_999, line: 1_000_000, end: 1_000_001 },
        ];
        entries.insert("boundary".into(), Arc::new(Index {
            tokens: 200_000, structure: prints.clone(), names: prints, limited: false,
        }));
        entries.insert("empty".into(), Arc::new(Index::default()));
        entries.insert("limited".into(), Arc::new(Index { tokens: 200_002, limited: true, ..Index::default() }));
        let source = "function step(value) {\n for (let i = 0; i < 20; i++) {\n value += i;\n }\n return value;\n}";
        entries.insert("winnowed".into(), Arc::new(fingerprint(source, "script", &Settings { min_tokens: 0, ..Settings::default() })));
        assert!(!entries["winnowed"].structure.is_empty());
        // Cross both dictionary-ID varint width boundaries (128 and 16,384).
        for entry in 0..2u64 {
            let view = |offset| (0..FINGERPRINT_MAX).map(|position| Fingerprint {
                hash: (entry * 2 + offset) * FINGERPRINT_MAX as u64 + position as u64,
                position: position as u32, line: position as u32 + 1, end: position as u32 + 1,
            }).collect();
            entries.insert(format!("dictionary{entry}"), Arc::new(Index {
                tokens: FINGERPRINT_MAX, structure: view(0), names: view(1), limited: false,
            }));
        }
        let bytes = encode_cache(&entries).unwrap();
        assert!(bytes.starts_with(b"chain-brief twins 4\n"));
        let found = decode_cache(&bytes).unwrap();
        assert_eq!(entries.len(), found.len());
        for (key, expected) in entries {
            let actual = &found[&key];
            assert_eq!(actual.tokens, expected.tokens);
            assert_eq!(actual.limited, expected.limited);
            assert_eq!(actual.structure, expected.structure);
            assert_eq!(actual.names, expected.names);
        }
        let repeated: Vec<_> = (0..FINGERPRINT_MAX).map(|position| Fingerprint {
            hash: 42, position: position as u32, line: position as u32 + 1, end: position as u32 + 1,
        }).collect();
        let entries = BTreeMap::from([("dense".into(), Arc::new(Index {
            tokens: FINGERPRINT_MAX, structure: repeated.clone(), names: repeated, limited: false,
        }))]);
        let bytes = encode_cache(&entries).unwrap();
        assert!(bytes.len() < 66_000, "four bytes per occurrence, one shared hash");
        assert_eq!(decode_cache(&bytes).unwrap()["dense"].structure.len(), FINGERPRINT_MAX);
    }

    #[test]
    fn compact_cache_rejects_truncation_corruption_old_headers_and_duplicate_keys() {
        let body = cache_record(&[42], &[0, 0, 1, 0], 1);
        let valid = checked_cache(body.clone());
        assert!(decode_cache(&valid).is_some());
        for end in 0..valid.len() { assert!(decode_cache(&valid[..end]).is_none()); }
        for at in 0..valid.len() {
            let mut corrupt = valid.clone();
            corrupt[at] ^= 1;
            assert!(decode_cache(&corrupt).is_none(), "byte {at}");
        }
        let mut old = body.clone();
        old[CACHE_HEAD.len() - 2] = b'3';
        assert!(decode_cache(&checked_cache(old)).is_none(), "old cache ignored even with a valid checksum");
        let mut duplicate = body.clone();
        duplicate.extend_from_slice(&body[CACHE_HEAD.len() + 4 + 8..]);
        assert!(decode_cache(&checked_cache(duplicate)).is_none());
        let mut trailing = body;
        trailing.push(0);
        assert!(decode_cache(&checked_cache(trailing)).is_none());
    }

    #[test]
    fn compact_cache_checks_varints_dictionary_coordinates_and_all_budgets() {
        for value in [0, 1, 127, 128, 16_383, 16_384, u32::MAX] {
            let mut bytes = Vec::new();
            cache_push_varint(&mut bytes, value);
            let mut remaining = bytes.as_slice();
            assert_eq!(cache_varint(&mut remaining), Some(value));
            assert!(remaining.is_empty());
            for end in 0..bytes.len() {
                assert!(cache_varint(&mut &bytes[..end]).is_none());
            }
        }
        for invalid in [&[128][..], &[128, 0], &[255, 255, 255, 255, 16], &[128, 128, 128, 128, 128], &[255, 255, 255, 255, 143, 0]] {
            assert!(cache_varint(&mut &invalid[..]).is_none());
        }
        for (dictionary, prints, count) in [
            (vec![42], vec![1, 0, 1, 0], 1), // Missing hash ID.
            (vec![42], vec![0, 0, 0, 0], 1), // Zero line.
            (vec![42], vec![0, 128, 0, 1, 0], 1), // Noncanonical position delta.
            (vec![42], vec![0, 255, 255, 255, 255, 15, 1, 0], 1), // Position bound.
            (vec![42], vec![0, 0, 255, 255, 255, 255, 15, 1], 1), // End overflow.
            (vec![42], vec![0, 0, 1, 0, 0, 0, 255, 255, 255, 255, 15, 0], 2), // Line overflow.
            (vec![42, 42], vec![0, 0, 1, 0], 1), // Duplicate dictionary hash.
            (vec![43, 42], vec![0, 0, 1, 0], 1), // Unsorted dictionary.
            (vec![], vec![0, 0, 1, 0], 1),
            (vec![42], vec![], FINGERPRINT_MAX as u32 + 1),
        ] {
            assert!(decode_cache(&checked_cache(cache_record(&dictionary, &prints, count))).is_none());
        }
        let mut dictionary_overflow = CACHE_HEAD.to_vec();
        dictionary_overflow.extend_from_slice(&(TOTAL_MAX as u32 + 1).to_le_bytes());
        assert!(decode_cache(&checked_cache(dictionary_overflow)).is_none());
        let prints = [1u32.to_le_bytes().as_slice(), &[0, 0, 1, 0]].concat();
        let mut total = TOTAL_MAX;
        assert!(cache_prints(&mut prints.as_slice(), &[42], 1, &mut total).is_none());
        let valid = checked_cache(cache_record(&[42], &[0, 0, 1, 0], 1));
        assert!(decode_cache(&valid).is_some(), "rejection must not retain partial state");
    }

    fn synthetic(number: usize, hashes: &[u64], selected: bool) -> File {
        let prints: Vec<_> = hashes.iter().enumerate().map(|(position, &hash)| Fingerprint {
            hash, position: position as u32, line: position as u32 + 1, end: position as u32 + 1,
        }).collect();
        File { path: format!("{number:06}.ts"), language: 0, blob: Some(number.to_string()), selected,
            index: Arc::new(Index { tokens: 100, structure: prints.clone(), names: prints, limited: false }) }
    }

    #[test]
    fn weighted_query_upper_bound_never_rejects_a_full_dice_match() {
        let mut random = 37u64;
        for _ in 0..20_000 {
            let mut a = Vec::new();
            let mut b = Vec::new();
            let mut overlap = 0usize;
            for hash in 0..12 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let left = (random >> 32) as usize % 6;
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let right = (random >> 32) as usize % 6;
                if left > 0 { a.push((hash, left)); }
                if right > 0 { b.push((hash, right)); }
                overlap += left.min(right);
            }
            let weight = a.iter().map(|item| item.1).sum();
            let actual = score(&a, &b);
            for minimum in [1.0, 60.0, 80.0, 100.0] {
                if actual + f64::EPSILON >= minimum {
                    assert!(overlap_can_match(weight, overlap, minimum), "{a:?} {b:?} {minimum}");
                }
            }
        }
        assert!(overlap_can_match(6, 4, 80.0), "exact 80% upper boundary");
        assert!(overlap_can_match(4, 4, 100.0), "exact 100% boundary");
        assert!(!overlap_can_match(6, 3, 80.0));
    }

    #[test]
    fn query_filter_counts_occurrences_removes_common_hashes_and_keeps_any_query() {
        let repeated = |hash, count| std::iter::repeat_n(hash, count).collect::<Vec<_>>();
        let files = vec![
            synthetic(0, &[repeated(1, 8), repeated(2, 2)].concat(), true),
            synthetic(1, &[repeated(1, 8), repeated(3, 2)].concat(), false),
            synthetic(2, &[1], false),
            synthetic(3, &[7, 7, 8, 8], true),
            synthetic(4, &[7, 7, 8, 8], false),
            synthetic(5, &[1, 7], false),
        ];
        let selected: Vec<_> = files.iter().map(|file| file.selected).collect();
        let wanted = wanted_hashes(&files, &selected, false);
        let postings = filtered_buckets(&files, false, 50, Some(&wanted));
        let (active, rejected_files) = query_active(&files, &postings, 50, 80.0, &selected);
        assert_eq!(active, vec![true, true, false, true, true, false]);
        assert_eq!(rejected_files, 2, "file units, including a peer failing both queries");
        let groups = compare(&files, &Settings::default(), 80.0, &mut Stats::default());
        assert_eq!(groups.len(), 2);
        let partial = groups.iter().flat_map(|group| &group.pairs).find(|pair| pair.b == "000001.ts").unwrap();
        assert_eq!(partial.structure, 80.0);
        assert_eq!(partial.names, 80.0);
        assert_eq!(groups[0].pairs[0].structure, 100.0);

        let files = vec![
            synthetic(0, &[repeated(9, 8), repeated(1, 4)].concat(), true),
            synthetic(1, &[1, 1, 1, 1, 9], false),
            synthetic(2, &[9], false),
        ];
        let selected = vec![true, false, false];
        let wanted = wanted_hashes(&files, &selected, false);
        let postings = filtered_buckets(&files, false, 2, Some(&wanted));
        assert_eq!(query_active(&files, &postings, 2, 100.0, &selected), (vec![true, true, false], 0));
        let groups = compare(&files, &Settings { bucket_cap: 2, ..Settings::default() }, 100.0, &mut Stats::default());
        assert_eq!(groups[0].pairs[0].structure, 100.0);
        assert_eq!(groups[0].pairs[0].names, 100.0);
    }

    #[test]
    fn query_survivors_keep_private_tails_and_empty_profiles_keep_identical_blobs() {
        let files = vec![
            synthetic(0, &[1, 1, 1, 1], true),
            synthetic(1, &[1, 1, 1, 1, 2, 2, 2, 2], false),
            synthetic(2, &[2, 2, 2, 2], false),
        ];
        let mut stats = Stats::default();
        assert!(compare(&files, &Settings::default(), 80.0, &mut stats).is_empty());
        assert_eq!(stats.candidates, 1, "the upper bound admits a peer whose private tail later rejects it");
        let groups = compare(&files, &Settings::default(), 60.0, &mut Stats::default());
        let pair = &groups[0].pairs[0];
        assert!((pair.structure - 200.0 / 3.0).abs() < 0.001);
        assert_eq!(pair.names, pair.structure);
        assert!(!pair.spans.is_empty());
        let mut files = vec![synthetic(0, &[9, 9], true), synthetic(1, &[9, 9], false)];
        files[1].blob = files[0].blob.clone();
        let groups = compare(&files, &Settings { bucket_cap: 1, ..Settings::default() }, 100.0, &mut Stats::default());
        assert_eq!(groups.len(), 1);
        assert!(groups[0].pairs[0].identical);
        assert_eq!(groups[0].pairs[0].structure, 100.0);
        assert_eq!(groups[0].pairs[0].names, 100.0);
        assert!(!groups[0].pairs[0].spans.is_empty(), "identical evidence bypasses the commonness cap");
    }

    #[test]
    fn query_pruning_preserves_full_pair_scores_and_spans_with_random_private_tails() {
        let mut random = 83u64;
        let mut files = Vec::new();
        for number in 0..36 {
            let mut hashes = Vec::new();
            for hash in 0..16 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                hashes.extend(std::iter::repeat_n(hash, (random >> 32) as usize % 4));
            }
            hashes.extend([100 + number as u64, 100 + number as u64]);
            let mut file = synthetic(number, &hashes, true);
            let index = Arc::get_mut(&mut file.index).unwrap();
            for fp in &mut index.names {
                // Shared and private names differ from structural identities.
                fp.hash = if fp.hash < 5 { 0 } else { fp.hash + (number % 3) as u64 * 1_000 };
            }
            files.push(file);
        }
        for cap in [5, 20, 50] {
            for min in [40.0, 80.0, 100.0] {
                let settings = Settings { bucket_cap: cap, ..Settings::default() };
                for file in &mut files { file.selected = true; }
                let full = compare(&files, &settings, min, &mut Stats::default());
                for (number, file) in files.iter_mut().enumerate() { file.selected = number % 9 == 0; }
                let selected: HashSet<_> = files.iter().filter(|file| file.selected).map(|file| file.path.clone()).collect();
                let query = compare(&files, &settings, min, &mut Stats::default());
                let pairs = |groups: &[Group]| {
                    groups.iter().flat_map(|group| &group.pairs)
                        .filter(|pair| selected.contains(&pair.a) || selected.contains(&pair.b))
                        .map(|pair| ((pair.a.clone(), pair.b.clone()), (
                            pair.structure.to_bits(), pair.names.to_bits(), pair.identical,
                            pair.spans.iter().map(|span| (span.a_start, span.a_end, span.b_start, span.b_end, span.tokens)).collect::<Vec<_>>(),
                        ))).collect::<BTreeMap<_, _>>()
                };
                assert_eq!(pairs(&query), pairs(&full), "cap {cap}, min {min}");
            }
        }
    }

    #[test]
    fn query_counter_counts_peer_files_not_content_groups_and_public_scopes_are_explicit() {
        let query = synthetic(0, &[1, 1, 1, 1, 1, 1, 1, 1, 2, 2], true);
        let peer = synthetic(1, &[1], false);
        let alias = File { path: "000002.ts".into(), language: peer.language, blob: peer.blob.clone(),
            index: peer.index.clone(), selected: false };
        let files = vec![query, peer, alias, synthetic(3, &[9], false)];
        let mut stats = Stats::default();
        let groups = compare(&files, &Settings::default(), 80.0, &mut stats);
        assert!(groups.is_empty());
        assert_eq!(stats.query_upper_bound_rejected_files, 2, "one shared content group, two peer files; zero-overlap peer excluded");
        assert_eq!(stats.candidates, 0);
        let report = Report { groups, stats, min: 80.0, missing: Vec::new() };
        let json = report.json();
        assert_eq!(json.get("stats").unwrap().get("queryUpperBoundRejectedFiles").unwrap().as_f64(), Some(2.0));
        let definitions = json.get("statsDefinitions").unwrap();
        assert!(definitions.get("candidatePairs").unwrap().as_str().unwrap().contains("after query upper-bound pruning"));
        assert!(definitions.get("ignoredHashes").unwrap().as_str().unwrap().contains("not a repository-wide census"));
        assert!(definitions.get("queryUpperBoundRejectedFiles").unwrap().as_str().unwrap().contains("counts files, not profile pairs"));
        assert!(report.text().contains("scored profile pairs after query upper-bound pruning"));
        assert!(report.text().contains("over-common scoring hash buckets"));
    }

    #[test]
    fn dense_eight_thousand_file_groups_do_not_exhaust_pair_visits() {
        let mut files: Vec<_> = (0..8_000).map(|number| {
            let base = (number / 50 * 32) as u64;
            synthetic(number, &(base..base + 32).collect::<Vec<_>>(), true)
        }).collect();
        let start = std::time::Instant::now();
        let mut stats = Stats::default();
        let groups = compare(&files, &Settings::default(), 80.0, &mut stats);
        assert_eq!(groups.len(), 160);
        assert!(groups.iter().all(|group| group.files.len() == 50));
        assert!(!stats.limited);
        assert!(stats.limits.is_empty());
        assert_eq!(stats.candidates, 0, "equal structural profiles need no cross-profile score");
        assert_eq!(groups.iter().map(|group| group.pairs.len()).sum::<usize>(), PRINT_MAX);
        assert_eq!(stats.omitted_pair_details, 160 * (50 * 49 / 2) - PRINT_MAX);
        eprintln!("dense 8000 file grouping: {:?}", start.elapsed());
        if !cfg!(debug_assertions) { assert!(start.elapsed().as_secs_f64() < 2.0); }
        for (number, file) in files.iter_mut().enumerate() { file.selected = number == 0; }
        let start = std::time::Instant::now();
        let mut stats = Stats::default();
        let groups = compare(&files, &Settings::default(), 80.0, &mut stats);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 50);
        assert_eq!(groups[0].pairs.len(), 49);
        assert_eq!(stats.candidates, 0);
        assert_eq!(stats.omitted_pair_details, 0);
        assert!(!stats.limited);
        eprintln!("dense 8000 file PATH query: {:?}", start.elapsed());
        if !cfg!(debug_assertions) { assert!(start.elapsed().as_secs_f64() < 2.0); }
    }

    #[test]
    fn path_query_preserves_global_commonness_and_candidate_denominators() {
        let files = vec![
            synthetic(0, &[1, 1, 1, 1], true),
            synthetic(1, &[1, 1, 1, 1, 2, 2, 2, 2], false),
            synthetic(2, &[2, 2, 2, 2], false),
        ];
        let mut stats = Stats::default();
        let query = compare(&files, &Settings::default(), 60.0, &mut stats);
        assert_eq!(query.len(), 1);
        assert_eq!(query[0].files, vec!["000000.ts", "000001.ts"]);
        assert!((query[0].pairs[0].structure - 200.0 / 3.0).abs() < 0.001);
        assert_eq!(stats.candidates, 1, "do not compare two non-query files");
        let selected = vec![true, false, false];
        let wanted = wanted_hashes(&files, &selected, false);
        let postings = filtered_buckets(&files, false, 50, Some(&wanted));
        assert_eq!(postings.hashes.len(), 1);
        let active = vec![true, true, false];
        let frequencies = build_buckets(&files, false, 50, Some(&wanted_hashes(&files, &active, false)), Some(&wanted));
        assert_eq!(frequencies.hashes[&(0, 2)].files, 2);
        assert!(frequencies.hashes[&(0, 2)].groups.is_empty(), "only query hashes have postings");
        let views = active_views(&files, false, &frequencies, 50, &active);
        assert!(views[2].is_empty(), "no count vector for unrelated files");
    }

    #[test]
    fn identical_clique_counts_omitted_details_without_enumerating_all_pairs() {
        let mut files: Vec<_> = (0..8_000).map(|number| synthetic(number, &[1], number == 7_999)).collect();
        for file in &mut files { file.blob = Some("shared".into()); }
        let mut stats = Stats::default();
        let groups = compare(&files, &Settings::default(), 80.0, &mut stats);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 8_000);
        assert_eq!(groups[0].pairs.len(), PRINT_MAX);
        assert_eq!(stats.omitted_pair_details, 7_999 - PRINT_MAX);
        assert!(!stats.limited);
    }

    #[test]
    fn named_limits_count_dropped_units_separately_from_output_details() {
        let mut stats = Stats::default();
        stats.limit("source bytes per file (dropped files)", FILE_MAX as usize, 2);
        stats.limit("source bytes per file (dropped files)", FILE_MAX as usize, 3);
        stats.omitted_pair_details = 10;
        let report = Report { groups: Vec::new(), stats, min: 80.0, missing: Vec::new() };
        let value = report.json();
        let limits = value.get("stats").unwrap().get("limits").unwrap().as_arr().unwrap();
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].get("dropped").unwrap().as_f64(), Some(5.0));
        assert!(report.text().contains("source bytes per file (dropped files) = 1000000; dropped 5"));
        assert!(report.text().contains("10 matching pair details omitted"));
    }

    #[test]
    fn candidate_limit_counts_unique_dropped_profile_pairs_exactly() {
        // An affine plane: each of 29² points shares exactly one line with
        // every other point, while each line occurs in only 29 files.
        let files: Vec<_> = (0..841).map(|number| {
            let (x, y) = (number % 29, number / 29);
            let mut hashes = vec![10_000 + x as u64, 20_000 + number as u64];
            for slope in 0..29 {
                let intercept = (y + 29 - slope * x % 29) % 29;
                hashes.push((slope * 29 + intercept) as u64);
            }
            synthetic(number, &hashes, true)
        }).collect();
        let mut stats = Stats::default();
        assert!(compare(&files, &Settings::default(), 80.0, &mut stats).is_empty());
        assert_eq!(stats.candidates, CANDIDATE_MAX);
        assert!(stats.limited);
        assert_eq!(stats.limits.len(), 1);
        assert_eq!(stats.limits[0].bound, "distinct structural profile candidate pairs (dropped pairs)");
        assert_eq!(stats.limits[0].dropped, 841 * 840 / 2 - CANDIDATE_MAX);
    }

    #[test]
    fn winnowing_uses_rightmost_ties_and_keeps_short_windows() {
        let tokens: Vec<_> = (1..=12).map(|line| Token { structure: 7, names: 7, line }).collect();
        let found = winnow(&tokens, 3, 4, false).unwrap();
        assert_eq!(found[0].position, 3);
        assert_eq!(found.last().unwrap().position, 9);
        assert_eq!(winnow(&tokens[..3], 3, 10, false).unwrap().len(), 1);
        assert!(winnow(&tokens[..2], 3, 10, false).unwrap().is_empty());
    }

    #[test]
    fn dice_counts_occurrences_not_just_distinct_hashes() {
        assert_eq!(score(&[(1, 10)], &[(1, 10)]), 100.0);
        assert_eq!(score(&[(1, 2)], &[(1, 8)]), 40.0);
        assert_eq!(score(&[], &[]), 0.0);
    }

    #[test]
    fn union_groups_transitive_twins_once() {
        let mut union = Union::new(7);
        for at in 1..6 { union.join(at - 1, at); }
        let root = union.root(0);
        assert_eq!(union.sizes[root], 6);
        assert_ne!(union.root(0), union.root(6));
    }

    #[test]
    fn commonness_counts_files_and_removes_the_whole_bucket() {
        let make = |path: &str| File { path: path.into(), language: 0, blob: None, selected: true, index: Arc::new(Index {
            tokens: 100, structure: vec![Fingerprint { hash: 1, position: 0, line: 1, end: 1 }; 10], names: Vec::new(), limited: false,
        }) };
        let files: Vec<_> = (0..6).map(|n| make(&n.to_string())).collect();
        let buckets = buckets(&files, false, 5);
        assert_eq!(buckets.hashes[&(0, 1)].files, 6);
        assert!(buckets.hashes[&(0, 1)].groups.is_empty());
        assert!(counts(&files[0], false, &buckets, 5).is_empty());
    }

    #[test]
    fn shared_blob_score_vectors_are_not_duplicated() {
        let index = Arc::new(fingerprint(&"if (item.active) { item.run(); } else { item.stop(); }\n".repeat(100), "script", &Settings::default()));
        let files: Vec<_> = (0..50).map(|number| File {
            path: number.to_string(), language: 0, blob: Some("same".into()), index: index.clone(), selected: true,
        }).collect();
        let buckets = buckets(&files, false, 50);
        assert!(buckets.hashes.values().all(|entries| entries.files == 50 && entries.groups.len() == 1));
        let views = count_views(&files, false, &buckets, 50);
        assert!(views.iter().all(|view| Arc::ptr_eq(view, &views[0])));
        assert!(!views[0].is_empty());
    }

    #[test]
    fn settings_validate_bounds_and_unknown_keys() {
        assert!(Config::parse(r#"{"twinsK":0}"#).is_err());
        assert!(Config::parse(r#"{"twinsBucketCap":100000}"#).is_err());
        assert!(Config::parse(r#"{"twinsMin":0}"#).is_err());
        assert!(Config::parse(r#"{"twinsWindows":4}"#).is_err());
        assert_eq!(Config::parse(r#"{"twinsK":8,"twinsMin":75}"#).unwrap().twins.k, 8);
    }

    #[test]
    fn hostile_fingerprints_are_bounded() {
        for text in ["(".repeat(1_000_000), "name; ".repeat(166_666), "/*".repeat(500_000), "\"".repeat(1_000_000)] {
            let start = std::time::Instant::now();
            let found = fingerprint(&text, "script", &Settings::default());
            assert!(found.structure.len() <= FINGERPRINT_MAX);
            if !cfg!(debug_assertions) { assert!(start.elapsed().as_secs_f64() < 2.0); }
            eprintln!("twins {} bytes: {:?}", text.len(), start.elapsed());
        }
    }
}
