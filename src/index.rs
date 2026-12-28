//! Syntax facts are immutable per (grammar, blob). Edges are rebuilt only
//! from the selected commit's tree, so a deleted file cannot leave a stale hit.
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
    fn read(&self, args: &[&str], input: Option<&[u8]>, limit: u64) -> Result<Vec<u8>> {
        let out = crate::process::run(
            Command::new(self.bin)
                .current_dir(self.dir)
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .arg("--literal-pathspecs")
                .args(args),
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
        let mut args = vec!["ls-tree", "-rzl", "--full-tree", revision, "--"];
        args.extend_from_slice(paths);
        let bytes = self.read(&args, None, 16 * 1024 * 1024)?;
        Ok(bytes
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
            .collect())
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
        format!("v1:{}:{}", self.grammar, self.oid)
    }
}
#[derive(Default, Debug)]
pub struct Evidence {
    pub parsed: usize,
    pub reused: usize,
    pub skipped: usize,
    pub text: String,
}

fn cache(dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(dir)?;
    let db = Connection::open(dir.join("syntax.sqlite3"))?;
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
) -> Result<Vec<Option<Facts>>> {
    let mut result = Vec::new();
    let mut refs = 0;
    let mut first = 0;
    while first < files.len() && refs < MAX_REFS && git.start.elapsed() < MAX_TIME {
        let mut end = first;
        let mut bytes = 0;
        let mut misses = Vec::new();
        while end < files.len() && end - first < 256 && bytes < 3 * 1024 * 1024 {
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
                serde_json::from_slice::<Facts>(&raw).ok()
            });
            if let Some(facts) = &cached {
                stats.reused += 1;
                refs += facts.references.len();
            } else {
                misses.push(f);
                bytes += f.size;
            }
            result.push(cached);
            end += 1;
            if refs >= MAX_REFS {
                break;
            }
        }
        let mut updates = Vec::new();
        let mut cursor = first;
        git.blobs(&misses, |f, body| {
            while result[cursor].is_some() {
                cursor += 1;
            }
            if refs < MAX_REFS && git.start.elapsed() < MAX_TIME {
                if let Some(facts) = syntax::parse(&f.path, body) {
                    refs += facts.references.len();
                    if db.is_some() {
                        updates.push((f.key(), cursor));
                    }
                    result[cursor] = Some(facts);
                    stats.parsed += 1;
                } else {
                    stats.skipped += 1;
                }
            } else {
                stats.skipped += 1;
            }
            cursor += 1;
        })?;
        if !updates.is_empty() {
            if let Some(conn) = db {
                let write = || -> Result<()> {
                    let tx = conn.unchecked_transaction()?;
                    for (key, i) in updates {
                        tx.execute(
                            "INSERT OR IGNORE INTO blobs(key,facts) VALUES(?,?)",
                            rusqlite::params![key, serde_json::to_vec(&result[i])?],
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
        first = end;
    }
    stats.skipped += files.len() - result.len();
    Ok(result)
}

fn intersects(lines: &[u32], start: u32, end: u32) -> bool {
    lines
        .get(lines.partition_point(|v| *v < start))
        .is_some_and(|n| *n <= end)
}

pub fn inspect(
    bin: &str,
    dir: &Path,
    store: &Path,
    paths: &[String],
    patch: Option<(&DiffMap, &str)>,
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
    let mut files = git.files("HEAD", &[])?;
    let prefixes: BTreeSet<_> = paths
        .iter()
        .filter_map(|s| s.split_once('/').map(|x| x.0))
        .collect();
    let languages: BTreeSet<_> = paths.iter().filter_map(|s| syntax::language(s)).collect();
    files.sort_by_key(|f| {
        (
            !changed.contains(f.path.as_str()),
            !languages.contains(f.grammar),
            !prefixes.contains(f.path.split('/').next().unwrap_or("")),
        )
    });
    let mut bytes = 0;
    let mut count = 0;
    files.retain(|f| {
        if count >= MAX_TREE || bytes + f.size > MAX_BYTES {
            stats.skipped += 1;
            false
        } else {
            count += 1;
            bytes += f.size;
            true
        }
    });
    let heads = files.len();
    if let Some((diff, base)) = patch {
        let removed: Vec<_> = paths
            .iter()
            .filter(|s| diff.removed.contains_key(*s))
            .take(64)
            .map(String::as_str)
            .collect();
        if !removed.is_empty() {
            // gh and local checks both compare from the common ancestor.
            let old = (|| -> Result<Vec<File>> {
                let oid = git.read(&["merge-base", base, "HEAD"], None, 100)?;
                git.files(std::str::from_utf8(&oid)?.trim(), &removed)
            })();
            match old {
                Ok(old) => files.extend(old),
                Err(e) => tracing::warn!(error=%e,"Missing base syntax"),
            }
        }
    }
    // Parse changed files on both sides before unrelated files under a tight budget.
    let mut order: Vec<_> = files.into_iter().enumerate().collect();
    order.sort_by_key(|(_, f)| !changed.contains(f.path.as_str()));
    let (positions, files): (Vec<_>, Vec<_>) = order.into_iter().unzip();
    let mut db = cache(store)
        .map_err(|e| tracing::warn!(error=%e,"Index cache unavailable"))
        .ok();
    let facts = load(&git, &files, &mut db, &mut stats)?;
    let mut anchors = BTreeMap::new();
    let mut outgoing = BTreeSet::new();
    let mut definitions: HashMap<&str, Vec<(usize, u32)>> = HashMap::new();
    for (i, entry) in facts.iter().enumerate() {
        let Some(f) = entry else { continue };
        let path = files[i].path.as_str();
        let old = positions[i] >= heads;
        let lines = patch
            .map(|(diff, _)| if old { &diff.removed } else { &diff.edited })
            .and_then(|m| m.get(path));
        for d in &f.definitions {
            if !old {
                definitions.entry(&d.name).or_default().push((i, d.start));
            }
            if changed.contains(path)
                && (patch.is_none() || lines.is_some_and(|l| intersects(l, d.start, d.end)))
            {
                anchors.entry(d.name.as_str()).or_insert((i, d.start, old));
            }
        }
        if !old && changed.contains(path) {
            for r in &f.references {
                if r.call
                    && (patch.is_none() || lines.is_some_and(|l| l.binary_search(&r.line).is_ok()))
                {
                    outgoing.insert(r.name.as_str());
                }
            }
        }
    }
    // Symbol names are leads, not binding resolution. Limit repeated names,
    // reward calls over incidental references and prefer an independent caller.
    let mut candidates = Vec::new();
    let mut next = BTreeMap::new();
    for hop in 1..=2 {
        let mut counts = HashMap::new();
        let mut following = BTreeMap::new();
        for (i, entry) in facts.iter().enumerate() {
            let Some(f) = entry else { continue };
            if positions[i] >= heads {
                continue;
            }
            let local = changed.contains(files[i].path.as_str());
            for r in &f.references {
                let name = r.name.as_str();
                let seed = if hop == 1 {
                    if !anchors.contains_key(name) {
                        continue;
                    }
                    name
                } else {
                    let Some(seed) = next.get(name) else { continue };
                    *seed
                };
                if r.caller.as_deref() == Some(name) || name.len() < 3 {
                    continue;
                }
                let n = counts.entry(name).or_insert(0);
                if *n >= 40 {
                    continue;
                }
                *n += 1;
                let ambiguous = definitions.get(name).is_some_and(|v| v.len() > 1);
                let caller = r.caller.as_deref().unwrap_or("<module>");
                if hop == 1
                    && r.call
                    && !ambiguous
                    && caller.len() > 3
                    && next.is_empty()
                    && definitions.get(caller).is_some_and(|v| v.len() == 1)
                    && !anchors.contains_key(caller)
                    && following.len() < 64
                {
                    following.entry(caller).or_insert(seed);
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
                    format!(
                        "{caller} → {name}{}",
                        if hop == 2 {
                            format!(" → {seed}")
                        } else {
                            String::new()
                        }
                    ),
                ));
            }
        }
        next = following;
        if next.is_empty() {
            break;
        }
    }
    for name in outgoing {
        if let Some(defs) = definitions.get(name).filter(|ds| ds.len() <= 3) {
            for &(i, line) in defs {
                if !changed.contains(files[i].path.as_str()) {
                    candidates.push((
                        1,
                        name,
                        i,
                        line,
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
    for (name, &(i, line, old)) in anchors.iter().take(12) {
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
    Ok(stats)
}
