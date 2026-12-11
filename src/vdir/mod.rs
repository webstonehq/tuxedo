//! Two-way sync between todo.txt and a vdir: a directory holding one `.ics`
//! file per task, as kept in sync with a CalDAV server by
//! [pimsync](https://pimsync.whynothugo.nl/) or vdirsyncer. Tuxedo never
//! speaks CalDAV itself.
//!
//! A task is linked to its VTODO by a `uid:` tag (added on first sync). A
//! state file under `$XDG_STATE_HOME` remembers a hash of each linked line
//! and `.ics` file as of the last sync, so each side's edits and deletions
//! can be told apart:
//!
//! * changed on one side → copied to the other;
//! * changed on both → todo.txt wins and the `.ics` is overwritten
//!   (reported as a conflict);
//! * deleted on one side, unchanged on the other → deleted on the other;
//!   deleted on one side, changed on the other → restored;
//! * new on either side → created on the other.
//!
//! Tasks archived to done.txt are pushed once more (as completed) and then
//! left alone in the vdir: their `.ics` is kept so the server retains the
//! history, and is never imported back.

mod ical;
mod mapping;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDate, Utc};

use crate::core::{ReplaceOutcome, Store};
use crate::todo::{self, Task};
use mapping::{Fields, Vtodo};

/// What a sync did (or, in a dry run, would do) to one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    CreateVdir,
    UpdateVdir,
    DeleteVdir,
    CreateTodo,
    UpdateTodo,
    DeleteTodo,
    /// Changed on both sides: todo.txt was kept and the `.ics` overwritten.
    Conflict,
}

impl ChangeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CreateVdir => "create-vdir",
            Self::UpdateVdir => "update-vdir",
            Self::DeleteVdir => "delete-vdir",
            Self::CreateTodo => "create-todo",
            Self::UpdateTodo => "update-todo",
            Self::DeleteTodo => "delete-todo",
            Self::Conflict => "conflict",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub uid: String,
    pub summary: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub changes: Vec<Change>,
    /// Tasks that received a new `uid:` tag (untagged or duplicate).
    pub uids_assigned: usize,
    /// Files skipped because they can't be synced.
    pub warnings: Vec<String>,
}

impl Report {
    pub fn conflicts(&self) -> usize {
        self.changes
            .iter()
            .filter(|c| c.kind == ChangeKind::Conflict)
            .count()
    }
}

/// Where the sync state for this todo file + vdir pair lives:
/// `${XDG_STATE_HOME:-$HOME/.local/state}/tuxedo/vdir/<hash>.state`.
pub fn state_path(todo_file: &Path, vdir: &Path) -> Option<PathBuf> {
    let base = crate::xdg::state_home()?;
    let abs = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let key = format!("{}\0{}", abs(todo_file).display(), abs(vdir).display());
    Some(
        base.join("tuxedo")
            .join("vdir")
            .join(format!("{:016x}.state", fnv(key.as_bytes()))),
    )
}

/// Sync `store`'s todo.txt with `vdir`. With `dry_run`, nothing is written
/// and the report lists the planned changes. todo.txt is written first (one
/// atomic write, as an `update` for the post-commit hook), then the `.ics`
/// files, then the state, so an interrupted run is picked up by the next.
pub fn sync(store: &mut Store, vdir: &Path, state_file: &Path, dry_run: bool) -> Result<Report> {
    let today = NaiveDate::parse_from_str(store.today(), "%Y-%m-%d")
        .unwrap_or_else(|_| chrono::Local::now().date_naive());
    let state = State::load(state_file)?;
    // Read done.txt afresh, failing on an unreadable one: an empty archive
    // would delete every archived task's `.ics`.
    let archived = store
        .read_archive_body()
        .with_context(|| format!("reading {}", store.archive().path().display()))?;
    let archived = todo::parse_file(&archived);
    let mut warnings = Vec::new();
    let scanned = scan(vdir, &mut warnings)?;
    let vdir_empty = scanned.remote.is_empty();
    let todo_empty = store.tasks().is_empty();
    let mut plan = plan(store.tasks(), &archived, scanned, &state, today, Utc::now())?;
    // One side holding nothing while synced items would vanish from the
    // other is far likelier an unmounted directory or a truncated file than
    // a deliberate wipe: refuse, as vdirsyncer does.
    let deleting = |kind| {
        plan.report
            .changes
            .iter()
            .filter(|c| c.kind == kind)
            .count()
    };
    let (delete_todo, delete_vdir) = (
        deleting(ChangeKind::DeleteTodo),
        deleting(ChangeKind::DeleteVdir),
    );
    if vdir_empty && delete_todo > 0 {
        bail!(
            "{} holds no tasks; refusing to delete {delete_todo} synced task(s) from todo.txt. \
             Delete them in todo.txt yourself, or remove {} to upload them again",
            vdir.display(),
            state_file.display()
        );
    }
    if todo_empty && delete_vdir > 0 {
        bail!(
            "todo.txt holds no tasks; refusing to delete {delete_vdir} synced item(s) from {}. \
             Delete their .ics files yourself, or remove {} to import them again",
            vdir.display(),
            state_file.display()
        );
    }
    warnings.append(&mut plan.report.warnings);
    plan.report.warnings = warnings;
    if dry_run {
        return Ok(plan.report);
    }
    if let Some(lines) = plan.todo {
        let tasks = lines
            .iter()
            .filter_map(|l| todo::parse_line(l).ok())
            .collect();
        match store.replace_all(tasks) {
            ReplaceOutcome::Replaced => {}
            ReplaceOutcome::Aborted(_) => bail!("todo file changed on disk; nothing synced"),
            ReplaceOutcome::Error(e) => return Err(e).context("writing todo file"),
        }
    }
    for (file, body) in &plan.writes {
        let path = vdir.join(file);
        todo::write_atomic(&path, body).with_context(|| format!("writing {}", path.display()))?;
    }
    for file in &plan.removes {
        let path = vdir.join(file);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
        }
    }
    plan.state.save(state_file)?;
    Ok(plan.report)
}

/// One VTODO file in the vdir.
struct Remote {
    file: String,
    hash: u64,
    vtodo: Vtodo,
    fields: Fields,
}

/// The `.ics` files of a vdir.
struct Scan {
    /// The VTODOs, keyed by UID.
    remote: BTreeMap<String, Remote>,
    /// Every `*.ics` file name, lowercased: file systems may ignore case.
    names: HashSet<String>,
    /// Files present but not in `remote` (skipped, or without a complete
    /// VTODO).
    unparsed: HashSet<String>,
}

/// Read every `*.ics` in `dir`, keyed by UID. Files without a VTODO are
/// ignored; ones that can't be synced are skipped with a warning.
fn scan(dir: &Path, warnings: &mut Vec<String>) -> Result<Scan> {
    let entries = std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.ends_with(".ics") || !entry.path().is_file() {
            continue;
        }
        files.push((name, entry.path()));
    }
    files.sort();
    let names = files.iter().map(|(n, _)| n.to_lowercase()).collect();
    let mut unparsed: HashSet<String> = files.iter().map(|(n, _)| n.clone()).collect();
    let mut out = BTreeMap::new();
    for (name, path) in files {
        if name.contains(['\t', '\n', '\r']) {
            warnings.push(format!("skipping {name}: unsupported file name"));
            continue;
        }
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let Ok(text) = String::from_utf8(bytes) else {
            warnings.push(format!("skipping {name}: not UTF-8"));
            continue;
        };
        let Some(vtodo) = Vtodo::parse(&text) else {
            continue;
        };
        let uid = match vtodo.uid() {
            Some(u) if mapping::is_valid_uid(&u) => u,
            Some(u) => {
                warnings.push(format!(
                    "skipping {name}: UID {u:?} can't be a todo.txt tag"
                ));
                continue;
            }
            None => {
                warnings.push(format!("skipping {name}: VTODO has no UID"));
                continue;
            }
        };
        if out.contains_key(&uid) {
            warnings.push(format!("skipping {name}: duplicate UID {uid}"));
            continue;
        }
        let fields = vtodo.fields();
        unparsed.remove(&name);
        out.insert(
            uid,
            Remote {
                file: name,
                hash: fnv(text.as_bytes()),
                vtodo,
                fields,
            },
        );
    }
    Ok(Scan {
        remote: out,
        names,
        unparsed,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    file: String,
    line: u64,
    ics: u64,
}

/// Last-synced hashes per UID.
#[derive(Debug, Default)]
struct State {
    entries: BTreeMap<String, Entry>,
}

const STATE_HEADER: &str = "# tuxedo sync-vdir state v1: uid, file, line hash, ics hash";

impl State {
    fn load(path: &Path) -> Result<Self> {
        let body = match std::fs::read_to_string(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let mut entries = BTreeMap::new();
        for line in body.lines().filter(|l| *l != STATE_HEADER) {
            let mut cols = line.split('\t');
            let (Some(uid), Some(file), Some(l), Some(i), None) = (
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
                cols.next(),
            ) else {
                continue;
            };
            let (Ok(line), Ok(ics)) = (u64::from_str_radix(l, 16), u64::from_str_radix(i, 16))
            else {
                continue;
            };
            let file = file.to_string();
            entries.insert(uid.to_string(), Entry { file, line, ics });
        }
        Ok(Self { entries })
    }

    fn save(&self, path: &Path) -> Result<()> {
        let mut body = format!("{STATE_HEADER}\n");
        for (uid, e) in &self.entries {
            body.push_str(&format!(
                "{uid}\t{}\t{:016x}\t{:016x}\n",
                e.file, e.line, e.ics
            ));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        todo::write_atomic(path, &body).with_context(|| format!("writing {}", path.display()))
    }
}

/// Everything a sync writes, computed up front so `--dry-run` is exact.
struct Plan {
    /// The new todo.txt lines, when they changed.
    todo: Option<Vec<String>>,
    /// `.ics` files to write, by file name.
    writes: Vec<(String, String)>,
    /// `.ics` files to delete.
    removes: Vec<String>,
    state: State,
    report: Report,
}

/// Accumulates the outputs of [`plan`].
struct Builder<'a> {
    remote: &'a BTreeMap<String, Remote>,
    now: DateTime<Utc>,
    /// Lowercased names of every `.ics` present or planned.
    used_files: HashSet<String>,
    writes: Vec<(String, String)>,
    removes: Vec<String>,
    state: State,
    report: Report,
}

impl Builder<'_> {
    fn change(&mut self, kind: ChangeKind, uid: &str, summary: String) {
        self.report.changes.push(Change {
            kind,
            uid: uid.to_string(),
            summary,
        });
    }

    fn link(&mut self, uid: &str, file: String, line: &str, ics: u64) {
        let line = fnv(line.as_bytes());
        self.state
            .entries
            .insert(uid.to_string(), Entry { file, line, ics });
    }

    /// Write `line` to the vdir (updating the existing file, if any) and
    /// link it.
    fn export(&mut self, kind: ChangeKind, uid: &str, line: &str) -> Result<()> {
        let task = todo::parse_line(line).map_err(|_| anyhow::anyhow!("empty task line"))?;
        let remote = self.remote;
        let (file, body) = match remote.get(uid) {
            Some(v) => (
                v.file.clone(),
                mapping::update_ics(&v.vtodo, &task, self.now),
            ),
            None => (self.file_for(uid), mapping::new_ics(uid, &task, self.now)),
        };
        let hash = fnv(body.as_bytes());
        self.writes.push((file.clone(), body));
        self.link(uid, file, line, hash);
        self.change(kind, uid, todo::body_only(line));
        Ok(())
    }

    /// A free file name for a new item: `<uid>.ics` when the UID is a safe
    /// file name, else a hash of it.
    fn file_for(&mut self, uid: &str) -> String {
        let safe = uid.len() <= 200
            && !uid.starts_with('.')
            && uid
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'));
        let mut name = if safe {
            format!("{uid}.ics")
        } else {
            format!("{:016x}.ics", fnv(uid.as_bytes()))
        };
        let mut n = 1;
        while self.used_files.contains(&name.to_lowercase()) {
            name = format!("{:016x}-{n}.ics", fnv(uid.as_bytes()));
            n += 1;
        }
        self.used_files.insert(name.to_lowercase());
        name
    }
}

fn plan(
    tasks: &[Task],
    archived: &[Task],
    scanned: Scan,
    state: &State,
    today: NaiveDate,
    now: DateTime<Utc>,
) -> Result<Plan> {
    let Scan {
        remote,
        names,
        unparsed,
    } = scanned;
    let remote = &remote;
    let original: Vec<&str> = tasks.iter().map(|t| t.raw.as_str()).collect();
    let mut lines: Vec<String> = original.iter().map(|s| s.to_string()).collect();
    let mut b = Builder {
        remote,
        now,
        used_files: names,
        writes: Vec::new(),
        removes: Vec::new(),
        state: State::default(),
        report: Report::default(),
    };

    // Identity: every task gets a unique uid. When a uid repeats (a recurring
    // task's successor copies it), the first open task keeps it.
    let mut taken: HashSet<String> = remote.keys().cloned().collect();
    taken.extend(state.entries.keys().cloned());
    taken.extend(
        lines
            .iter()
            .chain(archived.iter().map(|t| &t.raw))
            .filter_map(|l| mapping::uid_of(l))
            .map(str::to_string),
    );
    let mut keeper: HashMap<String, usize> = HashMap::new();
    for (i, t) in tasks.iter().enumerate() {
        if let Some(uid) = mapping::uid_of(&t.raw) {
            match keeper.get(uid) {
                Some(&k) if !tasks[k].done || t.done => {}
                _ => {
                    keeper.insert(uid.to_string(), i);
                }
            }
        }
    }
    for (i, line) in lines.iter_mut().enumerate() {
        let current = mapping::uid_of(line).map(str::to_string);
        if current.as_ref().is_some_and(|u| keeper[u] == i) {
            continue;
        }
        let uid = fresh_uid(&mut taken)?;
        *line = match current {
            None => format!("{line} uid:{uid}"),
            Some(_) => mapping::with_uid(line, &uid),
        };
        b.report.uids_assigned += 1;
    }

    let todo_index: HashMap<String, usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| mapping::uid_of(l).map(|u| (u.to_string(), i)))
        .collect();
    let mut done_lines: HashMap<String, &str> = HashMap::new();
    for t in archived {
        if let Some(uid) = mapping::uid_of(&t.raw)
            && !todo_index.contains_key(uid)
        {
            // done.txt is appended to: the last line for a uid is the newest.
            done_lines.insert(uid.to_string(), &t.raw);
        }
    }

    // Visit todo.txt order first so the report reads like the file.
    let mut order: Vec<String> = lines
        .iter()
        .filter_map(|l| mapping::uid_of(l).map(str::to_string))
        .collect();
    let mut seen: HashSet<String> = order.iter().cloned().collect();
    for uid in remote.keys().chain(state.entries.keys()) {
        if seen.insert(uid.clone()) {
            order.push(uid.clone());
        }
    }

    let mut deleted = vec![false; lines.len()];
    let mut appended: Vec<String> = Vec::new();
    for uid in &order {
        let v = remote.get(uid);
        let s = state.entries.get(uid);
        if let Some(s) = s
            && unparsed.contains(&s.file)
        {
            // Its file is there but unreadable: touching either side would
            // lose data, so wait until it parses again.
            b.report
                .warnings
                .push(format!("not syncing {uid}: {} can't be read", s.file));
            b.state.entries.insert(uid.clone(), s.clone());
            continue;
        }
        if let Some(&i) = todo_index.get(uid) {
            let line = lines[i].clone();
            let line_changed = s.is_none_or(|s| fnv(line.as_bytes()) != s.line);
            match (v, s) {
                (Some(v), Some(s)) if !line_changed && v.hash == s.ics => {
                    b.link(uid, v.file.clone(), &line, v.hash);
                }
                (Some(v), Some(_)) if !line_changed => {
                    let new = mapping::import_line(Some(&line), &v.fields, uid, today);
                    if new != line {
                        b.change(ChangeKind::UpdateTodo, uid, todo::body_only(&new));
                        lines[i] = new.clone();
                    }
                    b.link(uid, v.file.clone(), &new, v.hash);
                }
                (Some(v), s) => {
                    // todo.txt changed (or was never linked to this file).
                    let vdir_changed = s.is_none_or(|s| v.hash != s.ics);
                    let merged = mapping::import_line(Some(&line), &v.fields, uid, today);
                    if merged != line && vdir_changed {
                        b.export(ChangeKind::Conflict, uid, &line)?;
                    } else if s.is_none() {
                        b.link(uid, v.file.clone(), &line, v.hash);
                    } else {
                        b.export(ChangeKind::UpdateVdir, uid, &line)?;
                    }
                }
                (None, Some(_)) if !line_changed => {
                    b.change(ChangeKind::DeleteTodo, uid, todo::body_only(&line));
                    deleted[i] = true;
                }
                (None, _) => b.export(ChangeKind::CreateVdir, uid, &line)?,
            }
        } else if let Some(done) = done_lines.get(uid) {
            // Archived: push the final (completed) line once, then leave the
            // `.ics` alone. Never imported back.
            if let (Some(_), Some(s)) = (v, s) {
                if fnv(done.as_bytes()) != s.line {
                    b.export(ChangeKind::UpdateVdir, uid, done)?;
                } else {
                    b.state.entries.insert(uid.clone(), s.clone());
                }
            }
        } else if let Some(v) = v {
            match s {
                Some(s) if v.hash == s.ics => {
                    b.change(ChangeKind::DeleteVdir, uid, v.fields.summary.clone());
                    b.removes.push(v.file.clone());
                }
                _ => {
                    let base = v.vtodo.line();
                    let line = mapping::import_line(base.as_deref(), &v.fields, uid, today);
                    b.change(ChangeKind::CreateTodo, uid, todo::body_only(&line));
                    b.link(uid, v.file.clone(), &line, v.hash);
                    appended.push(line);
                }
            }
        }
    }

    let final_lines: Vec<String> = lines
        .into_iter()
        .zip(deleted)
        .filter_map(|(l, d)| (!d).then_some(l))
        .chain(appended)
        .collect();
    let todo = (final_lines != original).then_some(final_lines);
    Ok(Plan {
        todo,
        writes: b.writes,
        removes: b.removes,
        state: b.state,
        report: b.report,
    })
}

/// A new random uid not already in `taken`.
fn fresh_uid(taken: &mut HashSet<String>) -> Result<String> {
    loop {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("getrandom: {e}"))?;
        let uid: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        if taken.insert(uid.clone()) {
            return Ok(uid);
        }
    }
}

/// FNV-1a: a stable 64-bit hash for the state file (std's hasher may change
/// between Rust releases).
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(todo: &str) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "tuxedo-vdir-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("vdir")).unwrap();
            std::fs::write(root.join("todo.txt"), todo).unwrap();
            Self { root }
        }

        fn vdir(&self) -> PathBuf {
            self.root.join("vdir")
        }

        fn run(&self, dry_run: bool) -> Report {
            self.try_run(dry_run).unwrap()
        }

        fn try_run(&self, dry_run: bool) -> Result<Report> {
            let todo = self.root.join("todo.txt");
            let body = std::fs::read_to_string(&todo).unwrap();
            let done = self.root.join("done.txt");
            let mut store = Store::open_sync_with_done(todo, done, body, "2026-05-06".into());
            sync(&mut store, &self.vdir(), &self.root.join("state"), dry_run)
        }

        fn sync(&self) -> Vec<ChangeKind> {
            self.run(false).changes.iter().map(|c| c.kind).collect()
        }

        fn lines(&self) -> Vec<String> {
            let body = std::fs::read_to_string(self.root.join("todo.txt")).unwrap();
            body.lines().map(str::to_string).collect()
        }

        fn write_todo(&self, lines: &[&str]) {
            let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
            std::fs::write(self.root.join("todo.txt"), body).unwrap();
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.vdir())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }

        fn ics(&self, uid: &str) -> String {
            std::fs::read_to_string(self.vdir().join(format!("{uid}.ics"))).unwrap()
        }

        fn edit_ics(&self, uid: &str, from: &str, to: &str) {
            let body = self.ics(uid);
            assert!(body.contains(from), "{from:?} not in {body}");
            std::fs::write(
                self.vdir().join(format!("{uid}.ics")),
                body.replace(from, to),
            )
            .unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn uid(line: &str) -> String {
        mapping::uid_of(line).unwrap().to_string()
    }

    #[test]
    fn first_sync_exports_and_second_run_is_idempotent() {
        let long = "(A) 2026-05-01 Pay rent, utilities; and the long overdue parking ticket \
                    before the landlord calls again +home due:2026-06-01";
        let fx = Fixture::new(&format!("{long}\nx 2026-05-01 2026-04-01 Old thing\n"));
        let report = fx.run(false);
        assert_eq!(report.uids_assigned, 2);
        let kinds: Vec<ChangeKind> = report.changes.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, [ChangeKind::CreateVdir, ChangeKind::CreateVdir]);

        let lines = fx.lines();
        assert!(lines[0].starts_with(long), "{}", lines[0]);
        let rent = fx.ics(&uid(&lines[0]));
        assert!(rent.contains("PRIORITY:1\r\n"), "{rent}");
        assert!(rent.contains("DUE;VALUE=DATE:20260601\r\n"), "{rent}");
        assert!(
            rent.contains("SUMMARY:Pay rent\\, utilities\\; and"),
            "{rent}"
        );
        assert!(rent.contains("\r\n "), "long line not folded: {rent}");
        assert!(fx.ics(&uid(&lines[1])).contains("STATUS:COMPLETED\r\n"));

        let files_before: Vec<String> = fx
            .files()
            .iter()
            .map(|f| fx.ics(&f[..f.len() - 4]))
            .collect();
        assert!(fx.sync().is_empty());
        assert_eq!(fx.lines(), lines);
        let files_after: Vec<String> = fx
            .files()
            .iter()
            .map(|f| fx.ics(&f[..f.len() - 4]))
            .collect();
        assert_eq!(files_after, files_before);
    }

    #[test]
    fn imports_new_ics_from_another_client() {
        let fx = Fixture::new("");
        std::fs::write(
            fx.vdir().join("remote-1.ics"),
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:remote-1@example.com\r\n\
             SUMMARY:Buy milk\\, eggs\r\nPRIORITY:2\r\nDUE;VALUE=DATE:20260510\r\n\
             CATEGORIES:errands,@store\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        std::fs::write(
            fx.vdir().join("event.ics"),
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:ev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let report = fx.run(false);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.changes.len(), 1);
        assert_eq!(report.changes[0].kind, ChangeKind::CreateTodo);
        assert_eq!(
            fx.lines(),
            [
                "(A) 2026-05-06 Buy milk, eggs @store +errands due:2026-05-10 uid:remote-1@example.com"
            ]
        );
        let ics = fx.ics("remote-1");
        assert!(fx.sync().is_empty());
        assert_eq!(fx.ics("remote-1"), ics, "import must not rewrite the .ics");
    }

    #[test]
    fn todo_edit_updates_the_ics() {
        let fx = Fixture::new("Pay rent due:2026-06-01\n");
        fx.sync();
        let line = fx.lines()[0].clone();
        let u = uid(&line);
        let edited = line.replace("due:2026-06-01", "due:2026-06-15");
        fx.write_todo(&[&edited]);
        assert_eq!(fx.sync(), [ChangeKind::UpdateVdir]);
        let ics = fx.ics(&u);
        assert!(ics.contains("DUE;VALUE=DATE:20260615\r\n"), "{ics}");
        assert!(ics.contains(&format!("X-TUXEDO-LINE:{edited}")), "{ics}");
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn ics_edit_updates_todo_and_keeps_unmapped_tokens() {
        let fx = Fixture::new("2026-05-01 Call mom note:\"ask about june\" id:7\n");
        fx.sync();
        let u = uid(&fx.lines()[0]);
        fx.edit_ics(&u, "SUMMARY:Call mom", "SUMMARY:Call dad");
        fx.edit_ics(
            &u,
            "STATUS:NEEDS-ACTION",
            "STATUS:COMPLETED\r\nCOMPLETED:20260505T120000",
        );
        assert_eq!(fx.sync(), [ChangeKind::UpdateTodo]);
        assert_eq!(
            fx.lines(),
            [format!(
                "x 2026-05-05 2026-05-01 Call dad note:\"ask about june\" id:7 uid:{u}"
            )]
        );
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn conflict_keeps_todo_and_overwrites_the_ics() {
        let fx = Fixture::new("Pay rent\n");
        fx.sync();
        let line = fx.lines()[0].clone();
        let u = uid(&line);
        let edited = line.replace("Pay rent", "Pay rent today");
        fx.write_todo(&[&edited]);
        fx.edit_ics(&u, "SUMMARY:Pay rent", "SUMMARY:Pay the rent");
        assert_eq!(fx.sync(), [ChangeKind::Conflict]);
        assert_eq!(fx.lines(), [edited]);
        assert!(fx.ics(&u).contains("SUMMARY:Pay rent today\r\n"));
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn deletions_propagate_both_ways() {
        let fx = Fixture::new("One\nTwo\nThree\n");
        fx.sync();
        let lines = fx.lines();
        let (one, two) = (uid(&lines[0]), uid(&lines[1]));
        std::fs::remove_file(fx.vdir().join(format!("{one}.ics"))).unwrap();
        fx.write_todo(&[&lines[0], &lines[2]]);
        assert_eq!(fx.sync(), [ChangeKind::DeleteTodo, ChangeKind::DeleteVdir]);
        assert_eq!(fx.lines(), [lines[2].clone()]);
        assert!(!fx.files().contains(&format!("{two}.ics")));
        assert_eq!(fx.files().len(), 1);
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn deleted_ics_with_an_edited_task_is_recreated() {
        let fx = Fixture::new("One\n");
        fx.sync();
        let line = fx.lines()[0].clone();
        let u = uid(&line);
        std::fs::remove_file(fx.vdir().join(format!("{u}.ics"))).unwrap();
        fx.write_todo(&[&format!("(B) {line}")]);
        assert_eq!(fx.sync(), [ChangeKind::CreateVdir]);
        assert!(fx.ics(&u).contains("PRIORITY:5\r\n"));
    }

    #[test]
    fn dry_run_writes_nothing() {
        let fx = Fixture::new("One\n");
        let report = fx.run(true);
        assert_eq!(report.changes.len(), 1);
        assert_eq!(report.uids_assigned, 1);
        assert_eq!(fx.lines(), ["One"]);
        assert!(fx.files().is_empty());
        assert!(!fx.root.join("state").exists());
    }

    #[test]
    fn archived_task_is_completed_once_and_never_reimported() {
        let fx = Fixture::new("2026-05-01 Ship it\n");
        fx.sync();
        let line = fx.lines()[0].clone();
        let u = uid(&line);
        // `tuxedo do 1` + `tuxedo archive`.
        fx.write_todo(&[]);
        std::fs::write(fx.root.join("done.txt"), format!("x 2026-05-06 {line}\n")).unwrap();
        assert_eq!(fx.sync(), [ChangeKind::UpdateVdir]);
        assert!(fx.ics(&u).contains("STATUS:COMPLETED\r\n"));
        assert!(fx.sync().is_empty());
        assert!(fx.lines().is_empty());
        assert_eq!(fx.files(), [format!("{u}.ics")]);
    }

    #[test]
    fn duplicate_uid_stays_with_the_open_occurrence() {
        let fx = Fixture::new(
            "x 2026-05-06 2026-05-01 Water plants rec:1w uid:abc\n\
             2026-05-06 Water plants rec:1w due:2026-05-13 uid:abc\n",
        );
        let report = fx.run(false);
        assert_eq!(report.uids_assigned, 1);
        let lines = fx.lines();
        assert_ne!(uid(&lines[0]), "abc");
        assert_eq!(uid(&lines[1]), "abc");
        assert!(fx.ics("abc").contains("RRULE:FREQ=WEEKLY\r\n"));
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn completing_a_recurring_task_shifts_due_time_and_threshold_on_the_server() {
        let fx = Fixture::new(
            "(A) 2026-05-01 Standup status:todo due:2026-05-06T09:30 t:2026-05-04 rec:+1w uid:abc\n",
        );
        fx.sync();
        let ics = fx.ics("abc");
        assert!(ics.contains("DUE:20260506T093000\r\n"), "{ics}");
        assert!(ics.contains("DTSTART:20260504T000000\r\n"), "{ics}");

        // Complete it in tuxedo: the successor keeps `uid:abc` with the
        // shifted due (and time) and threshold, and drops `status:`.
        let todo = fx.root.join("todo.txt");
        let body = std::fs::read_to_string(&todo).unwrap();
        let mut store =
            Store::open_sync_with_done(todo, fx.root.join("done.txt"), body, "2026-05-06".into());
        assert!(matches!(
            store.toggle_complete_with_status(0, Some(Some("done"))),
            crate::core::CompleteOutcome::CompletedSpawned { .. }
        ));
        let report = fx.run(false);
        assert_eq!(report.uids_assigned, 1, "the done copy gets a fresh uid");
        let lines = fx.lines();
        assert!(lines[0].contains(" status:done "), "{}", lines[0]);
        assert!(lines[0].ends_with(" pri:A"), "{}", lines[0]);
        assert_eq!(
            lines[1],
            "(A) 2026-05-06 Standup due:2026-05-13T09:30 t:2026-05-11 rec:+1w uid:abc"
        );
        let next = fx.ics("abc");
        assert!(next.contains("DUE:20260513T093000\r\n"), "{next}");
        assert!(next.contains("DTSTART:20260511T000000\r\n"), "{next}");
        assert!(next.contains("PRIORITY:1\r\n"), "{next}");
        assert!(next.contains("STATUS:NEEDS-ACTION\r\n"), "{next}");
        let done = fx.ics(&uid(&lines[0]));
        assert!(done.contains("STATUS:COMPLETED\r\n"), "{done}");
        assert!(done.contains("PRIORITY:1\r\n"), "{done}");
        assert!(fx.sync().is_empty(), "stable after the round trip");
    }

    #[cfg(unix)]
    #[test]
    fn a_vetoing_before_hook_aborts_the_sync_before_anything_is_written() {
        let fx = Fixture::new("Plan trip\n");
        let guard = fx.root.join("guard.sh");
        crate::hooks::write_executable(&guard, "#!/bin/sh\necho 'sync frozen' >&2\nexit 1\n");
        let todo = fx.root.join("todo.txt");
        let body = std::fs::read_to_string(&todo).unwrap();
        let mut store =
            Store::open_sync_with_done(todo, fx.root.join("done.txt"), body, "2026-05-06".into());
        store.set_hooks(crate::hooks::HookConfig {
            before_mutation: Some(guard),
            ..Default::default()
        });
        let err = sync(&mut store, &fx.vdir(), &fx.root.join("state"), false).unwrap_err();
        assert!(format!("{err:#}").contains("sync frozen"), "{err:#}");
        assert_eq!(fx.lines(), ["Plan trip"]);
        assert!(fx.files().is_empty(), "no .ics written");
        assert!(!fx.root.join("state").exists(), "no state written");
    }

    #[test]
    fn summary_url_from_another_client_round_trips() {
        let fx = Fixture::new("");
        std::fs::write(
            fx.vdir().join("r.ics"),
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:r\r\n\
             SUMMARY:Read https://example.com/a\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        assert_eq!(fx.sync(), [ChangeKind::CreateTodo]);
        assert_eq!(fx.lines(), ["2026-05-06 Read https://example.com/a uid:r"]);
        fx.edit_ics("r", "END:VTODO", "PRIORITY:1\r\nEND:VTODO");
        assert_eq!(fx.sync(), [ChangeKind::UpdateTodo]);
        fx.edit_ics("r", "PRIORITY:1", "PRIORITY:5");
        assert_eq!(fx.sync(), [ChangeKind::UpdateTodo]);
        let line = "(B) 2026-05-06 Read https://example.com/a uid:r";
        assert_eq!(fx.lines(), [line]);
        fx.write_todo(&[&line.replace("(B)", "(A)")]);
        assert_eq!(fx.sync(), [ChangeKind::UpdateVdir]);
        let ics = fx.ics("r");
        assert!(
            ics.contains("SUMMARY:Read https://example.com/a\r\n"),
            "{ics}"
        );
        assert!(ics.contains("PRIORITY:1\r\n"), "{ics}");
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn unreadable_done_txt_fails_and_keeps_archived_ics() {
        let fx = Fixture::new("2026-05-01 Ship it\n");
        fx.sync();
        let line = fx.lines()[0].clone();
        let u = uid(&line);
        fx.write_todo(&[]);
        std::fs::write(fx.root.join("done.txt"), format!("x 2026-05-06 {line}\n")).unwrap();
        assert_eq!(fx.sync(), [ChangeKind::UpdateVdir]);
        let mut bytes = std::fs::read(fx.root.join("done.txt")).unwrap();
        bytes.push(0xE9);
        std::fs::write(fx.root.join("done.txt"), bytes).unwrap();
        assert!(fx.try_run(false).is_err());
        assert_eq!(fx.files(), [format!("{u}.ics")]);
    }

    #[test]
    fn unreadable_ics_keeps_its_task_and_is_never_overwritten() {
        let fx = Fixture::new("One\nTwo\n");
        fx.sync();
        let lines = fx.lines();
        let (one, two) = (uid(&lines[0]), uid(&lines[1]));
        let one_path = fx.vdir().join(format!("{one}.ics"));
        let two_path = fx.vdir().join(format!("{two}.ics"));
        let one_body = std::fs::read(&one_path).unwrap();
        let mut broken_one = one_body.clone();
        broken_one.push(0xE9);
        std::fs::write(&one_path, &broken_one).unwrap();
        let broken_two = format!("BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:{two}\r\nSUMMARY:Two\r\n");
        std::fs::write(&two_path, &broken_two).unwrap();

        let report = fx.run(false);
        assert!(report.changes.is_empty(), "{:?}", report.changes);
        assert_eq!(fx.lines(), lines);
        // Edited lines don't overwrite the files either.
        let edited: Vec<String> = lines.iter().map(|l| format!("(B) {l}")).collect();
        fx.write_todo(&[&edited[0], &edited[1]]);
        assert!(fx.sync().is_empty());
        assert_eq!(std::fs::read(&one_path).unwrap(), broken_one);
        assert_eq!(std::fs::read_to_string(&two_path).unwrap(), broken_two);
        assert_eq!(fx.files().len(), 2);

        // Once readable again, the edit made meanwhile is pushed.
        std::fs::write(&one_path, &one_body).unwrap();
        assert_eq!(fx.sync(), [ChangeKind::UpdateVdir]);
        assert!(fx.ics(&one).contains("PRIORITY:5\r\n"));
    }

    #[test]
    fn new_ics_never_overwrites_a_file_without_a_vtodo() {
        let fx = Fixture::new("Three uid:abc\n");
        let event = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:ev\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        std::fs::write(fx.vdir().join("abc.ics"), event).unwrap();
        assert_eq!(fx.sync(), [ChangeKind::CreateVdir]);
        assert_eq!(fx.ics("abc"), event);
        assert_eq!(fx.files().len(), 2);
    }

    #[test]
    fn uids_differing_in_case_get_distinct_files() {
        let fx = Fixture::new("One uid:Abc\nTwo uid:abc\n");
        assert_eq!(fx.sync(), [ChangeKind::CreateVdir, ChangeKind::CreateVdir]);
        let files = fx.files();
        assert_eq!(files.len(), 2, "{files:?}");
        let lower: HashSet<String> = files.iter().map(|f| f.to_lowercase()).collect();
        assert_eq!(lower.len(), 2, "{files:?}");
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn newest_archived_line_wins_for_a_repeated_uid() {
        let fx = Fixture::new("Water uid:abc\n");
        fx.sync();
        fx.write_todo(&[]);
        std::fs::write(
            fx.root.join("done.txt"),
            "x 2026-05-05 Water uid:abc\nx 2026-05-06 Water uid:abc\n",
        )
        .unwrap();
        assert_eq!(fx.sync(), [ChangeKind::UpdateVdir]);
        let ics = fx.ics("abc");
        assert!(
            ics.contains("X-TUXEDO-LINE:x 2026-05-06 Water uid:abc\r\n"),
            "{ics}"
        );
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn empty_vdir_never_deletes_synced_tasks() {
        let fx = Fixture::new("One\nTwo\n");
        fx.sync();
        let lines = fx.lines();
        for f in fx.files() {
            std::fs::remove_file(fx.vdir().join(f)).unwrap();
        }
        let err = fx.try_run(true).unwrap_err();
        assert!(
            format!("{err:#}").contains("refusing to delete 2"),
            "{err:#}"
        );
        assert!(fx.try_run(false).is_err());
        assert_eq!(fx.lines(), lines);
    }

    #[test]
    fn empty_todo_never_deletes_synced_ics() {
        let fx = Fixture::new("One\nTwo\n");
        fx.sync();
        let files = fx.files();
        fx.write_todo(&[]);
        let err = fx.try_run(false).unwrap_err();
        assert!(
            format!("{err:#}").contains("refusing to delete 2"),
            "{err:#}"
        );
        assert_eq!(fx.files(), files);
        assert!(fx.lines().is_empty());
    }

    #[test]
    fn remote_rule_edit_is_kept_through_a_later_todo_edit() {
        let fx = Fixture::new("Pay rent rec:1m uid:a\n");
        fx.sync();
        fx.edit_ics(
            "a",
            "RRULE:FREQ=MONTHLY\r\n",
            "RRULE:FREQ=MONTHLY;BYMONTHDAY=1\r\n",
        );
        assert!(fx.sync().is_empty());
        assert_eq!(fx.lines(), ["Pay rent rec:1m uid:a"]);
        fx.write_todo(&["(A) Pay rent rec:1m uid:a"]);
        assert_eq!(fx.sync(), [ChangeKind::UpdateVdir]);
        let ics = fx.ics("a");
        assert!(ics.contains("RRULE:FREQ=MONTHLY;BYMONTHDAY=1\r\n"), "{ics}");
        assert!(ics.contains("PRIORITY:1\r\n"), "{ics}");
        assert!(fx.sync().is_empty());
    }

    #[test]
    fn state_keeps_uids_starting_with_a_hash() {
        let fx = Fixture::new("");
        let path = fx.root.join("state");
        let mut state = State::default();
        let entry = Entry {
            file: "f.ics".into(),
            line: 1,
            ics: 2,
        };
        state.entries.insert("#42".into(), entry.clone());
        state.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap().entries.get("#42"), Some(&entry));

        // End to end: a remote edit of an unchanged `uid:#42` line imports.
        fx.write_todo(&["Pay rent uid:#42", "Other"]);
        std::fs::remove_file(&path).unwrap();
        fx.sync();
        let file = fx
            .files()
            .into_iter()
            .find(|f| {
                std::fs::read_to_string(fx.vdir().join(f))
                    .unwrap()
                    .contains("UID:#42")
            })
            .unwrap();
        let p = fx.vdir().join(&file);
        let body = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, body.replace("SUMMARY:Pay rent", "SUMMARY:Pay the rent")).unwrap();
        assert_eq!(fx.sync(), [ChangeKind::UpdateTodo]);
        assert_eq!(fx.lines()[0], "Pay the rent uid:#42");
    }
}
