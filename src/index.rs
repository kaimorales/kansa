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

    // Never index a truncated prefix. The relevant package might sort last.
    // All attempts share the original deadline and each listing stays bounded.
    fn head_files(&self, paths: &[String], limit: u64) -> Result<(Vec<File>, bool)> {
        if let Some(files) = self.tree("HEAD", &[], limit)? {
            return Ok((files, false));
        }
        let targets: Vec<_> = paths
            .iter()
            .map(String::as_str)
            .filter(|p| p.len() <= 400 && syntax::language(p).is_some())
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
                    if size > MAX_FILE
                        || path.len() > 400
                        || path.chars().any(char::is_control)
                        || path.split('/').any(|part| {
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
                        || path.ends_with(".min.js")
                        || path.ends_with(".pb.go")
                    {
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
        format!("v6:{}:{}", self.grammar, self.oid)
    }
}
pub type DirectCalls = BTreeMap<String, BTreeSet<u32>>;

#[derive(Default, Debug)]
pub struct Evidence {
    pub direct_calls: DirectCalls,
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
                read_ahead += facts.references.len();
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
            refs += facts.as_ref().map_or(0, |f| f.references.len());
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
        let mut removed: Vec<_> = paths
            .iter()
            .filter(|s| syntax::language(s).is_some() && diff.removed.contains_key(*s))
            .take(64)
            .map(String::as_str)
            .collect();
        if compare_base {
            removed.extend(
                paths
                    .iter()
                    .filter(|p| {
                        syntax::language(p).is_some()
                            && !diff.removed.contains_key(*p)
                            && diff.insertion_sites.contains_key(*p)
                    })
                    .take(64 - removed.len())
                    .map(String::as_str),
            );
        }
        if !removed.is_empty() {
            // gh and local checks both compare from the common ancestor.
            let old = (|| -> Result<Vec<File>> {
                let oid = git.read(&["merge-base", base, "HEAD"], None, 100)?;
                let revision = std::str::from_utf8(&oid)?.trim();
                let old = git.files(revision, &removed)?;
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
    let mut facts = load(&git, &files, &mut db, &mut stats, MAX_REFS)?;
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
        MAX_TREE.saturating_sub(base_end),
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
            stats
                .direct_calls
                .insert(path.to_owned(), f.direct_call_lines());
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
    if !text.is_empty() {
        stats.text=format!("Tree-sitter symbol leads (possible matches only, verify scope and guards). {} files analyzed, {} skipped by budget or parser.\n{}",
            stats.parsed+stats.reused,stats.skipped,text.join("\n").chars().take(3400).collect::<String>());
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
        let facts = load(&repo, &files, &mut None, &mut Evidence::default(), 100).unwrap();
        let diff = DiffMap::parse(
            "--- a/core.py\n+++ b/core.py\n@@ -2 +2 @@\n-    return 0\n+    return value",
        );
        let paths = matching_paths(&repo, &files, &facts, 1, Some(&diff)).unwrap();
        assert!(paths.contains("z report.py"), "{paths:?}");
        assert!(!paths.contains("unrelated.py"));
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
        load(&g, &files[1..], &mut db, &mut Evidence::default(), 100).unwrap();
        let mut stats = Evidence::default();
        let facts = load(&g, &files, &mut db, &mut stats, 1).unwrap();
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
}
