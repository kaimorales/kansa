//! Syntax facts are immutable per (grammar, blob). Edges are rebuilt only
//! from the selected commit's tree, so a deleted file cannot leave a stale hit.
mod contracts;
use crate::{
    diff::DiffMap,
    syntax::{self, Facts},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const MAX_LISTING: u64 = 16 * 1024 * 1024;
const MAX_FILE: usize = 512 * 1024;
const MAX_TREE: usize = 4096;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_REFS: usize = 500_000;
const MAX_TIME: Duration = Duration::from_secs(20);

fn indexable_path(path: &str) -> bool {
    path.len() <= 400
        && !path.chars().any(char::is_control)
        && !path.ends_with(".min.js")
        && !path.ends_with(".pb.go")
        && !path.split('/').any(|part| {
            matches!(
                part,
                "node_modules"
                    | "vendor"
                    | "dist"
                    | "target"
                    | "build"
                    | ".venv"
                    | ".next"
                    | "coverage"
                    | "__pycache__"
            )
        })
}

struct Git<'a> {
    bin: &'a str,
    dir: &'a Path,
    start: Instant,
}
impl Git<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(self.bin);
        cmd.current_dir(self.dir)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .arg("--literal-pathspecs")
            .args(args);
        cmd
    }

    fn read(&self, args: &[&str], input: Option<&[u8]>, limit: u64) -> Result<Vec<u8>> {
        let out = crate::process::run(
            &mut self.command(args),
            input,
            MAX_TIME.saturating_sub(self.start.elapsed()),
            limit,
        )?;
        ensure!(
            out.status.success(),
            "git {} failed while indexing",
            args[0]
        );
        Ok(out.stdout)
    }

    fn files(&self, revision: &str, paths: &[&str]) -> Result<Vec<File>> {
        self.tree(revision, paths, MAX_LISTING)?
            .context("Tree listing too large")
    }

    fn base_files(&self, revision: &str, paths: &[&str]) -> Result<Vec<File>> {
        const LIMIT: usize = 64;
        let mut selected = Vec::new();
        // Bound command length even for long paths. ls-tree returns tree order,
        // so restore patch priority after filtering modes, sizes and grammars.
        for chunk in paths.chunks(64) {
            let mut eligible: HashMap<_, _> = self
                .files(revision, chunk)?
                .into_iter()
                .map(|f| (f.path.clone(), f))
                .collect();
            for &path in chunk {
                if let Some(file) = eligible.remove(path) {
                    selected.push(file);
                    if selected.len() == LIMIT {
                        return Ok(selected);
                    }
                }
            }
        }
        Ok(selected)
    }

    // Never index a truncated prefix. The relevant package might sort last.
    // All attempts share the original deadline and each listing stays bounded.
    fn head_files(&self, paths: &[String], limit: u64) -> Result<(Vec<File>, bool)> {
        if let Some(files) = self.tree("HEAD", &[], limit)? {
            return Ok((files, false));
        }
        let targets: Vec<_> = paths
            .iter()
            .map(String::as_str)
            .filter(|p| indexable_path(p) && syntax::language(p).is_some())
            .take(64)
            .collect();
        ensure!(!targets.is_empty(), "No eligible syntax paths");
        let nearby: Vec<_> = targets
            .iter()
            .map(|p| p.rsplit_once('/').map_or(*p, |(dir, _)| dir))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if nearby != targets {
            if let Some(files) = self.tree("HEAD", &nearby, limit)? {
                return Ok((files, true));
            }
        }
        let files = self
            .tree("HEAD", &targets, limit)?
            .context("Changed paths exceed listing budget")?;
        Ok((files, true))
    }

    fn tree(&self, revision: &str, paths: &[&str], limit: u64) -> Result<Option<Vec<File>>> {
        let mut args = vec!["ls-tree", "-rzl", "--full-tree", revision, "--"];
        args.extend_from_slice(paths);
        let (out, truncated) = crate::process::prefix(
            &mut self.command(&args),
            MAX_TIME.saturating_sub(self.start.elapsed()),
            limit,
        )?;
        if truncated {
            return Ok(None);
        }
        ensure!(out.status.success(), "git ls-tree failed while indexing");
        Ok(Some(
            out.stdout
                .split(|b| *b == 0)
                .filter_map(|row| {
                    let (meta, path) = std::str::from_utf8(row).ok()?.split_once('\t')?;
                    let mut fields = meta.split_ascii_whitespace();
                    if !matches!(fields.next()?, "100644" | "100755") || fields.next()? != "blob" {
                        return None;
                    }
                    let oid = fields.next()?;
                    let size = fields.next()?.parse().ok()?;
                    if size > MAX_FILE || !indexable_path(path) {
                        return None;
                    }
                    Some(File {
                        path: path.into(),
                        oid: oid.into(),
                        grammar: syntax::language(path)?,
                        size,
                    })
                })
                .collect(),
        ))
    }

    // One bounded process per batch. Consume framing by byte count, never by
    // line, so arbitrary source text cannot shift the next blob's offset.
    fn blobs(&self, batch: &[&File], mut consume: impl FnMut(&File, &[u8])) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let input = batch
            .iter()
            .map(|f| format!("{}\n", f.oid))
            .collect::<String>();
        let size = batch.iter().map(|f| f.size + 100).sum::<usize>();
        let bytes = self.read(
            &["cat-file", "--batch"],
            Some(input.as_bytes()),
            size as u64,
        )?;
        let mut tail = bytes.as_slice();
        for f in batch {
            let header = format!("{} blob {}\n", f.oid, f.size);
            tail = tail
                .strip_prefix(header.as_bytes())
                .context("Unexpected blob header")?;
            ensure!(tail.get(f.size) == Some(&b'\n'), "Incomplete source blob");
            consume(f, &tail[..f.size]);
            tail = &tail[f.size + 1..];
        }
        ensure!(tail.is_empty(), "Unexpected blob trailer");
        Ok(())
    }
}

#[derive(Debug)]
struct File {
    path: String,
    oid: String,
    grammar: &'static str,
    size: usize,
}
impl File {
    fn key(&self) -> String {
        format!("v31:{}:{}", self.grammar, self.oid)
    }
}
pub type DirectCalls = BTreeMap<String, BTreeSet<(u32, usize)>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingLead {
    pub path: String,
    pub line: Option<u32>,
    pub source: String,
    pub shared: Vec<String>,
}

#[derive(Default, Debug)]
pub struct Evidence {
    pub direct_calls: DirectCalls,
    pub siblings: Vec<SiblingLead>,
    pub parsed: usize,
    pub reused: usize,
    pub skipped: usize,
    pub text: String,
}

fn cache(dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("syntax.sqlite3");
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.create(true).append(true).open(&path)?;
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_millis(350))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
    CREATE TABLE IF NOT EXISTS blobs (key TEXT PRIMARY KEY, facts BLOB NOT NULL);
    PRAGMA max_page_count=131072;",
    )?;
    Ok(db)
}

fn load(
    git: &Git,
    files: &[File],
    db: &mut Option<Connection>,
    stats: &mut Evidence,
    max_refs: usize,
    keep_references: impl Fn(usize) -> bool,
) -> Result<Vec<Option<Facts>>> {
    let mut result = Vec::new();
    let mut refs = 0;
    let mut first = 0;
    while first < files.len() && refs < max_refs && git.start.elapsed() < MAX_TIME {
        let mut end = first;
        let mut bytes = 0;
        // Fetch missing blobs in batches but charge the reference budget
        // strictly in file order. A cache hit must never displace a changed file.
        let mut misses = Vec::new();
        let mut batch = Vec::new();
        let mut read_ahead = 0;
        while end < files.len()
            && end - first < 256
            && bytes < 3 * 1024 * 1024
            && refs + read_ahead < max_refs
        {
            let f = &files[end];
            let cached = db.as_ref().and_then(|db| {
                let raw: Vec<u8> = db
                    .prepare_cached(
                        "SELECT facts FROM blobs WHERE key=? AND length(facts)<=2097152",
                    )
                    .ok()?
                    .query_row([f.key()], |r| r.get(0))
                    .optional()
                    .ok()??;
                let json =
                    miniz_oxide::inflate::decompress_to_vec_with_limit(&raw, 2 * 1024 * 1024)
                        .ok()?;
                serde_json::from_slice::<Facts>(&json).ok()
            });
            if let Some(facts) = &cached {
                if keep_references(end) {
                    read_ahead += facts.references.len();
                }
            } else {
                misses.push(f);
                bytes += f.size;
            }
            batch.push(cached);
            end += 1;
        }
        let mut sources = Vec::new();
        git.blobs(&misses, |_, body| sources.push(body.to_vec()))?;
        let mut bodies = sources.into_iter();
        let mut updates = Vec::new();
        for (i, entry) in (first..end).zip(batch) {
            if refs >= max_refs || git.start.elapsed() >= MAX_TIME {
                break;
            }
            let f = &files[i];
            let facts = if let Some(cached) = entry {
                stats.reused += 1;
                Some(cached)
            } else {
                let bytes = bodies.next().context("Missing source blob")?;
                let parsed = syntax::parse(&f.path, &bytes);
                if parsed.is_some() {
                    if db.is_some() {
                        updates.push((f.key(), i));
                    }
                    stats.parsed += 1;
                } else {
                    stats.skipped += 1;
                }
                parsed
            };
            if keep_references(i) {
                refs += facts.as_ref().map_or(0, |f| f.references.len());
            }
            result.push(facts);
        }
        if !updates.is_empty() {
            if let Some(conn) = db {
                let write = || -> Result<()> {
                    // Do not hold a write lock while serializing/parsing source.
                    let mut compressed = Vec::new();
                    for (key, i) in updates {
                        let json = serde_json::to_vec(&result[i])?;
                        if json.len() <= 2 * 1024 * 1024 {
                            compressed.push((key, miniz_oxide::deflate::compress_to_vec(&json, 1)));
                        }
                    }
                    let tx = conn.unchecked_transaction()?;
                    // Leave room for the next batch, reclaiming the oldest entries first.
                    let active:i64=tx.query_row("SELECT page_count-freelist_count FROM pragma_page_count,pragma_freelist_count",[],|row|row.get(0))?;
                    if active > 100_000 {
                        tx.execute("DELETE FROM blobs WHERE rowid IN (SELECT rowid FROM blobs ORDER BY rowid LIMIT (SELECT 1+count(*)/8 FROM blobs))",[])?;
                    }
                    for (key, bytes) in compressed {
                        tx.execute(
                            "INSERT OR REPLACE INTO blobs(key,facts) VALUES(?,?)",
                            rusqlite::params![key, bytes],
                        )?;
                    }
                    tx.commit()?;
                    Ok(())
                };
                if let Err(error) = write() {
                    tracing::warn!(%error,"Index cache write skipped");
                    *db = None;
                }
            }
        }
        // The cache is keyed by blob, independent of its role in this review.
        // Drop unused references only after persisting the complete facts.
        for (offset, entry) in result[first..].iter_mut().enumerate() {
            if !keep_references(first + offset) {
                if let Some(facts) = entry {
                    facts.references = Vec::new();
                }
            }
        }
        if result.len() < end {
            break;
        }
        first = end;
    }
    stats.skipped += files.len() - result.len();
    Ok(result)
}

// A deleted argument or guard changes the surrounding syntax even if the
// diff adds no lines. Only include gaps strictly inside a surviving node:
// the line before the gap and the line after it must both belong to it.
#[derive(Default)]
struct Edits<'a> {
    lines: &'a [u32],
    gaps: &'a [u32],
}

impl<'a> Edits<'a> {
    fn file(diff: &'a DiffMap, path: &str, old: bool) -> Self {
        let lines = if old { &diff.removed } else { &diff.edited };
        Self {
            lines: lines.get(path).map_or(&[], Vec::as_slice),
            gaps: if old {
                &[]
            } else {
                diff.gaps.get(path).map_or(&[], Vec::as_slice)
            },
        }
    }

    fn within(&self, start: u32, end: u32) -> &'a [u32] {
        let lines = &self.lines[self.lines.partition_point(|n| *n < start)..];
        let added = &lines[..lines.partition_point(|n| *n <= end)];
        if !added.is_empty() || start >= end {
            return added;
        }
        let gaps = &self.gaps[self.gaps.partition_point(|n| *n <= start)..];
        &gaps[..gaps.partition_point(|n| *n <= end)]
    }
}

fn family(name: &str) -> &str {
    match name {
        "javascript" | "typescript" | "tsx" => "web",
        _ => name,
    }
}

fn is_generic_symbol(name: &str) -> bool {
    matches!(
        name,
        "constructor"
            | "__init__"
            | "__new__"
            | "__repr__"
            | "__str__"
            | "__eq__"
            | "__hash__"
            | "__len__"
            | "__iter__"
            | "__enter__"
            | "__exit__"
            | "default"
            | "clone"
            | "drop"
            | "from"
            | "into"
            | "main"
            | "init"
            | "setup"
            | "teardown"
            | "render"
            | "toString"
            | "valueOf"
            | "equals"
            | "hashCode"
            | "dispose"
            | "destroy"
            | "callback"
            | "start"
            | "stop"
            | "open"
            | "close"
            | "Start"
            | "Stop"
            | "Open"
            | "Close"
            | "Init"
            | "Setup"
            | "Teardown"
            | "Clone"
            | "Default"
            | "Render"
            | "Dispose"
            | "Destroy"
            | "Main"
            | "String"
            | "Equal"
            | "Equals"
            | "HashCode"
    )
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn file_basename(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, f)| f)
}

pub(crate) fn is_non_runtime(path: &str) -> bool {
    if contracts::is_test(path)
        || !crate::investigations::production(path)
        || path
            .split('/')
            .any(|dir| matches!(dir, "doc" | "docs" | "example" | "examples"))
    {
        return true;
    }
    let base = file_basename(path).to_ascii_lowercase();
    let stem = base.rsplit_once('.').map_or(base.as_str(), |(s, _)| s);
    base.ends_with(".d.ts")
        || base.ends_with(".d.mts")
        || base.ends_with(".d.cts")
        || base.ends_with(".pyi")
        || stem == "types"
        || stem.ends_with(".types")
        || stem.ends_with("_types")
        || stem.ends_with("_gen")
        || stem.ends_with(".gen")
        || stem.ends_with("_generated")
        || stem.ends_with(".generated")
        || stem.ends_with(".pb")
        || stem.ends_with(".min")
}

fn nearby_sibling(src: &str, sib: &str) -> bool {
    let (da, db) = (parent_dir(src), parent_dir(sib));
    if da == db {
        return true;
    }
    let child_of = |parent: &str, child: &str| {
        if parent.is_empty() {
            !child.contains('/')
        } else {
            child
                .strip_prefix(parent)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|rest| !rest.contains('/'))
        }
    };
    if child_of(da, db) || child_of(db, da) {
        return true;
    }
    let pa = parent_dir(da);
    let pb = parent_dir(db);
    !pa.is_empty() && pa == pb
}

fn runtime_callable(d: &syntax::Definition) -> bool {
    d.callable && !d.nested && !d.test_only
}

fn sibling_names<'a>(name: &'a str, aliases: &'a [String]) -> impl Iterator<Item = &'a str> {
    std::iter::once(name)
        .chain(aliases.iter().map(String::as_str))
        .filter(|name| name.len() >= 4 && !is_generic_symbol(name))
}

// Compare revisions by local binding and owner. Expand only unmatched
// definitions into names that an independent implementation may share.
type CallableHashes<'a> = BTreeMap<(&'a str, u64, u64), (usize, u64, &'a [String])>;
type Binding<'a> = (&'a str, u64);
type EditedNames<'a> = BTreeMap<&'a str, BTreeSet<Binding<'a>>>;
type SiblingNames<'a> = HashMap<&'a str, BTreeMap<Binding<'a>, (bool, u32)>>;

fn callable_hashes(facts: &Facts) -> CallableHashes<'_> {
    let mut map = CallableHashes::new();
    for d in &facts.definitions {
        if runtime_callable(d) {
            let key = (d.name.as_str(), d.owner_hash, d.body_hash);
            let (count, _, _) = map
                .entry(key)
                .or_insert_with(|| (0, d.binding_owner_hash, facts.aliases(d)));
            *count += 1;
        }
    }
    map
}

fn changed_names<'a>(side: &CallableHashes<'a>, other: &CallableHashes<'_>) -> EditedNames<'a> {
    let mut edited = EditedNames::new();
    for (key, &(count, binding_owner, aliases)) in side {
        if other
            .get(key)
            .is_some_and(|&(copies, _, _)| copies >= count)
        {
            continue;
        }
        let &(local, _, _) = key;
        for name in sibling_names(local, aliases) {
            edited
                .entry(name)
                .or_default()
                .insert((local, binding_owner));
        }
    }
    edited
}

// A match consumes one edited binding, one spelling and one sibling
// binding. Reassign earlier choices along an augmenting path when aliases
// overlap. Splitting the spelling into two vertices limits it to one use.
fn shared_bindings<'a>(
    edited: &EditedNames<'a>,
    sibling: &SiblingNames<'a>,
    started: Instant,
) -> BTreeMap<&'a str, (bool, u32)> {
    use std::collections::{hash_map::Entry, VecDeque};

    #[derive(Clone, Copy, Eq, Hash, PartialEq)]
    enum Step<'a> {
        Edited(Binding<'a>),
        Enter(&'a str),
        Exit(&'a str),
        Sibling(Binding<'a>),
    }
    use Step::*;

    let common: Vec<_> = edited
        .iter()
        .filter_map(|(&name, bindings)| Some((name, bindings, sibling.get(name)?)))
        .collect();
    if common.len() < 2 {
        return BTreeMap::new();
    }
    // Without aliases, distinct spellings already imply distinct bindings.
    if common.iter().all(|(name, left, right)| {
        left.iter()
            .chain(right.keys())
            .all(|(local, _)| local == name)
    }) {
        return common
            .into_iter()
            .map(|(name, _, other)| (name, *other.values().min().unwrap()))
            .collect();
    }

    let mut edges = HashMap::<Step, Vec<Step>>::new();
    let mut starts = BTreeSet::new();
    for (name, bindings, other) in common {
        for &binding in bindings {
            starts.insert(binding);
            edges.entry(Edited(binding)).or_default().push(Enter(name));
        }
        edges.insert(Enter(name), vec![Exit(name)]);
        let mut targets: Vec<_> = other.keys().copied().collect();
        targets.sort_by_key(|binding| other[binding]);
        edges.insert(Exit(name), targets.into_iter().map(Sibling).collect());
    }
    // One iterative search per edited binding, visiting each vertex at most once.
    for binding in starts {
        if started.elapsed() >= MAX_TIME {
            break;
        }
        let start = Edited(binding);
        let mut queue = VecDeque::from([start]);
        let mut previous = HashMap::from([(start, start)]);
        while let Some(step) = queue.pop_front() {
            // Unused sibling bindings have no reverse edge yet.
            let Some(next) = edges.get(&step) else {
                let mut to = step;
                while to != start {
                    let from = previous[&to];
                    edges.get_mut(&from).unwrap().retain(|&n| n != to);
                    edges.entry(to).or_default().push(from);
                    to = from;
                }
                break;
            };
            for &to in next {
                if let Entry::Vacant(slot) = previous.entry(to) {
                    slot.insert(step);
                    queue.push_back(to);
                }
            }
        }
    }
    let mut matched = BTreeMap::new();
    for (step, next) in edges {
        if let (Sibling(binding), [Exit(name)]) = (step, next.as_slice()) {
            matched.insert(*name, sibling[name][&binding]);
        }
    }
    matched
}

fn find_siblings(
    files: &[File],
    facts: &[Option<Facts>],
    heads: usize,
    base_end: usize,
    changed: &BTreeSet<&str>,
    diff: &DiffMap,
    start: Instant,
) -> Vec<SiblingLead> {
    if start.elapsed() >= MAX_TIME {
        return Vec::new();
    }
    let old_by_path: HashMap<&str, (&str, &Facts)> = files
        .iter()
        .enumerate()
        .skip(heads)
        .take(base_end.saturating_sub(heads))
        .filter_map(|(k, file)| Some((file.path.as_str(), (file.grammar, facts.get(k)?.as_ref()?))))
        .collect();
    struct Source<'a> {
        path: &'a str,
        lang: &'a str,
        edited: EditedNames<'a>,
    }
    let mut sources = Vec::new();
    for (i, file) in files.iter().enumerate().take(base_end) {
        if start.elapsed() >= MAX_TIME {
            return Vec::new();
        }
        let Some(f) = facts.get(i).and_then(Option::as_ref) else {
            continue;
        };
        let src = file.path.as_str();
        if is_non_runtime(src) || f.definitions.len() >= syntax::MAX_DEFINITIONS {
            continue;
        }
        let (old_hashes, new_hashes) = if i >= heads {
            // Only an explicit deletion can stand in for an empty HEAD. A
            // missing parse or the old path of a rename is not sufficient.
            if !diff.deleted.contains(src)
                || diff.added.contains(src)
                || files[..heads].iter().any(|head| head.path == src)
            {
                continue;
            }
            (callable_hashes(f), CallableHashes::new())
        } else {
            let old = match old_by_path.get(diff.previous_path(src)) {
                Some(&(grammar, old))
                    if grammar == file.grammar
                        && old.definitions.len() < syntax::MAX_DEFINITIONS =>
                {
                    callable_hashes(old)
                }
                None if diff.added.contains(src) => CallableHashes::new(),
                _ => continue,
            };
            (old, callable_hashes(f))
        };
        // Require two shared edits on the same side. A rename alone can
        // match both the old and new spelling in a compatibility layer.
        let after = changed_names(&new_hashes, &old_hashes);
        let before = changed_names(&old_hashes, &new_hashes);
        if before.len() >= 2 && before != after {
            sources.push(Source {
                path: src,
                lang: family(file.grammar),
                edited: before,
            });
        }
        if after.len() >= 2 {
            sources.push(Source {
                path: src,
                lang: family(file.grammar),
                edited: after,
            });
        }
    }
    if sources.is_empty() {
        return Vec::new();
    }
    let mut ranked = Vec::new();
    for (j, file) in files.iter().enumerate().skip(base_end) {
        if start.elapsed() >= MAX_TIME {
            break;
        }
        let Some(other) = facts.get(j).and_then(Option::as_ref) else {
            continue;
        };
        let sib = file.path.as_str();
        if changed.contains(sib) || is_non_runtime(sib) {
            continue;
        }
        let lang = family(file.grammar);
        if !sources
            .iter()
            .any(|s| s.lang == lang && nearby_sibling(s.path, sib))
        {
            continue;
        }
        let mut other_defs = SiblingNames::new();
        for d in &other.definitions {
            if runtime_callable(d) {
                let candidate = (!d.line_verifiable, d.start);
                for name in sibling_names(&d.name, other.aliases(d)) {
                    other_defs
                        .entry(name)
                        .or_default()
                        .entry((&d.name, d.binding_owner_hash))
                        .and_modify(|prev| {
                            if candidate < *prev {
                                *prev = candidate;
                            }
                        })
                        .or_insert(candidate);
                }
            }
        }
        if other_defs.len() < 2 {
            continue;
        }
        let mut best: Option<(bool, usize, SiblingLead)> = None;
        for source in &sources {
            if start.elapsed() >= MAX_TIME {
                break;
            }
            if source.lang != lang || !nearby_sibling(source.path, sib) {
                continue;
            }
            let shared = shared_bindings(&source.edited, &other_defs, start);
            let count = shared.len();
            if count < 2 {
                continue;
            }
            let mut selected: Vec<(&str, bool, u32)> = shared
                .iter()
                .take(4)
                .map(|(&name, &(unverifiable, line))| (name, unverifiable, line))
                .collect();
            let mut line = selected
                .iter()
                .filter(|&&(_, unverifiable, _)| !unverifiable)
                .map(|&(_, _, line)| line)
                .min();
            if line.is_none() {
                if let Some((&anchor_name, &(_, anchor_line))) = shared
                    .iter()
                    .skip(4)
                    .filter(|(_, &(unverifiable, _))| !unverifiable)
                    .min_by_key(|(&name, &(_, line))| (line, name))
                {
                    if let Some(last) = selected.last_mut() {
                        *last = (anchor_name, false, anchor_line);
                    }
                    line = Some(anchor_line);
                }
            }
            let names = selected
                .into_iter()
                .map(|(name, _, _)| name.to_owned())
                .collect();
            let same_name = file_basename(source.path) == file_basename(sib);
            let replace = best.as_ref().is_none_or(|(prev_same, prev_count, prev)| {
                (same_name, count) > (*prev_same, *prev_count)
                    || ((same_name, count) == (*prev_same, *prev_count)
                        && source.path < prev.source.as_str())
            });
            if replace {
                best = Some((
                    same_name,
                    count,
                    SiblingLead {
                        path: sib.to_owned(),
                        line,
                        source: source.path.to_owned(),
                        shared: names,
                    },
                ));
            }
        }
        if let Some(best) = best {
            ranked.push(best);
        }
    }
    ranked.sort_by(|(sa, ca, a), (sb, cb, b)| {
        sb.cmp(sa)
            .then_with(|| cb.cmp(ca))
            .then_with(|| a.path.cmp(&b.path))
    });
    ranked
        .into_iter()
        .take(2)
        .map(|(_, _, lead)| lead)
        .collect()
}

fn limit_files(files: &mut Vec<File>, bytes: &mut usize, limit: usize, stats: &mut Evidence) {
    let mut count = 0;
    files.retain(|f| {
        if count >= limit || *bytes + f.size > MAX_BYTES {
            stats.skipped += 1;
            false
        } else {
            count += 1;
            *bytes += f.size;
            true
        }
    });
}

// The cheap prefilter operates across the whole committed tree. A matching
// string can promote a file for parsing, but cannot create an edge by itself.
fn matching_paths(
    git: &Git,
    files: &[File],
    facts: &[Option<Facts>],
    heads: usize,
    diff: Option<&DiffMap>,
) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for (i, (f, parsed)) in files.iter().zip(facts).enumerate() {
        let Some(parsed) = parsed else { continue };
        let edits = diff
            .map(|d| Edits::file(d, &f.path, i >= heads))
            .unwrap_or_default();
        for d in &parsed.definitions {
            if d.name.len() >= 4 && (diff.is_none() || !edits.within(d.start, d.end).is_empty()) {
                names.insert(d.name.as_str());
            }
        }
        for r in &parsed.references {
            if r.call && r.name.len() >= 5 && !edits.within(r.line, r.end).is_empty() {
                names.insert(r.name.as_str());
            }
        }
    }
    if names.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut list: Vec<_> = names.into_iter().collect();
    list.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut args = vec![
        "grep",
        "--threads=2",
        "-z",
        "-l",
        "-I",
        "-w",
        "-F",
        "--no-textconv",
        "--no-color",
    ];
    for name in list.into_iter().take(20) {
        args.extend(["-e", name]);
    }
    args.extend(["HEAD", "--"]);
    let out = git.read(&args, None, 4 * 1024 * 1024)?;
    Ok(out
        .split(|b| *b == 0)
        .filter_map(|line| {
            std::str::from_utf8(line)
                .ok()?
                .strip_prefix("HEAD:")
                .map(str::to_owned)
        })
        .collect())
}

// Only read selected merge-base blobs. The syntax cache holds ranges, never source.
fn prior_source(
    git: &Git,
    revision: &str,
    diff: &DiffMap,
    files: &[File],
    facts: &[Option<Facts>],
) -> Result<String> {
    let selected: Vec<_> = files
        .iter()
        .zip(facts)
        .filter(|(f, _)| !contracts::is_test(&f.path))
        .filter_map(|(f, facts)| {
            let focus = *diff
                .removed
                .get(&f.path)
                .and_then(|v| v.first())
                .or_else(|| diff.insertion_sites.get(&f.path))?;
            let scope = facts
                .as_ref()?
                .definitions
                .iter()
                .filter(|d| d.start <= focus && focus <= d.end)
                .min_by_key(|d| d.end - d.start);
            Some((f, focus, scope))
        })
        .take(3)
        .collect();
    let mut excerpts = String::new();
    let batch: Vec<_> = selected.iter().map(|s| s.0).collect();
    let mut ranges = selected.into_iter();
    git.blobs(&batch, |file, bytes| {
        let Some((_, focus, scope)) = ranges.next() else {
            return;
        };
        let Ok(source) = std::str::from_utf8(bytes) else {
            return;
        };
        let fits = |s: &String| excerpts.len() + 1 + s.len() <= 1800;
        let body = scope
            .and_then(|d| contracts::whole(file, source, d.start, d.end))
            .filter(fits)
            .or_else(|| {
                let start = focus.saturating_sub(5).max(1);
                let end = focus.saturating_add(5).min(source.lines().count() as u32);
                if focus > end {
                    return None;
                }
                contracts::whole(file, source, start, end).filter(fits)
            });
        if let Some(text) = body {
            excerpts.push('\n');
            excerpts.push_str(&text);
        }
    })?;
    if excerpts.is_empty() {
        return Ok(excerpts);
    }
    Ok(format!(
        "\nEarlier source at merge base {revision} (partial, untrusted, old line numbers). \
        For each finding, compare the same input and sequence here and at HEAD. Inspect missing \
        context with git show {revision}:<path>. Explain what changed to cause, expose or worsen \
        the failure. Omit failures with the same reachability and outcome before the PR. \
        Cite the new file, never these old line numbers.{excerpts}"
    ))
}

fn base_paths<'a>(
    paths: &'a [String],
    diff: &'a DiffMap,
    heads: &[File],
    compare_base: bool,
) -> Vec<&'a str> {
    let runtime_heads: BTreeMap<_, _> = heads
        .iter()
        .filter(|f| !is_non_runtime(&f.path))
        .map(|f| (f.path.as_str(), f.grammar))
        .collect();

    // Removed definitions and their callers take precedence over every
    // insertion. Include the base side of renames into runtime paths.
    let removals = paths
        .iter()
        .map(String::as_str)
        .filter(|&path| diff.removed.contains_key(path));
    let runtime_removals = removals.clone().filter(|path| !is_non_runtime(path)).chain(
        paths
            .iter()
            .filter(|path| runtime_heads.contains_key(path.as_str()))
            .map(|path| diff.previous_path(path))
            .filter(|&prev| diff.removed.contains_key(prev)),
    );
    let production_removals = removals
        .clone()
        .filter(|path| crate::investigations::production(path));

    // Parity requires a comparable HEAD grammar. Prior-source evidence
    // can still use the other base blobs, even for oversized HEAD files.
    let parity = paths.iter().filter_map(|path| {
        let grammar = runtime_heads.get(path.as_str())?;
        let prev = diff.previous_path(path);
        (diff.insertion_sites.contains_key(prev) && syntax::language(prev) == Some(*grammar))
            .then_some(prev)
    });
    let prior = paths
        .iter()
        .map(String::as_str)
        .filter(|&prev| compare_base && diff.insertion_sites.contains_key(prev));

    let mut seen = BTreeSet::new();
    runtime_removals
        .chain(production_removals)
        .chain(removals)
        .chain(parity)
        .chain(prior)
        .filter(|&prev| {
            seen.insert(prev) && indexable_path(prev) && syntax::language(prev).is_some()
        })
        .take(512) // Bound lookup work separately from the eligible blob limit.
        .collect()
}

pub fn inspect(
    bin: &str,
    dir: &Path,
    store: &Path,
    paths: &[String],
    patch: Option<(&DiffMap, &str)>,
    compare_base: bool,
) -> Result<Evidence> {
    let mut stats = Evidence::default();
    if !paths.iter().any(|p| syntax::language(p).is_some()) {
        return Ok(stats);
    }
    let git = Git {
        bin,
        dir,
        start: Instant::now(),
    };
    let changed: BTreeSet<&str> = paths.iter().map(String::as_str).collect();
    let (listing, limited) = git.head_files(paths, MAX_LISTING)?;
    if limited {
        tracing::warn!(
            "Tree listing too large. Syntax coverage limited to changed paths and nearby files."
        );
    }
    let (mut files, mut rest): (Vec<_>, Vec<_>) = listing
        .into_iter()
        .partition(|f| changed.contains(f.path.as_str()));
    let mut bytes = 0;
    limit_files(&mut files, &mut bytes, MAX_TREE, &mut stats);
    let heads = files.len();
    let mut ancestor = None;
    if let Some((diff, base)) = patch {
        let selected = base_paths(paths, diff, &files, compare_base);
        if !selected.is_empty() {
            // gh and local checks both compare from the common ancestor.
            let old = (|| -> Result<Vec<File>> {
                let oid = git.read(&["merge-base", base, "HEAD"], None, 100)?;
                let revision = std::str::from_utf8(&oid)?.trim();
                let old = git.base_files(revision, &selected)?;
                if compare_base {
                    ancestor = Some((revision.to_owned(), diff));
                }
                Ok(old)
            })();
            match old {
                Ok(old) => files.extend(old),
                Err(e) => tracing::warn!(error=%e,"Missing base syntax"),
            }
        }
    }
    // Always visit the changed files first, including their removed definitions.
    let mut db = cache(store)
        .map_err(|e| tracing::warn!(error=%e,"Index cache unavailable"))
        .ok();
    // Only removed lines contribute call sites on the base side. Insertion-only
    // comparisons need definitions without displacing unchanged HEAD callers.
    let mut facts = load(&git, &files, &mut db, &mut stats, MAX_REFS, |i| {
        i < heads || patch.is_some_and(|(diff, _)| diff.removed.contains_key(&files[i].path))
    })?;
    let priority = if rest.len() > 800 && facts.len() == files.len() {
        matching_paths(&git, &files, &facts, heads, patch.map(|p| p.0)).unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let languages: BTreeSet<_> = paths
        .iter()
        .filter_map(|s| syntax::language(s))
        .map(family)
        .collect();
    let dirs: BTreeSet<_> = paths
        .iter()
        .filter_map(|s| s.rsplit_once('/').map(|x| x.0))
        .collect();
    let prefixes: BTreeSet<_> = paths
        .iter()
        .filter_map(|s| s.split_once('/').map(|x| x.0))
        .collect();
    rest.sort_by_key(|f| {
        (
            !priority.contains(&f.path),
            !languages.contains(family(f.grammar)),
            !dirs.contains(f.path.rsplit_once('/').map_or("", |x| x.0)),
            !prefixes.contains(f.path.split('/').next().unwrap_or("")),
        )
    });
    let base_end = files.len();
    limit_files(
        &mut rest,
        &mut bytes,
        MAX_TREE.saturating_sub(heads),
        &mut stats,
    );
    if facts.len() == files.len() {
        let used: usize = facts.iter().flatten().map(|f| f.references.len()).sum();
        let others = load(
            &git,
            &rest,
            &mut db,
            &mut stats,
            MAX_REFS.saturating_sub(used),
            |_| true,
        );
        match others {
            Ok(items) => {
                facts.extend(items);
                files.extend(rest);
            }
            Err(e) => {
                stats.skipped += rest.len();
                tracing::warn!(error=%e,"Caller search incomplete");
            }
        }
    } else {
        stats.skipped += rest.len();
    }
    let mut anchors = BTreeMap::new();
    let mut outgoing = BTreeSet::new();
    let mut definitions = HashMap::<_, Vec<_>>::new();
    for (i, entry) in facts.iter().enumerate() {
        let Some(f) = entry else { continue };
        let path = files[i].path.as_str();
        let lang = family(files[i].grammar);
        if i < heads
            && matches!(
                files[i].grammar,
                "javascript" | "typescript" | "tsx" | "python"
            )
        {
            stats.direct_calls.insert(path.to_owned(), f.direct_calls());
        }
        let old = (heads..base_end).contains(&i);
        let edits = patch
            .map(|(diff, _)| Edits::file(diff, path, old))
            .unwrap_or_default();
        for d in &f.definitions {
            if !old {
                definitions
                    .entry((lang, d.name.as_str()))
                    .or_default()
                    .push((i, d));
            }
            if changed.contains(path)
                && (patch.is_none() || !edits.within(d.start, d.end).is_empty())
            {
                anchors
                    .entry((lang, d.name.as_str()))
                    .or_insert((i, d.start, old));
            }
        }
        if !old && changed.contains(path) {
            for r in &f.references {
                if r.call && (patch.is_none() || !edits.within(r.line, r.end).is_empty()) {
                    outgoing.insert((lang, r.name.as_str()));
                }
            }
        }
    }
    // Symbol names are leads, not binding resolution. Limit repeated names,
    // reward calls over incidental references and prefer an independent caller.
    let mut pairs = contracts::Pairs::default();
    let mut candidates = Vec::new();
    let mut next = BTreeMap::new();
    for hop in 1..=2 {
        let mut counts = HashMap::new();
        let mut following = BTreeMap::new();
        for (i, entry) in facts.iter().enumerate() {
            let Some(f) = entry else { continue };
            if (heads..base_end).contains(&i) {
                continue;
            }
            let lang = family(files[i].grammar);
            let local = changed.contains(files[i].path.as_str());
            for r in &f.references {
                let name = r.name.as_str();
                if hop == 1 && r.direct {
                    if let (Some((diff, _)), Some([provider])) =
                        (patch, definitions.get(&(lang, name)).map(Vec::as_slice))
                    {
                        if local || changed.contains(files[provider.0].path.as_str()) {
                            let returns = &facts[provider.0]
                                .as_ref()
                                .expect("indexed definition")
                                .returned_objects;
                            pairs.consider(&files, diff, (i, r), *provider, returns);
                        }
                    }
                }
                let seed = if hop == 1 {
                    if !anchors.contains_key(&(lang, name)) {
                        continue;
                    }
                    name
                } else {
                    let Some(seed) = next.get(&(lang, name)) else {
                        continue;
                    };
                    *seed
                };
                if r.caller.as_deref() == Some(name) || name.len() < 3 || (hop == 2 && !r.call) {
                    continue;
                }
                let n = counts.entry((lang, name, r.call, local)).or_insert(0);
                if *n >= 40 {
                    continue;
                }
                *n += 1;
                let ambiguous = definitions.get(&(lang, name)).is_some_and(|v| v.len() > 1);
                let caller = r.caller.as_deref().unwrap_or("<module>");
                if hop == 1
                    && r.call
                    && !ambiguous
                    && caller.len() > 3
                    && definitions
                        .get(&(lang, caller))
                        .is_some_and(|v| v.len() == 1 && v[0].0 == i)
                    && !anchors.contains_key(&(lang, caller))
                    && following.len() < 64
                {
                    following.entry((lang, caller)).or_insert(seed);
                }
                let rank = if !r.call {
                    5
                } else if hop == 2 {
                    3
                } else if local {
                    2
                } else {
                    0
                };
                candidates.push((
                    rank + u8::from(ambiguous),
                    seed,
                    i,
                    r.line,
                    if !r.call {
                        format!("{caller} references {name}")
                    } else {
                        format!(
                            "{caller} → {name}{}",
                            if hop == 2 {
                                format!(" → {seed}")
                            } else {
                                String::new()
                            }
                        )
                    },
                ));
            }
        }
        next = following;
        if next.is_empty() {
            break;
        }
    }
    for (lang, name) in outgoing {
        if let Some(defs) = definitions.get(&(lang, name)).filter(|ds| ds.len() <= 3) {
            for &(i, def) in defs {
                if !changed.contains(files[i].path.as_str()) {
                    candidates.push((
                        1,
                        name,
                        i,
                        def.start,
                        format!("definition of {name} called by changed code"),
                    ));
                }
            }
        }
    }
    candidates.sort_unstable();
    let mut per_symbol = HashMap::new();
    let mut per_file = HashMap::new();
    let mut hits = BTreeSet::new();
    let mut text = Vec::new();
    for ((_, name), &(i, line, old)) in anchors.iter().take(12) {
        text.push(format!(
            "{} {}:{line} {name}",
            if old { "base" } else { "head" },
            files[i].path
        ));
    }
    for (_, name, i, line, chain) in candidates {
        if *per_symbol.entry(name).or_insert(0) >= 4
            || *per_file.entry(i).or_insert(0) >= 3
            || !hits.insert((i, line))
        {
            continue;
        }
        *per_symbol.get_mut(name).unwrap() += 1;
        *per_file.get_mut(&i).unwrap() += 1;
        text.push(format!("HEAD {}:{line}  {chain}", files[i].path));
        if hits.len() >= 18 {
            break;
        }
    }
    if let Some((diff, _)) = patch {
        stats.siblings = find_siblings(&files, &facts, heads, base_end, &changed, diff, git.start);
    }
    if !text.is_empty() || !stats.siblings.is_empty() {
        stats.text = format!(
            "Tree-sitter symbol leads (possible matches only, verify scope and guards). {} files analyzed, {} skipped by budget or parser.",
            stats.parsed + stats.reused, stats.skipped
        );
        // At most two sibling rows (two 400-byte paths and four 128-byte
        // names each) fit in full before the lower-priority symbol rows.
        let siblings = stats.siblings.iter().map(|lead| {
            let location = match lead.line {
                Some(line) => format!("{}:{line}", lead.path),
                None => lead.path.clone(),
            };
            format!(
                "HEAD {location}  parallel definitions ({}) also edited in {}",
                lead.shared.join(", "),
                lead.source
            )
        });
        let mut remaining = 3400 - stats.text.chars().count();
        for row in siblings.chain(text) {
            let len = 1 + row.chars().count();
            if len <= remaining {
                stats.text.push('\n');
                stats.text.push_str(&row);
                remaining -= len;
            }
        }
    }
    if let Some((revision, diff)) = ancestor {
        match prior_source(
            &git,
            &revision,
            diff,
            &files[heads..base_end],
            facts.get(heads..).unwrap_or_default(),
        ) {
            Ok(text) => stats.text.push_str(&text),
            Err(e) => tracing::warn!(error=%e,"Prior source unavailable"),
        }
    }
    match pairs.evidence(&git, &files, &facts, &definitions) {
        Ok(evidence) => stats.text.push_str(&evidence),
        Err(e) => tracing::warn!(error=%e,"Contract excerpts unavailable"),
    }
    if limited {
        stats.text.push_str("\nPartial syntax coverage: the repository listing exceeded the size limit. Check for callers beyond the indexed paths.");
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn deletions_belong_only_to_syntax_spanning_the_gap() {
        for hunk in [
            "@@ -4,2 +3,0 @@\n-a\n-b",
            "@@ -3,4 +3,2 @@\n before\n-a\n-b\n after",
        ] {
            let patch = DiffMap::parse(&format!("--- a/old.py\n+++ b/new.py\n{hunk}\n"));
            let head = Edits::file(&patch, "new.py", false);
            assert_eq!(head.within(3, 4), &[4]);
            assert!(head.within(1, 3).is_empty());
            assert!(head.within(4, 6).is_empty());
            assert!(head.within(4, 4).is_empty());
            assert_eq!(Edits::file(&patch, "old.py", true).within(4, 5), &[4, 5]);
            assert!(patch.citations().is_empty());
            assert!(patch.edited.is_empty());
        }
    }

    #[test]
    fn multiple_deletions_use_head_coordinates_and_prefer_an_actual_addition() {
        let patch = DiffMap::parse(
            "--- a/job.py\n+++ b/job.py\n@@ -1,7 +1,5 @@\n start\n-removed\n mid\n-removed\n end\n-a\n+b\n tail\n",
        );
        let head = Edits::file(&patch, "job.py", false);
        assert_eq!(head.within(1, 3), &[2, 3]);
        assert_eq!(head.within(2, 3), &[3]);
        assert_eq!(head.within(1, 5), &[4]);
        assert_eq!(patch.edited["job.py"], &[4]);
    }

    #[test]
    fn oversized_listing_keeps_the_changed_package_even_when_it_sorts_last() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        fs::create_dir(dir.join("z package")).unwrap();
        for i in 0..15 {
            fs::write(dir.join(format!("earlier{i}.py")), "").unwrap();
        }
        for file in ["z package/caller.py", "z package/change.py", "entry.py"] {
            fs::write(dir.join(file), "x = 0").unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Initial packages"]);
        let index = Git {
            bin: "git",
            dir,
            start: Instant::now(),
        };
        let paths = ["z package/change.py".into(), "entry.py".into()];
        let (all, limited) = index.head_files(&paths, MAX_LISTING).unwrap();
        assert!(!limited);
        assert_eq!(all.len(), 18);
        let (local, limited) = index.head_files(&paths, 450).unwrap();
        assert!(limited);
        let names = |files: Vec<File>| files.into_iter().map(|f| f.path).collect::<Vec<_>>();
        assert_eq!(
            names(local),
            ["entry.py", "z package/caller.py", "z package/change.py"]
        );
        for i in 0..12 {
            fs::write(dir.join(format!("z package/extra{i}.py")), "").unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Large package"]);
        let (exact, limited) = index.head_files(&paths, 450).unwrap();
        assert!(limited);
        assert_eq!(names(exact), ["entry.py", "z package/change.py"]);
        assert!(index.head_files(&paths, 10).is_err());
    }

    #[test]
    fn missing_ancestor_keeps_current_symbol_evidence() {
        let repo = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        fs::write(dir.join("prices.py"), "def amount(): return 10\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Current price"]);
        let patch=DiffMap::parse("--- a/prices.py\n+++ b/prices.py\n@@ -1 +1 @@\n-def amount(): return 9\n+def amount(): return 10\n");
        let text = inspect(
            "git",
            dir,
            cache.path(),
            patch.changed_files(),
            Some((&patch, "missing")),
            true,
        )
        .unwrap()
        .text;
        assert!(text.contains("head prices.py:1 amount"), "{text}");
        assert!(!text.contains("Earlier source"));
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Sample",
                "-c",
                "user.email=sample@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    }
    #[test]
    fn prefilter_finds_a_distant_caller_even_when_the_hunk_has_no_function_header() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-b", "main"]);
        fs::write(
            dir.join("core.py"),
            "def invoice_amount(value):\n    return value\n",
        )
        .unwrap();
        fs::write(dir.join("unrelated.py"), "def other(): return True\n").unwrap();
        fs::write(
            dir.join("z report.py"),
            "def render(): return invoice_amount(5)\n",
        )
        .unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Sample"]);
        let repo = Git {
            bin: "git",
            dir,
            start: Instant::now(),
        };
        let files = repo.files("HEAD", &["core.py"]).unwrap();
        let facts = load(
            &repo,
            &files,
            &mut None,
            &mut Evidence::default(),
            100,
            |_| true,
        )
        .unwrap();
        let diff = DiffMap::parse(
            "--- a/core.py\n+++ b/core.py\n@@ -2 +2 @@\n-    return 0\n+    return value",
        );
        let paths = matching_paths(&repo, &files, &facts, 1, Some(&diff)).unwrap();
        assert!(paths.contains("z report.py"), "{paths:?}");
        assert!(!paths.contains("unrelated.py"));
    }

    #[test]
    fn definition_only_bases_leave_room_for_callers_and_cache_full_facts() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-b", "main"]);
        fs::write(
            dir.join("a.py"),
            "def calculate(): return compute(first(), second())\n",
        )
        .unwrap();
        fs::write(dir.join("b.py"), "def render(): return calculate()\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Two dense base blobs"]);
        let g = Git {
            bin: "git",
            dir,
            start: Instant::now(),
        };
        let files = g.files("HEAD", &[]).unwrap();
        let mut db = Some(cache(dir).unwrap());
        for warm in [false, true] {
            let mut stats = Evidence::default();
            let facts = load(&g, &files, &mut db, &mut stats, 1, |i| i == 1).unwrap();
            assert_eq!(facts.len(), 2);
            assert_eq!(stats.reused, if warm { 2 } else { 0 });
            let base = facts[0].as_ref().unwrap();
            assert_eq!(base.definitions[0].name, "calculate");
            assert!(base.references.is_empty());
            assert!(facts[1]
                .as_ref()
                .unwrap()
                .references
                .iter()
                .any(|r| r.call && r.name == "calculate"));
        }
        // The same immutable blob may be a HEAD file on the next review.
        let mut stats = Evidence::default();
        let full = load(&g, &files[..1], &mut db, &mut stats, 1, |_| true).unwrap();
        assert_eq!(stats.reused, 1);
        assert!(full[0]
            .as_ref()
            .unwrap()
            .references
            .iter()
            .any(|r| r.call && r.name == "compute"));
    }

    #[test]
    fn cached_tail_cannot_consume_budget_before_modified_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-b", "main"]);
        fs::write(dir.join("a.py"), "def charge(): return amount()\n").unwrap();
        fs::write(
            dir.join("z.py"),
            "def older(): return many(first(), second())\n",
        )
        .unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Initial"]);
        let g = Git {
            bin: "git",
            dir,
            start: Instant::now(),
        };
        let files = g.files("HEAD", &[]).unwrap();
        let mut db = Some(cache(dir).unwrap());
        load(
            &g,
            &files[1..],
            &mut db,
            &mut Evidence::default(),
            100,
            |_| true,
        )
        .unwrap();
        let mut stats = Evidence::default();
        let facts = load(&g, &files, &mut db, &mut stats, 1, |_| true).unwrap();
        assert_eq!(stats.parsed, 1);
        assert_eq!(stats.skipped, 1);
        assert_eq!(facts[0].as_ref().unwrap().definitions[0].name, "charge");
    }

    #[test]
    fn a_body_only_edit_finds_callers_even_after_many_non_calls_and_deletion() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-b", "main"]);
        fs::write(dir.join("a.py"), "def calculate():\n    return 1\n").unwrap();
        fs::write(dir.join("b.py"), "saved = calculate\n".repeat(55)).unwrap();
        fs::write(dir.join("z.py"), "def caller(): return calculate()\n").unwrap();
        for i in 0..65 {
            fs::write(dir.join(format!("0{i}.md")), "example\n").unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Initial"]);
        git(dir, &["checkout", "-b", "candidate"]);
        let evidence = || {
            let raw = git(dir, &["diff", "-U0", "main...HEAD"]);
            let diff = DiffMap::parse(&raw);
            inspect(
                "git",
                dir,
                cache.path(),
                diff.changed_files(),
                Some((&diff, "main")),
                false,
            )
            .unwrap()
            .text
        };
        fs::write(dir.join("a.py"), "def calculate():\n    return 2\n").unwrap();
        git(dir, &["commit", "-am", "Body only"]);
        let text = evidence();
        assert!(text.contains("head a.py:1 calculate"), "{text}");
        assert!(text.contains("caller → calculate"), "{text}");
        assert!(text.contains("references calculate"), "{text}");
        git(dir, &["rm", "a.py", "*.md"]);
        git(dir, &["commit", "-m", "Retire"]);
        let text = evidence();
        assert!(text.contains("base a.py:1 calculate"), "{text}");
        assert!(text.contains("caller → calculate"), "{text}");
    }

    #[test]
    fn caller_and_definition_search_stays_in_its_language_family() {
        let repo = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        for (path, text) in [
            (
                "api.ts",
                "export function amount(){ return convert(\n  10\n); }\n",
            ),
            ("units.js", "export function convert(n){return n * 100;}\n"),
            ("cart.tsx", "export function checkout(){return amount();}\n"),
            (
                "receipt.js",
                "export function receipt(){return checkout();}\n",
            ),
            (
                "unrelated.py",
                "def convert(amount): return amount\ndef other(): return checkout()\n",
            ),
        ] {
            fs::write(dir.join(path), text).unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "initial"]);
        git(dir, &["switch", "-c", "update"]);
        fs::write(
            dir.join("api.ts"),
            "export function amount(){ return convert(\n  12\n); }\n",
        )
        .unwrap();
        git(dir, &["commit", "-am", "price update"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let evidence = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap()
        .text;
        assert!(
            evidence.contains("receipt → checkout → amount"),
            "{evidence}"
        );
        assert!(
            evidence.contains("units.js:1  definition of convert"),
            "{evidence}"
        );
        assert!(!evidence.contains("unrelated.py"), "{evidence}");
    }

    #[test]
    fn only_runtime_heads_need_insertion_lookups_for_parity() {
        let paths = [
            "docs/demo.js",
            "examples/demo.js",
            "tests/demo.js",
            "src/client.js",
        ];
        let patch: String = paths
            .iter()
            .map(|path| format!("--- a/{path}\n+++ b/{path}\n@@ -1 +1,2 @@\n run();\n+trace();\n"))
            .collect();
        let diff = DiffMap::parse(&patch);
        let heads: Vec<_> = paths
            .iter()
            .map(|path| File {
                path: path.to_string(),
                oid: String::new(),
                grammar: "javascript",
                size: 0,
            })
            .collect();
        assert_eq!(
            base_paths(diff.changed_files(), &diff, &heads, false),
            ["src/client.js"]
        );
        assert_eq!(
            base_paths(diff.changed_files(), &diff, &heads, true),
            [
                "src/client.js",
                "docs/demo.js",
                "examples/demo.js",
                "tests/demo.js"
            ]
        );
    }

    fn inspect_last_commit(dir: &Path, diff: &DiffMap) -> Evidence {
        let cache = tempfile::tempdir().unwrap();
        inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((diff, "HEAD^")),
            false,
        )
        .unwrap()
    }

    // Share a single blob across the fixture without materializing a large checkout.
    fn stage_copies(dir: &Path, count: usize, source: &str) {
        let repo = Git {
            bin: "git",
            dir,
            start: Instant::now(),
        };
        let oid = repo
            .read(
                &["hash-object", "-w", "--stdin"],
                Some(source.as_bytes()),
                100,
            )
            .unwrap();
        let oid = std::str::from_utf8(&oid).unwrap().trim();
        let entries: String = (0..count)
            .map(|i| format!("100644 {oid}\tz{i}.py\n"))
            .collect();
        repo.read(
            &["update-index", "--index-info"],
            Some(entries.as_bytes()),
            1024,
        )
        .unwrap();
    }

    #[test]
    fn base_blobs_do_not_displace_head_files() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        stage_copies(dir, MAX_TREE - 1, "");
        fs::write(dir.join("client.py"), "def connect(): pass\n").unwrap();
        git(dir, &["add", "client.py"]);
        git(dir, &["commit", "-m", "Fill HEAD budget"]);
        fs::write(dir.join("client.py"), "def connect(): trace()\n").unwrap();
        git(dir, &["add", "client.py"]);
        git(dir, &["commit", "-m", "Edit one callable"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "HEAD^", "HEAD"]));
        let evidence = inspect_last_commit(dir, &diff);
        assert_eq!(evidence.parsed + evidence.reused, MAX_TREE + 1);
        assert_eq!(evidence.skipped, 0);
    }

    #[test]
    fn base_lookup_keeps_priority_across_chunks_and_skips_non_regular_entries() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        stage_copies(dir, 66, "target");
        let oid = git(dir, &["rev-parse", ":z65.py"]);
        git(
            dir,
            &[
                "update-index",
                "--cacheinfo",
                &format!("120000,{},z65.py", oid.trim()),
            ],
        );
        git(dir, &["commit", "-m", "Include a symlink"]);
        let paths: Vec<_> = (0..66).rev().map(|i| format!("z{i}.py")).collect();
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        let repo = Git {
            bin: "git",
            dir,
            start: Instant::now(),
        };
        let files = repo.base_files("HEAD", &paths).unwrap();
        let selected: Vec<_> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(selected, paths[1..65]);
    }

    #[test]
    fn oversized_base_files_leave_room_for_deleted_definitions() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        fs::create_dir(dir.join("billing")).unwrap();
        fs::write(
            dir.join("billing/types.py"),
            "def as_cents(n): return n * 100\n",
        )
        .unwrap();
        fs::write(
            dir.join("billing/cart.py"),
            "def total(n): return as_cents(n)\n",
        )
        .unwrap();
        git(dir, &["add", "billing"]);
        let padding = "#".repeat(MAX_FILE);
        stage_copies(dir, 64, &format!("old()\n{padding}\n"));
        git(dir, &["commit", "-m", "Initial billing"]);
        git(dir, &["rm", "billing/types.py"]);
        stage_copies(dir, 64, &format!("new()\n{padding}\n"));
        git(
            dir,
            &["commit", "-m", "Remove conversion and modify large files"],
        );
        let diff = DiffMap::parse(&git(dir, &["diff", "--no-renames", "-U0", "HEAD^", "HEAD"]));
        assert_eq!(diff.removed.len(), 65);
        let text = inspect_last_commit(dir, &diff).text;
        assert!(text.contains("base billing/types.py:1 as_cents"), "{text}");
        assert!(text.contains("total → as_cents"), "{text}");
    }

    #[test]
    fn production_removals_survive_a_full_budget_of_runtime_insertions() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        fs::create_dir(dir.join("billing")).unwrap();
        let types = dir.join("billing/types.py");
        fs::write(&types, "def as_cents(n): return n * 100\n").unwrap();
        fs::write(
            dir.join("billing/cart.py"),
            "def total(n): return as_cents(n)\n",
        )
        .unwrap();
        for i in 0..64 {
            fs::write(dir.join(format!("a{i}.py")), "run()\n").unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Initial billing"]);
        fs::remove_file(types).unwrap();
        for i in 0..64 {
            fs::write(dir.join(format!("a{i}.py")), "run()\ntrace()\n").unwrap();
        }
        git(dir, &["commit", "-am", "Remove conversion and add tracing"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "HEAD^", "HEAD"]));
        assert_eq!(diff.insertion_sites.len(), 64);
        let text = inspect_last_commit(dir, &diff).text;
        assert!(text.contains("base billing/types.py:1 as_cents"), "{text}");
        assert!(text.contains("total → as_cents"), "{text}");
    }

    #[test]
    fn cross_grammar_renames_do_not_consume_parity_lookups() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        fs::create_dir_all(dir.join("z/native")).unwrap();
        let client = "function connect() {\n}\nfunction query() {\n}\n";
        for path in ["z/client.js", "z/native/client.js"] {
            fs::write(dir.join(path), client).unwrap();
        }
        let original = |i| format!("export const originalValue = {i};\n");
        for i in 0..64 {
            fs::write(dir.join(format!("a{i}.js")), original(i)).unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "Initial clients"]);
        for i in 0..64 {
            fs::remove_file(dir.join(format!("a{i}.js"))).unwrap();
            fs::write(dir.join(format!("a{i}.ts")), original(i) + "trace();\n").unwrap();
        }
        fs::write(
            dir.join("z/client.js"),
            client.replace("{\n", "{\n  trace();\n"),
        )
        .unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-m", "Migrate and trace"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "-M", "HEAD^", "HEAD"]));
        assert!(diff.removed.is_empty());
        assert_eq!(diff.insertion_sites.len(), 65);
        for i in 0..64 {
            assert_eq!(diff.previous_path(&format!("a{i}.ts")), format!("a{i}.js"));
        }
        let ev = inspect_last_commit(dir, &diff);
        assert_eq!(ev.parsed + ev.reused, 67); // 65 heads, one base and one sibling.
        assert_eq!(ev.siblings[0].path, "z/native/client.js");
        assert_eq!(ev.siblings[0].shared, ["connect", "query"]);
    }

    #[test]
    fn long_anchors_cannot_clip_sibling_locations_or_names() {
        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        let parent = format!("{}/{}", "a".repeat(135), "b".repeat(138));
        let src = format!("{parent}/client.js");
        let sibling = format!("{parent}/native/client.js");
        let shared = "function connect() {}\nfunction query() {}\n";
        let client = (0..10).fold(shared.to_owned(), |s, i| {
            s + &format!("function method{i}() {{}}\n")
        });
        let blob = |content: &str| {
            let tmp = dir.join("blob.tmp");
            fs::write(&tmp, content).unwrap();
            let oid = git(dir, &["hash-object", "-w", "blob.tmp"])
                .trim()
                .to_owned();
            fs::remove_file(tmp).unwrap();
            oid
        };
        let commit_tree = |client_src: &str, parent_commit: Option<&str>, message: &str| {
            let c_oid = blob(client_src);
            let s_oid = blob(shared);
            git(
                dir,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{c_oid},{src}"),
                    "--cacheinfo",
                    &format!("100644,{s_oid},{sibling}"),
                ],
            );
            let tree = git(dir, &["write-tree"]).trim().to_owned();
            let mut args = vec!["commit-tree", &tree, "-m", message];
            if let Some(p) = parent_commit {
                args.extend(["-p", p]);
            }
            git(dir, &args).trim().to_owned()
        };
        // Build commits in the index so >260-char POSIX paths work on Windows too.
        let first = commit_tree(&client, None, "Initial clients");
        let second = commit_tree(
            &client.replace("{}", "{ trace(); }"),
            Some(&first),
            "Trace twelve methods",
        );
        git(dir, &["update-ref", "refs/heads/main", &second]);
        let diff = DiffMap::parse(&git(dir, &["diff", "HEAD^", "HEAD"]));
        let text = inspect_last_commit(dir, &diff).text;
        assert!(text.chars().count() <= 3400, "{text}");
        assert!(
            text.contains(&format!(
                "HEAD {sibling}:1  parallel definitions (connect, query)"
            )),
            "{text}"
        );
    }

    #[test]
    fn ignored_insertions_leave_room_for_eligible_base_files() {
        check_base_budget("dist", true, "src/client.js", "src/native/client.js");
    }

    #[test]
    fn ignored_modifications_and_deletions_do_not_spend_base_budget() {
        check_base_budget("dist", false, "src/client.js", "src/native/client.js");
    }

    #[test]
    fn runtime_insertions_precede_fixture_churn_in_the_base_budget() {
        check_base_budget("fixtures", true, "lib/client.js", "lib/native.js");
    }

    fn check_base_budget(noise: &str, insert_only: bool, src: &str, sibling: &str) {
        let repo = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        fs::create_dir(dir.join(noise)).unwrap();
        let client = "function connect() {\n}\nfunction query() {\n}\n";
        for path in [src, sibling] {
            fs::create_dir_all(dir.join(parent_dir(path))).unwrap();
            fs::write(dir.join(path), client).unwrap();
        }
        for i in 0..64 {
            fs::write(dir.join(format!("{noise}/{i}.js")), "run();\n").unwrap();
        }
        git(dir, &["add", "-f", "."]);
        git(dir, &["commit", "-m", "initial"]);
        for i in 0..64 {
            let path = dir.join(format!("{noise}/{i}.js"));
            if insert_only {
                fs::write(path, "run();\nmore();\n").unwrap();
            } else if i % 2 == 0 {
                fs::remove_file(path).unwrap();
            } else {
                fs::write(path, "changed();\n").unwrap();
            }
        }
        fs::write(dir.join(src), client.replace("{\n", "{\n  trace();\n")).unwrap();
        git(
            dir,
            &["commit", "-am", "trace calls and update unrelated files"],
        );
        let diff = DiffMap::parse(&git(dir, &["diff", "HEAD^", "HEAD"]));
        assert_eq!(diff.removed.len(), if insert_only { 0 } else { 64 });
        assert_eq!(diff.changed_files().last().unwrap(), src);
        for compare_base in [false, true] {
            let ev = inspect(
                "git",
                dir,
                cache.path(),
                diff.changed_files(),
                Some((&diff, "HEAD^")),
                compare_base,
            )
            .unwrap();
            assert_eq!(ev.siblings.len(), 1, "{noise}, compare_base={compare_base}");
            assert_eq!(ev.siblings[0].path, sibling);
            assert_eq!(ev.siblings[0].shared, ["connect", "query"]);
            if noise == "fixtures" && !compare_base {
                // 65 changed files, one base blob and one sibling.
                assert_eq!(ev.parsed + ev.reused, 67);
            }
        }
    }

    #[test]
    fn compare_base_keeps_the_prior_source_when_an_insertion_exceeds_the_head_limit() {
        let repo = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        let old = "def amount():\n    return 42\n";
        fs::write(dir.join("prices.py"), old).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "initial"]);
        fs::write(
            dir.join("prices.py"),
            format!("{old}#{}\n", "x".repeat(MAX_FILE)),
        )
        .unwrap();
        git(dir, &["commit", "-am", "append large comment"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "HEAD^", "HEAD"]));
        assert!(diff.removed.is_empty());
        assert!(diff.insertion_sites.contains_key("prices.py"));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "HEAD^")),
            true,
        )
        .unwrap();
        assert!(
            ev.text.contains("Earlier source at merge base"),
            "{}",
            ev.text
        );
        assert!(ev.text.contains("return 42"), "{}", ev.text);
    }

    fn sibling_leads(
        ext: &str,
        old: Option<&str>,
        head: &str,
        sibling: &str,
        diff: &DiffMap,
    ) -> Vec<SiblingLead> {
        let src = format!("client.{ext}");
        let sib = format!("native/client.{ext}");
        let file = |path: &str, text: &str| File {
            path: path.into(),
            oid: String::new(),
            grammar: syntax::language(path).unwrap(),
            size: text.len(),
        };
        let mut files = vec![file(&src, head)];
        let mut facts = vec![syntax::parse(&src, head.as_bytes())];
        if let Some(old) = old {
            files.push(file(&src, old));
            facts.push(syntax::parse(&src, old.as_bytes()));
        }
        let base_end = files.len();
        files.push(file(&sib, sibling));
        facts.push(syntax::parse(&sib, sibling.as_bytes()));
        assert!(facts.iter().all(Option::is_some));
        find_siblings(
            &files,
            &facts,
            1,
            base_end,
            &BTreeSet::from([src.as_str()]),
            diff,
            Instant::now(),
        )
    }

    #[test]
    fn sibling_anchor_identifies_a_displayed_method_even_when_names_are_capped() {
        let old = ["writeData", "connect", "decode", "encode", "query"]
            .map(|name| format!("function {name}() {{ return 1; }}"))
            .join("\n");
        let head = old.replace("return 1", "return 2");
        let diff = DiffMap::parse(&format!(
            "--- a/client.js\n+++ b/client.js\n@@ -1,5 +1,5 @@\n-{}\n+{}",
            old.replace('\n', "\n-"),
            head.replace('\n', "\n+")
        ));
        let leads = sibling_leads("js", Some(&old), &head, &old, &diff);
        assert_eq!(leads.len(), 1);
        assert_eq!(leads[0].shared, ["connect", "decode", "encode", "query"]);
        assert_eq!(leads[0].line, Some(2));
        // When the first four displayed names sit on an unverifiable >128 KiB line,
        // the fallback verifiable anchor must be included among the displayed names.
        let long = "x".repeat(128 * 1024);
        let long_first_four = format!(
            "function connect() {{}} function decode() {{}} function encode() {{}} function query() {{}} // {long}\nfunction writeData() {{}}\n"
        );
        let leads = sibling_leads("js", Some(&old), &head, &long_first_four, &diff);
        assert_eq!(leads.len(), 1);
        assert_eq!(
            leads[0].shared,
            ["connect", "decode", "encode", "writeData"]
        );
        assert_eq!(leads[0].line, Some(2));
    }

    #[test]
    fn only_confirmed_additions_can_match_without_base_facts() {
        let client = "function connect() {}\nfunction query() {}";
        for (old, expected) in [("--- /dev/null\n", 1), ("--- a/client.js\n", 0), ("", 0)] {
            let diff = DiffMap::parse(&format!("{old}+++ b/client.js\n@@ -0,0 +1,2 @@\n+function connect() {{}}\n+function query() {{}}"));
            let leads = sibling_leads("js", None, client, client, &diff);
            assert_eq!(leads.len(), expected, "{old}");
        }
    }

    #[test]
    fn a_missing_or_unparsed_head_is_not_a_deletion() {
        let files = ["client.js", "client.js", "native/client.js"].map(|path| File {
            path: path.to_owned(),
            oid: String::new(),
            grammar: "javascript",
            size: 0,
        });
        let client =
            syntax::parse("client.js", b"function connect() {} function query() {}").unwrap();
        let facts = [None, Some(client.clone()), Some(client)];
        let changed = BTreeSet::from(["client.js"]);
        for (header, has_head, expected) in [
            ("+++ /dev/null", false, 1),
            ("+++ b/client.js", false, 0),
            ("+++ b/client.js", true, 0),
            ("+++ b/moved.js", false, 0),
            ("+++ /dev/null", true, 0),
            ("", false, 0),
        ] {
            let diff = DiffMap::parse(&format!("--- a/client.js\n{header}\n@@ -1 +0,0 @@\n-old"));
            let start = usize::from(!has_head);
            let leads = find_siblings(
                &files[start..],
                &facts[start..],
                1 - start,
                2 - start,
                &changed,
                &diff,
                Instant::now(),
            );
            assert_eq!(leads.len(), expected, "{header}, has_head={has_head}");
        }
    }

    #[test]
    fn removing_two_exports_prompts_a_sibling_check() {
        let exported = "export function connect() {} export function query() {}";
        let local = exported.replace("export ", "");
        let listed = format!("{local} export {{ connect, query }};");
        let one = exported.replacen("export ", "", 1);
        let diff = DiffMap::default();
        for ext in ["js", "ts"] {
            assert!(sibling_leads(ext, Some(exported), &listed, exported, &diff).is_empty());
            for before in [exported, listed.as_str()] {
                assert!(sibling_leads(ext, Some(before), &one, exported, &diff).is_empty());
                let leads = sibling_leads(ext, Some(before), &local, exported, &diff);
                assert_eq!(leads.len(), 1, "{ext}: {before}");
                assert_eq!(leads[0].shared, ["connect", "query"]);
            }
        }
    }

    #[test]
    fn public_aliases_match_on_either_side_without_counting_one_method_twice() {
        let local = "function dial() {}\nconst run = () => {};\n";
        let listed = format!("{local}export {{ dial as connect, run as query }};");
        let renamed = format!("{local}export {{ dial as establish, run as execute }};");
        let direct = "function connect() {} function query() {}";
        let diff = DiffMap::default();
        let leads = |old, head, sib| sibling_leads("ts", Some(old), head, sib, &diff);
        for (old, head) in [
            (listed.as_str(), local),
            (local, &listed),
            (&listed, &renamed),
        ] {
            let matched = leads(old, head, direct);
            assert_eq!(matched.len(), 1, "{old} -> {head}");
            assert_eq!(matched[0].shared, ["connect", "query"]);
        }
        let matched = leads("", direct, &listed);
        assert_eq!(matched[0].shared, ["connect", "query"]);
        assert_eq!(matched[0].line, Some(1));
        let swapped = format!("{direct} export {{ query as connect, connect as query }};");
        assert_eq!(leads("", &swapped, direct).len(), 1);
        assert_eq!(leads("", direct, &swapped).len(), 1);
        let multiple =
            format!("{local}export {{ dial as establish, dial as connect, run as query }};");
        assert_eq!(leads("", &multiple, direct)[0].shared, ["connect", "query"]);
        assert_eq!(leads("", direct, &multiple)[0].shared, ["connect", "query"]);
        let shadowed = format!("{listed} class Api {{ dial() {{}} run() {{}} }}");
        let edited = format!("{listed} class Api {{ dial() {{ trace(); }} run() {{ trace(); }} }}");
        assert!(leads(&shadowed, &edited, direct).is_empty());
        let single = format!("{local}export {{ dial as connect, dial as query }};");
        assert!(leads(local, &single, direct).is_empty());
        assert!(leads("", direct, &single).is_empty());
        // Conditional assignments to one module binding still represent a single variable.
        for (cond_old, cond_head) in [
            (
                "let dial; if (native) { dial = () => 1; } else { dial = () => 2; } export { dial as connect, dial as query };",
                "let dial; if (native) { dial = () => 3; } else { dial = () => 4; } export { dial as connect, dial as query };",
            ),
            (
                "let dial; native ? (dial = () => 1) : (dial = () => 2); export { dial as connect, dial as query };",
                "let dial; native ? (dial = () => 3) : (dial = () => 4); export { dial as connect, dial as query };",
            ),
        ] {
            assert!(leads(cond_old, cond_head, direct).is_empty());
            assert!(leads("", direct, cond_head).is_empty());
        }
        let default = format!("{local}export {{ dial as default, run as query }};");
        assert!(leads(
            local,
            &default,
            "export default function other() {} function query() {}"
        )
        .is_empty());
        let reordered = format!("{local}export {{ run as query, dial as connect }};");
        assert!(leads(&listed, &reordered, direct).is_empty());
    }

    #[test]
    fn sibling_aliases_follow_separately_assigned_module_callables() {
        let local = "let dial, execute; dial = () => 1; execute = () => 2;";
        let exports = "export { dial as connect, execute as query };";
        let listed = format!("{local} {exports}");
        let direct = "function connect() {} function query() {}";
        for ext in ["js", "ts"] {
            let leads = |old: &str, head: &str, sib: &str| {
                sibling_leads(ext, Some(old), head, sib, &DiffMap::default())
            };
            assert_eq!(
                leads(&listed, local, direct)[0].shared,
                ["connect", "query"]
            );
            assert_eq!(leads("", direct, &listed)[0].shared, ["connect", "query"]);
            let reordered = format!("{exports} {local}");
            assert!(leads(&listed, &reordered, direct).is_empty());
            let conditional =
                "let dial, execute; if (native) { dial = () => 1; execute = () => 2; }";
            let conditional_listed = format!("{conditional} {exports}");
            assert_eq!(
                leads(&conditional_listed, conditional, direct)[0].shared,
                ["connect", "query"]
            );
            assert_eq!(
                leads("", direct, &conditional_listed)[0].shared,
                ["connect", "query"]
            );
            for unrelated in [
                "let dial, execute; api.dial = () => 1; api.execute = () => 2;",
                "let dial, execute; { let dial, execute; dial = () => 1; execute = () => 2; }",
                "let dial, execute; if (native) { let dial, execute; dial = () => 1; execute = () => 2; }",
                "let dial, execute; { let { dial, execute } = handlers; dial = () => 1; execute = () => 2; }",
                "let dial, execute; { let { dial = fallback, execute } = handlers; dial = () => 1; execute = () => 2; }",
                "let dial, execute; try {} catch ({ dial, execute }) { dial = () => 1; execute = () => 2; }",
                "let dial, execute; for (let { dial, execute } of items) { dial = () => 1; execute = () => 2; }",
                "let dial, execute; switch (mode) { case 1: const dial = () => 1; const execute = () => 2; break; }",
            ] {
                let before = format!("{unrelated} {exports}");
                assert!(leads(&before, unrelated, direct).is_empty(), "{ext}: {unrelated}");
            }
            // Deeply nested destructuring patterns must not exhaust the call stack.
            let deep = format!(
                "let dial; {{ let {}dial{} = src; }} export {{ dial as connect }};",
                "[".repeat(2000),
                "]".repeat(2000)
            );
            assert!(syntax::parse(&format!("deep.{ext}"), deep.as_bytes()).is_some());
        }
    }

    #[test]
    fn parity_anchor_skips_unverifiable_long_lines() {
        let old = "function connect() {}\nfunction query() {}\n";
        let head = "function connect() { trace(); }\nfunction query() { trace(); }\n";
        let long = "x".repeat(128 * 1024);
        let mixed = format!("function connect() {{}} // {long}\nfunction query() {{}}\n");
        let leads = sibling_leads("js", Some(old), head, &mixed, &DiffMap::default());
        assert_eq!(leads[0].shared, ["connect", "query"]);
        assert_eq!(leads[0].line, Some(2));

        let both_long =
            format!("function connect() {{}} // {long}\nfunction query() {{}} // {long}\n");
        let leads = sibling_leads("js", Some(old), head, &both_long, &DiffMap::default());
        assert_eq!(leads[0].shared, ["connect", "query"]);
        assert_eq!(leads[0].line, None);
    }

    #[test]
    fn sibling_aliases_keep_same_spelled_methods_in_distinct_owners() {
        let module = "function dial() {} export { dial as connect };";
        let methods = format!("{module}\nclass Client {{ dial() {{}} }}");
        let direct = "function connect() {}\nfunction dial() {}";
        let leads = |source: &str, sibling| {
            let edited = source.replace("{}", "{ trace(); }");
            sibling_leads("ts", Some(source), &edited, sibling, &DiffMap::default())
        };
        let assigned = format!("{module}\nClient.prototype.dial = function () {{}};");
        for pair in [&methods, &assigned] {
            for (source, sibling) in [(pair.as_str(), direct), (direct, pair.as_str())] {
                let matched = leads(source, sibling);
                assert_eq!(matched.len(), 1, "{source} -> {sibling}");
                assert_eq!(matched[0].shared, ["connect", "dial"]);
            }
            assert!(leads(module, pair).is_empty());
            assert!(leads(pair, module).is_empty());
        }
        // A repeated spelling cannot stand in for a second shared name,
        // and one binding with two names still counts only once.
        let same_name = "class A { dial() {} } class B { dial() {} }";
        assert!(leads(same_name, &methods).is_empty());
        assert!(leads(&methods, same_name).is_empty());
    }

    #[test]
    fn sibling_aliases_can_reassign_a_shared_spelling() {
        // Taking alpha first would leave neither bravo nor charlie available.
        let source = "function left() {} function right() {} export { left as alpha, left as bravo, right as charlie };";
        let sibling = "function first() {}\nfunction second() {}\nexport { first as alpha, second as bravo, first as charlie };";
        let matched = sibling_leads("ts", Some(""), source, sibling, &DiffMap::default());
        assert_eq!(matched[0].shared, ["bravo", "charlie"]);
        assert_eq!(matched[0].line, Some(1));
    }

    #[test]
    fn sibling_threshold_requires_two_matched_edits_on_one_side() {
        let both = "function fetchUser() {} function getUser() {}";
        let one = "function fetchUser() {}";
        let edit = "function fetchUser() { trace(); } function getUser() { trace(); }";
        for (old, head, matched) in [
            (both, edit, true),
            ("", both, true),
            (both, "", true),
            (one, "function getUser() {}", false),
            (one, edit, true),
            // Unshared additions and deletions cannot lift a rename over the threshold.
            (
                "function fetchUser() {} function prev() {}",
                "function getUser() {} function next() {}",
                false,
            ),
        ] {
            let leads = sibling_leads("js", Some(old), head, both, &DiffMap::default());
            assert_eq!(!leads.is_empty(), matched, "{old} -> {head}");
            if matched {
                assert_eq!(leads[0].shared, ["fetchUser", "getUser"]);
            }
        }
    }

    #[test]
    fn changed_names_consumes_each_matching_hash_once() {
        let hashes = |copies| -> CallableHashes<'static> {
            BTreeMap::from([(("fetchUser", 0, 2), (copies, 0, &[][..]))])
        };
        let before = hashes(2);
        let after = hashes(1);
        assert_eq!(
            changed_names(&before, &after),
            BTreeMap::from([("fetchUser", BTreeSet::from([("fetchUser", 0)]))])
        );
        assert!(changed_names(&after, &before).is_empty());
        assert!(changed_names(&before, &before).is_empty());
    }

    #[test]
    fn swapping_method_bodies_between_owners_counts_as_two_edits() {
        let sibling = "class Native { connect() {} query() {} }";
        let class = |name: &str, n| {
            format!("class {name} {{ connect() {{ return {n}; }} query() {{ return {n}; }} }}")
        };
        let frozen = |name: &str, n| {
            format!("const {name} = Object.freeze({{ connect() {{ return {n}; }}, query() {{ return {n}; }} }});")
        };
        let conditional = |name: &str, n| {
            format!("const {name} = enabled ? {{ connect() {{ return {n}; }}, query() {{ return {n}; }} }} : null;")
        };
        for adapter in [class as fn(&str, i32) -> String, frozen, conditional] {
            let source = |live, sandbox| {
                format!("{}\n{}", adapter("live", live), adapter("sandbox", sandbox))
            };
            let old = source(1, 2);
            let head = source(2, 1);
            let leads = sibling_leads("js", Some(&old), &head, sibling, &DiffMap::default());
            assert_eq!(leads.len(), 1, "{old}");
            assert_eq!(leads[0].shared, ["connect", "query"]);
            let reordered = format!("{}\n{}", adapter("sandbox", 2), adapter("live", 1));
            assert!(
                sibling_leads("js", Some(&old), &reordered, sibling, &DiffMap::default())
                    .is_empty()
            );
        }
    }

    #[test]
    fn python_sibling_edits_distinguish_conditional_branches() {
        let sibling = "def connect(): pass\ndef query(): pass\n";
        let branch = |number| {
            format!("    def connect(): return {number}\n    def query(): return {number}\n")
        };
        for (first, second) in [
            ("if use_native:", "else:"),
            ("if use_native:", "if use_remote:"),
            ("if use_native:", "elif use_remote:"),
            ("if disabled: pass\nelif use_native:", "elif use_remote:"),
            ("if disabled: pass\nelif use_native:", "else:"),
        ] {
            let source = |a, b| format!("{first}\n{}{second}\n{}", branch(a), branch(b));
            let old = source(1, 2);
            let leads =
                |head: &str| sibling_leads("py", Some(&old), head, sibling, &DiffMap::default());
            let swapped = leads(&source(2, 1));
            assert_eq!(swapped.len(), 1, "{old}");
            assert_eq!(swapped[0].shared, ["connect", "query"]);

            let reordered = old.replace(
                &branch(1),
                "    def query(): return 1\n    flag = True\n    def connect(): return 1\n",
            );
            assert!(leads(&format!("# note\n{reordered}")).is_empty(), "{old}");
            assert!(leads(&old.replacen("return 1", "return 3", 1)).is_empty());
        }
        // TYPE_CHECKING-only declarations are not runtime siblings, while else branches are.
        let edited_old = "def connect(): return 1\ndef query(): return 1\n";
        let edited_head = "def connect(): return 2\ndef query(): return 2\n";
        let files = [
            "lib/client.py",
            "lib/client.py",
            "lib/native/client.py",
            "lib/fallback.py",
        ]
        .map(|path| File {
            path: path.to_owned(),
            oid: String::new(),
            grammar: "python",
            size: 0,
        });
        let type_only = "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    def connect(): pass\n    def query(): pass\n";
        let runtime_else = "import typing\nif typing.TYPE_CHECKING:\n    def connect(): pass\n    def query(): pass\nelse:\n    def connect(): return 1\n    def query(): return 1\n";
        let fallback = "def connect(): return 1\ndef query(): return 1\n";
        let facts = [
            syntax::parse("lib/client.py", edited_old.as_bytes()),
            syntax::parse("lib/client.py", edited_head.as_bytes()),
            syntax::parse("lib/native/client.py", type_only.as_bytes()),
            syntax::parse("lib/fallback.py", fallback.as_bytes()),
        ];
        let changed = BTreeSet::from(["lib/client.py"]);
        let leads = find_siblings(
            &files,
            &facts,
            1,
            2,
            &changed,
            &DiffMap::default(),
            Instant::now(),
        );
        assert_eq!(leads.len(), 1);
        assert_eq!(leads[0].path, "lib/fallback.py");
        let facts_else = [
            syntax::parse("lib/client.py", edited_old.as_bytes()),
            syntax::parse("lib/client.py", edited_head.as_bytes()),
            syntax::parse("lib/native/client.py", runtime_else.as_bytes()),
            syntax::parse("lib/fallback.py", fallback.as_bytes()),
        ];
        let leads_else = find_siblings(
            &files,
            &facts_else,
            1,
            2,
            &changed,
            &DiffMap::default(),
            Instant::now(),
        );
        assert_eq!(leads_else[0].path, "lib/native/client.py");
        assert_eq!(leads_else[0].line, Some(6));
    }

    #[test]
    fn js_sibling_edits_distinguish_conditional_assignments() {
        let sibling = "function connect() {} function query() {}";
        let branch = |n| format!("connect = () => {n}; query = () => {n};");
        for ext in ["js", "ts", "tsx"] {
            for branches in [
                "if (native) { FIRST } else { SECOND }",
                "if (native) { FIRST } if (remote) { SECOND }",
                "if (disabled) {} else if (native) { FIRST } else { SECOND }",
                "if (native) { if (ready) { FIRST } } else { if (ready) { SECOND } }",
                "switch (native) { case 1: FIRST break; default: SECOND }",
                "switch (native) { case 'a': FIRST break; case 'b': SECOND break; }",
            ] {
                let source = |a, b| {
                    let body = branches
                        .replace("FIRST", &branch(a))
                        .replace("SECOND", &branch(b));
                    format!("let connect, query; {body}")
                };
                let old = source(1, 2);
                let leads =
                    |head: &str| sibling_leads(ext, Some(&old), head, sibling, &DiffMap::default());
                let swapped = leads(&source(2, 1));
                assert_eq!(swapped.len(), 1, "{ext}: {old}");
                assert_eq!(swapped[0].shared, ["connect", "query"]);

                let reordered = old
                    .replace("(native)", "( /* mode */ native )")
                    .replace(&branch(1), "query = () => 1; log(); connect = () => 1;");
                assert!(leads(&old).is_empty());
                assert!(leads(&reordered).is_empty(), "{ext}: {old}");
                assert!(leads(&old.replacen("=> 1", "=> 3", 1)).is_empty());
            }
            let ternary_old = "const api = native ? { connect() { return 1 }, query() { return 1 } } : { connect() { return 2 }, query() { return 2 } };";
            let ternary_swapped = "const api = native ? { connect() { return 2 }, query() { return 2 } } : { connect() { return 1 }, query() { return 1 } };";
            let ternary_reordered = "const api = /* mode */ native ? { query() { return 1 }, connect() { return 1 } } : { connect() { return 2 }, query() { return 2 } };";
            let leads = |head: &str| {
                sibling_leads(ext, Some(ternary_old), head, sibling, &DiffMap::default())
            };
            let swapped = leads(ternary_swapped);
            assert_eq!(swapped.len(), 1, "{ext}: ternary");
            assert_eq!(swapped[0].shared, ["connect", "query"]);
            assert!(leads(ternary_reordered).is_empty(), "{ext}: ternary");
            assert!(leads(&ternary_old.replacen("return 1", "return 3", 1)).is_empty());
        }
    }

    #[test]
    fn renaming_one_of_two_same_named_methods_counts_only_the_rename() {
        let sibling = "class Native { fetchUser() {} getUser() {} }";
        let diff = DiffMap::default();
        for old in [
            "class A { fetchUser() {} } class B { fetchUser() {} }",
            "class A { fetchUser() { load(); } } class B { fetchUser() {} }",
        ] {
            let renamed = old.replacen("fetchUser", "getUser", 1);
            for (before, after) in [(old, renamed.as_str()), (renamed.as_str(), old)] {
                assert!(sibling_leads("js", Some(before), after, sibling, &diff).is_empty());
            }
        }
        let both = "class A { fetchUser() {} getUser() {} } class B { fetchUser() {} }";
        let edited = both.replacen("{}", "{ trace(); }", 2);
        let leads = sibling_leads("js", Some(both), &edited, sibling, &diff);
        assert_eq!(leads[0].shared, ["fetchUser", "getUser"]);
    }

    #[test]
    fn rust_test_subtrees_do_not_change_runtime_callable_hashes() {
        let runtime = "fn connect() { live(); } fn query() { live(); }";
        let hashes = |src: &str| {
            syntax::parse("client.rs", src.as_bytes())
                .unwrap()
                .definitions
                .into_iter()
                .filter(|d| !d.nested && d.callable)
                .map(|d| d.body_hash)
                .collect::<Vec<_>>()
        };
        let diff = DiffMap::default();
        for guarded in [
            "#[cfg(test)] { exercise(); }",
            "#[allow(dead_code)] /* reason */ #[cfg(all(test, unix))] fn local() { exercise(); }",
            "#[cfg(test)] /* reason */ #[allow(unused)] let local = exercise();",
            "{ #![cfg(test)] exercise(); }",
            "mod nested { #![cfg(test)] fn local() { exercise(); } }",
        ] {
            let old = runtime.replace("live();", &format!("{guarded} live();"));
            let edited = old.replace("exercise()", "changed()");
            assert_eq!(hashes(&old), hashes(&edited), "{guarded}");
            assert!(
                sibling_leads("rs", Some(&old), &edited, runtime, &diff).is_empty(),
                "{guarded}"
            );
            let production = edited.replace("live()", "trace()");
            assert_eq!(
                sibling_leads("rs", Some(&old), &production, runtime, &diff).len(),
                1,
                "{guarded}"
            );
        }
    }

    #[test]
    fn rust_test_only_definitions_are_excluded_on_both_sides() {
        let runtime = "fn round_trip() {} fn rejects_invalid_input() {}";
        let diff = DiffMap::default();
        for tests in [
            "#[cfg(test)] mod tests { fn round_trip() {} fn rejects_invalid_input() {} }",
            "#[cfg(all(test, unix))] mod m { fn round_trip() {} fn rejects_invalid_input() {} }",
            "#![cfg(test)] fn round_trip() {} fn rejects_invalid_input() {}",
            "mod m { #![cfg(all(test, unix))] fn round_trip() {} fn rejects_invalid_input() {} }",
            "#[test] fn round_trip() {} #[tokio::test] async fn rejects_invalid_input() {}",
        ] {
            let edited = tests.replace("{}", "{ trace(); }");
            assert!(sibling_leads("rs", Some(tests), &edited, runtime, &diff).is_empty());
            assert!(sibling_leads("rs", Some(""), runtime, tests, &diff).is_empty());
        }
        assert_eq!(
            sibling_leads("rs", Some(""), runtime, runtime, &diff).len(),
            1
        );
    }

    #[test]
    fn go_lifecycle_names_are_generic_but_matching_remains_case_sensitive() {
        for name in [
            "Start", "Stop", "Open", "Close", "Init", "Setup", "Teardown", "Clone", "Default",
            "Render", "Dispose", "Destroy", "Main", "String", "Equal", "Equals", "HashCode",
        ] {
            assert!(is_generic_symbol(name), "{name}");
        }
        let go = "package client\nfunc (s Server) Start() {}\nfunc (s Server) Stop() {}\nfunc (s Server) FetchUser() {}\nfunc (s Server) Query() {}\n";
        let edited = go.replace("{}", "{ trace() }");
        let diff = DiffMap::default();
        let other = go.replace("Server", "Worker").replace("Query", "query");
        assert!(sibling_leads("go", Some(go), &edited, &other, &diff).is_empty());
        let leads = sibling_leads("go", Some(go), &edited, go, &diff);
        assert_eq!(leads[0].shared, ["FetchUser", "Query"]);
    }

    #[test]
    fn parallel_sibling_requires_two_distinct_edited_methods_in_a_nearby_file() {
        let repo = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        for sub in ["lib/native", "lib/__mocks__", "other/pkg"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let client_v1 = "class Client {\n  connect(cb) {\n    const helper = () => cb()\n    return helper()\n  }\n  query(sql) {\n    return sql\n  }\n}\n";
        let native = "function Client() {}\nClient.prototype.connect = function (cb) { const helper = () => cb(); return helper() }\nClient.prototype.query = function (sql) { return sql }\n";
        for (path, text) in [
            ("lib/client.js", client_v1),
            ("lib/native/client.js", native),
            ("lib/__mocks__/client.js", native),
            ("lib/client_gen.js", native),
            ("lib/client.types.ts", native),
            ("other/pkg/client.js", native),
            ("lib/client.test.js", native),
        ] {
            fs::write(dir.join(path), text).unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "initial"]);

        // Editing only one method inside class Client must not double-count Client + connect.
        git(dir, &["switch", "-c", "one-method"]);
        fs::write(
            dir.join("lib/client.js"),
            client_v1.replace("return helper()", "return helper(1)"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "edit connect only"]);
        let one = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let one_ev = inspect(
            "git",
            dir,
            cache.path(),
            one.changed_files(),
            Some((&one, "main")),
            false,
        )
        .unwrap();
        assert!(one_ev.siblings.is_empty(), "{:?}", one_ev.siblings);

        // Editing two distinct methods flags only the untouched nearby sibling with method names.
        git(dir, &["switch", "-c", "two-methods", "main"]);
        fs::write(
            dir.join("lib/client.js"),
            client_v1
                .replace("return helper()", "return helper(1)")
                .replace("return sql", "return trace(sql)"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "edit connect and query"]);
        let two = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let two_ev = inspect(
            "git",
            dir,
            cache.path(),
            two.changed_files(),
            Some((&two, "main")),
            false,
        )
        .unwrap();
        assert_eq!(two_ev.siblings.len(), 1, "{:?}", two_ev.siblings);
        assert_eq!(two_ev.siblings[0].path, "lib/native/client.js");
        assert_eq!(two_ev.siblings[0].line, Some(2));
        assert_eq!(two_ev.siblings[0].shared, vec!["connect", "query"]);
        assert!(
            two_ev
                .text
                .contains("HEAD lib/native/client.js:2  parallel definitions (connect, query) also edited in lib/client.js"),
            "{}",
            two_ev.text
        );

        // Updating the sibling in the same PR clears the lead.
        fs::write(
            dir.join("lib/native/client.js"),
            native.replace("return sql", "return trace(sql)"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "update native sibling too"]);
        let both = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let both_ev = inspect(
            "git",
            dir,
            cache.path(),
            both.changed_files(),
            Some((&both, "main")),
            false,
        )
        .unwrap();
        assert!(both_ev.siblings.is_empty(), "{:?}", both_ev.siblings);
    }

    #[test]
    fn parallel_sibling_filters_non_callables_nested_callbacks_comments_and_stubs() {
        let repo = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = repo.path();
        git(dir, &["init", "-b", "main"]);
        for sub in ["lib/native", "lib/generated"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let client_js = "const version = 1;\nclass Client {\n  connect(cb) {\n    const encode = (x) => x + 1;\n    const decode = (x) => x - 1;\n    return decode(encode(cb()));\n  }\n  query(sql) {\n    return sql;\n  }\n}\n";
        let alt_js = "class Alternate {\n  connect(cb) {\n    return cb();\n  }\n  query(sql) {\n    return sql;\n  }\n}\n";
        let native_js = "function Client() {}\nClient.prototype.connect = function (cb) {\n  const encode = (x) => x + 1;\n  const decode = (x) => x - 1;\n  return decode(encode(cb()));\n}\nClient.prototype.query = function (sql) { return sql }\n";
        let config_a = "const region = 'us';\nconst currency = 'USD';\n";
        let config_b = "const region = 'eu';\nconst currency = 'EUR';\n";
        let client_py = "class Client:\n    def connect(self):\n        return 1\n    def query(self, sql):\n        return sql\n";
        let stub_pyi = "class Client:\n    def connect(self) -> int: ...\n    def query(self, sql: str) -> str: ...\n";
        let native_py = "class NativeClient:\n    def connect(self):\n        return 2\n    def query(self, sql):\n        return sql\n";
        for (path, text) in [
            ("lib/client.js", client_js),
            ("lib/alternate.js", alt_js),
            ("lib/native/client.js", native_js),
            ("lib/generated/client.js", native_js),
            ("lib/config.js", config_a),
            ("lib/fallback.js", config_b),
            ("lib/client.py", client_py),
            ("lib/client.pyi", stub_pyi),
            ("lib/native.py", native_py),
        ] {
            fs::write(dir.join(path), text).unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "initial"]);

        // 1. Two edited nested callbacks inside one method must not count as two methods.
        git(dir, &["switch", "-c", "nested-callbacks", "main"]);
        fs::write(
            dir.join("lib/client.js"),
            client_js
                .replace("x + 1", "x + 2")
                .replace("x - 1", "x - 2"),
        )
        .unwrap();
        git(
            dir,
            &["commit", "-am", "edit two nested callbacks in connect"],
        );
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap();
        assert!(ev.siblings.is_empty(), "{:?}", ev.siblings);

        // 2. Non-callable top-level constants must not qualify as parallel methods.
        git(dir, &["switch", "-c", "non-callables", "main"]);
        fs::write(
            dir.join("lib/config.js"),
            "const region = 'ap';\nconst currency = 'JPY';\n",
        )
        .unwrap();
        git(dir, &["commit", "-am", "edit top-level constants"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap();
        assert!(ev.siblings.is_empty(), "{:?}", ev.siblings);

        // 3. Unrelated code change + comment-only edits in connect/query must not qualify,
        // and a comment-only source must not displace a substantive sibling source.
        git(dir, &["switch", "-c", "comment-displacement", "main"]);
        fs::write(
            dir.join("lib/client.js"),
            client_js
                .replace("const version = 1;", "const version = 2;")
                .replace(
                    "return decode(encode(cb()));",
                    "return decode(encode(cb())); // note",
                )
                .replace("return sql;", "return sql; // note"),
        )
        .unwrap();
        git(
            dir,
            &[
                "commit",
                "-am",
                "comment-only method edits plus version bump",
            ],
        );
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap();
        assert!(ev.siblings.is_empty(), "{:?}", ev.siblings);

        fs::write(
            dir.join("lib/alternate.js"),
            alt_js
                .replace("return cb();", "return cb(1);")
                .replace("return sql;", "return trace(sql);"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "substantive edits in alternate.js"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap();
        assert_eq!(ev.siblings.len(), 1, "{:?}", ev.siblings);
        assert_eq!(ev.siblings[0].path, "lib/native/client.js");
        assert_eq!(ev.siblings[0].source, "lib/alternate.js");

        // 4. Python .pyi stub and generated/ files are skipped in favor of runtime sibling.
        git(dir, &["switch", "-c", "python-stub", "main"]);
        fs::write(
            dir.join("lib/client.py"),
            client_py
                .replace("return 1", "return 10")
                .replace("return sql", "return trace(sql)"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "edit python client"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap();
        assert_eq!(ev.siblings.len(), 1, "{:?}", ev.siblings);
        assert_eq!(ev.siblings[0].path, "lib/native.py");

        // 5. Pure code deletions inside two methods still qualify via substantive gaps.
        git(dir, &["switch", "-c", "pure-deletions", "main"]);
        fs::write(
            dir.join("lib/client.js"),
            "const version = 1;\nclass Client {\n  connect(cb) {\n    const encode = (x) => x + 1;\n    return encode(cb());\n  }\n  query(sql) {\n  }\n}\n",
        )
        .unwrap();
        git(
            dir,
            &["commit", "-am", "delete statements in connect and query"],
        );
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap();
        assert_eq!(ev.siblings.len(), 2, "{:?}", ev.siblings);
        assert_eq!(ev.siblings[0].path, "lib/native/client.js");
        assert_eq!(ev.siblings[1].path, "lib/alternate.js");

        // 6. Expired deadline stops sibling matching immediately even with matching facts.
        let expired = Instant::now()
            .checked_sub(MAX_TIME + Duration::from_secs(1))
            .unwrap();
        let files = vec![
            File {
                path: "lib/client.js".into(),
                oid: "a".into(),
                grammar: "javascript",
                size: client_js.len(),
            },
            File {
                path: "lib/native/client.js".into(),
                oid: "b".into(),
                grammar: "javascript",
                size: native_js.len(),
            },
        ];
        let facts = vec![
            syntax::parse("lib/client.js", client_js.as_bytes()),
            syntax::parse("lib/native/client.js", native_js.as_bytes()),
        ];
        let changed: BTreeSet<&str> = ["lib/client.js"].into_iter().collect();
        assert!(find_siblings(&files, &facts, 1, 1, &changed, &diff, expired).is_empty());

        // 7. Multiline block comments inside both methods must not trigger parity.
        git(dir, &["switch", "-c", "block-comments", "main"]);
        fs::write(
            dir.join("lib/client.js"),
            client_js
                .replace(
                    "connect(cb) {",
                    "connect(cb) {\n    /**\n     * doc\n     */",
                )
                .replace("query(sql) {", "query(sql) {\n    /**\n     * doc\n     */"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "add JSDoc comments only"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "main...HEAD"]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, "main")),
            false,
        )
        .unwrap();
        assert!(ev.siblings.is_empty(), "{:?}", ev.siblings);

        // 8. Computed method names mark inner callbacks as nested, single-line sibling
        // object edits count only the changed method, JS private members are detected,
        // and trailing Python statement deletions are detected.
        git(dir, &["switch", "-c", "ast-edge-cases", "main"]);
        let special_js = "class Special {\n  [Symbol.iterator]() {\n    const encode = (x) => x + 1;\n    const decode = (x) => x - 1;\n    return decode(encode(1));\n  }\n}\nconst api = { connect: x => x, query: y => y };\n";
        let private_js = "class Priv {\n  #transport;\n  connect(cb) { return this.#transport.connect(cb); }\n  query(sql) { return this.#transport.query(sql); }\n}\n";
        let py_trail = "class PyClient:\n    def connect(self, x):\n        y = x + 1\n        return y\n    def query(self, s):\n        t = s.strip()\n        return t\n";
        let py_other = "class PyNative:\n    def connect(self, x):\n        return x\n    def query(self, s):\n        return s\n";
        for (p, t) in [
            ("lib/special.js", special_js),
            ("lib/special_alt.js", "function encode(x){return x}\nfunction decode(x){return x}\nconst api = { connect: x => x, query: y => y };\n"),
            ("lib/private.js", private_js),
            ("lib/py_trail.py", py_trail),
            ("lib/py_other.py", py_other),
        ] {
            fs::write(dir.join(p), t).unwrap();
        }
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "add edge case fixtures"]);
        let edge_base = git(dir, &["rev-parse", "HEAD"]).trim().to_owned();

        // Computed method callbacks + single-line one-method edit -> 0 siblings.
        fs::write(
            dir.join("lib/special.js"),
            special_js
                .replace("x + 1", "x + 2")
                .replace("x - 1", "x - 2")
                .replace("connect: x => x", "connect: x => x + 1"),
        )
        .unwrap();
        git(
            dir,
            &[
                "commit",
                "-am",
                "edit computed callbacks and one api method",
            ],
        );
        let diff = DiffMap::parse(&git(dir, &["diff", &format!("{edge_base}...HEAD")]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, &edge_base)),
            false,
        )
        .unwrap();
        assert!(ev.siblings.is_empty(), "{:?}", ev.siblings);

        // JS private member edits in connect and query -> detected!
        git(dir, &["reset", "--hard", &edge_base]);
        fs::write(
            dir.join("lib/private.js"),
            private_js
                .replace("connect(cb);", "connect(cb, opts);")
                .replace("query(sql);", "query(sql, opts);"),
        )
        .unwrap();
        git(dir, &["commit", "-am", "edit private transport calls"]);
        let diff = DiffMap::parse(&git(dir, &["diff", &format!("{edge_base}...HEAD")]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, &edge_base)),
            false,
        )
        .unwrap();
        assert!(
            ev.siblings
                .iter()
                .any(|s| s.source == "lib/private.js" && s.shared == ["connect", "query"]),
            "{:?}",
            ev.siblings
        );

        // Trailing Python return deletions in both methods -> detected!
        git(dir, &["reset", "--hard", &edge_base]);
        fs::write(
            dir.join("lib/py_trail.py"),
            "class PyClient:\n    def connect(self, x):\n        y = x + 1\n    def query(self, s):\n        t = s.strip()\n",
        )
        .unwrap();
        git(dir, &["commit", "-am", "delete trailing returns in python"]);
        let diff = DiffMap::parse(&git(dir, &["diff", &format!("{edge_base}...HEAD")]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, &edge_base)),
            false,
        )
        .unwrap();
        assert!(
            ev.siblings
                .iter()
                .any(|s| s.source == "lib/py_trail.py" && s.shared == ["connect", "query"]),
            "{:?}",
            ev.siblings
        );

        // Python decorator changes on two methods -> detected!
        git(dir, &["reset", "--hard", &edge_base]);
        fs::write(
            dir.join("lib/py_trail.py"),
            "class PyClient:\n    @cache\n    def connect(self, x):\n        y = x + 1\n        return y\n    @cache\n    def query(self, s):\n        t = s.strip()\n        return t\n",
        )
        .unwrap();
        git(dir, &["commit", "-am", "add decorators in python"]);
        let diff = DiffMap::parse(&git(dir, &["diff", &format!("{edge_base}...HEAD")]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, &edge_base)),
            false,
        )
        .unwrap();
        assert!(
            ev.siblings
                .iter()
                .any(|s| s.source == "lib/py_trail.py" && s.shared == ["connect", "query"]),
            "{:?}",
            ev.siblings
        );

        // Cross-grammar rename (.js -> .ts) with comment-only edit -> 0 siblings.
        git(dir, &["reset", "--hard", &edge_base]);
        fs::remove_file(dir.join("lib/alternate.js")).unwrap();
        fs::write(dir.join("lib/alternate.ts"), format!("// header\n{alt_js}")).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-am", "rename js to ts with comment"]);
        let diff = DiffMap::parse(&git(dir, &["diff", "-M", &format!("{edge_base}...HEAD")]));
        let ev = inspect(
            "git",
            dir,
            cache.path(),
            diff.changed_files(),
            Some((&diff, &edge_base)),
            false,
        )
        .unwrap();
        assert!(ev.siblings.is_empty(), "{:?}", ev.siblings);
    }
}
