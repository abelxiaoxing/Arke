//! Whole-computer search uses the distribution's `plocate` database, with its normal
//! per-user visibility checks. Arke filters and ranks candidates; it never builds an index.

use std::ffi::OsStr;
use std::io::{self, BufRead as _, BufReader};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use arke_core::index::IndexHit;
use arke_core::index_query::{NameMatch, Query};
use arke_core::rank::Stat;

/// Run off the UI thread: the setgid executable, not the GUI, must open the database.
pub fn available() -> bool {
    can_query(Command::new("plocate"))
}

fn can_query(mut command: Command) -> bool {
    // plocate uses 1 for both an empty result and a DB error, but diagnoses the latter.
    command
        .args(["--limit", "1", "--", "/"])
        .stdout(Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.success() || (out.status.code() == Some(1) && out.stderr.is_empty())
        })
}

/// A basename prefilter, not Arke's matcher program. Choose one positive term; the ranker
/// applies all terms, folder constraints and metadata filters to the returned candidates.
fn pattern(query: &Query) -> String {
    let name = query.text.rsplit(['/', '\\']).next().unwrap_or_default();
    let term = name
        .split_whitespace()
        .filter(|s| !s.starts_with('!'))
        .max_by_key(|s| s.len())
        .unwrap_or_default();
    let text = term.trim_start_matches(['\'', '^']).trim_end_matches('$');
    let fuzzy = query.names != NameMatch::Exact && text == term;
    let mut glob = String::from("*");
    let literal = |glob: &mut String, ch| {
        if matches!(ch, '*' | '?' | '[' | ']' | '\\') {
            glob.push('\\');
        }
        glob.push(ch);
    };
    if text.is_empty() {
        if let [ext] = query.ext.as_slice() {
            glob.push('.');
            ext.chars().for_each(|ch| literal(&mut glob, ch));
        }
    } else {
        for ch in text.chars() {
            literal(&mut glob, ch);
            if fuzzy {
                glob.push('*');
            }
        }
        if !fuzzy {
            glob.push('*');
        }
    }
    glob
}

/// Stop the producer when the ranker has enough visible matches or the query is replaced.
/// A filename can contain a newline or invalid UTF-8; `--null` preserves both.
pub fn search(
    query: &Query,
    limit: usize,
    cancel: &AtomicBool,
    stat: impl Fn(&Path) -> Option<Stat>,
) -> io::Result<Vec<IndexHit>> {
    search_with(Command::new("plocate"), query, limit, cancel, stat)
}

fn search_with(
    mut command: Command,
    query: &Query,
    limit: usize,
    cancel: &AtomicBool,
    stat: impl Fn(&Path) -> Option<Stat>,
) -> io::Result<Vec<IndexHit>> {
    let (read, write) = io::pipe()?;
    let mut child = command
        .args(["--basename", "--ignore-case", "--null", "--"])
        .arg(pattern(query))
        .stdout(write)
        .stderr(Stdio::null())
        .spawn()?;
    drop(command); // close the parent's write end before reading to EOF
    let mut input = BufReader::new(read);
    let mut record = Vec::new();
    let mut error = None;
    let paths = std::iter::from_fn(|| {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        record.clear();
        match input.read_until(0, &mut record) {
            Ok(0) => None,
            Ok(_) => record
                .strip_suffix(&[0])
                .map(|bytes| arke_core::name::encode_path(Path::new(OsStr::from_bytes(bytes)))),
            Err(err) => {
                error = Some(err);
                None
            }
        }
    });
    let hits = arke_core::rank::hits_among(paths, query, false, limit, stat);
    let _ = child.kill();
    child.wait()?;
    error.map_or(Ok(hits), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::index_query::Clock;

    #[test]
    fn plocate_sees_file_names_not_search_operators() {
        let mut q = Query::parse("notes/report ext:txt", Clock::default());
        q.names = NameMatch::Exact;
        assert_eq!(pattern(&q), "*report*");
        q.names = NameMatch::Similar;
        assert_eq!(pattern(&q), "*r*e*p*o*r*t*");
        assert_eq!(pattern(&Query::parse("ext:txt", Clock::default())), "*.txt");
        assert_eq!(
            pattern(&Query::parse("'v[1]", Clock::default())),
            "*v\\[1\\]*"
        );
    }

    #[test]
    #[ignore = "needs plocate and its updatedb; uses a private database"]
    fn private_database_searches_newlines_filters_and_similar_names() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("files");
        fs::create_dir(&root).unwrap();
        let file = root.join("report\n1.txt");
        fs::write(&file, b"report").unwrap();
        fs::write(root.join("report.pdf"), b"pdf").unwrap();
        let db = tmp.path().join("private.db");
        let command = || {
            let mut c = Command::new("plocate");
            c.arg("--database").arg(&db);
            c
        };
        assert!(!can_query(command()));
        assert!(
            Command::new("updatedb")
                .arg("--database-root")
                .arg(&root)
                .arg("--output")
                .arg(&db)
                .args([
                    "--require-visibility",
                    "no",
                    "--prunepaths",
                    "",
                    "--prunefs",
                    ""
                ])
                .status()
                .unwrap()
                .success()
        );
        assert!(can_query(command()));
        for (text, names) in [
            ("report ext:txt", NameMatch::Exact),
            ("rprt ext:txt", NameMatch::Similar),
            ("ext:txt", NameMatch::Exact),
        ] {
            let q = Query {
                names,
                ..Query::parse(text, Clock::default())
            };
            let hits = search_with(command(), &q, 1, &AtomicBool::new(false), |p| {
                Some(Stat {
                    is_dir: false,
                    size: fs::metadata(p).ok()?.len(),
                    modified: None,
                    hidden: false,
                })
            })
            .unwrap();
            assert_eq!(
                hits.into_iter().map(|h| h.path).collect::<Vec<_>>(),
                [file.clone()]
            );
        }
    }
}
