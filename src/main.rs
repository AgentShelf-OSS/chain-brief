//! The command line: argument parsing and nothing else. The work is in the library.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use chain_brief::brief::brief;
use chain_brief::cost::{report, Head};
use chain_brief::git::Repo;
use chain_brief::hook::{hook, HARNESSES};
use chain_brief::mcp::serve;
use chain_brief::scan::{config, scan};

/// A hook event larger than this is not read: it is cut, fails to parse, and the hook says nothing.
const EVENT_MAX: u64 = 16_000_000;

const USAGE: &str = "chain-brief: what a file touches before you change it, and what a change costs after.

Usage:
  chain-brief scan  [--json | --edges]       build or refresh the cached import graph, print its size
                                             (--edges: every import as IMPORTER<tab>IMPORTED)
  chain-brief brief PATH... [--json]         reach, hub, cycle, nearest tests, costly functions, change coupling
  chain-brief brief PATH --symbol Class.method [--depth N] [--nodes N] [--json]
                                             direct calls and shortest test paths for a TS/JS instance method
  chain-brief cost  --base REF [--head REF | --worktree] [--only FILE_LIST] [--method-impact] [--json]
                                             functions that got costlier or cheaper since the merge base of REF
  chain-brief twins [PATH...] [--files | --functions] [--min PERCENT] [--json]
                                             similar functions first, files second; factual copy differences
  chain-brief mcp                            MCP server on standard input and output (tools: brief, cost, twins)
  chain-brief hook  --harness NAME           read that harness's hook event on standard input, reply with the
                                             brief for the file being edited (NAME: claude-code, codex)
  chain-brief help | version

Options for every command:
  --root DIR    the repository to read (default: the one holding the current folder)

PATH is a file or a folder; a folder is one subject. FILE_LIST is a file with one path per line.
--worktree compares with the files on disk, committed or not. Without it the head is HEAD.
--method-impact includes changed methods and untouched twins for review.

Exit code 0 means it ran, whatever it found. Non-zero means it could not run.
Settings: an optional chain-brief.json at the repository root. See the README.
";

#[derive(Default)]
struct Args {
    method_impact: bool,
    depth: Option<usize>,
    nodes: Option<usize>,
    root: Option<String>,
    symbol: Option<String>,
    json: bool,
    base: Option<String>,
    head: Option<String>,
    only: Option<String>,
    harness: Option<String>,
    worktree: bool,
    edges: bool,
    rest: Vec<String>,
    min: Option<f64>,
    files: bool,
    functions: bool,
}

fn parse(args: Vec<String>) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    let mut literal = false;
    while let Some(arg) = args.next() {
        if literal || !arg.starts_with("--") {
            parsed.rest.push(arg);
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        let mut value = |name: &str| inline.clone().or_else(|| args.next()).ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--" => literal = true,
            "--method-impact" if !parsed.method_impact && inline.is_none() => parsed.method_impact = true,
            "--method-impact" => return Err("give --method-impact once without a value".into()),
            "--depth" | "--nodes" => {
                let slot = if flag == "--depth" { &mut parsed.depth } else { &mut parsed.nodes };
                if slot.is_some() { return Err(format!("give {flag} only once")); }
                *slot = Some(value(&flag)?.parse().map_err(|_| format!("{flag} needs a positive integer"))?);
            }
            "--json" => parsed.json = true,
            "--worktree" => parsed.worktree = true,
            "--edges" => parsed.edges = true,
            "--symbol" if parsed.symbol.is_none() => parsed.symbol = Some(value("--symbol")?),
            "--symbol" => return Err("give --symbol only once".into()),
            "--root" => parsed.root = Some(value("--root")?),
            "--base" => parsed.base = Some(value("--base")?),
            "--head" => parsed.head = Some(value("--head")?),
            "--only" => parsed.only = Some(value("--only")?),
            "--harness" => parsed.harness = Some(value("--harness")?),
            "--min" => parsed.min = Some(chain_brief::twins::percentage(value("--min")?.parse().map_err(|_| "--min needs a percentage")?)?),
            "--files" => parsed.files = true,
            "--functions" => parsed.functions = true,
            "--help" => parsed.rest.insert(0, "help".to_string()),
            "--version" => parsed.rest.insert(0, "version".to_string()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(parsed)
}

fn run(args: Vec<String>) -> Result<String, String> {
    let args = parse(args)?;
    if args.method_impact && args.rest.first().map(String::as_str) != Some("cost") {
        return Err("--method-impact needs cost".into());
    }
    if args.symbol.is_none() && (args.depth.is_some() || args.nodes.is_some()) {
        return Err("--depth and --nodes need brief --symbol".into());
    }
    let Some(command) = args.rest.first().map(String::as_str) else { return Ok(USAGE.to_string()) };
    if args.symbol.is_some() && (command != "brief" || args.rest.len() != 2) {
        return Err("--symbol needs brief and exactly one file".into());
    }
    match command {
        "help" => return Ok(USAGE.to_string()),
        "version" => return Ok(format!("chain-brief {}\n", env!("CARGO_PKG_VERSION"))),
        "mcp" => {
            let start = args.root.map_or(std::env::current_dir().map_err(|error| format!("no current folder: {error}"))?, PathBuf::from);
            serve(std::io::stdin().lock(), std::io::stdout().lock(), &start).map_err(|error| format!("mcp: {error}"))?;
            return Ok(String::new());
        }
        "hook" => {
            let harness = args.harness.as_deref().ok_or("hook needs --harness NAME")?;
            if !HARNESSES.contains(&harness) {
                return Err(format!("unknown harness {harness}; known: {}", HARNESSES.join(", ")));
            }
            let mut event = String::new();
            let read = std::io::stdin().lock().take(EVENT_MAX).read_to_string(&mut event);
            // A hook must never get in the way of the edit: say why on standard error, and succeed.
            return Ok(match read.map_err(|error| error.to_string()).and_then(|_| hook(harness, &event)) {
                Ok(reply) => reply.unwrap_or_default(),
                Err(message) => {
                    eprintln!("chain-brief hook: {message}");
                    String::new()
                }
            });
        }
        "scan" | "brief" | "cost" | "twins" => {}
        other => return Err(format!("unknown command {other}\n\n{USAGE}")),
    }
    let cwd = std::env::current_dir().map_err(|error| format!("no current folder: {error}"))?;
    let repo = Repo::open(&args.root.as_ref().map_or(cwd.clone(), PathBuf::from))?;
    let config = config(&repo)?;
    if command == "twins" {
        let paths: Vec<String> = args.rest[1..].iter().map(|path| repo.relative(&cwd, path)).collect();
        if args.files && args.functions { return Err("give --files or --functions, not both".to_string()); }
        let found = chain_brief::function_twins::combined(&repo, &config, &paths, args.min, !args.files, !args.functions)?;
        return Ok(if args.json { format!("{}\n", found.json().pretty()) } else { found.text() });
    }
    if command == "cost" {
        let base = args.base.as_deref().ok_or("cost needs --base REF")?;
        if args.worktree && args.head.is_some() {
            return Err("give --head or --worktree, not both".to_string());
        }
        let only: Option<HashSet<String>> = match &args.only {
            Some(list) => {
                let text = std::fs::read_to_string(list).map_err(|error| format!("{list}: {error}"))?;
                Some(text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect())
            }
            None => None,
        };
        let head = if args.worktree { Head::Worktree } else { Head::Ref(args.head.as_deref().unwrap_or("HEAD")) };
        if args.method_impact {
            let found = chain_brief::cost::method_impact(&repo, &config, base, head, only.as_ref())?;
            return Ok(if args.json { format!("{}\n", found.json().pretty()) } else { found.text() });
        }
        let (graph, _) = scan(&repo, &config)?;
        let found = report(&repo, &graph, &config, base, head, only.as_ref())?;
        return Ok(if args.json { format!("{}\n", found.json().pretty()) } else { found.text() });
    }
    let (graph, stats) = scan(&repo, &config)?;
    match command {
        "scan" if args.edges => {
            let mut text = String::new();
            for (importer, targets) in graph.imports.iter().enumerate() {
                for &target in targets {
                    text.push_str(&format!("{}\t{}\n", graph.paths[importer], graph.paths[target]));
                }
            }
            Ok(text)
        }
        "scan" => Ok(if args.json { format!("{}\n", stats.json().pretty()) } else { format!("scan: {}\n", stats.line()) }),
        "brief" => {
            if args.rest.len() < 2 {
                return Err("brief needs at least one PATH".to_string());
            }
            let paths: Vec<String> = args.rest[1..].iter().map(|path| repo.relative(&cwd, path)).collect();
            if let Some(symbol) = args.symbol {
                let limits = chain_brief::symbol::Limits::checked(args.depth, args.nodes)?;
                let result = chain_brief::symbol::bounded(&repo, &graph, &config, &paths[0], &symbol, limits)
                    .map_err(|e|format!("{e}. For a file brief, omit --symbol."))?;
                return Ok(if args.json { format!("{}\n", result.json().pretty()) } else { result.text() });
            }
            let found = brief(&repo, &graph, &config, &paths);
            Ok(if args.json { format!("{}\n", found.json().pretty()) } else { found.text() })
        }
        _ => unreachable!("command checked above"),
    }
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(text) => {
            // A reader that stops early (a closed pipe) is not a failure to run.
            let _ = std::io::stdout().lock().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("chain-brief: {message}");
            ExitCode::from(2)
        }
    }
}
