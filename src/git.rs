//! Thin wrapper around the `git` command line.
//!
//! We shell out to the real `git` instead of using libgit2 so that the user's
//! existing credentials, SSH keys, hooks and config all behave exactly like in
//! the terminal. Every function here is blocking; the UI runs them on worker
//! threads.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

// ---------------------------------------------------------------------------
// Running git
// ---------------------------------------------------------------------------

/// Commands that changed something, shown in the "What Git did" window so that
/// beginners can learn the real commands behind the buttons.
pub static COMMAND_LOG: Mutex<Vec<LogEntry>> = Mutex::new(Vec::new());

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub cmd: String,
    pub ok: bool,
}

#[derive(Debug, Clone)]
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrKind {
    Generic,
    Identity,
    NotRepo,
    NeedsPull,
    Conflict,
    Auth,
    DirtyTree,
}

#[derive(Debug, Clone)]
pub struct GitError {
    pub kind: ErrKind,
    /// Plain-language explanation for beginners.
    pub friendly: String,
    /// What git really said.
    pub raw: String,
}

impl GitError {
    pub fn msg(text: impl Into<String>) -> Self {
        GitError {
            kind: ErrKind::Generic,
            friendly: text.into(),
            raw: String::new(),
        }
    }

    fn from_output(o: &Output) -> Self {
        let raw = [o.stderr.trim(), o.stdout.trim()]
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let (kind, friendly) = explain(&raw);
        GitError { kind, friendly, raw }
    }
}

pub type GResult<T> = Result<T, GitError>;

fn quote_for_log(a: &str) -> String {
    if a.is_empty() || a.contains(char::is_whitespace) {
        format!("\"{}\"", a.replace('"', "\\\""))
    } else {
        a.to_string()
    }
}

fn run(dir: &Path, args: &[&str], stdin: Option<Vec<u8>>, quiet: bool) -> Output {
    let mut cmd = Command::new("git");
    cmd.arg("--no-pager")
        .args(["-c", "color.ui=false"])
        .args(args)
        .current_dir(dir)
        // Never wait for a password on a terminal that does not exist.
        .env("GIT_TERMINAL_PROMPT", "0")
        // Never open an editor.
        .env("GIT_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no")
        // English messages, so we can recognise them.
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    // Treat file names literally (no glob magic). `git stash -u` misbehaves
    // with this setting, so it is skipped there.
    if args.first() != Some(&"stash") {
        cmd.env("GIT_LITERAL_PATHSPECS", "1");
    }
    if quiet {
        // Background polling must not fight with the user's own git commands.
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let out = match cmd.spawn() {
        Err(e) => Output {
            ok: false,
            stdout: String::new(),
            stderr: format!("Could not start git: {e}"),
        },
        Ok(mut child) => {
            if let Some(data) = stdin {
                if let Some(mut si) = child.stdin.take() {
                    std::thread::spawn(move || {
                        let _ = si.write_all(&data);
                    });
                }
            }
            match child.wait_with_output() {
                Ok(o) => Output {
                    ok: o.status.success(),
                    stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
                },
                Err(e) => Output {
                    ok: false,
                    stdout: String::new(),
                    stderr: format!("git stopped unexpectedly: {e}"),
                },
            }
        }
    };

    if !quiet {
        let mut log = COMMAND_LOG.lock().unwrap();
        let shown: Vec<String> = args.iter().map(|a| quote_for_log(a)).collect();
        log.push(LogEntry {
            cmd: format!("git {}", shown.join(" ")),
            ok: out.ok,
        });
        let len = log.len();
        if len > 300 {
            log.drain(0..len - 300);
        }
    }
    out
}

fn must(o: Output) -> GResult<String> {
    if o.ok {
        Ok(o.stdout)
    } else {
        Err(GitError::from_output(&o))
    }
}

/// Returns the version string if git can be started.
pub fn git_version() -> Result<String, String> {
    let o = run(Path::new("."), &["--version"], None, true);
    if o.ok {
        Ok(o.stdout.trim().to_string())
    } else {
        Err(o.stderr)
    }
}

// ---------------------------------------------------------------------------
// Friendly error messages
// ---------------------------------------------------------------------------

pub fn explain(raw: &str) -> (ErrKind, String) {
    let t = raw.to_lowercase();
    let has = |s: &str| t.contains(s);

    if has("please tell me who you are")
        || has("unable to auto-detect email")
        || has("author identity unknown")
        || has("empty ident name")
    {
        return (
            ErrKind::Identity,
            "Git doesn't know who you are yet. Enter your name and email in Settings so your saves are labelled with them.".into(),
        );
    }
    if has("dubious ownership") {
        return (
            ErrKind::Generic,
            "Git refuses to use this folder because it belongs to a different user. If you trust it, run this once in a terminal:  git config --global --add safe.directory \"*\"".into(),
        );
    }
    if has("authentication failed")
        || has("could not read username")
        || has("could not read password")
        || has("terminal prompts disabled")
        || has("permission denied (publickey)")
        || has("invalid username or password")
        || has("requested url returned error: 403")
        || has("requested url returned error: 401")
        || has("support for password authentication was removed")
    {
        return (
            ErrKind::Auth,
            "Git couldn't sign in to the server. Make sure you are signed in to GitHub/GitLab on this computer (Git Credential Manager, a personal access token, or an SSH key), then try again.".into(),
        );
    }
    if has("stash entry is kept") {
        return (
            ErrKind::Conflict,
            "Putting your set-aside changes back clashed with newer changes in some files. Open the Changes tab and choose which version to keep for each file marked \"Conflict\". Your set-aside copy stays in the list until you delete it.".into(),
        );
    }
    if has("automatic merge failed") || has("conflict (") || has("fix conflicts") {
        return (
            ErrKind::Conflict,
            "Some files were changed both here and on the server, and Git can't combine them on its own. Open the Changes tab, fix each file marked \"Conflict\", then save (commit).".into(),
        );
    }
    if has("non-fast-forward")
        || has("fetch first")
        || has("updates were rejected")
        || has("tip of your current branch is behind")
    {
        return (
            ErrKind::NeedsPull,
            "The server has newer changes than you. Click Pull first to download them, then Push again.".into(),
        );
    }
    if has("would be overwritten by merge")
        || has("would be overwritten by checkout")
        || has("would be overwritten by")
        || has("please commit your changes or stash them")
        || has("local changes to the following files would be overwritten")
    {
        return (
            ErrKind::DirtyTree,
            "You have changes that aren't saved yet in files this action would overwrite. Save (commit) or discard those changes first, then try again.".into(),
        );
    }
    if has("not a git repository") {
        return (ErrKind::NotRepo, "This folder is not a Git repository.".into());
    }
    if has("could not resolve host")
        || has("could not resolve hostname")
        || has("failed to connect")
        || has("network is unreachable")
        || has("connection timed out")
        || has("connection refused")
    {
        return (
            ErrKind::Generic,
            "Couldn't reach the server. Check your internet connection and that the repository address is correct.".into(),
        );
    }
    if has("repository not found") || has("does not appear to be a git repository") {
        return (
            ErrKind::Generic,
            "Repository not found. Check the address, and that you have access to it.".into(),
        );
    }
    if has("refusing to merge unrelated histories") {
        return (
            ErrKind::Generic,
            "These two projects were started separately and share no history, so Git won't merge them automatically.".into(),
        );
    }
    if has("src refspec") && has("does not match any") {
        return (
            ErrKind::Generic,
            "There is nothing to push yet. Save (commit) your changes first.".into(),
        );
    }
    if has("couldn't find remote ref") {
        return (
            ErrKind::Generic,
            "That branch doesn't exist on the server yet. Use Push to publish it first.".into(),
        );
    }
    if has("index.lock") {
        return (
            ErrKind::Generic,
            "Another Git process seems to be running in this folder. Close other Git tools and try again. If you are sure nothing else is running, delete the file .git/index.lock.".into(),
        );
    }
    if has("already exists and is not an empty directory") {
        return (
            ErrKind::Generic,
            "That folder already exists and isn't empty. Pick a different folder name.".into(),
        );
    }
    if has("unmerged files") || has("unresolved conflict") {
        return (
            ErrKind::Conflict,
            "Some files still have conflicts. Resolve every file marked \"Conflict\" first.".into(),
        );
    }
    if has("nothing to commit") || has("no changes added to commit") {
        return (ErrKind::Generic, "There is nothing to save.".into());
    }

    // Fallback: the most useful line git printed.
    let line = raw
        .lines()
        .rev()
        .map(|l| l.trim())
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .or_else(|| raw.lines().map(|l| l.trim()).find(|l| !l.is_empty()))
        .unwrap_or("Git reported an unknown problem.");
    let line = line
        .trim_start_matches("fatal:")
        .trim_start_matches("error:")
        .trim();
    (ErrKind::Generic, format!("Git said: {line}"))
}

// ---------------------------------------------------------------------------
// Repository state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    New,
    Modified,
    Deleted,
    Renamed,
    Conflict,
}

impl ChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            ChangeKind::New => "New",
            ChangeKind::Modified => "Edited",
            ChangeKind::Deleted => "Deleted",
            ChangeKind::Renamed => "Renamed",
            ChangeKind::Conflict => "Conflict",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    pub path: String,
    /// Old name when the file was renamed.
    pub orig: Option<String>,
    pub x: char,
    pub y: char,
    pub kind: ChangeKind,
}

impl FileEntry {
    pub fn untracked(&self) -> bool {
        self.x == '?'
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Branch {
    pub name: String,
    pub remote_only: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InProgress {
    Merge,
    Other(&'static str),
}

#[derive(Debug, Clone)]
pub struct RepoState {
    pub branch: String,
    pub detached: bool,
    /// `None` while the repository has no commits at all.
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<FileEntry>,
    pub truncated: bool,
    pub in_progress: Option<InProgress>,
    pub remote: Option<(String, String)>,
    pub user_name: Option<String>,
    pub user_email: Option<String>,
    pub branches: Vec<Branch>,
    /// Files changed on the server that we haven't downloaded yet.
    pub incoming_files: Vec<String>,
    /// `Some` when the folder is a Godot project (has project.godot).
    pub godot: Option<GodotSetup>,
    pub stashes: Vec<StashEntry>,
}

impl RepoState {
    pub fn has_commits(&self) -> bool {
        self.head.is_some()
    }
    pub fn conflicts(&self) -> usize {
        self.files
            .iter()
            .filter(|f| f.kind == ChangeKind::Conflict)
            .count()
    }
}

struct StatusParsed {
    branch: String,
    detached: bool,
    head: Option<String>,
    upstream: Option<String>,
    ahead: u32,
    behind: u32,
    files: Vec<FileEntry>,
}

fn parse_status(raw: &str) -> StatusParsed {
    let mut p = StatusParsed {
        branch: String::new(),
        detached: false,
        head: None,
        upstream: None,
        ahead: 0,
        behind: 0,
        files: Vec::new(),
    };
    let mut it = raw.split('\0').peekable();
    while let Some(tok) = it.next() {
        if tok.is_empty() {
            continue;
        }
        if let Some(rest) = tok.strip_prefix("# branch.oid ") {
            if rest != "(initial)" {
                p.head = Some(rest.to_string());
            }
        } else if let Some(rest) = tok.strip_prefix("# branch.head ") {
            if rest == "(detached)" {
                p.detached = true;
            } else {
                p.branch = rest.to_string();
            }
        } else if let Some(rest) = tok.strip_prefix("# branch.upstream ") {
            p.upstream = Some(rest.to_string());
        } else if let Some(rest) = tok.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    p.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    p.behind = n.parse().unwrap_or(0);
                }
            }
        } else if tok.starts_with('#') {
            // other header
        } else if let Some(rest) = tok.strip_prefix("? ") {
            p.files.push(FileEntry {
                path: rest.to_string(),
                orig: None,
                x: '?',
                y: '?',
                kind: ChangeKind::New,
            });
        } else if tok.starts_with("1 ") {
            let f: Vec<&str> = tok.splitn(9, ' ').collect();
            if f.len() == 9 {
                let (x, y) = xy(f[1]);
                p.files.push(FileEntry {
                    path: f[8].to_string(),
                    orig: None,
                    x,
                    y,
                    kind: kind_of(x, y),
                });
            }
        } else if tok.starts_with("2 ") {
            let f: Vec<&str> = tok.splitn(10, ' ').collect();
            let orig = it.next().unwrap_or("").to_string();
            if f.len() == 10 {
                let (x, y) = xy(f[1]);
                p.files.push(FileEntry {
                    path: f[9].to_string(),
                    orig: if orig.is_empty() { None } else { Some(orig) },
                    x,
                    y,
                    kind: if x == 'C' || y == 'C' {
                        ChangeKind::New
                    } else {
                        ChangeKind::Renamed
                    },
                });
            }
        } else if tok.starts_with("u ") {
            let f: Vec<&str> = tok.splitn(11, ' ').collect();
            if f.len() == 11 {
                let (x, y) = xy(f[1]);
                p.files.push(FileEntry {
                    path: f[10].to_string(),
                    orig: None,
                    x,
                    y,
                    kind: ChangeKind::Conflict,
                });
            }
        }
    }
    p
}

fn xy(s: &str) -> (char, char) {
    let mut c = s.chars();
    (c.next().unwrap_or('.'), c.next().unwrap_or('.'))
}

fn kind_of(x: char, y: char) -> ChangeKind {
    if x == 'D' || y == 'D' {
        ChangeKind::Deleted
    } else if x == 'A' {
        ChangeKind::New
    } else {
        ChangeKind::Modified
    }
}

const MAX_FILES: usize = 3000;

pub fn load_state(root: &Path, gitdir: &Path) -> GResult<RepoState> {
    let raw = must(run(
        root,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
        None,
        true,
    ))?;
    let mut p = parse_status(&raw);
    let truncated = p.files.len() > MAX_FILES;
    p.files.truncate(MAX_FILES);
    p.files.sort_by(|a, b| {
        (a.kind != ChangeKind::Conflict)
            .cmp(&(b.kind != ChangeKind::Conflict))
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });

    let in_progress = if gitdir.join("MERGE_HEAD").exists() {
        Some(InProgress::Merge)
    } else if gitdir.join("rebase-merge").exists() || gitdir.join("rebase-apply").exists() {
        Some(InProgress::Other("rebase"))
    } else if gitdir.join("CHERRY_PICK_HEAD").exists() {
        Some(InProgress::Other("cherry-pick"))
    } else if gitdir.join("REVERT_HEAD").exists() {
        Some(InProgress::Other("revert"))
    } else {
        None
    };

    // Remote: prefer "origin".
    let remotes_raw = run(root, &["remote"], None, true).stdout;
    let remotes: Vec<String> = remotes_raw
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let remote = remotes
        .iter()
        .find(|r| r.as_str() == "origin")
        .or_else(|| remotes.first())
        .map(|name| {
            let url = run(root, &["remote", "get-url", name], None, true)
                .stdout
                .trim()
                .to_string();
            (name.clone(), url)
        });

    let cfg = |key: &str| -> Option<String> {
        let o = run(root, &["config", key], None, true);
        let v = o.stdout.trim().to_string();
        if o.ok && !v.is_empty() {
            Some(v)
        } else {
            None
        }
    };

    // Branches
    let mut branches: Vec<Branch> = Vec::new();
    let local = run(root, &["branch", "--format=%(refname:short)"], None, true).stdout;
    for l in local.lines() {
        let l = l.trim();
        if !l.is_empty() && !l.starts_with('(') {
            branches.push(Branch {
                name: l.to_string(),
                remote_only: false,
            });
        }
    }
    if !p.detached && !p.branch.is_empty() && !branches.iter().any(|b| b.name == p.branch) {
        branches.push(Branch {
            name: p.branch.clone(),
            remote_only: false,
        });
    }
    let remote_b = run(
        root,
        &["branch", "-r", "--format=%(refname:short)"],
        None,
        true,
    )
    .stdout;
    for l in remote_b.lines() {
        let l = l.trim();
        if l.is_empty() || l.ends_with("/HEAD") {
            continue;
        }
        for r in &remotes {
            if let Some(name) = l.strip_prefix(&format!("{r}/")) {
                if !branches.iter().any(|b| b.name == name) {
                    branches.push(Branch {
                        name: name.to_string(),
                        remote_only: true,
                    });
                }
                break;
            }
        }
    }
    branches.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let incoming_files = if p.behind > 0 && p.upstream.is_some() {
        let o = run(root, &["diff", "--name-only", "-z", "HEAD...@{u}"], None, true);
        if o.ok {
            o.stdout
                .split('\0')
                .filter(|t| !t.is_empty())
                .map(|t| t.to_string())
                .collect()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let godot = if is_godot_project(root) {
        Some(godot_setup_status(root))
    } else {
        None
    };

    let stashes = list_stashes(root);
    Ok(RepoState {
        incoming_files,
        godot,
        stashes,
        branch: p.branch,
        detached: p.detached,
        head: p.head,
        upstream: p.upstream,
        ahead: p.ahead,
        behind: p.behind,
        files: p.files,
        truncated,
        in_progress,
        remote,
        user_name: cfg("user.name"),
        user_email: cfg("user.email"),
        branches,
    })
}

// ---------------------------------------------------------------------------
// Godot support
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GodotSetup {
    /// `.godot/` (the cache folder) is ignored.
    pub ignore_ok: bool,
    /// Scene files are never "merged" line by line.
    pub attrs_ok: bool,
}

impl GodotSetup {
    pub fn all_ok(&self) -> bool {
        self.ignore_ok && self.attrs_ok
    }
}

const GODOT_IGNORE: &[&str] = &[".godot/", "/android/"];
const GODOT_ATTRS: &[&str] = &[
    "* text=auto eol=lf",
    "*.tscn merge=binary",
    "*.tres merge=binary",
    "*.scn binary",
    "*.res binary",
];

pub fn is_godot_project(root: &Path) -> bool {
    root.join("project.godot").is_file()
}

/// Scene and resource files: the ones that break when two people edit them.
pub fn is_scene_file(path: &str) -> bool {
    let p = path.to_lowercase();
    [".tscn", ".tres", ".scn", ".res"].iter().any(|e| p.ends_with(e))
}

/// Text files where a leftover conflict marker would make Godot fail.
fn is_marker_checked(path: &str) -> bool {
    let p = path.to_lowercase();
    [".tscn", ".tres", ".gd", ".godot", ".cfg", ".gdshader", ".import"]
        .iter()
        .any(|e| p.ends_with(e))
}

fn file_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .collect()
}

pub fn godot_setup_status(root: &Path) -> GodotSetup {
    let ign = file_lines(&root.join(".gitignore"));
    let att = file_lines(&root.join(".gitattributes"));
    GodotSetup {
        ignore_ok: ign.iter().any(|l| l == ".godot/" || l == ".godot" || l == "/.godot/" || l == "/.godot"),
        attrs_ok: att.iter().any(|l| l.split_whitespace().collect::<Vec<_>>() == ["*.tscn", "merge=binary"])
            && att.iter().any(|l| l.split_whitespace().collect::<Vec<_>>() == ["*.tres", "merge=binary"]),
    }
}

fn append_missing(path: &Path, header: &str, wanted: &[&str]) -> std::io::Result<bool> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let have: HashSet<String> = existing.lines().map(|l| l.trim().to_string()).collect();
    let missing: Vec<&&str> = wanted.iter().filter(|w| !have.contains(**w)).collect();
    if missing.is_empty() {
        return Ok(false);
    }
    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(header);
    out.push('\n');
    for m in missing {
        out.push_str(m);
        out.push('\n');
    }
    std::fs::write(path, out)?;
    Ok(true)
}

/// Adds the Godot-friendly `.gitignore` / `.gitattributes` lines and stops
/// tracking the `.godot/` cache folder if it was committed by mistake.
pub fn setup_godot(root: &Path) -> GResult<String> {
    let io = |e: std::io::Error| GitError::msg(format!("Couldn't write the file: {e}"));
    append_missing(&root.join(".gitignore"), "# Godot", GODOT_IGNORE).map_err(io)?;
    append_missing(
        &root.join(".gitattributes"),
        "# Godot: never merge scenes line by line (keeps files valid)",
        GODOT_ATTRS,
    )
    .map_err(io)?;
    let tracked = run(root, &["ls-files", "-z", "--", ".godot"], None, true).stdout;
    if !tracked.trim_matches('\0').is_empty() {
        must(run(
            root,
            &["rm", "-r", "--cached", "-q", "--ignore-unmatch", "--", ".godot"],
            None,
            false,
        ))?;
    }
    Ok("Godot setup done. Save (commit) .gitignore and .gitattributes, then push so your friend gets them too.".into())
}

/// True if the file still contains git's `<<<<<<<` / `>>>>>>>` lines.
pub fn has_conflict_markers(root: &Path, rel: &str) -> bool {
    let full = root.join(rel);
    match std::fs::metadata(&full) {
        Ok(m) if m.is_file() && m.len() < 5_000_000 => {}
        _ => return false,
    }
    std::fs::read_to_string(full)
        .map(|t| t.lines().any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ")))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Opening / creating repositories
// ---------------------------------------------------------------------------

pub enum OpenError {
    NotRepo,
    Other(GitError),
}

pub fn open(path: &Path) -> Result<(PathBuf, PathBuf), OpenError> {
    let o = run(
        path,
        &["rev-parse", "--show-toplevel", "--absolute-git-dir"],
        None,
        true,
    );
    if !o.ok {
        let e = GitError::from_output(&o);
        return Err(if e.kind == ErrKind::NotRepo {
            OpenError::NotRepo
        } else {
            OpenError::Other(e)
        });
    }
    let mut lines = o.stdout.lines();
    let root = lines.next().unwrap_or("").trim();
    let gitdir = lines.next().unwrap_or("").trim();
    if root.is_empty() || gitdir.is_empty() {
        return Err(OpenError::Other(GitError::msg(
            "Couldn't find the project folder of this repository.",
        )));
    }
    Ok((PathBuf::from(root), PathBuf::from(gitdir)))
}

pub fn init(path: &Path) -> GResult<String> {
    let o = run(path, &["init", "-b", "main"], None, false);
    if !o.ok {
        // Older git without -b
        must(run(path, &["init"], None, false))?;
        let _ = run(path, &["symbolic-ref", "HEAD", "refs/heads/main"], None, false);
    }
    Ok("Created a new repository.".into())
}

pub fn clone_repo(url: &str, parent: &Path, name: &str) -> GResult<PathBuf> {
    let url = url.trim();
    if url.is_empty() {
        return Err(GitError::msg("Please enter the repository address."));
    }
    let dest = parent.join(name);
    must(run(
        parent,
        &["clone", "--", url, &dest.to_string_lossy()],
        None,
        false,
    ))?;
    Ok(dest)
}

// ---------------------------------------------------------------------------
// Diffs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Add,
    Remove,
    Context,
    Hunk,
    Note,
    /// Conflict preview: your side
    Mine,
    /// Conflict preview: the other side
    Theirs,
    /// Conflict marker line
    Marker,
}

#[derive(Debug, Clone)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedDiff {
    /// A plain-language version for Godot scene files.
    pub summary: Option<Box<ParsedDiff>>,
    pub lines: Vec<DiffLine>,
    pub max_chars: usize,
    pub truncated: bool,
}

impl ParsedDiff {
    fn push(&mut self, kind: DiffKind, old: Option<u32>, new: Option<u32>, text: String) {
        const MAX_LINES: usize = 20_000;
        if self.lines.len() >= MAX_LINES {
            self.truncated = true;
            return;
        }
        let text = text.replace('\t', "    ");
        self.max_chars = self.max_chars.max(text.chars().count().min(400));
        self.lines.push(DiffLine {
            kind,
            old,
            new,
            text,
        });
    }

    fn note(msg: &str) -> Self {
        let mut d = ParsedDiff::default();
        d.push(DiffKind::Note, None, None, msg.to_string());
        d
    }
}

pub fn parse_unified(text: &str) -> ParsedDiff {
    let mut d = ParsedDiff::default();
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    let mut binary = false;
    let mut notes: Vec<String> = Vec::new();

    for line in text.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        if line.starts_with("@@") {
            in_hunk = true;
            let parts: Vec<&str> = line.splitn(3, "@@").collect();
            let nums = parts.get(1).copied().unwrap_or("");
            let trailing = parts.get(2).copied().unwrap_or("").trim();
            for tok in nums.split_whitespace() {
                if let Some(t) = tok.strip_prefix('-') {
                    old = t.split(',').next().and_then(|n| n.parse().ok()).unwrap_or(1);
                } else if let Some(t) = tok.strip_prefix('+') {
                    new = t.split(',').next().and_then(|n| n.parse().ok()).unwrap_or(1);
                }
            }
            let label = if trailing.is_empty() {
                format!("Line {new}")
            } else {
                format!("Line {new}   {trailing}")
            };
            d.push(DiffKind::Hunk, None, None, label);
            continue;
        }
        if !in_hunk {
            if line.starts_with("Binary files") || line.starts_with("GIT binary patch") {
                binary = true;
            } else if let Some(r) = line.strip_prefix("rename from ") {
                notes.push(format!("Renamed from {r}"));
            } else if line.starts_with("old mode") {
                notes.push("File permissions changed".into());
            }
            continue;
        }
        let mut chars = line.chars();
        match chars.next() {
            Some('+') => {
                d.push(DiffKind::Add, None, Some(new), chars.collect());
                new += 1;
            }
            Some('-') => {
                d.push(DiffKind::Remove, Some(old), None, chars.collect());
                old += 1;
            }
            Some('\\') => d.push(DiffKind::Note, None, None, "No newline at end of file".into()),
            Some(' ') => {
                d.push(DiffKind::Context, Some(old), Some(new), chars.collect());
                old += 1;
                new += 1;
            }
            None => {
                d.push(DiffKind::Context, Some(old), Some(new), String::new());
                old += 1;
                new += 1;
            }
            Some(_) => {
                d.push(DiffKind::Context, Some(old), Some(new), line.to_string());
                old += 1;
                new += 1;
            }
        }
    }

    if binary {
        return ParsedDiff::note("Binary file - Git can't show a text comparison for it.");
    }
    if d.lines.is_empty() {
        if let Some(n) = notes.first() {
            return ParsedDiff::note(n);
        }
        return ParsedDiff::note("No line changes to show (the file may be empty).");
    }
    d
}

const MAX_PREVIEW_BYTES: usize = 1_000_000;

fn read_text(root: &Path, rel: &str) -> Result<String, ParsedDiff> {
    let full = root.join(rel);
    let meta = match std::fs::metadata(&full) {
        Ok(m) => m,
        Err(e) => return Err(ParsedDiff::note(&format!("Can't read this file: {e}"))),
    };
    if meta.is_dir() {
        return Err(ParsedDiff::note("This is a folder."));
    }
    if meta.len() as usize > MAX_PREVIEW_BYTES {
        return Err(ParsedDiff::note("File is too large to preview."));
    }
    let bytes = match std::fs::read(&full) {
        Ok(b) => b,
        Err(e) => return Err(ParsedDiff::note(&format!("Can't read this file: {e}"))),
    };
    if bytes.iter().take(8000).any(|b| *b == 0) {
        return Err(ParsedDiff::note(
            "Binary file - Git can't show a text comparison for it.",
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn untracked_preview(root: &Path, rel: &str) -> ParsedDiff {
    match read_text(root, rel) {
        Err(note) => note,
        Ok(text) => {
            if text.is_empty() {
                return ParsedDiff::note("Empty file.");
            }
            let mut d = ParsedDiff::default();
            for (i, l) in text.lines().enumerate() {
                d.push(DiffKind::Add, None, Some(i as u32 + 1), l.to_string());
            }
            d
        }
    }
}

fn conflict_preview(root: &Path, rel: &str) -> ParsedDiff {
    let text = match read_text(root, rel) {
        Err(note) => return note,
        Ok(t) => t,
    };
    let mut d = ParsedDiff::default();
    if !text.lines().any(|l| l.starts_with("<<<<<<<")) {
        d.push(
            DiffKind::Note,
            None,
            None,
            "Git can't combine this file automatically, so it kept YOUR version. Choose which version to keep (buttons above).".into(),
        );
    }
    #[derive(PartialEq)]
    enum Side {
        Normal,
        Mine,
        Theirs,
    }
    let mut side = Side::Normal;
    for (i, l) in text.lines().enumerate() {
        let n = Some(i as u32 + 1);
        if l.starts_with("<<<<<<<") {
            side = Side::Mine;
            d.push(DiffKind::Marker, None, n, "Your version starts here".into());
        } else if l.starts_with("=======") && side == Side::Mine {
            side = Side::Theirs;
            d.push(DiffKind::Marker, None, n, "The other version starts here".into());
        } else if l.starts_with(">>>>>>>") && side == Side::Theirs {
            side = Side::Normal;
            d.push(DiffKind::Marker, None, n, "End of conflict".into());
        } else {
            let kind = match side {
                Side::Normal => DiffKind::Context,
                Side::Mine => DiffKind::Mine,
                Side::Theirs => DiffKind::Theirs,
            };
            d.push(kind, None, n, l.to_string());
        }
    }
    d
}

pub fn working_diff(root: &Path, e: &FileEntry, has_head: bool) -> GResult<ParsedDiff> {
    if e.kind == ChangeKind::Conflict {
        return Ok(conflict_preview(root, &e.path));
    }
    if e.untracked() {
        let mut d = untracked_preview(root, &e.path);
        if is_text_scene(&e.path) {
            if let Ok(text) = read_text(root, &e.path) {
                d.summary = Some(Box::new(scene_summary("", &text)));
            }
        }
        return Ok(d);
    }
    let mut args: Vec<&str> = vec!["diff", "--no-color", "-M"];
    args.push(if has_head { "HEAD" } else { "--cached" });
    args.push("--");
    if let Some(o) = &e.orig {
        args.push(o);
    }
    args.push(&e.path);
    let out = must(run(root, &args, None, true))?;
    let mut d = parse_unified(&out);
    if is_text_scene(&e.path) {
        let old = if has_head {
            git_show(root, &format!("HEAD:{}", e.orig.as_deref().unwrap_or(&e.path)))
        } else {
            Some(String::new())
        };
        let new = if e.kind == ChangeKind::Deleted {
            Some(String::new())
        } else {
            read_text(root, &e.path).ok()
        };
        if let (Some(old), Some(new)) = (old, new) {
            d.summary = Some(Box::new(scene_summary(&old, &new)));
        }
    }
    Ok(d)
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub email: String,
    pub when_rel: String,
    pub when_abs: String,
    pub subject: String,
    pub refs: String,
    pub parents: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LogData {
    pub commits: Vec<CommitInfo>,
    pub graph: Vec<GraphRow>,
    /// Commits on the server that we haven't downloaded yet.
    pub incoming: Vec<CommitInfo>,
    pub unpushed: HashSet<String>,
    /// There is a remote but this branch isn't on it yet.
    pub all_unpushed: bool,
}

const LOG_FORMAT: &str = "--pretty=format:%H%x1f%h%x1f%an%x1f%ae%x1f%ar%x1f%ad%x1f%s%x1f%D%x1f%P%x1e";
const LOG_DATE: &str = "--date=format-local:%Y-%m-%d %H:%M";

fn parse_log(raw: &str) -> Vec<CommitInfo> {
    raw.split('\x1e')
        .filter_map(|rec| {
            let rec = rec.trim_start_matches(['\n', '\r']);
            if rec.trim().is_empty() {
                return None;
            }
            let f: Vec<&str> = rec.split('\x1f').collect();
            if f.len() < 8 {
                return None;
            }
            Some(CommitInfo {
                hash: f[0].to_string(),
                short: f[1].to_string(),
                author: f[2].to_string(),
                email: f[3].to_string(),
                when_rel: f[4].to_string(),
                when_abs: f[5].to_string(),
                subject: f[6].to_string(),
                refs: f[7].to_string(),
                parents: f.get(8).map(|p| p.split_whitespace().map(|x| x.to_string()).collect()).unwrap_or_default(),
            })
        })
        .collect()
}

pub fn load_log(root: &Path, st: &RepoState, limit: usize) -> GResult<LogData> {
    let mut data = LogData::default();
    if !st.has_commits() {
        return Ok(data);
    }
    let n = format!("-n{limit}");
    data.commits = parse_log(&must(run(
        root,
        &["log", "--topo-order", LOG_FORMAT, LOG_DATE, &n, "HEAD"],
        None,
        true,
    ))?);
    data.graph = compute_graph(&data.commits);
    if st.upstream.is_some() {
        let o = run(root, &["rev-list", "@{u}..HEAD"], None, true);
        if o.ok {
            data.unpushed = o.stdout.lines().map(|l| l.trim().to_string()).collect();
        }
        let o = run(
            root,
            &["log", LOG_FORMAT, LOG_DATE, "-n200", "HEAD..@{u}"],
            None,
            true,
        );
        if o.ok {
            data.incoming = parse_log(&o.stdout);
        }
    } else if st.remote.is_some() {
        data.all_unpushed = true;
    }
    Ok(data)
}

#[derive(Debug, Clone)]
pub struct CommitFile {
    pub status: char,
    pub path: String,
    pub orig: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CommitDetail {
    pub body: String,
    pub files: Vec<CommitFile>,
}

fn is_merge_commit(root: &Path, hash: &str) -> bool {
    let o = run(root, &["rev-list", "--parents", "-n1", hash], None, true);
    o.ok && o.stdout.split_whitespace().count() > 2
}

pub fn commit_detail(root: &Path, hash: &str) -> GResult<CommitDetail> {
    let body = must(run(root, &["show", "-s", "--format=%b", hash], None, true))?
        .trim()
        .to_string();
    let first_parent = format!("{hash}^1");
    let raw = if is_merge_commit(root, hash) {
        must(run(
            root,
            &["diff", "--name-status", "-z", "-M", &first_parent, hash],
            None,
            true,
        ))?
    } else {
        must(run(
            root,
            &["show", "--format=", "--name-status", "-z", "-M", hash],
            None,
            true,
        ))?
    };
    let mut files = Vec::new();
    let mut it = raw.split('\0').filter(|t| !t.is_empty());
    while let Some(st) = it.next() {
        let status = st.chars().next().unwrap_or('M');
        if status == 'R' || status == 'C' {
            let old = it.next().unwrap_or("").to_string();
            let new = it.next().unwrap_or("").to_string();
            files.push(CommitFile {
                status,
                path: new,
                orig: Some(old),
            });
        } else if let Some(p) = it.next() {
            files.push(CommitFile {
                status,
                path: p.to_string(),
                orig: None,
            });
        }
    }
    Ok(CommitDetail { body, files })
}

pub fn commit_file_diff(root: &Path, hash: &str, f: &CommitFile) -> GResult<ParsedDiff> {
    let mut paths: Vec<&str> = Vec::new();
    if let Some(o) = &f.orig {
        paths.push(o);
    }
    paths.push(&f.path);
    let first_parent = format!("{hash}^1");
    let mut args: Vec<&str> = Vec::new();
    if is_merge_commit(root, hash) {
        args.extend(["diff", "--no-color", "-M", &first_parent, hash]);
    } else {
        args.extend(["show", "--format=", "--no-color", "-M", hash]);
    }
    args.push("--");
    args.extend(paths);
    let out = must(run(root, &args, None, true))?;
    let mut d = parse_unified(&out);
    if is_text_scene(&f.path) {
        let old = if f.status == 'A' || f.status == 'C' {
            Some(String::new())
        } else {
            git_show(root, &format!("{hash}^1:{}", f.orig.as_deref().unwrap_or(&f.path)))
                .or_else(|| Some(String::new()))
        };
        let new = if f.status == 'D' {
            Some(String::new())
        } else {
            git_show(root, &format!("{hash}:{}", f.path))
        };
        if let (Some(old), Some(new)) = (old, new) {
            d.summary = Some(Box::new(scene_summary(&old, &new)));
        }
    }
    Ok(d)
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

pub fn commit(
    root: &Path,
    summary: &str,
    description: &str,
    entries: &[FileEntry],
    merging: bool,
) -> GResult<String> {
    let summary = summary.trim();
    if summary.is_empty() {
        return Err(GitError::msg("Please write a short summary of your changes."));
    }
    for e in entries {
        if e.kind != ChangeKind::Deleted && is_marker_checked(&e.path) && has_conflict_markers(root, &e.path) {
            return Err(GitError::msg(format!(
                "{} still contains conflict lines (<<<<<<< and >>>>>>>). Godot can't open it like this. Fix the file or choose \"Keep mine\" / \"Keep theirs\", then save again.",
                e.path
            )));
        }
    }
    const BIG: u64 = 95 * 1024 * 1024;
    for e in entries {
        if e.kind == ChangeKind::Deleted {
            continue;
        }
        if let Ok(m) = std::fs::metadata(root.join(&e.path)) {
            if m.is_file() && m.len() > BIG && !is_lfs_tracked(root, &e.path) {
                return Err(GitError::msg(format!(
                    "{} is over 95 MB. GitHub rejects files bigger than 100 MB. Turn on Large files (LFS) from the project menu at the top, or leave this file out.",
                    e.path
                )));
            }
        }
    }
    if !merging {
        // Start from a clean index so that exactly the ticked files are saved.
        must(run(root, &["reset", "-q"], None, false))?;
    }
    // Deleted files (including ones that are now ignored, like a cache folder
    // that was committed by mistake) are removed from the index with
    // `rm --cached`; everything else is added.
    let mut add_spec: Vec<u8> = Vec::new();
    let mut rm_spec: Vec<u8> = Vec::new();
    for e in entries {
        if e.kind == ChangeKind::Deleted {
            rm_spec.extend_from_slice(e.path.as_bytes());
            rm_spec.push(0);
            continue;
        }
        if let Some(o) = &e.orig {
            add_spec.extend_from_slice(o.as_bytes());
            add_spec.push(0);
        }
        add_spec.extend_from_slice(e.path.as_bytes());
        add_spec.push(0);
    }
    if !rm_spec.is_empty() {
        must(run(
            root,
            &["rm", "--cached", "-q", "-r", "--ignore-unmatch", "--pathspec-from-file=-", "--pathspec-file-nul"],
            Some(rm_spec),
            false,
        ))?;
    }
    if !add_spec.is_empty() {
        must(run(
            root,
            &["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"],
            Some(add_spec),
            false,
        ))?;
    }
    let mut msg = summary.to_string();
    let desc = description.trim();
    if !desc.is_empty() {
        msg.push_str("\n\n");
        msg.push_str(desc);
    }
    msg.push('\n');
    must(run(root, &["commit", "-F", "-"], Some(msg.into_bytes()), false))?;
    Ok(format!("Saved: {summary}"))
}

pub fn undo_last_commit(root: &Path) -> GResult<String> {
    let has_parent = run(root, &["rev-parse", "--verify", "-q", "HEAD~1"], None, true).ok;
    if has_parent {
        must(run(root, &["reset", "--soft", "HEAD~1"], None, false))?;
    } else {
        must(run(root, &["update-ref", "-d", "HEAD"], None, false))?;
    }
    Ok("Undid your last save. Your changes are back in the Changes tab.".into())
}

pub fn fetch(root: &Path) -> GResult<String> {
    must(run(root, &["fetch", "--all", "--prune"], None, false))?;
    Ok("Checked the server for updates.".into())
}

pub fn pull(root: &Path, st: &RepoState) -> GResult<String> {
    let o = if st.upstream.is_some() {
        run(root, &["pull", "--no-rebase", "--no-edit"], None, false)
    } else if let Some((remote, _)) = &st.remote {
        run(
            root,
            &["pull", "--no-rebase", "--no-edit", remote, &st.branch],
            None,
            false,
        )
    } else {
        return Err(GitError::msg(
            "This project isn't connected to a server yet. Use Push to connect it.",
        ));
    };
    let text = must(o)?;
    if text.contains("Already up to date") {
        Ok("Already up to date.".into())
    } else {
        Ok("Downloaded the latest changes.".into())
    }
}

pub fn push(root: &Path, st: &RepoState) -> GResult<String> {
    if st.detached {
        return Err(GitError::msg(
            "You're not on a branch right now. Switch to a branch before pushing.",
        ));
    }
    let o = if st.upstream.is_some() {
        run(root, &["push"], None, false)
    } else if let Some((remote, _)) = &st.remote {
        run(root, &["push", "-u", remote, &st.branch], None, false)
    } else {
        return Err(GitError::msg(
            "This project isn't connected to a server yet.",
        ));
    };
    must(o)?;
    Ok("Sent your saved changes to the server.".into())
}

pub fn switch_branch(root: &Path, name: &str) -> GResult<String> {
    must(run(root, &["switch", name], None, false))?;
    Ok(format!("Switched to branch \"{name}\"."))
}

pub fn create_branch(root: &Path, name: &str) -> GResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(GitError::msg("Please enter a branch name."));
    }
    if !run(root, &["check-ref-format", "--branch", name], None, true).ok {
        return Err(GitError::msg(
            "That isn't a valid branch name. Avoid spaces and characters like ~ ^ : ? * [ \\ and use something like \"my-feature\".",
        ));
    }
    must(run(root, &["switch", "-c", name], None, false))?;
    Ok(format!("Created and switched to branch \"{name}\"."))
}

pub fn discard(root: &Path, gitdir: &Path, e: &FileEntry) -> GResult<String> {
    // Keep a safety copy so a mistaken click can be undone.
    if e.kind != ChangeKind::Deleted {
        backup_file(root, gitdir, &e.path).map_err(|err| {
            GitError::msg(format!(
                "Couldn't make a safety copy of the file, so nothing was discarded ({err})."
            ))
        })?;
    }
    if e.untracked() {
        std::fs::remove_file(root.join(&e.path))
            .map_err(|err| GitError::msg(format!("Couldn't delete the file: {err}")))?;
    } else if e.x == 'A' {
        must(run(root, &["rm", "-f", "-q", "--", &e.path], None, false))?;
        if let Some(o) = &e.orig {
            must(run(
                root,
                &["restore", "--source=HEAD", "--staged", "--worktree", "--", o],
                None,
                false,
            ))?;
        }
    } else {
        must(run(
            root,
            &["restore", "--source=HEAD", "--staged", "--worktree", "--", &e.path],
            None,
            false,
        ))?;
    }
    Ok(format!(
        "Discarded changes to {}. You can get the old version back from \"Recover discarded files\".",
        e.path
    ))
}

pub fn resolve_with(root: &Path, path: &str, mine: bool) -> GResult<String> {
    let side = if mine { "--ours" } else { "--theirs" };
    must(run(root, &["checkout", side, "--", path], None, false))?;
    must(run(root, &["add", "--", path], None, false))?;
    Ok(format!(
        "Kept {} version of {path}.",
        if mine { "your" } else { "the other" }
    ))
}

pub fn mark_resolved(root: &Path, path: &str) -> GResult<String> {
    if has_conflict_markers(root, path) {
        return Err(GitError::msg(
            "This file still contains conflict markers (the <<<<<<< and >>>>>>> lines). Edit the file to keep what you want and delete those lines, or use \"Keep mine\" / \"Keep theirs\".",
        ));
    }
    must(run(root, &["add", "--", path], None, false))?;
    Ok(format!("Marked {path} as resolved."))
}

pub fn abort_merge(root: &Path) -> GResult<String> {
    must(run(root, &["merge", "--abort"], None, false))?;
    Ok("Cancelled the update. Everything is back how it was.".into())
}

pub fn set_identity(name: &str, email: &str) -> GResult<String> {
    let (name, email) = (name.trim(), email.trim());
    if name.is_empty() || email.is_empty() {
        return Err(GitError::msg("Please fill in both your name and your email."));
    }
    let here = Path::new(".");
    must(run(here, &["config", "--global", "user.name", name], None, false))?;
    must(run(here, &["config", "--global", "user.email", email], None, false))?;
    Ok("Saved your name and email.".into())
}

/// The name and email stored in the user's global git config (empty if unset).
pub fn global_identity() -> (String, String) {
    let get = |key: &str| {
        run(Path::new("."), &["config", "--global", key], None, true)
            .stdout
            .trim()
            .to_string()
    };
    (get("user.name"), get("user.email"))
}

pub fn set_remote(root: &Path, url: &str, existing: Option<&str>) -> GResult<String> {
    let url = url.trim();
    if url.is_empty() {
        return Err(GitError::msg("Please enter the repository address."));
    }
    match existing {
        Some(name) => must(run(root, &["remote", "set-url", name, url], None, false))?,
        None => must(run(root, &["remote", "add", "origin", url], None, false))?,
    };
    Ok("Connected this project to the server.".into())
}

// ---------------------------------------------------------------------------
// Stash ("set changes aside")
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct StashEntry {
    pub index: usize,
    pub message: String,
    pub when_rel: String,
}

pub fn list_stashes(root: &Path) -> Vec<StashEntry> {
    let o = run(
        root,
        &["stash", "list", "--format=%gd%x1f%gs%x1f%ar%x1e"],
        None,
        true,
    );
    if !o.ok {
        return Vec::new();
    }
    o.stdout
        .split('\x1e')
        .filter_map(|rec| {
            let rec = rec.trim_matches(['\n', '\r']);
            if rec.trim().is_empty() {
                return None;
            }
            let f: Vec<&str> = rec.split('\x1f').collect();
            if f.len() < 3 {
                return None;
            }
            let index = f[0]
                .trim_start_matches("stash@{")
                .trim_end_matches('}')
                .parse()
                .ok()?;
            let raw = f[1];
            let message = if let Some(rest) = raw.strip_prefix("On ") {
                match rest.split_once(": ") {
                    Some((_, m)) if !m.trim().is_empty() => m.trim().to_string(),
                    Some((b, _)) => format!("Set aside on {b}"),
                    None => raw.to_string(),
                }
            } else if let Some(rest) = raw.strip_prefix("WIP on ") {
                let branch = rest.split(':').next().unwrap_or("").trim();
                format!("Set aside on {branch}")
            } else {
                raw.to_string()
            };
            Some(StashEntry {
                index,
                message,
                when_rel: f[2].to_string(),
            })
        })
        .collect()
}

pub fn stash_push(root: &Path, message: &str) -> GResult<String> {
    let mut args = vec!["stash", "push", "-u"];
    let msg = message.trim();
    if !msg.is_empty() {
        args.push("-m");
        args.push(msg);
    }
    let out = must(run(root, &args, None, false))?;
    if out.contains("No local changes") {
        return Err(GitError::msg("There is nothing to set aside."));
    }
    Ok("Set your changes aside. Use \"Restore\" in the Set aside list to get them back.".into())
}

pub fn stash_pop(root: &Path, index: usize) -> GResult<String> {
    let r = format!("stash@{{{index}}}");
    must(run(root, &["stash", "pop", &r], None, false))?;
    Ok("Put your set-aside changes back.".into())
}

pub fn stash_drop(root: &Path, index: usize) -> GResult<String> {
    let r = format!("stash@{{{index}}}");
    must(run(root, &["stash", "drop", &r], None, false))?;
    Ok("Deleted the set-aside changes.".into())
}

/// Pull when local edits are in the way: set them aside, pull, put them back.
pub fn stash_and_pull(root: &Path, st: &RepoState) -> GResult<String> {
    stash_push(root, "Automatic: before pull")?;
    if let Err(e) = pull(root, st) {
        let _ = stash_pop(root, 0);
        return Err(e);
    }
    stash_pop(root, 0)?;
    Ok("Downloaded the latest changes and put your own changes back.".into())
}

// ---------------------------------------------------------------------------
// Merging branches
// ---------------------------------------------------------------------------

pub fn merge_branch(root: &Path, reference: &str, delete_after: Option<&str>) -> GResult<String> {
    let out = must(run(root, &["merge", "--no-edit", reference], None, false))?;
    if let Some(local) = delete_after {
        let _ = run(root, &["branch", "-d", local], None, false);
    }
    if out.contains("Already up to date") {
        Ok("Nothing to merge - already up to date.".into())
    } else {
        Ok(format!("Merged \"{reference}\" into your current branch."))
    }
}

// ---------------------------------------------------------------------------
// Safety copies of discarded files
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TrashEntry {
    pub stamp: u128,
    pub rel: String,
    pub full: PathBuf,
    pub size: u64,
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn trash_dir(gitdir: &Path) -> PathBuf {
    gitdir.join("git-easy-trash")
}

const TRASH_MAX_FILE: u64 = 100 * 1024 * 1024;
const TRASH_KEEP_DAYS: u128 = 30;

fn backup_file(root: &Path, gitdir: &Path, rel: &str) -> Result<(), String> {
    let src = root.join(rel);
    let meta = match std::fs::metadata(&src) {
        Ok(m) => m,
        Err(_) => return Ok(()), // nothing on disk to lose
    };
    if !meta.is_file() || meta.len() > TRASH_MAX_FILE {
        return Ok(());
    }
    let dest = trash_dir(gitdir).join(now_ms().to_string()).join(rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::copy(&src, &dest).map_err(|e| e.to_string())?;
    Ok(())
}

fn walk_files(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf, u64)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk_files(&p, base, out);
        } else if let Ok(rel) = p.strip_prefix(base) {
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push((rel, p, size));
        }
    }
}

/// Lists safety copies, newest first, and deletes copies older than 30 days.
pub fn list_trash(gitdir: &Path) -> Vec<TrashEntry> {
    let base = trash_dir(gitdir);
    let Ok(rd) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let now = now_ms();
    let mut all = Vec::new();
    for e in rd.flatten() {
        let Some(stamp) = e.file_name().to_string_lossy().parse::<u128>().ok() else {
            continue;
        };
        if now.saturating_sub(stamp) > TRASH_KEEP_DAYS * 24 * 3600 * 1000 {
            let _ = std::fs::remove_dir_all(e.path());
            continue;
        }
        let mut files = Vec::new();
        walk_files(&e.path(), &e.path(), &mut files);
        for (rel, full, size) in files {
            all.push(TrashEntry { stamp, rel, full, size });
        }
    }
    all.sort_by(|a, b| b.stamp.cmp(&a.stamp).then(a.rel.cmp(&b.rel)));
    all
}

pub fn restore_trash(root: &Path, t: &TrashEntry) -> GResult<String> {
    let mut dest = root.join(&t.rel);
    if dest.exists() {
        let name = format!("{}.restored", t.rel);
        dest = root.join(name);
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| GitError::msg(format!("Couldn't restore the file: {e}")))?;
    }
    std::fs::copy(&t.full, &dest)
        .map_err(|e| GitError::msg(format!("Couldn't restore the file: {e}")))?;
    let shown = dest
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| t.rel.clone());
    Ok(format!("Restored {shown}."))
}

// ---------------------------------------------------------------------------
// Signing in
// ---------------------------------------------------------------------------

/// `(host, uses_https)` of a remote address; `None` for local paths.
pub fn remote_host(url: &str) -> Option<(String, bool)> {
    let u = url.trim();
    if let Some(rest) = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")) {
        let auth = rest.split('/').next()?;
        let host = auth.rsplit('@').next()?;
        let host = host.split(':').next()?;
        return if host.is_empty() { None } else { Some((host.to_string(), true)) };
    }
    if let Some(rest) = u.strip_prefix("ssh://") {
        let auth = rest.split('/').next()?;
        let host = auth.rsplit('@').next()?.split(':').next()?;
        return if host.is_empty() { None } else { Some((host.to_string(), false)) };
    }
    // scp style: git@github.com:user/repo.git
    if let Some((left, _)) = u.split_once(':') {
        if !left.contains('/') && !left.contains('\\') && left.len() > 1 {
            let host = left.rsplit('@').next()?;
            return Some((host.to_string(), false));
        }
    }
    None
}

pub fn credential_helper() -> String {
    run(Path::new("."), &["config", "--global", "credential.helper"], None, true)
        .stdout
        .trim()
        .to_string()
}

/// Saves a personal access token for `host` and checks it against the remote.
pub fn save_credentials(root: &Path, remote: &str, host: &str, user: &str, token: &str) -> GResult<String> {
    let (user, token) = (user.trim(), token.trim());
    if user.is_empty() || token.is_empty() {
        return Err(GitError::msg("Please fill in your username and token."));
    }
    if user.contains(['\n', '\r']) || token.contains(['\n', '\r']) || host.contains(['\n', '\r']) {
        return Err(GitError::msg("The username or token contains an invalid character."));
    }
    let here = Path::new(".");
    if credential_helper().is_empty() {
        must(run(here, &["config", "--global", "credential.helper", "store"], None, false))?;
    }
    let input = format!("protocol=https\nhost={host}\nusername={user}\npassword={token}\n\n");
    must(run(here, &["credential", "approve"], Some(input.clone().into_bytes()), false))?;
    let o = run(root, &["ls-remote", "--heads", remote], None, false);
    if !o.ok {
        let _ = run(here, &["credential", "reject"], Some(input.into_bytes()), true);
        let mut e = GitError::from_output(&o);
        if e.kind == ErrKind::Auth {
            e.friendly = "GitHub didn't accept that username and token. Check that the token is copied fully, hasn't expired, and has the \"repo\" permission.".into();
        }
        return Err(e);
    }
    Ok("Signed in. You can Push and Pull now.".into())
}

// ---------------------------------------------------------------------------
// Git LFS (large files)
// ---------------------------------------------------------------------------

/// (pattern, description, ticked by default)
pub const LFS_CHOICES: &[(&str, &str, bool)] = &[
    ("*.png", "Images: png", true),
    ("*.jpg", "Images: jpg", true),
    ("*.jpeg", "Images: jpeg", true),
    ("*.webp", "Images: webp", true),
    ("*.psd", "Photoshop files", true),
    ("*.wav", "Sound: wav", true),
    ("*.ogg", "Sound: ogg", true),
    ("*.mp3", "Sound: mp3", true),
    ("*.mp4", "Video: mp4", true),
    ("*.webm", "Video: webm", true),
    ("*.ogv", "Video: ogv", true),
    ("*.glb", "3D models: glb", true),
    ("*.fbx", "3D models: fbx", true),
    ("*.obj", "3D models: obj", true),
    ("*.blend", "Blender files", true),
    ("*.ttf", "Fonts: ttf", false),
    ("*.otf", "Fonts: otf", false),
    ("*.zip", "Archives: zip", false),
];

pub fn lfs_installed() -> bool {
    run(Path::new("."), &["lfs", "version"], None, true).ok
}

pub fn lfs_patterns(root: &Path) -> Vec<String> {
    file_lines(&root.join(".gitattributes"))
        .into_iter()
        .filter(|l| l.contains("filter=lfs"))
        .filter_map(|l| l.split_whitespace().next().map(|s| s.to_string()))
        .collect()
}

pub fn setup_lfs(root: &Path, patterns: &[String]) -> GResult<String> {
    if !lfs_installed() {
        return Err(GitError::msg(
            "Git LFS isn't installed. Install it from https://git-lfs.com (it is included with recent Git for Windows), then try again.",
        ));
    }
    if patterns.is_empty() {
        return Err(GitError::msg("Tick at least one kind of file."));
    }
    must(run(root, &["lfs", "install", "--local"], None, false))?;
    for p in patterns {
        must(run(root, &["lfs", "track", p], None, false))?;
    }
    Ok("Large-file storage is on. Save (commit) the .gitattributes change. New files of these types are stored with LFS (files already committed stay as they are).".into())
}

fn is_lfs_tracked(root: &Path, path: &str) -> bool {
    run(root, &["check-attr", "filter", "--", path], None, true)
        .stdout
        .trim()
        .ends_with("lfs")
}

// ---------------------------------------------------------------------------
// Readable summary of Godot scene files (.tscn / .tres)
// ---------------------------------------------------------------------------

pub fn is_text_scene(path: &str) -> bool {
    let p = path.to_lowercase();
    p.ends_with(".tscn") || p.ends_with(".tres")
}

#[derive(Default, Clone, Debug)]
struct SceneSection {
    kind: String,
    attrs: Vec<(String, String)>,
    props: Vec<(String, String)>,
}

impl SceneSection {
    fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

/// True when a (possibly multi-line) value is complete: quotes and brackets balanced.
fn value_complete(s: &str) -> bool {
    let (mut depth, mut in_q, mut esc) = (0i32, false, false);
    for ch in s.chars() {
        if in_q {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_q = false;
            }
            continue;
        }
        match ch {
            '"' => in_q = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    !in_q && depth <= 0
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        v[1..v.len() - 1].replace("\\\"", "\"")
    } else {
        v.to_string()
    }
}

fn parse_header(line: &str) -> Option<(String, Vec<(String, String)>)> {
    let inner = line.trim().strip_prefix('[')?;
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0;
    let mut kind = String::new();
    while i < chars.len() && !chars[i].is_whitespace() && chars[i] != ']' {
        kind.push(chars[i]);
        i += 1;
    }
    if kind.is_empty() {
        return None;
    }
    let mut attrs = Vec::new();
    loop {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() || chars[i] == ']' {
            break;
        }
        let mut key = String::new();
        while i < chars.len() && chars[i] != '=' && !chars[i].is_whitespace() && chars[i] != ']' {
            key.push(chars[i]);
            i += 1;
        }
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            let mut val = String::new();
            let (mut depth, mut in_q, mut esc) = (0i32, false, false);
            while i < chars.len() {
                let ch = chars[i];
                if in_q {
                    val.push(ch);
                    if esc {
                        esc = false;
                    } else if ch == '\\' {
                        esc = true;
                    } else if ch == '"' {
                        in_q = false;
                    }
                    i += 1;
                    continue;
                }
                if depth == 0 && (ch.is_whitespace() || ch == ']') {
                    break;
                }
                match ch {
                    '"' => in_q = true,
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => depth -= 1,
                    _ => {}
                }
                val.push(ch);
                i += 1;
            }
            attrs.push((key, unquote(&val)));
        } else {
            attrs.push((key, String::new()));
        }
    }
    Some((kind, attrs))
}

fn parse_scene(text: &str) -> Vec<SceneSection> {
    let mut out: Vec<SceneSection> = Vec::new();
    let mut pending: Option<(String, String)> = None;
    for line in text.lines() {
        if let Some((k, buf)) = &mut pending {
            buf.push('\n');
            buf.push_str(line);
            if value_complete(buf) {
                let (k, v) = (std::mem::take(k), std::mem::take(buf));
                if let Some(cur) = out.last_mut() {
                    cur.props.push((k, v.trim().to_string()));
                }
                pending = None;
            }
            continue;
        }
        let t = line.trim();
        if t.is_empty() || t.starts_with(';') {
            continue;
        }
        if t.starts_with('[') {
            if let Some((kind, attrs)) = parse_header(t) {
                out.push(SceneSection {
                    kind,
                    attrs,
                    props: Vec::new(),
                });
                continue;
            }
        }
        if let Some((k, v)) = t.split_once('=') {
            let (k, v) = (k.trim().to_string(), v.trim().to_string());
            if value_complete(&v) {
                if let Some(cur) = out.last_mut() {
                    cur.props.push((k, v));
                }
            } else {
                pending = Some((k, v));
            }
        }
    }
    out
}

struct SceneEntry {
    key: String,
    label: String,
    props: Vec<(String, String)>,
}

fn scene_entries(text: &str) -> Vec<SceneEntry> {
    let secs = parse_scene(text);
    // Resource ids can change between saves; compare by file path instead.
    let mut ids: Vec<(String, String)> = Vec::new();
    for s in &secs {
        if s.kind == "ext_resource" {
            if let (Some(id), Some(p)) = (s.attr("id"), s.attr("path")) {
                ids.push((id.to_string(), p.to_string()));
            }
        }
    }
    let norm = |v: &str| -> String {
        let mut v = v.to_string();
        for (id, path) in &ids {
            v = v.replace(&format!("ExtResource(\"{id}\")"), &format!("ExtResource({path})"));
            v = v.replace(&format!("ExtResource( \"{id}\" )"), &format!("ExtResource({path})"));
            v = v.replace(&format!("ExtResource( {id} )"), &format!("ExtResource({path})"));
        }
        v
    };
    let mut out = Vec::new();
    for s in &secs {
        let (key, label, mut props) = match s.kind.as_str() {
            "gd_scene" | "gd_resource" => continue,
            "node" => {
                let name = s.attr("name").unwrap_or("?");
                let parent = s.attr("parent");
                let path = match parent {
                    None | Some(".") => name.to_string(),
                    Some(p) => format!("{p}/{name}"),
                };
                let extra = if let Some(t) = s.attr("type") {
                    format!(" ({t})")
                } else if s.attr("instance").is_some() {
                    " (scene instance)".to_string()
                } else {
                    String::new()
                };
                let mut props = Vec::new();
                for k in ["type", "instance", "groups"] {
                    if let Some(v) = s.attr(k) {
                        props.push((format!("@{k}"), v.to_string()));
                    }
                }
                (
                    format!("node:{}/{}", parent.unwrap_or(""), name),
                    format!("Node {path}{extra}"),
                    props,
                )
            }
            "ext_resource" => {
                let p = s.attr("path").unwrap_or("?");
                (format!("ext:{p}"), format!("File used: {p}"), Vec::new())
            }
            "sub_resource" => {
                let (t, id) = (s.attr("type").unwrap_or("?"), s.attr("id").unwrap_or("?"));
                (format!("sub:{t}:{id}"), format!("Resource {t} [{id}]"), Vec::new())
            }
            "connection" => {
                let g = |k| s.attr(k).unwrap_or("?").to_string();
                let (sig, from, to, m) = (g("signal"), g("from"), g("to"), g("method"));
                (
                    format!("conn:{sig}:{from}:{to}:{m}"),
                    format!("Signal \"{sig}\" from {from} calls {to}.{m}()"),
                    Vec::new(),
                )
            }
            "resource" => ("resource".to_string(), "Resource settings".to_string(), Vec::new()),
            other => (
                format!("{other}:{:?}", s.attrs),
                format!("[{other}]"),
                Vec::new(),
            ),
        };
        for (k, v) in &s.props {
            props.push((k.clone(), v.clone()));
        }
        for (_, v) in props.iter_mut() {
            *v = norm(v);
        }
        out.push(SceneEntry { key, label, props });
    }
    out
}

fn short(v: &str) -> String {
    let one: String = v.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 100 {
        let t: String = one.chars().take(100).collect();
        format!("{t}…")
    } else {
        one
    }
}

pub fn scene_summary(old: &str, new: &str) -> ParsedDiff {
    let a = scene_entries(old);
    let b = scene_entries(new);
    let mut d = ParsedDiff::default();
    const MAX_PROPS: usize = 14;

    for nb in &b {
        match a.iter().find(|x| x.key == nb.key) {
            None => {
                d.push(DiffKind::Add, None, None, format!("Added: {}", nb.label));
            }
            Some(oa) => {
                let mut lines: Vec<(DiffKind, String)> = Vec::new();
                for (k, v) in &nb.props {
                    match oa.props.iter().find(|(ok, _)| ok == k) {
                        None => lines.push((DiffKind::Add, format!("  {k} = {}", short(v)))),
                        Some((_, ov)) if ov != v => {
                            lines.push((DiffKind::Remove, format!("  {k} = {}", short(ov))));
                            lines.push((DiffKind::Add, format!("  {k} = {}", short(v))));
                        }
                        _ => {}
                    }
                }
                for (k, v) in &oa.props {
                    if !nb.props.iter().any(|(nk, _)| nk == k) {
                        lines.push((DiffKind::Remove, format!("  {k} = {}", short(v))));
                    }
                }
                if !lines.is_empty() {
                    d.push(DiffKind::Hunk, None, None, format!("Changed: {}", nb.label));
                    let total = lines.len();
                    for (k, t) in lines.into_iter().take(MAX_PROPS * 2) {
                        d.push(k, None, None, t);
                    }
                    if total > MAX_PROPS * 2 {
                        d.push(
                            DiffKind::Note,
                            None,
                            None,
                            format!("  …and {} more changed lines", total - MAX_PROPS * 2),
                        );
                    }
                }
            }
        }
    }
    for oa in &a {
        if !b.iter().any(|x| x.key == oa.key) {
            d.push(DiffKind::Remove, None, None, format!("Removed: {}", oa.label));
        }
    }
    if d.lines.is_empty() {
        return ParsedDiff::note(
            "No real changes - only formatting or ordering. (Godot sometimes rewrites a scene when you open and save it.)",
        );
    }
    d
}

fn git_show(root: &Path, spec: &str) -> Option<String> {
    let o = run(root, &["show", spec], None, true);
    if o.ok && o.stdout.len() < 2_000_000 {
        Some(o.stdout)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// History graph
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct GraphRow {
    pub lane: usize,
    /// Lines coming from the row above into this commit's dot.
    pub top: Vec<usize>,
    /// Lines going from this commit's dot to the row below.
    pub bottom: Vec<usize>,
    /// Lanes that simply pass through this row.
    pub through: Vec<usize>,
    pub lanes: usize,
}

pub fn compute_graph(commits: &[CommitInfo]) -> Vec<GraphRow> {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());
    for c in commits {
        let before_len = lanes.len();
        let mine: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter(|(_, l)| l.as_deref() == Some(c.hash.as_str()))
            .map(|(i, _)| i)
            .collect();
        let lane = match mine.first() {
            Some(&f) => f,
            None => match lanes.iter().position(|l| l.is_none()) {
                Some(p) => p,
                None => {
                    lanes.push(None);
                    lanes.len() - 1
                }
            },
        };
        let through: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter(|(i, l)| l.is_some() && !mine.contains(i))
            .map(|(i, _)| i)
            .collect();
        for &j in &mine {
            lanes[j] = None;
        }
        let mut bottom = Vec::new();
        for (k, p) in c.parents.iter().enumerate() {
            if let Some(j) = lanes.iter().position(|l| l.as_deref() == Some(p.as_str())) {
                bottom.push(j);
                continue;
            }
            let slot = if k == 0 && lanes[lane].is_none() {
                lane
            } else {
                match lanes.iter().position(|l| l.is_none()) {
                    Some(s) => s,
                    None => {
                        lanes.push(None);
                        lanes.len() - 1
                    }
                }
            };
            lanes[slot] = Some(p.clone());
            bottom.push(slot);
        }
        while matches!(lanes.last(), Some(None)) {
            lanes.pop();
        }
        let width = before_len.max(lanes.len()).max(lane + 1).max(bottom.iter().map(|b| b + 1).max().unwrap_or(0));
        rows.push(GraphRow {
            lane,
            top: mine,
            bottom,
            through,
            lanes: width,
        });
    }
    rows
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "git-easy-test-{}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst),
            name
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn g(dir: &Path, args: &[&str]) -> String {
        let o = run(dir, args, None, true);
        assert!(o.ok, "git {:?} failed: {} {}", args, o.stderr, o.stdout);
        o.stdout
    }

    fn identity(dir: &Path, who: &str) {
        g(dir, &["config", "user.name", who]);
        g(dir, &["config", "user.email", &format!("{who}@example.com")]);
    }

    fn state(root: &Path) -> RepoState {
        let (_, gd) = open(root).ok().unwrap();
        load_state(root, &gd).unwrap()
    }

    #[test]
    fn parses_status_v2() {
        let raw = "# branch.oid abc123\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
                   1 .M N... 100644 100644 100644 aaa bbb src/a b.rs\0\
                   2 R. N... 100644 100644 100644 aaa bbb R100 new name.txt\0old name.txt\0\
                   u UU N... 100644 100644 100644 100644 a b c conflict.txt\0\
                   ? untracked.txt\0";
        let p = parse_status(raw);
        assert_eq!(p.branch, "main");
        assert_eq!(p.upstream.as_deref(), Some("origin/main"));
        assert_eq!((p.ahead, p.behind), (2, 1));
        assert_eq!(p.files.len(), 4);
        assert_eq!(p.files[0].path, "src/a b.rs");
        assert_eq!(p.files[0].kind, ChangeKind::Modified);
        assert_eq!(p.files[1].path, "new name.txt");
        assert_eq!(p.files[1].orig.as_deref(), Some("old name.txt"));
        assert_eq!(p.files[1].kind, ChangeKind::Renamed);
        assert_eq!(p.files[2].kind, ChangeKind::Conflict);
        assert!(p.files[3].untracked());
    }

    #[test]
    fn parses_unified_diff() {
        let t = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@ fn main\n a\n-b\n+B\n c\n";
        let d = parse_unified(t);
        let kinds: Vec<_> = d.lines.iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            vec![
                DiffKind::Hunk,
                DiffKind::Context,
                DiffKind::Remove,
                DiffKind::Add,
                DiffKind::Context
            ]
        );
        assert_eq!(d.lines[2].old, Some(2));
        assert_eq!(d.lines[3].new, Some(2));
        assert!(d.lines[0].text.contains("fn main"));
    }

    #[test]
    fn friendly_errors() {
        assert_eq!(
            explain("! [rejected] main -> main (fetch first)\nerror: failed to push some refs").0,
            ErrKind::NeedsPull
        );
        assert_eq!(
            explain("fatal: could not read Username for 'https://github.com': terminal prompts disabled").0,
            ErrKind::Auth
        );
        assert_eq!(
            explain("Auto-merging a.txt\nCONFLICT (content): Merge conflict in a.txt\nAutomatic merge failed").0,
            ErrKind::Conflict
        );
        assert_eq!(
            explain("Author identity unknown\n*** Please tell me who you are.").0,
            ErrKind::Identity
        );
    }

    #[test]
    fn full_workflow_with_conflict() {
        let base = tmp("flow");
        let server = base.join("server.git");
        std::fs::create_dir_all(&server).unwrap();
        g(&server, &["init", "--bare", "-b", "main"]);

        // Alice: first repo, first commit on an unborn branch
        let alice = base.join("alice");
        std::fs::create_dir_all(&alice).unwrap();
        init(&alice).unwrap();
        identity(&alice, "alice");
        std::fs::write(alice.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(alice.join("b.txt"), "bee\n").unwrap();
        let st = state(&alice);
        assert!(!st.has_commits());
        assert_eq!(st.files.len(), 2);
        assert!(st.files.iter().all(|f| f.untracked()));
        let d = working_diff(&alice, &st.files[0], false).unwrap();
        assert_eq!(d.lines.len(), 3);

        // Commit only a.txt; b.txt must stay untracked
        let only_a: Vec<FileEntry> = st.files.iter().filter(|f| f.path == "a.txt").cloned().collect();
        commit(&alice, "first", "some details", &only_a, false).unwrap();
        let st = state(&alice);
        assert!(st.has_commits());
        assert_eq!(st.files.len(), 1);
        assert_eq!(st.files[0].path, "b.txt");

        // Connect the server and push (creates upstream)
        set_remote(&alice, &server.to_string_lossy(), None).unwrap();
        let st = state(&alice);
        assert_eq!(st.remote.as_ref().unwrap().0, "origin");
        push(&alice, &st).unwrap();
        let st = state(&alice);
        assert_eq!(st.upstream.as_deref(), Some("origin/main"));
        assert_eq!((st.ahead, st.behind), (0, 0));

        // Bob clones
        let bob = clone_repo(&server.to_string_lossy(), &base, "bob").unwrap();
        identity(&bob, "bob");

        // Alice edits line two and pushes
        std::fs::write(alice.join("a.txt"), "one\nTWO from alice\nthree\n").unwrap();
        let st = state(&alice);
        assert_eq!(st.files[0].kind, ChangeKind::Modified);
        let d = working_diff(&alice, &st.files[0], true).unwrap();
        assert!(d.lines.iter().any(|l| l.kind == DiffKind::Add && l.text == "TWO from alice"));
        commit(&alice, "alice edit", "", &st.files.iter().filter(|f| f.path == "a.txt").cloned().collect::<Vec<_>>(), false).unwrap();
        push(&alice, &state(&alice)).unwrap();

        // Bob edits the same line and commits, push is rejected
        std::fs::write(bob.join("a.txt"), "one\nTWO from bob\nthree\n").unwrap();
        let st = state(&bob);
        commit(&bob, "bob edit", "", &st.files, false).unwrap();
        let st = state(&bob);
        assert_eq!(st.ahead, 1);
        let err = push(&bob, &st).unwrap_err();
        assert_eq!(err.kind, ErrKind::NeedsPull, "{}", err.raw);

        // Bob pulls -> conflict
        let err = pull(&bob, &st).unwrap_err();
        assert_eq!(err.kind, ErrKind::Conflict, "{}", err.raw);
        let st = state(&bob);
        assert_eq!(st.in_progress, Some(InProgress::Merge));
        assert_eq!(st.conflicts(), 1);
        let cf = st.files.iter().find(|f| f.kind == ChangeKind::Conflict).unwrap().clone();
        let d = working_diff(&bob, &cf, true).unwrap();
        assert!(d.lines.iter().any(|l| l.kind == DiffKind::Mine));
        assert!(d.lines.iter().any(|l| l.kind == DiffKind::Theirs));

        // Marking resolved without editing must be refused
        assert!(mark_resolved(&bob, "a.txt").is_err());
        resolve_with(&bob, "a.txt", false).unwrap();
        let st = state(&bob);
        assert_eq!(st.conflicts(), 0);
        commit(&bob, "Merge", "", &st.files, true).unwrap();
        let st = state(&bob);
        assert!(st.in_progress.is_none());
        push(&bob, &st).unwrap();
        assert_eq!(std::fs::read_to_string(bob.join("a.txt")).unwrap(), "one\nTWO from alice\nthree\n");

        // Alice fetches: sees incoming commits, then pulls
        fetch(&alice).unwrap();
        let st = state(&alice);
        assert_eq!(st.behind, 2);
        let log = load_log(&alice, &st, 50).unwrap();
        assert_eq!(log.incoming.len(), 2);
        pull(&alice, &st).unwrap();
        let st = state(&alice);
        assert_eq!((st.ahead, st.behind), (0, 0));

        // History + commit detail (including the merge commit)
        let log = load_log(&alice, &st, 50).unwrap();
        assert!(log.commits.len() >= 4);
        for c in &log.commits {
            let det = commit_detail(&alice, &c.hash).unwrap();
            for f in &det.files {
                commit_file_diff(&alice, &c.hash, f).unwrap();
            }
        }
        let first = log.commits.last().unwrap();
        let det = commit_detail(&alice, &first.hash).unwrap();
        assert_eq!(det.body, "some details");
        assert_eq!(det.files.len(), 1);
        assert_eq!(det.files[0].status, 'A');

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn branches_discard_undo() {
        let base = tmp("misc");
        init(&base).unwrap();
        identity(&base, "tester");
        std::fs::write(base.join("f.txt"), "x\n").unwrap();
        let st = state(&base);
        commit(&base, "init", "", &st.files, false).unwrap();

        create_branch(&base, "feature-1").unwrap();
        assert!(create_branch(&base, "bad name~").is_err());
        let st = state(&base);
        assert_eq!(st.branch, "feature-1");
        switch_branch(&base, "main").unwrap();

        // discard edit, new file, and a staged new file
        std::fs::write(base.join("f.txt"), "changed\n").unwrap();
        std::fs::write(base.join("new.txt"), "n\n").unwrap();
        std::fs::write(base.join("staged.txt"), "s\n").unwrap();
        g(&base, &["add", "staged.txt"]);
        let st = state(&base);
        assert_eq!(st.files.len(), 3);
        for f in st.files.clone() {
            discard(&base, &base.join(".git"), &f).unwrap();
        }
        assert!(state(&base).files.is_empty());
        assert_eq!(std::fs::read_to_string(base.join("f.txt")).unwrap(), "x\n");

        // undo a commit (not the first one)
        std::fs::write(base.join("g.txt"), "g\n").unwrap();
        let st = state(&base);
        commit(&base, "second", "", &st.files, false).unwrap();
        undo_last_commit(&base).unwrap();
        let st = state(&base);
        assert_eq!(st.files.len(), 1);
        // undo the very first commit too
        commit(&base, "second again", "", &st.files, false).unwrap();
        undo_last_commit(&base).unwrap();
        undo_last_commit(&base).unwrap();
        assert!(!state(&base).has_commits());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rename_and_special_names() {
        let base = tmp("names");
        init(&base).unwrap();
        identity(&base, "tester");
        std::fs::write(base.join("weird [name]*.txt"), "hello\nworld\n").unwrap();
        let st = state(&base);
        commit(&base, "add", "", &st.files, false).unwrap();
        g(&base, &["mv", "weird [name]*.txt", "ünïcode file.txt"]);
        let st = state(&base);
        assert_eq!(st.files.len(), 1);
        assert_eq!(st.files[0].kind, ChangeKind::Renamed);
        assert_eq!(st.files[0].orig.as_deref(), Some("weird [name]*.txt"));
        let d = working_diff(&base, &st.files[0], true).unwrap();
        assert!(!d.lines.is_empty());
        commit(&base, "rename", "", &st.files, false).unwrap();
        assert!(state(&base).files.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn godot_setup_and_scene_conflict() {
        let base = tmp("godot");
        let server = base.join("s.git");
        std::fs::create_dir_all(&server).unwrap();
        g(&server, &["init", "--bare", "-b", "main"]);

        let alice = base.join("alice");
        std::fs::create_dir_all(alice.join(".godot")).unwrap();
        init(&alice).unwrap();
        identity(&alice, "alice");
        std::fs::write(alice.join("project.godot"), "config_version=5\n").unwrap();
        std::fs::write(alice.join("game.tscn"), "[gd_scene format=3]\n\n[node name=\"Game\" type=\"Node2D\"]\nposition = Vector2(0, 0)\n").unwrap();
        std::fs::write(alice.join(".godot/cache.bin"), "x").unwrap();
        // Oops: the cache folder was committed.
        g(&alice, &["add", "-A", "-f"]);
        g(&alice, &["commit", "-q", "-m", "init"]);
        assert!(!g(&alice, &["ls-files", ".godot"]).trim().is_empty());

        let st = state(&alice);
        assert_eq!(st.godot, Some(GodotSetup { ignore_ok: false, attrs_ok: false }));
        setup_godot(&alice).unwrap();
        let after = std::fs::read_to_string(alice.join(".gitattributes")).unwrap();
        setup_godot(&alice).unwrap(); // idempotent
        assert_eq!(after, std::fs::read_to_string(alice.join(".gitattributes")).unwrap());
        assert_eq!(state(&alice).godot.unwrap().all_ok(), true);
        assert!(g(&alice, &["ls-files", ".godot"]).trim().is_empty());
        assert!(alice.join(".godot/cache.bin").exists());
        let st = state(&alice);
        commit(&alice, "godot setup", "", &st.files, false).unwrap();
        assert!(state(&alice).files.is_empty());

        set_remote(&alice, &server.to_string_lossy(), None).unwrap();
        push(&alice, &state(&alice)).unwrap();
        let bob = clone_repo(&server.to_string_lossy(), &base, "bob").unwrap();
        identity(&bob, "bob");
        assert!(state(&bob).godot.unwrap().all_ok());

        // Both edit the same line of game.tscn
        let scene = |who: &str| format!("[gd_scene format=3]\n\n[node name=\"Game\" type=\"Node2D\"]\nposition = Vector2({who}, 0)\n");
        std::fs::write(alice.join("game.tscn"), scene("111")).unwrap();
        let st = state(&alice);
        commit(&alice, "alice moves", "", &st.files, false).unwrap();
        push(&alice, &state(&alice)).unwrap();
        std::fs::write(bob.join("game.tscn"), scene("222")).unwrap();
        let st = state(&bob);
        commit(&bob, "bob moves", "", &st.files, false).unwrap();

        fetch(&bob).unwrap();
        let st = state(&bob);
        assert_eq!(st.behind, 1);
        assert_eq!(st.incoming_files, vec!["game.tscn".to_string()]);
        assert!(is_scene_file(&st.incoming_files[0]));

        let err = pull(&bob, &st).unwrap_err();
        assert_eq!(err.kind, ErrKind::Conflict, "{}", err.raw);
        // The scene file must stay valid: no conflict markers inside it.
        assert!(!has_conflict_markers(&bob, "game.tscn"));
        let st = state(&bob);
        let cf = st.files.iter().find(|f| f.kind == ChangeKind::Conflict).unwrap().clone();
        let d = working_diff(&bob, &cf, true).unwrap();
        assert_eq!(d.lines[0].kind, DiffKind::Note);
        resolve_with(&bob, "game.tscn", false).unwrap();
        assert!(std::fs::read_to_string(bob.join("game.tscn")).unwrap().contains("111"));
        let st = state(&bob);
        commit(&bob, "merge", "", &st.files, true).unwrap();
        assert!(state(&bob).in_progress.is_none());

        // A scene file with leftover markers can't be committed.
        std::fs::write(bob.join("game.tscn"), "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n").unwrap();
        let st = state(&bob);
        assert!(has_conflict_markers(&bob, "game.tscn"));
        let err = commit(&bob, "bad", "", &st.files, false).unwrap_err();
        assert!(err.friendly.contains("game.tscn"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stash_merge_trash() {
        let base = tmp("sm");
        init(&base).unwrap();
        identity(&base, "tester");
        std::fs::write(base.join("a.txt"), "one\n").unwrap();
        let st = state(&base);
        commit(&base, "init", "", &st.files, false).unwrap();

        // stash: tracked edit + untracked file come back after pop
        std::fs::write(base.join("a.txt"), "two\n").unwrap();
        std::fs::write(base.join("new.txt"), "n\n").unwrap();
        stash_push(&base, "my idea").unwrap();
        assert!(state(&base).files.is_empty(), "{:?}", state(&base).files);
        let st = state(&base);
        assert_eq!(st.stashes.len(), 1);
        assert_eq!(st.stashes[0].message, "my idea");
        assert!(stash_push(&base, "").is_err());
        stash_pop(&base, 0).unwrap();
        assert_eq!(state(&base).files.len(), 2);
        assert!(state(&base).stashes.is_empty());
        stash_push(&base, "").unwrap();
        assert!(state(&base).stashes[0].message.starts_with("Set aside on"));
        stash_drop(&base, 0).unwrap();
        assert!(state(&base).stashes.is_empty());

        // merge: fast-forward, then a conflict
        create_branch(&base, "feature").unwrap();
        std::fs::write(base.join("a.txt"), "feature\n").unwrap();
        let st = state(&base);
        let only_a: Vec<FileEntry> = st.files.iter().filter(|f| f.path == "a.txt").cloned().collect();
        commit(&base, "feature work", "", &only_a, false).unwrap();
        switch_branch(&base, "main").unwrap();
        let msg = merge_branch(&base, "feature", Some("feature")).unwrap();
        assert!(msg.contains("Merged"), "{msg}");
        assert_eq!(std::fs::read_to_string(base.join("a.txt")).unwrap(), "feature\n");
        assert!(!state(&base).branches.iter().any(|b| b.name == "feature"));
        assert!(merge_branch(&base, "main", None).unwrap().contains("up to date"));

        create_branch(&base, "other").unwrap();
        std::fs::write(base.join("a.txt"), "other side\n").unwrap();
        let st = state(&base);
        let only_a: Vec<FileEntry> = st.files.iter().filter(|f| f.path == "a.txt").cloned().collect();
        commit(&base, "other", "", &only_a, false).unwrap();
        switch_branch(&base, "main").unwrap();
        std::fs::write(base.join("a.txt"), "main side\n").unwrap();
        let st = state(&base);
        let only_a: Vec<FileEntry> = st.files.iter().filter(|f| f.path == "a.txt").cloned().collect();
        commit(&base, "main", "", &only_a, false).unwrap();
        let err = merge_branch(&base, "other", Some("other")).unwrap_err();
        assert_eq!(err.kind, ErrKind::Conflict, "{}", err.raw);
        assert_eq!(state(&base).in_progress, Some(InProgress::Merge));
        abort_merge(&base).unwrap();

        // safe discard keeps a copy that can be restored
        std::fs::write(base.join("a.txt"), "precious edit\n").unwrap();
        std::fs::write(base.join("untracked.txt"), "precious new file\n").unwrap();
        let gd = base.join(".git");
        for f in state(&base).files {
            discard(&base, &gd, &f).unwrap();
        }
        assert!(!base.join("untracked.txt").exists());
        let trash = list_trash(&gd);
        assert_eq!(trash.len(), 2);
        for t in &trash {
            restore_trash(&base, t).unwrap();
        }
        assert_eq!(std::fs::read_to_string(base.join("untracked.txt")).unwrap(), "precious new file\n");
        // a.txt exists again (reset to the saved version), so the copy gets a new name
        assert_eq!(std::fs::read_to_string(base.join("a.txt")).unwrap(), "main side\n");
        assert_eq!(std::fs::read_to_string(base.join("a.txt.restored")).unwrap(), "precious edit\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn host_parsing() {
        assert_eq!(remote_host("https://github.com/u/r.git"), Some(("github.com".into(), true)));
        assert_eq!(remote_host("https://me@gitlab.com:443/u/r"), Some(("gitlab.com".into(), true)));
        assert_eq!(remote_host("git@github.com:u/r.git"), Some(("github.com".into(), false)));
        assert_eq!(remote_host("ssh://git@host.org/u/r"), Some(("host.org".into(), false)));
        assert_eq!(remote_host("/tmp/server.git"), None);
        assert_eq!(remote_host("C:\\repos\\x.git"), None);
    }

    #[test]
    fn lfs_setup_and_big_file_guard() {
        if !lfs_installed() {
            return;
        }
        let base = tmp("lfs");
        init(&base).unwrap();
        identity(&base, "tester");
        setup_lfs(&base, &["*.png".to_string(), "*.wav".to_string()]).unwrap();
        assert_eq!(lfs_patterns(&base), vec!["*.png".to_string(), "*.wav".to_string()]);
        std::fs::write(base.join("pic.png"), vec![7u8; 5000]).unwrap();
        let st = state(&base);
        commit(&base, "add", "", &st.files, false).unwrap();
        assert!(g(&base, &["lfs", "ls-files"]).contains("pic.png"));
        // an untracked 96 MB file is refused unless LFS handles it
        let big = std::fs::File::create(base.join("big.bin")).unwrap();
        big.set_len(96 * 1024 * 1024).unwrap();
        let st = state(&base);
        let err = commit(&base, "big", "", &st.files, false).unwrap_err();
        assert!(err.friendly.contains("95 MB"), "{}", err.friendly);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scene_summary_is_readable() {
        let old = "[gd_scene load_steps=3 format=3]\n\n[ext_resource type=\"Texture2D\" path=\"res://p.png\" id=\"1_abc\"]\n\n[node name=\"Game\" type=\"Node2D\"]\n\n[node name=\"Player\" type=\"Sprite2D\" parent=\".\"]\nposition = Vector2(0, 0)\ntexture = ExtResource(\"1_abc\")\npoints = PackedVector2Array(1, 2,\n3, 4)\n\n[node name=\"Old\" type=\"Node\" parent=\".\"]\n";
        // same scene, resource id renumbered, position changed, Old removed, Enemy added
        let new = "[gd_scene load_steps=4 format=3]\n\n[ext_resource type=\"Texture2D\" path=\"res://p.png\" id=\"7_zzz\"]\n\n[node name=\"Game\" type=\"Node2D\"]\n\n[node name=\"Player\" type=\"Sprite2D\" parent=\".\"]\nposition = Vector2(5, 9)\ntexture = ExtResource(\"7_zzz\")\npoints = PackedVector2Array(1, 2,\n3, 4)\n\n[node name=\"Enemy\" type=\"Area2D\" parent=\".\"]\n";
        let d = scene_summary(old, new);
        let texts: Vec<String> = d.lines.iter().map(|l| l.text.clone()).collect();
        let all = texts.join("\n");
        assert!(all.contains("Changed: Node Player (Sprite2D)"), "{all}");
        assert!(all.contains("position = Vector2(0, 0)") && all.contains("position = Vector2(5, 9)"), "{all}");
        assert!(all.contains("Added: Node Enemy (Area2D)"), "{all}");
        assert!(all.contains("Removed: Node Old (Node)"), "{all}");
        assert!(!all.contains("texture"), "renumbered id must not show as a change: {all}");
        assert!(!all.contains("points"), "{all}");
        // formatting-only difference
        let d = scene_summary(old, &old.replace("load_steps=3", "load_steps=9"));
        assert_eq!(d.lines.len(), 1);
        assert_eq!(d.lines[0].kind, DiffKind::Note);
    }

    #[test]
    fn scene_summary_in_working_and_commit_diffs() {
        let base = tmp("scenediff");
        init(&base).unwrap();
        identity(&base, "tester");
        let v1 = "[gd_scene format=3]\n\n[node name=\"Game\" type=\"Node2D\"]\nposition = Vector2(0, 0)\n";
        let v2 = "[gd_scene format=3]\n\n[node name=\"Game\" type=\"Node2D\"]\nposition = Vector2(3, 3)\n";
        std::fs::write(base.join("game.tscn"), v1).unwrap();
        let st = state(&base);
        let d = working_diff(&base, &st.files[0], false).unwrap();
        assert!(d.summary.as_ref().unwrap().lines.iter().any(|l| l.text.starts_with("Added: Node Game")));
        commit(&base, "v1", "", &st.files, false).unwrap();
        std::fs::write(base.join("game.tscn"), v2).unwrap();
        let st = state(&base);
        let d = working_diff(&base, &st.files[0], true).unwrap();
        assert!(d.summary.as_ref().unwrap().lines.iter().any(|l| l.text.contains("Vector2(3, 3)")));
        commit(&base, "v2", "", &st.files, false).unwrap();
        let log = load_log(&base, &state(&base), 10).unwrap();
        let det = commit_detail(&base, &log.commits[0].hash).unwrap();
        let d = commit_file_diff(&base, &log.commits[0].hash, &det.files[0]).unwrap();
        assert!(d.summary.as_ref().unwrap().lines.iter().any(|l| l.text.contains("Vector2(0, 0)")));
        let det = commit_detail(&base, &log.commits[1].hash).unwrap();
        let d = commit_file_diff(&base, &log.commits[1].hash, &det.files[0]).unwrap();
        assert!(d.summary.as_ref().unwrap().lines.iter().any(|l| l.text.starts_with("Added: Node Game")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn graph_lanes() {
        let c = |h: &str, ps: &[&str]| CommitInfo {
            hash: h.into(),
            short: h.into(),
            author: String::new(),
            email: String::new(),
            when_rel: String::new(),
            when_abs: String::new(),
            subject: String::new(),
            refs: String::new(),
            parents: ps.iter().map(|p| p.to_string()).collect(),
        };
        // linear
        let rows = compute_graph(&[c("c", &["b"]), c("b", &["a"]), c("a", &[])]);
        assert!(rows.iter().all(|r| r.lane == 0));
        // merge: m(a, b), a(r), b(r), r
        let rows = compute_graph(&[c("m", &["a", "b"]), c("a", &["r"]), c("b", &["r"]), c("r", &[])]);
        assert_eq!(rows[0].bottom.len(), 2);
        assert_eq!(rows[1].lane, 0);
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[2].bottom, vec![0]);
        assert_eq!(rows[3].lane, 0);
        assert_eq!(rows[3].top, vec![0]);
        assert!(rows[1].through.contains(&1));
    }
}
