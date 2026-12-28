// Keep borrowed source only while parsing. The map retains just the rendered index.
#[derive(Default)]
pub(super) struct Anchors<'a> {
    first_in_hunk: bool,
    files: Vec<File<'a>>,
}

struct File<'a> {
    path: String,
    rows: Vec<(u32, &'a str)>,
    starts: Vec<usize>,
}

const ROWS: usize = 50;
const BYTES: usize = 3200;

// Visit both ends first, then bisect the gaps in breadth-first order.
// Any prefix covers the range, even when the byte budget runs out early.
fn spread(n: usize) -> impl Iterator<Item = usize> {
    let mut gaps = std::collections::VecDeque::from([(1, n.saturating_sub(1))]);
    let middle = std::iter::from_fn(move || {
        while let Some((lo, hi)) = gaps.pop_front() {
            if lo < hi {
                let mid = lo + (hi - lo) / 2;
                gaps.extend([(lo, mid), (mid + 1, hi)]);
                return Some(mid);
            }
        }
        None
    });
    [0, n.saturating_sub(1)]
        .into_iter()
        .chain(middle)
        .take(n.min(ROWS))
}

impl<'a> Anchors<'a> {
    pub(super) fn start_hunk(&mut self) {
        self.first_in_hunk = true;
    }

    pub(super) fn push(&mut self, path: &str, line: u32, text: &'a str) {
        let text = text.trim();
        if !(8..=180).contains(&text.len()) || path.len() > 160 {
            return;
        }
        if self.files.last().is_none_or(|f| f.path != path) {
            self.files.push(File {
                path: path.to_owned(),
                rows: vec![],
                starts: vec![],
            });
        }
        let file = self.files.last_mut().unwrap();
        if std::mem::take(&mut self.first_in_hunk) {
            file.starts.push(file.rows.len());
        }
        file.rows.push((line, text));
    }

    pub(super) fn render(&self) -> String {
        // One turn per file. Cover separate hunks before adding extra lines.
        let mut files: Vec<_> = spread(self.files.len())
            .map(|i| {
                let file = &self.files[i];
                let starts = &file.starts;
                let hunks = spread(starts.len()).map(|j| starts[j]);
                let extra = spread(file.rows.len()).filter(|j| starts.binary_search(j).is_err());
                (i, file, hunks, extra)
            })
            .collect();
        let mut selected = Vec::new();
        let mut bytes = 0;
        'budget: for first in [true, false] {
            loop {
                let mut done = true;
                for (i, file, hunks, extra) in &mut files {
                    let next = if first { hunks.next() } else { extra.next() };
                    let Some(j) = next else { continue };
                    done = false;
                    let (line, text) = file.rows[j];
                    let row = format!("{}:{line} | {text}\n", file.path);
                    if bytes + row.len() <= BYTES {
                        bytes += row.len();
                        selected.push((*i, j, row));
                        if selected.len() == ROWS || bytes == BYTES {
                            break 'budget;
                        }
                    }
                }
                if done {
                    break;
                }
            }
        }
        // Preserve patch order and byte-identical output when everything fits.
        selected.sort_unstable_by_key(|(i, j, _)| (*i, *j));
        selected.into_iter().map(|(_, _, row)| row).collect()
    }
}
