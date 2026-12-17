//! The repository: git as a child process, and files read from the working tree.
//!
//! Every git call is a plain argument list, never a shell string. Refs given
//! by a caller are resolved to commit ids before use, so a value that starts
//! with `-` cannot be taken as an option. Files are read only when they are
//! regular files that stay inside the repository.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

pub struct Repo {
    /// Top of the working tree, as git reports it.
    pub root: PathBuf,
    /// The repository's own folder (`.git`, or the worktree's folder under it).
    pub git_dir: PathBuf,
    canonical: PathBuf,
}

impl Repo {
    /// The repository that holds `dir`.
    pub fn open(dir: &Path) -> Result<Repo, String> {
        Self::discover(dir, false).map(|(repo, _)| repo)
    }

    /// Ask the existing rev-parse process for HEAD only when a caller needs
    /// to validate it. An unborn branch still yields the two repository paths.
    pub(crate) fn discover(dir: &Path, include_head: bool) -> Result<(Repo, Option<String>), String> {
        let mut command = Command::new("git");
        command.arg("-C").arg(dir).args(["rev-parse", "--show-toplevel", "--absolute-git-dir"]);
        if include_head {
            command.args(["--revs-only", "HEAD"]);
        }
        let output = command
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("cannot run git: {error}"))?;
        if !output.status.success() {
            return Err(format!("{} is not inside a git working tree", dir.display()));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines();
        let (Some(root), Some(git_dir)) = (lines.next(), lines.next()) else {
            return Err("git did not name the repository root".to_string());
        };
        let root = PathBuf::from(root);
        let canonical = fs::canonicalize(&root).map_err(|error| format!("{}: {error}", root.display()))?;
        let head = lines.next().filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_hexdigit())).map(str::to_owned);
        Ok((Repo { root, git_dir: PathBuf::from(git_dir), canonical }, head))
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=off"])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Standard output of a git command. `None`: it failed.
    pub fn bytes(&self, args: &[&str]) -> Option<Vec<u8>> {
        let output = self.command().args(args).output().ok()?;
        output.status.success().then_some(output.stdout)
    }

    pub fn text(&self, args: &[&str]) -> Option<String> {
        self.bytes(args).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    /// NUL-separated output, as `-z` gives. Entries that are not UTF-8 are dropped.
    pub fn list(&self, args: &[&str]) -> Option<Vec<String>> {
        let bytes = self.bytes(args)?;
        Some(bytes.split(|&byte| byte == 0).filter(|part| !part.is_empty()).filter_map(|part| String::from_utf8(part.to_vec()).ok()).collect())
    }

    /// The commit id a ref names. `None`: not a commit, or not a ref at all.
    pub fn commit(&self, reference: &str) -> Option<String> {
        if reference.is_empty() || reference.starts_with('-') || reference.contains(['\0', '\n']) {
            return None;
        }
        let spec = format!("{reference}^{{commit}}");
        let id = self.text(&["rev-parse", "--verify", "--quiet", "--end-of-options", &spec])?;
        let id = id.trim();
        (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| id.to_string())
    }

    /// A file's content at a commit. `commit` must come from `Repo::commit`.
    pub fn blob(&self, commit: &str, path: &str) -> Option<Vec<u8>> {
        self.bytes(&["cat-file", "blob", &format!("{commit}:{path}")])
    }

    /// The contents of many files at commits, in the order asked, through one git process.
    /// Each request is (commit, path); commits must come from `Repo::commit`. `None`: no such file.
    pub fn blobs(&self, requests: &[(&str, &str)]) -> Vec<Option<Vec<u8>>> {
        // The batch protocol is one request per line, so a path with a newline is asked for alone.
        let batched: Vec<usize> = (0..requests.len()).filter(|&number| !requests[number].1.contains('\n')).collect();
        let mut found: Vec<Option<Vec<u8>>> = requests.iter().map(|(commit, path)| if path.contains('\n') { self.blob(commit, path) } else { None }).collect();
        if batched.is_empty() {
            return found;
        }
        let mut input = String::new();
        for &number in &batched {
            input.push_str(&format!("{}:{}\n", requests[number].0, requests[number].1));
        }
        let Ok(mut child) = self.command().args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn() else { return found };
        let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else { return found };
        let mut output = Vec::new();
        // Write and read at the same time: git answers while it is still being asked.
        thread::scope(|scope| {
            scope.spawn(move || {
                let _ = stdin.write_all(input.as_bytes());
            });
            let _ = stdout.read_to_end(&mut output);
        });
        let _ = child.wait();
        let mut at = 0;
        for &number in &batched {
            // "<id> <type> <size>\n<content>\n", or "<request> missing\n"
            let Some(line_end) = output[at..].iter().position(|&byte| byte == b'\n').map(|offset| at + offset) else { break };
            let header = String::from_utf8_lossy(&output[at..line_end]).into_owned();
            at = line_end + 1;
            let mut fields = header.rsplitn(3, ' ');
            let (size, kind) = (fields.next().and_then(|size| size.parse::<usize>().ok()), fields.next());
            let (Some(size), Some(kind)) = (size, kind) else { continue }; // missing, or ambiguous
            let Some(end) = at.checked_add(size).filter(|&end| end <= output.len()) else { break };
            if kind == "blob" {
                found[number] = Some(output[at..end].to_vec());
            }
            at = end + 1;
            if at > output.len() {
                break;
            }
        }
        found
    }

    /// A working-tree file, by its path from the root. `None` unless it is a
    /// regular file of at most `size_max` bytes that stays inside the
    /// repository: no absolute path, no `..`, no symlink out.
    pub fn read(&self, relative: &str, size_max: u64) -> Option<Vec<u8>> {
        if relative.is_empty() || relative.starts_with('/') || relative.contains('\0') || relative.split('/').any(|part| part == "..") {
            return None;
        }
        let path = self.root.join(relative);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file() || meta.len() > size_max {
            return None;
        }
        let resolved = fs::canonicalize(&path).ok()?;
        if !resolved.starts_with(&self.canonical) {
            return None;
        }
        fs::read(resolved).ok()
    }

    /// The path from the repository root for what a caller typed: absolute,
    /// relative to `cwd`, or already relative to the root. No trailing slash;
    /// the root itself is the empty string.
    pub fn relative(&self, cwd: &Path, given: &str) -> String {
        let typed = Path::new(given);
        let joined = if typed.is_absolute() { typed.to_path_buf() } else { cwd.join(typed) };
        let tidy = normalize(&joined);
        for root in [&self.root, &self.canonical] {
            if let Ok(inside) = tidy.strip_prefix(root) {
                return slashed(inside);
            }
        }
        if let Ok(resolved) = fs::canonicalize(&tidy) {
            if let Ok(inside) = resolved.strip_prefix(&self.canonical) {
                return slashed(inside);
            }
        }
        if typed.is_absolute() {
            return given.to_string(); // outside the repository: it will not be found, and is named as typed
        }
        slashed(&normalize(typed))
    }
}

fn slashed(path: &Path) -> String {
    path.components().filter_map(|part| part.as_os_str().to_str()).collect::<Vec<_>>().join("/")
}

/// Remove `.` and resolve `..` by the text of the path alone.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
