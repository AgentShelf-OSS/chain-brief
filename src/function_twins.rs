//! Function-level structural copies. Source is measured, never executed.
//! Cached extents and metadata are content keyed; paths are attached afterwards.
//! Exact normalized bodies share matching work even across different source blobs.
//! The catalog holds globally rare weighted profiles. Its inventory stamp is
//! independent of query paths. Changed inventories restore checked full profiles
//! before recomputing commonness; unchanged queries never read that payload.
//! Call/parameter records have separate checksums and are loaded only for output.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;

use crate::config::Config;
use crate::git::Repo;
use crate::json::Json;
use crate::lang::{self, LANGUAGES};
use crate::twin_tokens::{function_scan, hash, FunctionOmission, Token};
use crate::twins::{score, winnow};

const FILE_MAX: u64 = 1_000_000;
const CACHE_MAX: u64 = 512_000_000;
const FP_MAX: usize = 8_000_000;
const METADATA_MAX: usize = 32_000_000;
const UNITS_MAX: usize = 200_000;
const FILES_MAX: usize = 100_000;
const POSTINGS_MAX: usize = 20_000_000;
const COMPARISONS_MAX: usize = 500_000;
const DETAILS_MAX: usize = 5_000;
const UNREAD_PATHS_MAX: usize = 10;
const OUTPUT_MEMBERS_MAX: usize = 20_000;
const OUTPUT_METADATA_MAX: usize = 8_000_000;
const SIBLING_PAIRS_MAX: usize = 100_000;
const SIBLING_SUPPORT_MAX: usize = 200_000;
const CACHE_HEADER: &[u8] = b"chain-brief function twins 7\n";
// Raise when lexical extents, metadata completeness or normalized tokens change.
const READER_VERSION: usize = 10;
const OMISSION_BOUNDS: &[(&str, usize)] = &[
    ("source bytes per file", 1_000_000),
    ("raw tokens per file", 200_000),
    ("function generic header tokens", 256),
    ("function header tokens", 4096),
    ("function name bytes", 256),
    ("functions per file", 512),
    ("function body tokens per file", 200_000),
    ("fallback raw tokens per file", 200_000),
];
static NEXT: AtomicU64 = AtomicU64::new(0);
type ProfileKey<'a> = (usize, bool, &'a [(u64, usize)]);
type Correspondence = (usize, usize, f64);
type EvidenceKey<'a> = (&'a str, &'a str, &'a str);
type CanonicalProfiles = HashMap<usize, Arc<Vec<(u64, usize)>>>;

#[derive(Default)]
struct Bundle {
    units: Vec<Function>,
    unread: bool,
    omissions: Vec<FunctionOmission>,
    fingerprints_omitted: usize,
    oversized: bool,
    extent_reasons: Vec<(String, usize)>,
    source_unavailable: bool,
    measured_functions: usize,
    below_minimum: usize,
    recovered_functions: usize,
}

#[derive(Default)]
struct Details {
    calls: Vec<String>,
    parameters: Vec<String>,
    valid: bool,
}

struct Record {
    path: std::path::PathBuf,
    offset: u64,
    length: usize,
    budget: Arc<AtomicUsize>,
    bytes_read: AtomicUsize,
}

struct Function {
    name: String,
    simple: String,
    start: u32,
    end: u32,
    tokens: usize,
    digest: u64,
    names_digest: u64,
    structure: Arc<Vec<(u64, usize)>>,
    names: Arc<Vec<(u64, usize)>>,
    details: OnceLock<Details>,
    record: Option<Record>,
    call_reasons: Vec<String>,
    calls_complete: bool,
    parameters_complete: bool,
}

impl Function {
    fn details(&self) -> &Details {
        self.details.get_or_init(|| {
            let Some(record) = &self.record else { return Details::default() };
            let read = || -> Option<Details> {
                let mut file = fs::File::open(&record.path).ok()?;
                if !file.metadata().ok()?.is_file() || file.metadata().ok()?.len() > CACHE_MAX { return None; }
                file.seek(SeekFrom::Start(record.offset)).ok()?;
                let mut bytes = Vec::with_capacity(record.length);
                let read = file.take(record.length as u64).read_to_end(&mut bytes);
                record.bytes_read.store(bytes.len(), Ordering::Relaxed);
                if read.is_err() || bytes.len() != record.length { return None; }
                let split = bytes.len().checked_sub(8)?;
                if hash(&bytes[..split]) != u64::from_le_bytes(bytes[split..].try_into().ok()?) { return None; }
                let mut reader = Reader { bytes: &bytes[..split], strings: 0 };
                let calls = reader.strings(256)?;
                let parameters = reader.strings(64)?;
                if !reader.bytes.is_empty() { return None; }
                record.budget.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
                    |used| used.checked_add(reader.strings).filter(|&total| total <= METADATA_MAX)).ok()?;
                Some(Details { calls, parameters, valid: true })
            };
            read().unwrap_or_default()
        })
    }
}
struct Source {
    path: String,
    language: usize,
    key: Option<String>,
    bundle: Arc<Bundle>,
    selected: bool,
}

struct LoadedCatalog {
    entries: HashMap<String, Arc<Bundle>>,
    ignored: usize,
    filtered: bool,
}

#[derive(Clone, Debug)]
pub struct Member {
    pub path: String,
    pub name: String,
    pub simple: String,
    pub start: u32,
    pub end: u32,
}

pub struct Pair {
    pub a: usize,
    pub b: usize,
    pub structure: f64,
    pub names: f64,
}

pub enum Difference {
    Calls { call: String, present: Vec<usize>, absent: Vec<usize> },
    Parameters { orders: Vec<ParameterOrder> },
}

pub struct ParameterOrder {
    pub member: usize,
    pub parameters: Vec<String>,
    pub members: Vec<usize>,
}

pub struct Group {
    pub name: String,
    pub same_name: bool,
    pub members: Vec<Member>,
    pub pairs: Vec<Pair>,
    pub differences: Vec<Difference>,
    pub copies: usize,
    pub omitted_members: usize,
}

#[derive(Default)]
pub struct Stats {
    pub read: usize,
    pub cached: usize,
    pub functions: usize,
    pub unread: usize,
    pub unread_paths: Vec<String>,
    pub structure_minimum: f64,
    pub ignored: usize,
    pub comparisons: usize,
    pub candidates: usize,
    pub pruned: usize,
    pub catalog_bytes_read: usize,
    pub metadata_records_read: usize,
    pub metadata_bytes_read: usize,
    pub profile_payload_bytes_read: usize,
    pub profile_payload_records_read: usize,
    pub catalog_profiles_decoded: usize,
    pub sibling_candidates: usize,
    pub sibling_body_pairs: usize,
    pub omitted_details: usize,
    pub limits: Vec<Limit>,
    pub omitted_members: usize,
    pub omitted_groups: usize,
    pub omitted_differences: usize,
    pub incomplete_calls: usize,
    pub incomplete_parameters: usize,
    pub unread_reasons: BTreeMap<String, usize>,
    pub extent_reasons: BTreeMap<String, usize>,
    pub incomplete_call_reasons: BTreeMap<String, usize>,
    pub source_reasons: BTreeMap<String, usize>,
    pub measured_functions: usize,
    pub below_minimum: usize,
    pub recovered_functions: usize,
    cache_dirty: bool,
    snapshot: u64,
    cached_filtered: bool,
}

pub struct Limit {
    pub bound: &'static str,
    pub limit: usize,
    pub dropped: usize,
}

pub struct Report {
    pub groups: Vec<Group>,
    pub drifted_groups: Vec<DriftedGroup>,
    pub stats: Stats,
}

pub struct SharedFunction {
    pub left: Member,
    pub right: Member,
    pub structure: f64,
}

pub struct SiblingEvidence {
    pub left_path: String,
    pub right_path: String,
    pub shared_count: usize,
    pub shared_functions: Vec<SharedFunction>,
}

pub struct DriftedGroup {
    pub group: Group,
    pub sibling_strength: usize,
    pub evidence: Vec<SiblingEvidence>,
}

impl DriftedGroup {
    fn json(&self) -> Json {
        let mut value = self.group.json();
        if let Json::Obj(fields) = &mut value {
            fields.push(("classification".into(), Json::str("siblingSameNameDiverged")));
            fields.push(("siblingStrength".into(), Json::count(self.sibling_strength)));
            fields.push(("evidence".into(), Json::Arr(self.evidence.iter().map(|evidence| Json::obj(vec![
                ("leftPath", Json::str(&evidence.left_path)), ("rightPath", Json::str(&evidence.right_path)),
                ("sharedNormalFunctionCount", Json::count(evidence.shared_count)),
                ("omittedSharedNormalFunctions", Json::count(evidence.shared_count.saturating_sub(evidence.shared_functions.len()))),
                ("sharedNormalFunctions", Json::Arr(evidence.shared_functions.iter().map(|shared| Json::obj(vec![
                    ("left", shared.left.json()), ("right", shared.right.json()), ("structure", Json::num(shared.structure)),
                ])).collect())),
            ])).collect())));
        }
        value
    }
}

impl Member {
    fn json(&self) -> Json {
        Json::obj(vec![
            ("path", Json::str(&self.path)), ("name", Json::str(&self.name)),
            ("simpleName", Json::str(&self.simple)), ("startLine", Json::num(self.start)), ("endLine", Json::num(self.end)),
        ])
    }
}

impl Group {
    fn json(&self) -> Json {
        Json::obj(vec![
            ("name", Json::str(&self.name)), ("sameName", Json::Bool(self.same_name)),
            ("copies", Json::count(self.copies)), ("omittedMembers", Json::count(self.omitted_members)),
            ("members", Json::Arr(self.members.iter().map(Member::json).collect())),
            ("pairs", Json::Arr(self.pairs.iter().map(|pair| Json::obj(vec![
                ("a", Json::count(pair.a)), ("b", Json::count(pair.b)),
                ("structure", Json::num(pair.structure)), ("names", Json::num(pair.names)),
            ])).collect())),
            ("differences", Json::Arr(self.differences.iter().map(|difference| match difference {
                Difference::Calls { call, present, absent } => Json::obj(vec![
                    ("kind", Json::str("calls")), ("call", Json::str(call)),
                    ("present", Json::Arr(present.iter().map(|&n| Json::count(n)).collect())),
                    ("absent", Json::Arr(absent.iter().map(|&n| Json::count(n)).collect())),
                ]),
                Difference::Parameters { orders } => Json::obj(vec![
                    ("kind", Json::str("parameterOrder")),
                    ("orders", Json::Arr(orders.iter().map(|order| Json::obj(vec![
                        ("member", Json::count(order.member)), ("parameters", Json::strings(&order.parameters)),
                        ("members", Json::Arr(order.members.iter().map(|&n| Json::count(n)).collect())),
                    ])).collect())),
                ]),
            }).collect())),
        ])
    }
}

impl Stats {
    fn omitted_unread_paths(&self) -> usize {
        self.unread.saturating_sub(self.unread_paths.len())
    }

    fn json(&self) -> Json {
        Json::obj(vec![
            ("read", Json::count(self.read)), ("fromCache", Json::count(self.cached)),
            ("functions", Json::count(self.functions)), ("unreadFiles", Json::count(self.unread)),
            ("structureMinimum", Json::num(self.structure_minimum)),
            ("unreadPaths", Json::strings(&self.unread_paths)),
            ("omittedUnreadPaths", Json::count(self.omitted_unread_paths())),
            ("ignoredHashes", Json::count(self.ignored)), ("comparisons", Json::count(self.comparisons)),
            ("candidatePairs", Json::count(self.candidates)), ("prunedPairs", Json::count(self.pruned)),
            ("candidate", Json::count(self.candidates)), ("upperBoundRejected", Json::count(self.pruned)),
            ("fullComparisons", Json::count(self.comparisons)),
            ("catalogBytesRead", Json::count(self.catalog_bytes_read)),
            ("metadataRecordsRead", Json::count(self.metadata_records_read)),
            ("metadataBytesRead", Json::count(self.metadata_bytes_read)),
            ("profilePayloadBytesRead", Json::count(self.profile_payload_bytes_read)),
            ("profilePayloadRecordsRead", Json::count(self.profile_payload_records_read)),
            ("catalogProfilesDecoded", Json::count(self.catalog_profiles_decoded)),
            ("filteredCatalog", Json::Bool(self.cached_filtered)),
            ("siblingCandidateFilePairs", Json::count(self.sibling_candidates)),
            ("siblingBodyPairs", Json::count(self.sibling_body_pairs)),
            ("unreadReasons", reasons_json(&self.unread_reasons)), ("extentReasons", reasons_json(&self.extent_reasons)),
            ("incompleteCallReasons", reasons_json(&self.incomplete_call_reasons)),
            ("sourceReasons", reasons_json(&self.source_reasons)),
            ("measuredFunctions", Json::count(self.measured_functions)),
            ("belowMinimumFunctions", Json::count(self.below_minimum)),
            ("recoveredFunctions", Json::count(self.recovered_functions)),
            ("omittedPairDetails", Json::count(self.omitted_details)),
            ("pairDetails", Json::str("bounded sample: complete qualifying pairs for small families; spanning edges for dense families")),
            ("omittedMembers", Json::count(self.omitted_members)), ("omittedGroups", Json::count(self.omitted_groups)),
            ("omittedDifferenceDetails", Json::count(self.omitted_differences)),
            ("outputTruncated", Json::Bool(self.omitted_members + self.omitted_groups + self.omitted_differences > 0)),
            ("incompleteCallMetadata", Json::count(self.incomplete_calls)),
            ("unavailableParameterMetadata", Json::count(self.incomplete_parameters)),
            ("limited", Json::Bool(!self.limits.is_empty())),
            ("limits", Json::Arr(self.limits.iter().map(|limit| Json::obj(vec![
                ("bound", Json::str(limit.bound)), ("limit", Json::count(limit.limit)), ("dropped", Json::count(limit.dropped)),
            ])).collect())),
        ])
    }

    fn limit(&mut self, bound: &'static str, limit: usize, dropped: usize) {
        if dropped == 0 { return; }
        if let Some(existing) = self.limits.iter_mut().find(|item| item.bound == bound) { existing.dropped += dropped; }
        else { self.limits.push(Limit { bound, limit, dropped }); }
    }
}

impl Report {
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("schema", Json::num(1)), ("functionGroups", Json::Arr(self.groups.iter().map(Group::json).collect())),
            ("driftedFunctionGroups", Json::Arr(self.drifted_groups.iter().map(DriftedGroup::json).collect())),
            ("functionStats", self.stats.json()),
        ])
    }

    pub fn text(&self) -> String {
        let mut text = format!("## Function twins\n\n{} normal group(s), {} drifted group(s), {} eligible function(s); {} read, {} from cache, {} unread file(s).\n",
            self.groups.len(), self.drifted_groups.len(), self.stats.functions, self.stats.read, self.stats.cached, self.stats.unread);
        text.push_str("A function twin shares body-token structure, not proven behavior. Structure blanks identifiers/literals; names keeps identifiers. Scores are weighted fingerprint Dice shares. SAME NAME is additional evidence, not a binding or equivalence claim.\n");
        if !self.stats.unread_paths.is_empty() {
            text.push_str("Unread paths across the repository");
            for path in &self.stats.unread_paths {
                text.push_str(&format!("\n- {}", Json::str(path).compact()));
            }
            text.push('\n');
            let omitted = self.stats.omitted_unread_paths();
            if omitted > 0 { text.push_str(&format!("Additional unread paths omitted: {omitted}.\n")); }
        }
        if self.stats.incomplete_calls > 0 {
            text.push_str(&format!("Call metadata incomplete for {} function(s) (reader limitation, unavailable cache record, or bound: 256 names / 256 bytes per name); call absence comparisons are suppressed in affected groups.\n", self.stats.incomplete_calls));
        }
        if self.stats.incomplete_parameters > 0 {
            text.push_str(&format!("Parameter metadata unavailable for {} function(s); their parameter-order comparisons are suppressed.\n", self.stats.incomplete_parameters));
        }
        for (reason, count) in &self.stats.source_reasons {
            text.push_str(&format!("Source diagnostic: {} ({} file(s)); separate from language-measure unread files.\n", reason, count));
        }
        for (reason, count) in &self.stats.extent_reasons {
            text.push_str(&format!("Extent diagnostic: {} ({}); separate from language-measure unread files.\n", reason, count));
        }
        for limit in &self.stats.limits {
            text.push_str(&format!("Bound reached: {} (limit {}, dropped {}); function results may be incomplete.\n", limit.bound, limit.limit, limit.dropped));
        }
        if self.stats.omitted_details > 0 {
            text.push_str(&format!("{} additional pair detail(s) omitted; group membership is retained.\n", self.stats.omitted_details));
        }
        if self.stats.omitted_members + self.stats.omitted_groups + self.stats.omitted_differences > 0 {
            text.push_str(&format!("Output budget: {} members, {} groups and {} difference details omitted (limits: {} members, {} metadata bytes); copy counts are retained.\n",
                self.stats.omitted_members, self.stats.omitted_groups, self.stats.omitted_differences, OUTPUT_MEMBERS_MAX, OUTPUT_METADATA_MAX));
        }
        let ordered = self.groups.iter().filter(|group| group.same_name).map(|group| (group, None))
            .chain(self.drifted_groups.iter().map(|drift| (&drift.group, Some(drift))))
            .chain(self.groups.iter().filter(|group| !group.same_name).map(|group| (group, None)));
        for (group, drift) in ordered {
            text.push_str(&format!("\n### {} — {} functions ({})\n", Json::str(&group.name).compact(), group.copies,
                if drift.is_some() { "DRIFTED SAME NAME" } else if group.same_name { "SAME NAME" } else { "different names" }));
            if let Some(drift) = drift {
                text.push_str(&format!("Sibling strength: {} distinct other shared normal functions.\n", drift.sibling_strength));
                for evidence in &drift.evidence {
                    text.push_str(&format!("  Sibling evidence {} <> {}: {}.\n", Json::str(&evidence.left_path).compact(),
                        Json::str(&evidence.right_path).compact(), evidence.shared_functions.iter().map(|shared|
                            format!("{} ({:.1}%)", Json::str(&shared.left.simple).compact(), shared.structure)).collect::<Vec<_>>().join(", ")));
                }
            }
            if group.omitted_members > 0 { text.push_str(&format!("{} member location(s) omitted by output budget.\n", group.omitted_members)); }
            for (at, member) in group.members.iter().enumerate() {
                text.push_str(&format!("- member {}: {}:{}-{} {}\n", at + 1, Json::str(&member.path).compact(), member.start, member.end, Json::str(&member.name).compact()));
            }
            for pair in &group.pairs {
                text.push_str(&format!("  members {} <> {}: structure {:.1}%, names {:.1}%", pair.a + 1, pair.b + 1, pair.structure, pair.names));
                if drift.is_none() && pair.names + f64::EPSILON < self.stats.structure_minimum {
                    text.push_str(&format!(" (only structure meets {}%)", self.stats.structure_minimum));
                }
                text.push('\n');
            }
            for difference in &group.differences {
                match difference {
                    Difference::Calls { call, present, absent } => text.push_str(&format!(
                        "  Call {}: present in member(s) {}; absent in member(s) {}.\n", Json::str(call).compact(), numbers(present), numbers(absent))),
                    Difference::Parameters { orders } => {
                        let values: Vec<_> = orders.iter().map(|order| format!("member(s) {} {}", numbers(&order.members), Json::strings(&order.parameters).compact())).collect();
                        text.push_str(&format!("  Parameter-name order differs (same prefix name set): {}.\n", values.join("; ")));
                    }
                }
            }
        }
        text
    }
}

fn reasons_json(reasons: &BTreeMap<String, usize>) -> Json {
    Json::Arr(reasons.iter().map(|(reason, count)| Json::obj(vec![("reason", Json::str(reason)), ("count", Json::count(*count))])).collect())
}

fn numbers(values: &[usize]) -> String {
    let mut text = values.iter().take(20).map(|n| (n + 1).to_string()).collect::<Vec<_>>().join(", ");
    if values.len() > 20 { text.push_str(&format!(" and {} more", values.len() - 20)); }
    text
}

/// Same escaping rules as Json::Str, counted without allocating a second string.
fn json_bytes(value: &str) -> usize {
    value.chars().fold(2, |size, ch| size + match ch {
        '"' | '\\' | '\n' | '\r' | '\t' => 2,
        ch if (ch as u32) < 0x20 || ch == '\u{2028}' || ch == '\u{2029}' => 6,
        ch => ch.len_utf8(),
    })
}

fn digest(tokens: &[Token], names: bool) -> u64 {
    tokens.iter().fold(0xcbf29ce484222325u64, |hash, token| (hash ^ if names { token.names } else { token.structure }).wrapping_mul(0x100000001b3))
}

fn build(path: &str, text: &str, config: &Config) -> Bundle {
    let scan = function_scan(path, text, config.twins_function_min_tokens);
    let mut bundle = Bundle { unread: scan.measure_unread, omissions: scan.omissions,
        measured_functions: scan.measured_functions, below_minimum: scan.below_minimum, recovered_functions: scan.recovered_functions,
        extent_reasons: scan.extent_reasons.into_iter().map(|reason| (reason.reason.to_string(), reason.count)).collect(), ..Bundle::default() };
    let k = config.twins.k.min(9);
    let window = config.twins.window.min(5);
    for unit in scan.units {
        let structure = winnow(&unit.tokens, k, window, false);
        let names = winnow(&unit.tokens, k, window, true);
        let (structure, names) = match (structure, names) {
            (Some(a), Some(b)) => (a, b),
            _ => { bundle.fingerprints_omitted += 1; (Vec::new(), Vec::new()) }
        };
        bundle.units.push(Function {
            name: unit.name, simple: unit.simple, start: unit.start, end: unit.end, tokens: unit.tokens.len(),
            digest: digest(&unit.tokens, false), names_digest: digest(&unit.tokens, true),
            structure: Arc::new(counted_prints(&structure)), names: Arc::new(counted_prints(&names)),
            details: OnceLock::from(Details { calls: unit.calls, parameters: unit.parameters, valid: true }),
            record: None, call_reasons: unit.call_reasons.into_iter().map(str::to_string).collect(),
            calls_complete: unit.calls_complete, parameters_complete: unit.parameters_complete,
        });
    }
    bundle
}

struct Reader<'a> { bytes: &'a [u8], strings: usize }
impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let found = self.bytes.get(..len)?;
        self.bytes = &self.bytes[len..];
        Some(found)
    }
    fn number(&mut self) -> Option<usize> { Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize) }
    fn wide(&mut self) -> Option<u64> { Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?)) }
    fn string(&mut self, max: usize) -> Option<String> {
        let size = self.number()?;
        if size > max { return None; }
        self.strings = self.strings.checked_add(size)?;
        if self.strings > METADATA_MAX { return None; }
        Some(std::str::from_utf8(self.take(size)?).ok()?.to_string())
    }
    fn strings(&mut self, max: usize) -> Option<Vec<String>> {
        let count = self.number()?;
        if count > max { return None; }
        (0..count).map(|_| self.string(1024)).collect()
    }
    fn profile(&mut self, total: &mut usize) -> Option<Arc<Vec<(u64, usize)>>> {
        let size = self.number()?;
        if size > 8192 || size.checked_mul(12)? > self.bytes.len() { return None; }
        *total += size;
        if *total > FP_MAX { return None; }
        let mut values = Vec::with_capacity(size);
        let mut sum = 0usize;
        for _ in 0..size {
            let value = self.wide()?;
            let count = self.number()?;
            sum += count;
            if count == 0 || sum > 8192 || values.last().is_some_and(|&(last, _)| last >= value) { return None; }
            values.push((value, count));
        }
        Some(Arc::new(values))
    }
}

fn load(repo: &Repo, stats: &mut Stats, snapshot: u64, dirty: bool) -> HashMap<String, Arc<Bundle>> {
    fn decode(repo: &Repo, bytes: &[u8], snapshot: u64, dirty: bool, stats: &mut Stats) -> Option<LoadedCatalog> {
        let split = bytes.len().checked_sub(8)?;
        let (data, checksum) = bytes.split_at(split);
        if hash(data) != u64::from_le_bytes(checksum.try_into().ok()?) { return None; }
        let mut reader = Reader { bytes: data, strings: 0 };
        if reader.take(CACHE_HEADER.len())? != CACHE_HEADER { return None; }
        let mut found = HashMap::new();
        let (mut total, mut units) = (0, 0);
        let generation = reader.wide()?;
        let payload_length = reader.wide()?;
        let filtered = reader.wide()? == snapshot && !dirty;
        let ignored = reader.number()?;
        if payload_length > CACHE_MAX { return None; }
        let payload = repo.git_dir.join(format!("chain-brief/function-twins-data-{generation:016x}"));
        let meta = fs::symlink_metadata(&payload).ok()?;
        if !meta.is_file() || meta.len() != payload_length { return None; }
        let profile_count = reader.number()?;
        if profile_count > UNITS_MAX * 2 { return None; }
        let mut payload_file = if filtered { None } else { Some(fs::File::open(&payload).ok()?) };
        let mut profiles = Vec::with_capacity(profile_count);
        let metadata_budget = Arc::new(AtomicUsize::new(0));
        let mut raw_total = 0usize;
        for _ in 0..profile_count {
            let offset = reader.wide()?;
            let length = reader.number()?;
            if !(12..=100_000).contains(&length) || offset.checked_add(length as u64)? > payload_length { return None; }
            let rare = reader.profile(&mut total)?;
            stats.catalog_profiles_decoded += 1;
            let profile = if let Some(file) = &mut payload_file {
                file.seek(SeekFrom::Start(offset)).ok()?;
                let mut bytes = Vec::with_capacity(length);
                let read = file.take(length as u64).read_to_end(&mut bytes);
                stats.profile_payload_bytes_read += bytes.len();
                stats.profile_payload_records_read += usize::from(!bytes.is_empty());
                if read.is_err() || bytes.len() != length { return None; }
                let split = length.checked_sub(8)?;
                if hash(&bytes[..split]) != u64::from_le_bytes(bytes[split..].try_into().ok()?) { return None; }
                let mut raw_reader = Reader { bytes: &bytes[..split], strings: 0 };
                let profile = raw_reader.profile(&mut raw_total)?;
                if !raw_reader.bytes.is_empty() { return None; }
                profile
            } else { rare };
            profiles.push(profile);
        }
        while !reader.bytes.is_empty() {
            if found.len() >= FILES_MAX { return None; }
            let key = reader.string(256)?;
            let unread = match reader.number()? { 0 => false, 1 => true, _ => return None };
            let omission_count = reader.number()?;
            if omission_count > OMISSION_BOUNDS.len() { return None; }
            let mut omissions = Vec::new();
            let mut seen_bounds = HashSet::new();
            for _ in 0..omission_count {
                let id = reader.number()?;
                if !seen_bounds.insert(id) { return None; }
                let &(bound, limit) = OMISSION_BOUNDS.get(id)?;
                let dropped = reader.number()?;
                if dropped == 0 || dropped > 200_000 { return None; }
                omissions.push(FunctionOmission { bound, limit, dropped });
            }
            let fingerprints_omitted = reader.number()?;
            let oversized = match reader.number()? { 0 => false, 1 => true, _ => return None };
            let source_unavailable = match reader.number()? { 0 => false, 1 => true, _ => return None };
            let measured_functions = reader.number()?;
            let below_minimum = reader.number()?;
            let recovered_functions = reader.number()?;
            if measured_functions > 200_000 || below_minimum > 200_000 || recovered_functions > 200_000 { return None; }
            let reason_count = reader.number()?;
            if reason_count > 64 { return None; }
            let mut extent_reasons = Vec::new();
            for _ in 0..reason_count {
                let reason = reader.string(256)?;
                let count = reader.number()?;
                if count == 0 || count > 200_000 { return None; }
                extent_reasons.push((reason, count));
            }
            let count = reader.number()?;
            if count > 512 { return None; }
            units += count;
            if units > UNITS_MAX { return None; }
            let mut functions = Vec::with_capacity(count);
            for _ in 0..count {
                let name = reader.string(1024)?;
                let simple = reader.string(1024)?;
                let start = reader.number()? as u32;
                let end = reader.number()? as u32;
                let tokens = reader.number()?;
                if start == 0 || end < start || end > 1_000_001 || tokens > 200_000 { return None; }
                let digest = reader.wide()?;
                let names_digest = reader.wide()?;
                let structure = profiles.get(reader.number()?)?.clone();
                let names = profiles.get(reader.number()?)?.clone();
                let calls_complete = match reader.number()? { 0 => false, 1 => true, _ => return None };
                let parameters_complete = match reader.number()? { 0 => false, 1 => true, _ => return None };
                let call_reasons = reader.strings(64)?;
                let offset = reader.wide()?;
                let length = reader.number()?;
                if !(16..=400_000).contains(&length) || offset.checked_add(length as u64)? > payload_length { return None; }
                functions.push(Function { name, simple, start, end, tokens, digest, names_digest, structure, names,
                    details: OnceLock::new(), record: Some(Record { path: payload.clone(), offset, length, budget: metadata_budget.clone(),
                        bytes_read: AtomicUsize::new(0) }), call_reasons,
                    calls_complete, parameters_complete });
            }
            if found.insert(key, Arc::new(Bundle { units: functions, unread, omissions, fingerprints_omitted, oversized, extent_reasons,
                source_unavailable, measured_functions, below_minimum, recovered_functions })).is_some() { return None; }
        }
        Some(LoadedCatalog { entries: found, ignored: if filtered { ignored } else { 0 }, filtered })
    }
    let path = repo.git_dir.join("chain-brief/function-twins");
    let Ok(file) = fs::File::open(&path) else { return HashMap::new() };
    if fs::symlink_metadata(&path).ok().is_none_or(|meta| !meta.is_file() || meta.len() > CACHE_MAX) { return HashMap::new(); }
    let mut bytes = Vec::new();
    if file.take(CACHE_MAX + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > CACHE_MAX { return HashMap::new(); }
    stats.catalog_bytes_read += bytes.len();
    match decode(repo, &bytes, snapshot, dirty, stats) {
        Some(loaded) => {
            stats.ignored += loaded.ignored; stats.cache_dirty = !loaded.filtered; stats.cached_filtered = loaded.filtered;
            loaded.entries
        },
        None => HashMap::new(),
    }
}

fn atomic_write(folder: &std::path::Path, name: &str, bytes: &[u8]) -> bool {
    if fs::create_dir_all(folder).is_err() { return false; }
    let staged = folder.join(format!("{name}.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let Ok(mut file) = fs::OpenOptions::new().write(true).create_new(true).open(&staged) else { return false };
    let success = file.write_all(bytes).is_ok();
    drop(file);
    if !success || fs::rename(&staged, folder.join(name)).is_err() { let _ = fs::remove_file(staged); return false; }
    true
}

fn store(repo: &Repo, entries: &BTreeMap<&str, &Arc<Bundle>>, snapshot: u64, ignored: usize,
    allowed: &HashMap<usize, HashSet<u64>>, name_allowed: &HashMap<usize, HashSet<u64>>) {
    fn number(bytes: &mut Vec<u8>, n: usize) { bytes.extend_from_slice(&(n as u32).to_le_bytes()); }
    fn string(bytes: &mut Vec<u8>, value: &str) { number(bytes, value.len()); bytes.extend_from_slice(value.as_bytes()); }
    fn strings(bytes: &mut Vec<u8>, values: &[String]) { number(bytes, values.len()); for value in values { string(bytes, value); } }
    let mut payload = Vec::new();
    fn profile(bytes: &mut Vec<u8>, values: &[(u64, usize)]) {
        number(bytes, values.len());
        for &(hash, count) in values { bytes.extend_from_slice(&hash.to_le_bytes()); number(bytes, count); }
    }
    let mut profiles: HashMap<ProfileKey<'_>, usize> = HashMap::new();
    let mut ordered_profiles = Vec::new();
    let language = |key: &str| LANGUAGES.iter().position(|language| key.starts_with(language.name())).unwrap_or(0);
    for (key, bundle) in entries {
        let language = language(key);
        for function in &bundle.units {
            for (names, profile) in [(false, &function.structure), (true, &function.names)] {
                let key = (language, names, profile.as_slice());
                if let std::collections::hash_map::Entry::Vacant(entry) = profiles.entry(key) {
                    entry.insert(ordered_profiles.len());
                    ordered_profiles.push((language, names, profile));
                }
            }
        }
    }
    let mut profile_records = Vec::new();
    for (_, _, values) in &ordered_profiles {
        let offset = payload.len();
        profile(&mut payload, values);
        let checksum = hash(&payload[offset..]);
        payload.extend_from_slice(&checksum.to_le_bytes());
        profile_records.push((offset, payload.len() - offset));
        if payload.len() as u64 > CACHE_MAX { return; }
    }
    let mut records = Vec::new();
    for bundle in entries.values() {
        for function in &bundle.units {
            let details = function.details();
            // A damaged old metadata record must never be laundered into an
            // apparently complete empty record by a partial cache refresh.
            if !details.valid { return; }
            let offset = payload.len();
            strings(&mut payload, &details.calls);
            strings(&mut payload, &details.parameters);
            let checksum = hash(&payload[offset..]);
            payload.extend_from_slice(&checksum.to_le_bytes());
            records.push((offset, payload.len() - offset));
            if payload.len() as u64 > CACHE_MAX { return; }
        }
    }
    let generation = hash(&payload);
    let mut bytes = CACHE_HEADER.to_vec();
    bytes.extend_from_slice(&generation.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&snapshot.to_le_bytes());
    number(&mut bytes, ignored);
    number(&mut bytes, ordered_profiles.len());
    for ((language, names, values), (offset, length)) in ordered_profiles.into_iter().zip(profile_records) {
        bytes.extend_from_slice(&(offset as u64).to_le_bytes()); number(&mut bytes, length);
        let selected = if names { name_allowed.get(&language) } else { allowed.get(&language) };
        profile(&mut bytes, &counted(values, selected));
    }
    let mut records = records.into_iter();
    for (key, bundle) in entries {
        string(&mut bytes, key);
        number(&mut bytes, usize::from(bundle.unread));
        number(&mut bytes, bundle.omissions.len());
        for omission in &bundle.omissions {
            let Some(id) = OMISSION_BOUNDS.iter().position(|&(bound, limit)| bound == omission.bound && limit == omission.limit) else { return };
            number(&mut bytes, id);
            number(&mut bytes, omission.dropped);
        }
        number(&mut bytes, bundle.fingerprints_omitted);
        number(&mut bytes, usize::from(bundle.oversized));
        number(&mut bytes, usize::from(bundle.source_unavailable));
        number(&mut bytes, bundle.measured_functions);
        number(&mut bytes, bundle.below_minimum);
        number(&mut bytes, bundle.recovered_functions);
        number(&mut bytes, bundle.extent_reasons.len());
        for (reason, count) in &bundle.extent_reasons { string(&mut bytes, reason); number(&mut bytes, *count); }
        number(&mut bytes, bundle.units.len());
        for function in &bundle.units {
            string(&mut bytes, &function.name);
            string(&mut bytes, &function.simple);
            number(&mut bytes, function.start as usize);
            number(&mut bytes, function.end as usize);
            number(&mut bytes, function.tokens);
            bytes.extend_from_slice(&function.digest.to_le_bytes());
            bytes.extend_from_slice(&function.names_digest.to_le_bytes());
            number(&mut bytes, profiles[&(language(key), false, function.structure.as_slice())]);
            number(&mut bytes, profiles[&(language(key), true, function.names.as_slice())]);
            number(&mut bytes, usize::from(function.calls_complete));
            number(&mut bytes, usize::from(function.parameters_complete));
            strings(&mut bytes, &function.call_reasons);
            let Some((offset, length)) = records.next() else { return };
            bytes.extend_from_slice(&(offset as u64).to_le_bytes());
            number(&mut bytes, length);
        }
        if bytes.len() as u64 > CACHE_MAX { return; }
    }
    bytes.extend_from_slice(&hash(&bytes).to_le_bytes());
    let folder = repo.git_dir.join("chain-brief");
    if atomic_write(&folder, &format!("function-twins-data-{generation:016x}"), &payload) {
        atomic_write(&folder, "function-twins", &bytes);
    }
}

mod revision;
pub(crate) use revision::Revision;

fn sources(repo: &Repo, config: &Config, paths: &[String], stats: &mut Stats, revision: Option<&Revision<'_>>) -> Result<Vec<Source>, String> {
    let listed = match revision {
        Some(revision) => revision.listed(),
        None => crate::scan::listing(repo)?,
    };
    // The compact rare catalog is valid only for this exact repository-wide
    // inventory and matching settings. A refresh restores checked full profiles
    // from the payload before recomputing commonness, never partial denominators.
    let mut inventory = format!("{READER_VERSION}:{}:{}:{}:{}\n", config.twins.k.min(9),
        config.twins.window.min(5), config.twins_function_min_tokens, config.twins.bucket_cap);
    let mut dirty = false;
    for entry in &listed {
        if !config.measurable(&entry.path) || lang::of(&entry.path).is_none() { continue; }
        inventory.push_str(&format!("{}:{}:{}\n", entry.path.len(), entry.path, entry.blob.as_deref().unwrap_or("dirty")));
        dirty |= entry.blob.is_none();
    }
    let snapshot = hash(inventory.as_bytes());
    stats.snapshot = snapshot;
    let cache = load(repo, stats, snapshot, dirty);
    let mut sources = Vec::new();
    let mut pending = Vec::new();
    let mut shared = HashMap::new();
    let mut copies = Vec::new();
    let mut counted = HashSet::new();
    let mut total = 0;
    let mut cached_units = 0;
    let mut cached_metadata = 0;
    for listed in listed {
        if !config.measurable(&listed.path) { continue; }
        let Some(language) = lang::of(&listed.path) else { continue };
        if sources.len() >= FILES_MAX { stats.limit("eligible source files", FILES_MAX, 1); continue; }
        let key = listed.blob.as_ref().map(|blob| format!(
            "{}.{READER_VERSION}.{}.{}.{}:{blob}", dialect(language, &listed.path), config.twins.k.min(9), config.twins.window.min(5), config.twins_function_min_tokens));
        let number = sources.len();
        let bundle = if let Some(found) = key.as_ref().and_then(|key| cache.get(key)) {
            stats.cached += 1;
            if counted.insert(key.clone()) {
                total += weight(found); cached_units += found.units.len();
                cached_metadata += metadata_weight(found) + key.as_ref().map_or(0, String::len);
            }
            found.clone()
        } else {
            if let Some(&first) = key.as_ref().and_then(|key| shared.get(key)) { copies.push((number, first)); stats.cached += 1; }
            else {
                pending.push(number);
                if let Some(key) = &key { shared.insert(key.clone(), number); }
            }
            Arc::new(Bundle::default())
        };
        let selected = paths.is_empty() || paths.iter().any(|path| listed.path == *path || lang::inside(&listed.path, path));
        sources.push(Source { path: listed.path, language, key, bundle, selected });
    }
    if !pending.is_empty() && stats.cached_filtered {
        stats.ignored = 0;
        stats.cached_filtered = false;
        let full = load(repo, stats, snapshot, true);
        for source in &mut sources {
            if let Some(bundle) = source.key.as_ref().and_then(|key| full.get(key)) { source.bundle = bundle.clone(); }
        }
    }
    let budget = AtomicUsize::new(total);
    let rejected = AtomicUsize::new(0);
    let unit_budget = AtomicUsize::new(cached_units);
    let rejected_units = AtomicUsize::new(0);
    // Fresh metadata and lazy cached records share one byte budget. Otherwise
    // a mixed refresh could allocate a full fresh budget plus a second cached
    // budget later while rendering differences.
    let metadata = sources.iter().flat_map(|source| &source.bundle.units)
        .find_map(|function| function.record.as_ref().map(|record| record.budget.clone()))
        .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
    metadata.store(cached_metadata, Ordering::Relaxed);
    let rejected_metadata = AtomicUsize::new(0);
    let workers = thread::available_parallelism().map_or(1, |count| count.get()).clamp(1, 16);
    let chunk = pending.len().div_ceil(workers).max(1);
    let results: Vec<_> = thread::scope(|scope| {
        let sources = &sources;
        let budget = &budget;
        let rejected = &rejected;
        let unit_budget = &unit_budget;
        let rejected_units = &rejected_units;
        let metadata = &metadata;
        let rejected_metadata = &rejected_metadata;
        let handles: Vec<_> = pending.chunks(chunk).map(|part| scope.spawn(move || {
            let mut batch = Vec::new().into_iter();
            part.iter().enumerate().map(|(i, &number)| {
            let source = &sources[number];
            let bytes = if let Some(revision) = revision {
                if batch.len() == 0 {
                    let paths: Vec<_> = part[i..].iter().take(4).map(|&n| sources[n].path.as_str()).collect();
                    batch = revision.read(repo, &paths).into_iter();
                }
                batch.next().flatten()
            } else {
                repo.read(&source.path, FILE_MAX)
            };
            let mut bundle = match bytes {
                Some(bytes) => build(&source.path, &String::from_utf8_lossy(&bytes), config),
                None => {
                    let oversized = if revision.is_some() { source.key.is_none() }
                        else { fs::symlink_metadata(repo.root.join(&source.path)).ok().is_some_and(|meta| meta.is_file() && meta.len() > FILE_MAX) };
                    Bundle { source_unavailable: !oversized, oversized, ..Bundle::default() }
                }
            };
            let start = unit_budget.fetch_add(bundle.units.len(), Ordering::Relaxed);
            let keep = UNITS_MAX.saturating_sub(start).min(bundle.units.len());
            rejected_units.fetch_add(bundle.units.len() - keep, Ordering::Relaxed);
            bundle.units.truncate(keep);
            let bytes = metadata_weight(&bundle) + source.key.as_ref().map_or(0, String::len);
            if metadata.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(bytes).filter(|&sum| sum <= METADATA_MAX)).is_err() {
                rejected_metadata.fetch_add(bytes, Ordering::Relaxed);
                bundle.units.clear();
            }
            let count = weight(&bundle);
            if budget.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(count).filter(|&sum| sum <= FP_MAX)).is_err() {
                rejected.fetch_add(count, Ordering::Relaxed);
                for function in &mut bundle.units { function.structure = Arc::default(); function.names = Arc::default(); }
            }
            (number, Arc::new(bundle))
            }).collect::<Vec<_>>()
        })).collect();
        handles.into_iter().flat_map(|handle| handle.join().unwrap_or_default()).collect()
    });
    let fresh = !results.is_empty();
    for (number, bundle) in results { sources[number].bundle = bundle; stats.read += 1; }
    for (number, first) in copies { sources[number].bundle = sources[first].bundle.clone(); }
    let lost = rejected.load(Ordering::Relaxed);
    stats.limit("function fingerprint occurrences", FP_MAX, lost);
    let lost_units = rejected_units.load(Ordering::Relaxed);
    stats.limit("cached distinct functions", UNITS_MAX, lost_units);
    let lost_metadata = rejected_metadata.load(Ordering::Relaxed);
    stats.limit("function metadata bytes", METADATA_MAX, lost_metadata);
    for source in &sources {
        if source.bundle.unread {
            stats.unread += 1;
            *stats.unread_reasons.entry("language measure returned unread".into()).or_default() += 1;
            // listing() orders paths before extraction, including cache hits and identical blobs.
            if stats.unread_paths.len() < UNREAD_PATHS_MAX {
                stats.unread_paths.push(source.path.clone());
            }
        }
        stats.measured_functions += source.bundle.measured_functions;
        stats.below_minimum += source.bundle.below_minimum;
        stats.recovered_functions += source.bundle.recovered_functions;
        if source.bundle.source_unavailable { *stats.source_reasons.entry("source read unavailable".into()).or_default() += 1; }
        if source.bundle.oversized { *stats.source_reasons.entry("source byte limit".into()).or_default() += 1; }
        for (reason, count) in &source.bundle.extent_reasons { *stats.extent_reasons.entry(reason.clone()).or_default() += count; }
        stats.limit("files over source-byte limit", FILE_MAX as usize, usize::from(source.bundle.oversized));
        for omission in &source.bundle.omissions { stats.limit(omission.bound, omission.limit, omission.dropped); }
        stats.limit("fingerprints per function view", 8192, source.bundle.fingerprints_omitted);
    }
    let entries: BTreeMap<_, _> = sources.iter().filter_map(|source| Some((source.key.as_deref()?, &source.bundle))).collect();
    stats.cache_dirty = lost == 0 && lost_units == 0 && lost_metadata == 0 && (stats.cache_dirty || fresh || entries.len() != cache.len());
    Ok(sources)
}

fn weight(bundle: &Bundle) -> usize { bundle.units.iter().map(|f| f.structure.len() + f.names.len()).sum() }
fn metadata_weight(bundle: &Bundle) -> usize {
    bundle.units.iter().map(|f| f.name.len() + f.simple.len()
        + f.details.get().map_or(0, |details| details.calls.iter().map(String::len).sum::<usize>() + details.parameters.iter().map(String::len).sum::<usize>())
        + f.call_reasons.iter().map(String::len).sum::<usize>()).sum()
}

/// The import-graph language combines JS with TS and C with C++, but a
/// generic-call spelling is not legal in plain JS/C. Metadata caches must
/// distinguish those dialects even when git stores exactly the same blob.
fn dialect(language: usize, path: &str) -> &'static str {
    match LANGUAGES[language].name() {
        "script" if path.ends_with(".ts") || path.ends_with(".tsx") => "script-ts",
        "script" => "script-js",
        "cpp" if path.ends_with(".c") => "cpp-c",
        other => other,
    }
}

struct Unit<'a> {
    source: &'a Source,
    function: &'a Function,
}

struct Canonical {
    units: Vec<usize>,
    selected: bool,
}

#[derive(Default)]
struct Posting { groups: Vec<(usize, usize)>, count: usize }

fn counted_prints(prints: &[crate::twins::Fingerprint]) -> Vec<(u64, usize)> {
    let mut hashes: Vec<_> = prints.iter().map(|fp| fp.hash).collect();
    hashes.sort_unstable();
    let mut counts: Vec<(u64, usize)> = Vec::new();
    for hash in hashes {
        if let Some(last) = counts.last_mut().filter(|last| last.0 == hash) { last.1 += 1; }
        else { counts.push((hash, 1)); }
    }
    counts
}

fn counted(prints: &[(u64, usize)], allowed: Option<&HashSet<u64>>) -> Vec<(u64, usize)> {
    prints.iter().copied().filter(|(hash, _)| allowed.is_some_and(|allowed| allowed.contains(hash))).collect()
}
struct Union { parent: Vec<usize>, size: Vec<usize> }
impl Union {
    fn new(count: usize) -> Self { Self { parent: (0..count).collect(), size: vec![1; count] } }
    fn root(&mut self, mut n: usize) -> usize {
        while self.parent[n] != n { self.parent[n] = self.parent[self.parent[n]]; n = self.parent[n]; }
        n
    }
    fn join(&mut self, a: usize, b: usize) {
        let (mut a, mut b) = (self.root(a), self.root(b));
        if a == b { return; }
        if self.size[a] < self.size[b] { std::mem::swap(&mut a, &mut b); }
        self.parent[b] = a; self.size[a] += self.size[b];
    }
}

/// A path query only generates comparisons touching its selected canonical
/// bodies. A repository query compares canonical bodies, never the quadratic
/// cross-product of thousands of equivalent copies.
pub fn report(repo: &Repo, config: &Config, paths: &[String], min: Option<f64>) -> Result<Report, String> {
    report_at(repo, config, paths, min, None)
}

pub(crate) fn report_at(repo: &Repo, config: &Config, paths: &[String], min: Option<f64>, revision: Option<&Revision<'_>>) -> Result<Report, String> {
    let minimum = crate::twins::percentage(min.unwrap_or(config.twins.min))?;
    let mut stats = Stats { structure_minimum: minimum, ..Stats::default() };
    let sources = sources(repo, config, paths, &mut stats, revision)?;
    let mut units = Vec::new();
    for source in &sources {
        for function in &source.bundle.units {
            if units.len() >= UNITS_MAX { stats.limit("functions per repository", UNITS_MAX, 1); continue; }
            units.push(Unit { source, function });
        }
    }
    stats.functions = units.len();
    stats.incomplete_calls = units.iter().filter(|unit| !unit.function.calls_complete).count();
    stats.incomplete_parameters = units.iter().filter(|unit| !unit.function.parameters_complete).count();
    for unit in &units {
        for reason in &unit.function.call_reasons { *stats.incomplete_call_reasons.entry(reason.clone()).or_default() += 1; }
    }
    let mut canonical: Vec<Canonical> = Vec::new();
    let mut by_body = HashMap::new();
    let mut unit_group = Vec::new();
    for (number, unit) in units.iter().enumerate() {
        let key = (unit.source.language, unit.function.digest, unit.function.tokens);
        let next = canonical.len();
        let group = *by_body.entry(key).or_insert(next);
        if group == next { canonical.push(Canonical { units: Vec::new(), selected: false }); }
        canonical[group].units.push(number);
        canonical[group].selected |= unit.source.selected;
        unit_group.push(group);
    }
    let interested: HashSet<_> = if paths.is_empty() { HashSet::new() } else {
        canonical.iter().filter(|group| group.selected).flat_map(|group| {
            let unit = &units[group.units[0]];
            unit.function.structure.iter().map(move |&(hash, _)| (unit.source.language, hash))
        }).collect()
    };
    let mut postings: HashMap<(usize, u64), Posting> = HashMap::new();
    for (number, group) in canonical.iter().enumerate() {
        let unit = &units[group.units[0]];
        for &(hash, weight) in unit.function.structure.iter() {
            let key = (unit.source.language, hash);
            // A warm catalog already proves global eligibility. Avoid building
            // unrelated posting lists, but retain every peer's complete rare
            // vector below: private hashes still contribute to its denominator.
            if stats.cached_filtered && !paths.is_empty() && !interested.contains(&key) { continue; }
            let posting = postings.entry(key).or_default();
            posting.count = (posting.count + group.units.len()).min(config.twins.bucket_cap + 1);
            if posting.count > config.twins.bucket_cap { posting.groups.clear(); }
            else { posting.groups.push((number, weight)); }
        }
    }
    stats.ignored += postings.values().filter(|posting| posting.count > config.twins.bucket_cap).count();
    let mut allowed: HashMap<usize, HashSet<u64>> = HashMap::new();
    if !stats.cached_filtered {
        for (&(language, hash), posting) in &postings {
            if posting.count <= config.twins.bucket_cap { allowed.entry(language).or_default().insert(hash); }
        }
    }
    if !paths.is_empty() { postings.retain(|key, _| interested.contains(key)); }
    let mut counts = CanonicalProfiles::new();
    for (number, group) in canonical.iter().enumerate() {
        let unit = &units[group.units[0]];
        counts.insert(number, if stats.cached_filtered { unit.function.structure.clone() }
            else { Arc::new(counted(&unit.function.structure, allowed.get(&unit.source.language))) });
    }
    let totals: Vec<usize> = (0..canonical.len()).map(|number| counts[&number].iter().map(|(_, count)| count).sum()).collect();
    // Weighted postings retain multiplicity, so accumulation computes the
    // exact Dice numerator, not just a one-shared-hash candidate heuristic.
    let mut union = Union::new(units.len());
    let mut edges = Vec::new();
    let mut exact_pairs = 0usize;
    for group in canonical.iter().filter(|group| group.selected && group.units.len() > 1) {
        let first = group.units.iter().copied().find(|&n| units[n].source.selected).unwrap_or(group.units[0]);
        for &other in &group.units {
            if first == other { continue; }
            union.join(first, other);
        }
        // Count exact cliques arithmetically. Output builds its small clique
        // or spanning sample later; no quadratic pair list is ever stored.
        let n = group.units.len();
        let selected = group.units.iter().filter(|&&number| units[number].source.selected).count();
        let unselected = n - selected;
        exact_pairs += n.saturating_mul(n - 1) / 2 - unselected.saturating_mul(unselected.saturating_sub(1)) / 2;
    }
    let mut visits = 0usize;
    let evidence_minimum = config.twins.min;
    let comparison_minimum = minimum.min(evidence_minimum);
    for (number, group) in canonical.iter().enumerate() {
        if !group.selected { continue; }
        let unit = &units[group.units[0]];
        let mut candidates: HashMap<usize, usize> = HashMap::new();
        for &(hash, weight) in counts[&number].iter() {
            let Some(posting) = postings.get(&(unit.source.language, hash)) else { continue };
            if posting.count > config.twins.bucket_cap { continue; }
            let posting = &posting.groups;
            // A pair contributes once, not once in each direction (and never
            // against itself). Count the work actually accumulated, rather than
            // spending the safety budget on skipped symmetric entries.
            let eligible = posting.iter().filter(|&&(other, _)| other != number && !(other < number && canonical[other].selected)).count();
            if visits.saturating_add(eligible) > POSTINGS_MAX {
                stats.limit("function candidate posting visits", POSTINGS_MAX, eligible);
                continue;
            }
            visits += eligible;
            for &(other, other_weight) in posting {
                if other == number || (other < number && canonical[other].selected) { continue; }
                *candidates.entry(other).or_default() += weight.min(other_weight);
            }
        }
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        candidates.sort_unstable_by_key(|&(other, _)| other);
        for (other, overlap) in candidates {
            stats.candidates += 1;
            let denominator = totals[number] + totals[other];
            let structure = if denominator == 0 { 0.0 } else { 200.0 * overlap as f64 / denominator as f64 };
            // Exact weighted overlap is an upper bound with no false rejection;
            // a size bound alone cannot remove weak boilerplate candidates.
            if structure + f64::EPSILON < comparison_minimum { stats.pruned += 1; continue; }
            if stats.comparisons >= COMPARISONS_MAX {
                stats.limit("function canonical comparisons", COMPARISONS_MAX, 1);
                continue;
            }
            stats.comparisons += 1;
            let peer = &canonical[other];
            if structure + f64::EPSILON < minimum { continue; }
            if !group.selected && !peer.selected { continue; }
            // Join each body family once; selected path representatives stay visible.
            let a = group.units.iter().copied().find(|&n| units[n].source.selected).unwrap_or(group.units[0]);
            let b = peer.units[0];
            for &member in group.units.iter().chain(&peer.units) { union.join(a, member); }
            // At most COMPARISONS_MAX canonical bridges are retained, separate
            // from the much smaller display-detail budget.
            edges.push((a, b, structure));
        }
    }
    let mut grouped: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for number in 0..units.len() {
        let root = union.root(number);
        if union.size[root] > 1 { grouped.entry(root).or_default().push(number); }
    }
    let mut pair_by_root: HashMap<usize, Vec<(usize, usize, f64)>> = HashMap::new();
    let mut known_edges = HashSet::new();
    for (a, b, score) in edges {
        known_edges.insert((a.min(b), a.max(b)));
        pair_by_root.entry(union.root(a)).or_default().push((a, b, score));
    }
    let mut emitted_edges = HashSet::new();
    // Only hashes needed by reported families need a names-frequency entry.
    // Equal lexical bodies share this pass; multiplicity still counts functions.
    let mut name_frequency: HashMap<(usize, u64), usize> = HashMap::new();
    if !stats.cached_filtered {
        let mut lexical: HashMap<(usize, u64, usize), (usize, usize)> = HashMap::new();
        for (number, unit) in units.iter().enumerate() {
            let entry = lexical.entry((unit.source.language, unit.function.names_digest, unit.function.tokens)).or_insert((number, 0));
            entry.1 += 1;
        }
        for ((language, _, _), (number, count)) in lexical {
            for &(hash, _) in units[number].function.names.iter() {
                let key = (language, hash);
                let entry = name_frequency.entry(key).or_default();
                *entry = (*entry + count).min(config.twins.bucket_cap + 1);
            }
        }
    }
    let mut name_allowed: HashMap<usize, HashSet<u64>> = HashMap::new();
    stats.ignored += name_frequency.values().filter(|&&count| count > config.twins.bucket_cap).count();
    for ((language, hash), count) in name_frequency {
        if count <= config.twins.bucket_cap { name_allowed.entry(language).or_default().insert(hash); }
    }
    if stats.cache_dirty && revision.is_none() {
        let entries: BTreeMap<_, _> = sources.iter().filter_map(|source| Some((source.key.as_deref()?, &source.bundle))).collect();
        store(repo, &entries, stats.snapshot, stats.ignored, &allowed, &name_allowed);
    }
    let empty_allowed = HashSet::new();
    let mut groups = Vec::new();
    let mut detail_count = 0;
    let mut name_counts = HashMap::new();
    let mut output_members = 0usize;
    let mut output_metadata = 0usize;
    for (root, component) in grouped {
        let original_edges = pair_by_root.remove(&root).unwrap_or_default();
        let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for &number in &component { by_name.entry(&units[number].function.simple).or_default().push(number); }
        let mut subsets = Vec::new();
        if by_name.len() > 1 {
            subsets.extend(by_name.into_values().filter(|members| members.len() > 1
                && members.iter().any(|&number| units[number].source.selected)));
        }
        // Preserve renamed matches as a lower-ranked, explicitly mixed-name view.
        subsets.push(component);
        for mut members in subsets {
            members.sort_by_key(|&number| !units[number].source.selected);
            let copies = members.len();
            let same_name = members.iter().all(|&n| units[n].function.simple == units[members[0]].function.simple);
            let header_bytes = json_bytes(&units[members[0]].function.simple) + 256;
            if output_metadata + header_bytes > OUTPUT_METADATA_MAX || output_members >= OUTPUT_MEMBERS_MAX {
                stats.omitted_groups += 1;
                stats.omitted_members += copies;
                continue;
            }
            output_metadata += header_bytes;
            let mut keep = 0;
            for &number in &members {
                let unit = &units[number];
                let bytes = json_bytes(&unit.source.path) + json_bytes(&unit.function.name) + json_bytes(&unit.function.simple) + 128;
                if output_members >= OUTPUT_MEMBERS_MAX || output_metadata + bytes > OUTPUT_METADATA_MAX { break; }
                output_members += 1;
                output_metadata += bytes;
                keep += 1;
            }
            let omitted_members = members.len() - keep;
            stats.omitted_members += omitted_members;
            members.truncate(keep);
            if members.is_empty() { stats.omitted_groups += 1; continue; }
            let positions: HashMap<_, _> = members.iter().enumerate().map(|(at, &number)| (number, at)).collect();
            let candidate_edges: Vec<_> = if members.len() <= 8 {
                members.iter().enumerate().flat_map(|(at, &a)| members[at + 1..].iter().copied().map(move |b| (a, b, None))).collect()
            } else if members.iter().all(|&n| units[n].function.digest == units[members[0]].function.digest
                && units[n].function.tokens == units[members[0]].function.tokens) {
                members[1..].iter().copied().map(|b| (members[0], b, Some(100.0))).collect()
            } else {
                original_edges.iter().filter(|(a, b, _)| positions.contains_key(a) && positions.contains_key(b)).map(|&(a, b, value)| (a, b, Some(value))).collect()
            };
            let mut pairs = Vec::new();
            for (a, b, known) in candidate_edges {
                if !units[a].source.selected && !units[b].source.selected { continue; }
                let left = units[a].function;
                let right = units[b].function;
                let structure = if left.digest == right.digest && left.tokens == right.tokens { 100.0 }
                    else if let Some(known) = known { known }
                    else {
                        score(&counts[&unit_group[a]], &counts[&unit_group[b]])
                    };
                if structure + f64::EPSILON < minimum { continue; }
                if detail_count >= DETAILS_MAX { continue; }
                detail_count += 1;
                emitted_edges.insert((a.min(b), a.max(b)));
                let names = if left.names_digest == right.names_digest && left.tokens == right.tokens { 100.0 }
                    else {
                        let ka = (units[a].source.language, left.names_digest, left.tokens);
                        let kb = (units[b].source.language, right.names_digest, right.tokens);
                        name_counts.entry(ka).or_insert_with(|| if stats.cached_filtered { left.names.as_ref().clone() }
                            else { counted(&left.names, Some(name_allowed.get(&ka.0).unwrap_or(&empty_allowed))) });
                        name_counts.entry(kb).or_insert_with(|| if stats.cached_filtered { right.names.as_ref().clone() }
                            else { counted(&right.names, Some(name_allowed.get(&kb.0).unwrap_or(&empty_allowed))) });
                        score(&name_counts[&ka], &name_counts[&kb])
                    };
                pairs.push(Pair { a: positions[&a], b: positions[&b], structure, names });
            }
            pairs.sort_by(|a, b| b.structure.total_cmp(&a.structure).then_with(|| b.names.total_cmp(&a.names)).then_with(|| (a.a, a.b).cmp(&(b.a, b.b))));
            let differences = if omitted_members == 0 { differences(&members, &units, same_name, &mut output_metadata, &mut stats) }
                else { stats.omitted_differences += 1; Vec::new() };
            groups.push(Group {
                name: units[members[0]].function.simple.clone(), same_name,
                members: members.iter().map(|&n| {
                    let unit = &units[n];
                    Member { path: unit.source.path.clone(), name: unit.function.name.clone(), simple: unit.function.simple.clone(), start: unit.function.start, end: unit.function.end }
                }).collect(),
                pairs, differences,
                copies, omitted_members,
            });
        }
    }
    let drifted_groups = drifted(&units, &unit_group, &counts, &name_allowed, config,
        (&mut output_members, &mut output_metadata, &mut detail_count), &mut stats);
    // Metadata is never decoded by catalog loading or candidate scoring.
    // Count only independently checked lazy records actually requested.
    let mut seen_records = HashSet::new();
    for unit in &units {
        if unit.function.details.get().is_some_and(|details| !details.valid) {
            stats.incomplete_calls += usize::from(unit.function.calls_complete);
            stats.incomplete_parameters += usize::from(unit.function.parameters_complete);
            *stats.incomplete_call_reasons.entry("cache metadata record unavailable".into()).or_default() += 1;
        }
        if let Some(record) = &unit.function.record {
            let bytes = record.bytes_read.load(Ordering::Relaxed);
            if bytes > 0 && seen_records.insert(unit.function as *const Function) {
                stats.metadata_records_read += 1;
                stats.metadata_bytes_read += bytes;
            }
        }
    }
    groups.sort_by(|a, b| b.same_name.cmp(&a.same_name).then_with(|| b.copies.cmp(&a.copies))
        .then_with(|| b.pairs.first().map_or(0.0, |pair| pair.structure).total_cmp(&a.pairs.first().map_or(0.0, |pair| pair.structure)))
        .then_with(|| a.name.cmp(&b.name)).then_with(|| a.members[0].path.cmp(&b.members[0].path)));
    let exact_emitted = emitted_edges.iter().filter(|&&(a, b)| unit_group[a] == unit_group[b]).count();
    stats.omitted_details += exact_pairs.saturating_sub(exact_emitted) + known_edges.difference(&emitted_edges).count();
    Ok(Report { groups, drifted_groups, stats })
}

fn member(unit: &Unit<'_>) -> Member {
    Member { path: unit.source.path.clone(), name: unit.function.name.clone(), simple: unit.function.simple.clone(),
        start: unit.function.start, end: unit.function.end }
}

/// Evidence is built for a potential divergent pair, not for the quadratic
/// cross product of copies of ubiquitous exact helpers. Each correspondence
/// consumes one distinct function on each side and excludes the target name.
fn sibling_support(left: &[usize], right: &[usize], exclude: &str, units: &[Unit<'_>],
    unit_group: &[usize], counts: &CanonicalProfiles, minimum: f64) -> Vec<(usize, usize, f64)> {
    let mut options: BTreeMap<usize, Vec<(usize, f64)>> = BTreeMap::new();
    for &a in left {
        if units[a].function.simple == exclude { continue; }
        for &b in right {
            if units[b].function.simple == exclude || units[a].source.language != units[b].source.language { continue; }
            let structure = if unit_group[a] == unit_group[b] { 100.0 }
                else { score(&counts[&unit_group[a]], &counts[&unit_group[b]]) };
            if structure + f64::EPSILON >= minimum { options.entry(a).or_default().push((b, structure)); }
        }
    }
    for choices in options.values_mut() { choices.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0))); }
    // Iterative augmenting paths avoid both one-to-many double counting and
    // greedy undercounting when two functions share a possible counterpart.
    let mut matched: HashMap<usize, (usize, f64)> = HashMap::new();
    for &start in options.keys() {
        let mut queue = std::collections::VecDeque::from([start]);
        let mut reached_left = HashSet::from([start]);
        let mut parents: HashMap<usize, (usize, f64)> = HashMap::new();
        let mut finish = None;
        while let Some(a) = queue.pop_front() {
            let Some(choices) = options.get(&a) else { continue };
            for &(b, structure) in choices {
                if parents.contains_key(&b) { continue; }
                parents.insert(b, (a, structure));
                if let Some(&(next, _)) = matched.get(&b) {
                    if reached_left.insert(next) { queue.push_back(next); }
                } else { finish = Some(b); break; }
            }
            if finish.is_some() { break; }
        }
        if let Some(mut b) = finish {
            loop {
                let (a, structure) = parents[&b];
                let previous = matched.iter().find_map(|(&right, &(left, _))| (left == a).then_some(right));
                matched.insert(b, (a, structure));
                if let Some(previous) = previous { b = previous; } else { break; }
            }
        }
    }
    let mut shared: Vec<_> = matched.into_iter().map(|(b, (a, structure))| (a, b, structure)).collect();
    shared.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| (a.0, a.1).cmp(&(b.0, b.1))));
    shared
}

fn drifted(units: &[Unit<'_>], unit_group: &[usize], counts: &CanonicalProfiles,
    name_allowed: &HashMap<usize, HashSet<u64>>, config: &Config,
    output: (&mut usize, &mut usize, &mut usize), stats: &mut Stats) -> Vec<DriftedGroup> {
    let (output_members, output_metadata, detail_count) = output;
    let mut by_name: BTreeMap<(usize, &str), BTreeMap<usize, Vec<usize>>> = BTreeMap::new();
    let mut files: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut file_names: HashMap<(&str, &str), usize> = HashMap::new();
    for (number, unit) in units.iter().enumerate() {
        files.entry(&unit.source.path).or_default().push(number);
        *file_names.entry((&unit.source.path, &unit.function.simple)).or_default() += 1;
    }
    for (number, unit) in units.iter().enumerate() {
        // The target name cannot supply its own evidence. Reject impossible
        // files before creating any body/file-pair work, including dense
        // repositories containing only two functions per file at default N=2.
        let other_functions = files[unit.source.path.as_str()].len()
            - file_names[&(unit.source.path.as_str(), unit.function.simple.as_str())];
        if other_functions < config.twins_drift_min_shared { continue; }
        by_name.entry((unit.source.language, &unit.function.simple)).or_default()
            .entry(unit_group[number]).or_default().push(number);
    }
    let mut out = Vec::new();
    let mut evidence_cache: HashMap<EvidenceKey<'_>, Vec<Correspondence>> = HashMap::new();
    let mut attempted = 0usize;
    let mut canonical_pairs = 0usize;
    let mut support_entries = 0usize;
    let empty = HashSet::new();
    for ((_, simple), bodies) in by_name {
        if bodies.len() < 2 { continue; }
        let distinct_files: HashSet<_> = bodies.values().flatten().map(|&number| units[number].source.path.as_str()).collect();
        if distinct_files.len() < 2 { continue; }
        let bodies: Vec<_> = bodies.into_iter().collect();
        let local: HashMap<_, _> = bodies.iter().flat_map(|(_, members)| members.iter().copied())
            .enumerate().map(|(at, number)| (number, at)).collect();
        let mut union = Union::new(local.len());
        let mut edges = Vec::new();
        let small = local.len() <= 8;
        let mut active: HashSet<_> = local.keys().copied().filter(|&number| units[number].source.selected).collect();
        let mut frontier: std::collections::VecDeque<_> = bodies.iter().flat_map(|(_, members)| members.iter().copied())
            .filter(|number| active.contains(number)).collect();
        let mut checked = HashSet::new();
        let mut body_scores = HashMap::new();
        // Once every copy of a body has a directly proven divergent edge into
        // one component, it can be represented by one root for later joins.
        // No member is added merely because its normal body equals a member's.
        let mut united_bodies: HashMap<usize, usize> = HashMap::new();
        'frontier: while let Some(a) = frontier.pop_front() {
            let root = union.root(local[&a]);
            if !small && union.size[root] == local.len() { break; }
            for (other, right) in &bodies {
                let body = unit_group[a];
                if body == *other { continue; }
                let key = (body.min(*other), body.max(*other));
                let structure = if let Some(&structure) = body_scores.get(&key) { structure } else {
                    canonical_pairs += 1;
                    if canonical_pairs > SIBLING_PAIRS_MAX {
                        stats.limit("same-name sibling body pairs", SIBLING_PAIRS_MAX, 1); break 'frontier;
                    }
                    let structure = score(&counts[&body], &counts[other]);
                    body_scores.insert(key, structure);
                    structure
                };
                if structure + f64::EPSILON >= config.twins.min { continue; }
                if !small && united_bodies.get(other).is_some_and(|&representative|
                    union.root(local[&representative]) == union.root(local[&a])) { continue; }
                for &b in right {
                    if units[a].source.path == units[b].source.path { continue; }
                    if !small && union.root(local[&a]) == union.root(local[&b]) { continue; }
                    if !checked.insert((a.min(b), a.max(b))) { continue; }
                    attempted += 1;
                    if attempted > SIBLING_PAIRS_MAX {
                        stats.limit("sibling candidate file pairs", SIBLING_PAIRS_MAX, 1); break 'frontier;
                    }
                    let pa = units[a].source.path.as_str();
                    let pb = units[b].source.path.as_str();
                    let (pl, pr) = if pa < pb { (pa, pb) } else { (pb, pa) };
                    if evidence_cache.len() >= FILES_MAX && !evidence_cache.contains_key(&(pl, pr, simple)) {
                        stats.limit("sibling evidence file pairs", FILES_MAX, 1); continue;
                    }
                    if let std::collections::hash_map::Entry::Vacant(entry) = evidence_cache.entry((pl, pr, simple)) {
                        let support = sibling_support(&files[pl], &files[pr], simple, units, unit_group, counts, config.twins.min);
                        if support_entries + support.len() > SIBLING_SUPPORT_MAX {
                            stats.limit("sibling function correspondences", SIBLING_SUPPORT_MAX, support.len()); continue;
                        }
                        support_entries += support.len();
                        entry.insert(support);
                    }
                    let support = &evidence_cache[&(pl, pr, simple)];
                    if support.len() < config.twins_drift_min_shared { continue; }
                    union.join(local[&a], local[&b]);
                    edges.push((a, b, structure, (pl, pr, simple)));
                    if active.insert(b) { frontier.push_back(b); }
                    if !small && united_bodies.get(other).is_some_and(|&representative|
                        union.root(local[&representative]) == union.root(local[&a])) { break; }
                }
                if !small && !united_bodies.contains_key(other) {
                    let first = right[0];
                    let root = union.root(local[&first]);
                    if right.iter().all(|number| union.root(local[number]) == root) {
                        united_bodies.insert(*other, first);
                    }
                }
            }
        }
        let mut grouped: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for &(a, b, _, _) in &edges {
            let members = grouped.entry(union.root(local[&a])).or_default();
            members.insert(a); members.insert(b);
        }
        for (root, members) in grouped {
            let copies = members.len();
            let header = json_bytes(simple) + 256;
            if output_metadata.saturating_add(header) > OUTPUT_METADATA_MAX || *output_members >= OUTPUT_MEMBERS_MAX {
                stats.omitted_groups += 1; stats.omitted_members += copies; continue;
            }
            *output_metadata += header;
            let mut members: Vec<_> = members.into_iter().collect();
            members.sort_by_key(|&number| (!units[number].source.selected, number));
            let mut keep = 0;
            for &number in &members {
                let bytes = json_bytes(&units[number].source.path) + json_bytes(&units[number].function.name) + json_bytes(simple) + 128;
                if *output_members >= OUTPUT_MEMBERS_MAX || output_metadata.saturating_add(bytes) > OUTPUT_METADATA_MAX { break; }
                *output_members += 1; *output_metadata += bytes; keep += 1;
            }
            stats.omitted_members += copies - keep;
            members.truncate(keep);
            if members.len() < 2 { stats.omitted_groups += 1; stats.omitted_members += keep; continue; }
            let positions: HashMap<_, _> = members.iter().enumerate().map(|(at, &number)| (number, at)).collect();
            let mut pairs = Vec::new();
            let mut evidence = Vec::new();
            let mut evidence_seen = HashSet::new();
            let mut strength = usize::MAX;
            for &(a, b, structure, key) in &edges {
                if union.root(local[&a]) != root || !positions.contains_key(&a) || !positions.contains_key(&b) { continue; }
                let fa = units[a].function;
                let fb = units[b].function;
                let names = if fa.names_digest == fb.names_digest && fa.tokens == fb.tokens { 100.0 }
                else if stats.cached_filtered { score(&fa.names, &fb.names) } else {
                    score(&counted(&fa.names, Some(name_allowed.get(&units[a].source.language).unwrap_or(&empty))),
                        &counted(&fb.names, Some(name_allowed.get(&units[b].source.language).unwrap_or(&empty))))
                };
                if *detail_count < DETAILS_MAX && output_metadata.saturating_add(128) <= OUTPUT_METADATA_MAX {
                    *detail_count += 1; *output_metadata += 128;
                    pairs.push(Pair { a: positions[&a], b: positions[&b], structure, names });
                } else { stats.omitted_details += 1; }
                let support = &evidence_cache[&key];
                strength = strength.min(support.len());
                if evidence.len() >= 16 || !evidence_seen.insert(key) { continue; }
                let shared: Vec<_> = support.iter().take(16).map(|&(a, b, structure)| SharedFunction {
                    left: member(&units[a]), right: member(&units[b]), structure,
                }).collect();
                let bytes = shared.iter().map(|shared| json_bytes(&shared.left.path) + json_bytes(&shared.right.path)
                    + json_bytes(&shared.left.name) + json_bytes(&shared.right.name) + 512).sum::<usize>();
                if output_metadata.saturating_add(bytes) > OUTPUT_METADATA_MAX { stats.omitted_differences += 1; continue; }
                *output_metadata += bytes;
                evidence.push(SiblingEvidence { left_path: key.0.to_string(), right_path: key.1.to_string(),
                    shared_count: support.len(), shared_functions: shared });
            }
            if evidence.is_empty() { stats.omitted_groups += 1; continue; }
            let differences = if keep == copies { differences(&members, units, true, output_metadata, stats) } else { Vec::new() };
            out.push(DriftedGroup { group: Group { name: simple.to_string(), same_name: true,
                members: members.iter().map(|&number| member(&units[number])).collect(), pairs, differences,
                copies, omitted_members: copies - keep }, sibling_strength: strength, evidence });
        }
    }
    out.sort_by(|a, b| b.sibling_strength.cmp(&a.sibling_strength).then_with(|| b.group.copies.cmp(&a.group.copies))
        .then_with(|| a.group.name.cmp(&b.group.name)).then_with(|| a.group.members[0].path.cmp(&b.group.members[0].path)));
    stats.sibling_candidates = attempted;
    stats.sibling_body_pairs = canonical_pairs;
    out
}

fn differences(members: &[usize], units: &[Unit<'_>], same_name: bool, output_metadata: &mut usize, stats: &mut Stats) -> Vec<Difference> {
    // Unavailable or corrupt lazy metadata is never evidence of absence.
    if members.iter().any(|&number| !units[number].function.details().valid) { return Vec::new(); }
    let mut out = Vec::new();
    if same_name && members.iter().all(|&number| units[number].function.parameters_complete) {
        let length = members.iter().map(|&n| units[n].function.details().parameters.len()).min().unwrap_or(0);
        if length >= 2 {
            let sorted = |names: &[String]| { let mut names: Vec<_> = names.iter().map(|name| name.trim_start_matches('_').to_string()).collect(); names.sort_unstable(); names };
            let first = &units[members[0]].function.details().parameters[..length];
            let reference = sorted(first);
            let same_set = members.iter().all(|&n| sorted(&units[n].function.details().parameters[..length]) == reference);
            let first_order: Vec<_> = first.iter().map(|name| name.trim_start_matches('_')).collect();
            let reordered = members.iter().any(|&n| units[n].function.details().parameters[..length].iter()
                .map(|name| name.trim_start_matches('_')).ne(first_order.iter().copied()));
            if same_set && reordered {
                let mut grouped: BTreeMap<&[String], Vec<usize>> = BTreeMap::new();
                for (at, &n) in members.iter().enumerate() {
                    let parameters = &units[n].function.details().parameters[..length];
                    if members.len() <= 8 {
                        // Keep the small-group schema convenient: one order per member.
                        continue;
                    }
                    grouped.entry(parameters).or_default().push(at);
                }
                let mut orders = Vec::new();
                let variants: Vec<_> = if members.len() <= 8 {
                    members.iter().enumerate().map(|(at, &n)| (&units[n].function.details().parameters[..length], vec![at])).collect()
                } else { grouped.into_iter().collect() };
                let bytes = variants.iter().map(|(parameters, locations)| parameters.iter().map(|name| json_bytes(name) + 8).sum::<usize>()
                    + locations.len().saturating_mul(12) + 128).sum::<usize>();
                if variants.len() <= 16 && output_metadata.saturating_add(bytes) <= OUTPUT_METADATA_MAX {
                    *output_metadata += bytes;
                    for (parameters, locations) in variants {
                        orders.push(ParameterOrder { member: locations[0], parameters: parameters.to_vec(), members: locations });
                    }
                    out.push(Difference::Parameters { orders });
                } else { stats.omitted_differences += 1; }
            }
        }
    }
    if members.iter().any(|&number| !units[number].function.calls_complete) { return out; }
    let mut calls: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (at, &n) in members.iter().enumerate() {
        let mut seen = HashSet::new();
        for call in &units[n].function.details().calls {
            if seen.insert(call.as_str()) { calls.entry(call).or_default().push(at); }
        }
    }
    let mut differing: Vec<_> = calls.into_iter().filter(|(_, present)| present.len() != members.len()).collect();
    // Several callee names changing together are one co-varying family of
    // facts. Prefer an isolated presence pattern when minority sizes tie;
    // this uses exact member masks, never semantic guesses about call names.
    let mut pattern_counts: HashMap<Vec<usize>, usize> = HashMap::new();
    for (_, present) in &differing { *pattern_counts.entry(present.clone()).or_default() += 1; }
    differing.sort_by(|(a, left), (b, right)| left.len().min(members.len() - left.len())
        .cmp(&right.len().min(members.len() - right.len()))
        .then_with(|| pattern_counts[left].cmp(&pattern_counts[right])).then_with(|| a.cmp(b)));
    for (call, present) in differing.into_iter().take(5usize.saturating_sub(out.len())) {
        let bytes = json_bytes(call) + members.len().saturating_mul(12) + 128;
        if output_metadata.saturating_add(bytes) > OUTPUT_METADATA_MAX { stats.omitted_differences += 1; continue; }
        *output_metadata += bytes;
        let included: HashSet<_> = present.iter().copied().collect();
        let absent = (0..members.len()).filter(|n| !included.contains(n)).collect();
        out.push(Difference::Calls { call: call.to_string(), present, absent });
    }
    out
}

pub struct Combined {
    functions: Option<Report>,
    files: Option<crate::twins::Report>,
}

pub fn combined(repo: &Repo, config: &Config, paths: &[String], min: Option<f64>, functions: bool, files: bool) -> Result<Combined, String> {
    let (function_report, file_report) = thread::scope(|scope| {
        let function_report = functions.then(|| scope.spawn(|| report(repo, config, paths, min)));
        let file_report = files.then(|| scope.spawn(|| crate::twins::report(repo, config, paths, min)));
        let functions = function_report.map(|handle| handle.join().map_err(|_| "function index worker failed".to_string()).and_then(|result| result)).transpose();
        let files = file_report.map(|handle| handle.join().map_err(|_| "file index worker failed".to_string()).and_then(|result| result)).transpose();
        (functions, files)
    });
    Ok(Combined { functions: function_report?, files: file_report? })
}

impl Combined {
    pub fn text(&self) -> String {
        let mut text = self.functions.as_ref().map_or(String::new(), Report::text);
        if let Some(files) = &self.files { if !text.is_empty() { text.push('\n'); } text.push_str(&files.text()); }
        text
    }
    pub fn json(&self) -> Json {
        let mut value = self.files.as_ref().map_or_else(|| Json::obj(vec![("schema", Json::num(1)), ("groups", Json::Arr(Vec::new()))]), crate::twins::Report::json);
        if let Json::Obj(ref mut fields) = value {
            fields.push(("functionGroups".to_string(), Json::Arr(self.functions.as_ref().map_or_else(Vec::new, |report| report.groups.iter().map(Group::json).collect()))));
            fields.push(("driftedFunctionGroups".to_string(), Json::Arr(self.functions.as_ref().map_or_else(Vec::new, |report| report.drifted_groups.iter().map(DriftedGroup::json).collect()))));
            fields.push(("functionStats".to_string(), self.functions.as_ref().map_or(Json::Null, |report| report.stats.json())));
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_weighted_accumulation_matches_bruteforce_with_global_private_tails() {
        let mut seed = 9137u64;
        let mut raw = Vec::new();
        for family in 0..24u64 {
            let mut base = vec![(0, 3)];
            for item in 0..20 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                if seed >> 62 != 0 { base.push((family * 100 + item + 1, (seed as usize % 4) + 1)); }
            }
            raw.push(base.clone());
            if family % 4 != 0 {
                base.push((family * 100 + 90, 4));
                if family % 2 != 0 { base.remove(1); }
            }
            raw.push(base);
        }
        let mut frequency = HashMap::<u64, usize>::new();
        for values in &raw { for &(hash, _) in values { *frequency.entry(hash).or_default() += 1; } }
        let allowed: HashSet<_> = frequency.into_iter().filter(|&(_, count)| count <= 8).map(|(hash, _)| hash).collect();
        let counts: Vec<_> = raw.iter().map(|values| counted(values, Some(&allowed))).collect();
        let totals: Vec<usize> = counts.iter().map(|values| values.iter().map(|&(_, count)| count).sum()).collect();
        let mut postings: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
        for (number, values) in counts.iter().enumerate() {
            for &(hash, weight) in values { postings.entry(hash).or_default().push((number, weight)); }
        }
        for query in [false, true] {
            let selected = |number: usize| !query || number.is_multiple_of(3);
            let mut overlaps = HashMap::<(usize, usize), usize>::new();
            for (number, values) in counts.iter().enumerate().filter(|(number, _)| selected(*number)) {
                for &(hash, weight) in values {
                    for &(other, other_weight) in &postings[&hash] {
                        if other == number || (other < number && selected(other)) { continue; }
                        *overlaps.entry((number.min(other), number.max(other))).or_default() += weight.min(other_weight);
                    }
                }
            }
            for threshold in [40.0, 80.0, 95.0, 100.0] {
                let sparse: BTreeSet<_> = overlaps.iter().filter_map(|(&(a, b), &overlap)| {
                    let score = 200.0 * overlap as f64 / (totals[a] + totals[b]) as f64;
                    (score + f64::EPSILON >= threshold).then_some((a, b))
                }).collect();
                let mut brute = BTreeSet::new();
                for a in 0..counts.len() {
                    for b in a + 1..counts.len() {
                        if (selected(a) || selected(b)) && score(&counts[a], &counts[b]) + f64::EPSILON >= threshold { brute.insert((a, b)); }
                    }
                }
                assert_eq!(sparse, brute, "threshold {threshold}, path query {query}");
                assert!(!brute.is_empty());
            }
        }
    }

    fn function(parameters: &[&str]) -> Function {
        Function {
            name: "owner.work".into(), simple: "work".into(), start: 1, end: 10, tokens: 50,
            digest: 1, names_digest: 1, structure: Arc::default(), names: Arc::default(),
            details: OnceLock::from(Details { calls: Vec::new(), parameters: parameters.iter().map(|name| name.to_string()).collect(), valid: true }),
            record: None, call_reasons: Vec::new(), calls_complete: true, parameters_complete: true,
        }
    }

    #[test]
    fn underscore_renaming_alone_is_not_a_parameter_order_change() {
        let source = Source { path: "synthetic.ts".into(), language: 0, key: None, bundle: Arc::new(Bundle::default()), selected: true };
        let first = function(&["_left", "_right"]);
        let second = function(&["left", "right"]);
        let units = [Unit { source: &source, function: &first }, Unit { source: &source, function: &second }];
        assert!(differences(&[0, 1], &units, true, &mut 0, &mut Stats::default()).is_empty());
        let swapped = function(&["right", "left"]);
        let units = [Unit { source: &source, function: &first }, Unit { source: &source, function: &swapped }];
        assert!(matches!(differences(&[0, 1], &units, true, &mut 0, &mut Stats::default()).first(), Some(Difference::Parameters { .. })));
    }

    #[test]
    fn incomplete_call_sets_never_establish_absence() {
        let source = Source { path: "synthetic.ts".into(), language: 0, key: None, bundle: Arc::new(Bundle::default()), selected: true };
        let mut first = function(&[]);
        first.details.get_mut().unwrap().calls = vec!["guard".into()];
        let mut second = function(&[]);
        second.calls_complete = false;
        let units = [Unit { source: &source, function: &first }, Unit { source: &source, function: &second }];
        assert!(differences(&[0, 1], &units, true, &mut 0, &mut Stats::default()).is_empty());
    }

    #[test]
    fn isolated_presence_patterns_win_ties_without_using_callee_name_semantics() {
        let source = Source { path: "synthetic.ts".into(), language: 0, key: None, bundle: Arc::new(Bundle::default()), selected: true };
        for absent_in_one in [false, true] {
            let mut functions = [function(&[]), function(&[]), function(&[])];
            functions[0].details.get_mut().unwrap().calls = (0..6).map(|at| format!("aVariant{at}")).collect();
            for (at, function) in functions.iter_mut().enumerate() {
                if if absent_in_one { at != 0 } else { at == 2 } {
                    function.details.get_mut().unwrap().calls.push("zUniqueCheckpoint".into());
                }
            }
            let units: Vec<_> = functions.iter().map(|function| Unit { source: &source, function }).collect();
            let differences = differences(&[0, 1, 2], &units, true, &mut 0, &mut Stats::default());
            assert_eq!(differences.len(), 5);
            let Difference::Calls { call, present, absent } = &differences[0] else { panic!("expected call fact") };
            assert_eq!(call, "zUniqueCheckpoint");
            assert_eq!(present, if absent_in_one { &[1, 2][..] } else { &[2][..] });
            assert_eq!(absent, if absent_in_one { &[0][..] } else { &[0, 1][..] });
        }
    }

    #[test]
    fn impossible_files_and_exact_only_names_do_no_sibling_pair_work() {
        for per_file in [2, 3] {
            let sources: Vec<_> = (0..16).map(|file| {
                let functions = (0..per_file).map(|offset| {
                    let mut function = function(&[]);
                    function.name = format!("Owner.method{offset}");
                    function.simple = format!("method{offset}");
                    function.digest = if per_file == 2 { file } else { offset } as u64;
                    function
                }).collect();
                Source { path: format!("synthetic/file{file}.ts"), language: 0, key: None, selected: true,
                    bundle: Arc::new(Bundle { units: functions, ..Bundle::default() }) }
            }).collect();
            let units: Vec<_> = sources.iter().flat_map(|source|
                source.bundle.units.iter().map(move |function| Unit { source, function })).collect();
            let unit_group: Vec<_> = (0..units.len()).map(|number| if per_file == 2 { number } else { number % per_file }).collect();
            let mut stats = Stats::default();
            // An empty profile map intentionally makes any attempted scoring
            // fail: neither case has a potentially eligible divergent target.
            assert!(drifted(&units, &unit_group, &CanonicalProfiles::new(), &HashMap::new(), &Config::default(),
                (&mut 0, &mut 0, &mut 0), &mut stats).is_empty());
            assert_eq!(stats.sibling_candidates, 0);
            assert_eq!(stats.sibling_body_pairs, 0);
            assert!(stats.limits.is_empty());
        }
    }

    #[test]
    fn output_metadata_counts_actual_json_escaping() {
        for value in ["plain", "quote\"slash\\", "line\n\t", "\u{0}\u{2028}", "日本語"] {
            assert_eq!(json_bytes(value), Json::str(value).compact().len());
        }
    }
}
