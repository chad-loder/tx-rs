//! `--cwd` and `--exclude-cwd`: conversations by the directory they started
//! in.
//!
//! A conversation's directory is its main transcript's first recorded `cwd`;
//! a subagent goes with its conversation. Folder names decide what they can,
//! so most transcripts are never opened:
//!
//! - A folder whose name the glob's folder regex rejects cannot hold a match,
//!   and is skipped unlisted.
//! - A literal glob's folder regex stands for exactly the directories it
//!   names, provided no two directories share a folder name, so a matching
//!   folder is taken whole.
//! - Everything else (a wildcard or class, a name cut to [`NAME_MAX`] with a
//!   hash, a name that is not a converted path) is decided by reading the
//!   conversation's first `cwd`, once per conversation.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use regex::bytes::Regex as BytesRegex;
use unicode_normalization::UnicodeNormalization;

use crate::error::Result;
use crate::glob::{canonical_glob, folder_regex, is_literal, path_regex};
use crate::paths::{Env, NAME_MAX, join};

/// The directory beneath a conversation that holds its subagents.
pub const SUBAGENT_DIR: &str = "subagents";

/// Bytes read at a time while looking for the first `cwd`.
pub const CHUNK: usize = 1 << 16;

static CWD: LazyLock<BytesRegex> = LazyLock::new(|| {
    BytesRegex::new(r#"(?-u)"cwd"\s*:\s*"((?:[^"\\]|\\.)*)""#)
        .unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// A JSON string body, unescaped and in NFC.
fn decode(body: &[u8]) -> Option<String> {
    let mut quoted = Vec::with_capacity(body.len() + 2);
    quoted.push(b'"');
    quoted.extend_from_slice(body);
    quoted.push(b'"');
    let s: String = serde_json::from_slice(&quoted).ok()?;
    Some(s.nfc().collect())
}

/// The first `cwd` a transcript records, NFC, read only as far as it.
/// `None` when there is none, or it cannot be read or decoded.
#[must_use]
pub fn first_cwd(path: &str) -> Option<String> {
    let mut fh = File::open(path).ok()?;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let before = buf.len();
        (&mut fh).take(CHUNK as u64).read_to_end(&mut buf).ok()?;
        if buf.len() == before {
            return None;
        }
        if let Some(m) = CWD.captures(&buf) {
            return decode(m.get(1)?.as_bytes());
        }
        // Keep a tail long enough to hold a key split across chunks.
        if buf.len() > CHUNK {
            buf.drain(..buf.len() - CHUNK);
        }
    }
}

/// (project folder name, the conversation's main transcript) for `path`.
#[must_use]
pub fn folder_and_main(path: &str) -> (String, String) {
    let parts: Vec<&str> = path.split('/').collect();
    if let Some(i) = parts.iter().rposition(|p| *p == SUBAGENT_DIR)
        && i > 1
    {
        let folder_dir = parts[..i - 1].join("/");
        let main = join(&folder_dir, &format!("{}.jsonl", parts[i - 1]));
        return (parts[i - 2].to_owned(), main);
    }
    let folder = if parts.len() > 1 {
        parts[parts.len() - 2]
    } else {
        ""
    };
    (folder.to_owned(), path.to_owned())
}

/// Whether folder `name` is a converted path short enough to test.
#[must_use]
pub fn decidable(name: &str) -> bool {
    name.starts_with('-') && name.chars().count() <= NAME_MAX
}

#[derive(Debug)]
struct Glob {
    path: Regex,
    folder: Regex,
    literal: bool,
}

impl Glob {
    fn new(arg: &str, env: &impl Env) -> Result<Self> {
        let g = canonical_glob(arg, env)?;
        Ok(Self {
            path: path_regex(&g)?,
            folder: folder_regex(&g)?,
            literal: is_literal(&g),
        })
    }
}

/// Include and exclude globs over a conversation's starting directory.
#[derive(Debug, Default)]
pub struct CwdFilter {
    includes: Vec<Glob>,
    excludes: Vec<Glob>,
    cwd: HashMap<String, Option<String>>,
    read: usize,
}

impl CwdFilter {
    /// Compiles `includes` and `excludes`, each a `--cwd` glob.
    ///
    /// # Errors
    ///
    /// When a glob is relative and the working directory cannot be read, or
    /// its regex exceeds the `regex` crate's size limit.
    pub fn new<S: AsRef<str>>(includes: &[S], excludes: &[S], env: &impl Env) -> Result<Self> {
        let compile = |gs: &[S]| {
            gs.iter()
                .map(|g| Glob::new(g.as_ref(), env))
                .collect::<Result<Vec<_>>>()
        };
        Ok(Self {
            includes: compile(includes)?,
            excludes: compile(excludes)?,
            cwd: HashMap::new(),
            read: 0,
        })
    }

    /// Whether any include or exclude was given.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.includes.is_empty() || !self.excludes.is_empty()
    }

    /// How many transcripts have been opened for their first `cwd`.
    #[must_use]
    pub fn reads(&self) -> usize {
        self.read
    }

    /// Whether no transcript in folder `name` can be selected, from its name
    /// alone; such a folder need not be listed.
    #[must_use]
    pub fn prunable(&self, name: &str) -> bool {
        if !decidable(name) {
            return false;
        }
        if !self.includes.is_empty() && !self.includes.iter().any(|g| g.folder.is_match(name)) {
            return true;
        }
        self.excludes
            .iter()
            .any(|g| g.literal && g.folder.is_match(name))
    }

    fn launch(&mut self, main: &str, path: &str) -> Option<String> {
        let key = if Path::new(main).is_file() {
            main
        } else {
            path
        };
        if let Some(cwd) = self.cwd.get(key) {
            return cwd.clone();
        }
        self.read += 1;
        let cwd = first_cwd(key);
        self.cwd.insert(key.to_owned(), cwd.clone());
        cwd
    }

    fn test(&mut self, exclude: bool, k: usize, name: &str, main: &str, path: &str) -> bool {
        let g = if exclude {
            &self.excludes[k]
        } else {
            &self.includes[k]
        };
        if decidable(name) {
            if !g.folder.is_match(name) {
                return false;
            }
            if g.literal {
                return true;
            }
        }
        let rx = g.path.clone();
        self.launch(main, path).is_some_and(|cwd| rx.is_match(&cwd))
    }

    /// Whether transcript `path` belongs to a selected conversation.
    pub fn matches(&mut self, path: &str) -> bool {
        let (name, main) = folder_and_main(path);
        if !self.includes.is_empty()
            && !(0..self.includes.len()).any(|k| self.test(false, k, &name, &main, path))
        {
            return false;
        }
        !(0..self.excludes.len()).any(|k| self.test(true, k, &name, &main, path))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rstest::rstest;

    use super::*;
    use crate::paths::tests::env;
    use crate::paths::{canonical_path, sanitize_path};

    fn long_dir() -> String {
        format!("/srv/{}", "l".repeat(250))
    }

    fn user(cwd: &str) -> String {
        serde_json::json!({"type": "user", "message": "hi", "cwd": cwd}).to_string()
    }

    /// A transcript whose first `cwd` is `start_dir`, after `lead` lines.
    fn started_in(start_dir: &str, lead: &[&str]) -> String {
        let mut lines: Vec<String> = lead.iter().map(|&l| l.to_owned()).collect();
        lines.push(user(start_dir));
        lines.push(user("/elsewhere"));
        lines.join("\n") + "\n"
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    // Folders a.b and a-b collide; S3 has a subagent; `shared` is an override
    // name; one folder is cut and hashed; S7's main transcript is missing.
    fn layout(root: &Path) {
        write(root, "-srv-a-b/S1.jsonl", &started_in("/srv/a.b", &[]));
        write(root, "-srv-a-b/S2.jsonl", &started_in("/srv/a-b", &[]));
        write(root, "-srv-x-web/S3.jsonl", &started_in("/srv/x/web", &[]));
        write(
            root,
            "-srv-x-web/S3/subagents/agent-a.jsonl",
            &user("/srv/x/web/deep"),
        );
        write(root, "-srv-x-api/S4.jsonl", &started_in("/srv/x/api", &[]));
        write(root, "shared/S5.jsonl", &started_in("/srv/x/web", &[]));
        write(
            root,
            &format!("{}/S6.jsonl", sanitize_path(&long_dir())),
            &started_in(&long_dir(), &[]),
        );
        write(
            root,
            "-srv-gone/S7/subagents/agent-b.jsonl",
            &user("/srv/gone"),
        );
    }

    /// The transcripts the CLI's walk keeps under `filter`, sorted by name,
    /// pruning folders as it goes. `list` reads one directory and records
    /// each one it is asked for.
    fn walk(
        dir: &Path,
        filter: &mut CwdFilter,
        subagents: bool,
        list: &mut dyn FnMut(&Path) -> Vec<(String, bool)>,
        out: &mut Vec<String>,
    ) {
        for (name, is_dir) in list(dir) {
            let path = dir.join(&name);
            if is_dir {
                if !(filter.is_active() && filter.prunable(&name)) {
                    walk(&path, filter, subagents, list, out);
                }
                continue;
            }
            let path = path.to_str().unwrap();
            let jsonl = Path::new(&name).extension().is_some_and(|e| e == "jsonl");
            if !jsonl || (filter.is_active() && !filter.matches(path)) {
                continue;
            }
            if !subagents && path.split('/').any(|p| p == SUBAGENT_DIR) {
                continue;
            }
            out.push(name);
        }
    }

    fn files(
        root: &Path,
        filter: &mut CwdFilter,
        subagents: bool,
        listed: &mut Vec<String>,
    ) -> Vec<String> {
        let mut list = |dir: &Path| {
            listed.push(dir.file_name().unwrap().to_str().unwrap().to_owned());
            fs::read_dir(dir)
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    (
                        e.file_name().into_string().unwrap(),
                        e.file_type().unwrap().is_dir(),
                    )
                })
                .collect()
        };
        let mut out = Vec::new();
        walk(root, filter, subagents, &mut list, &mut out);
        out.sort();
        out
    }

    fn filter(includes: &[&str], excludes: &[&str]) -> CwdFilter {
        CwdFilter::new(includes, excludes, &env(&[])).unwrap()
    }

    // --- first_cwd ---

    #[test]
    fn first_cwd_skips_bookkeeping_and_takes_the_first() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        fs::write(
            &p,
            started_in("/srv/app", &[r#"{"type": "mode", "mode": "normal"}"#]),
        )
        .unwrap();
        assert_eq!(first_cwd(p.to_str().unwrap()).as_deref(), Some("/srv/app"));
    }

    #[test]
    fn first_cwd_unescapes_and_normalizes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        fs::write(
            &p,
            concat!(r#"{"cwd": "C:\\x \"q\" cafe"#, "\x5cu0301", "\"}\n"),
        )
        .unwrap();
        assert_eq!(
            first_cwd(p.to_str().unwrap()).as_deref(),
            Some("C:\\x \"q\" caf\u{e9}")
        );
    }

    #[test]
    fn first_cwd_past_and_across_a_chunk_boundary() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        let pad = serde_json::json!({"type": "user", "message": "x".repeat(CHUNK * 2)});
        fs::write(&p, format!("{pad}\n{{\"cwd\": \"/deep\"}}\n")).unwrap();
        assert_eq!(first_cwd(p.to_str().unwrap()).as_deref(), Some("/deep"));
        let mut head = b"{\"pad\":\"".to_vec();
        head.extend(std::iter::repeat_n(b'y', CHUNK - 12));
        head.extend_from_slice(b"\",\"cwd\":\"/split\"}\n");
        let key = head.windows(5).position(|w| w == b"\"cwd\"").unwrap();
        let val = head.windows(6).position(|w| w == b"/split").unwrap();
        assert!(key < CHUNK && CHUNK < val, "the key straddles the boundary");
        fs::write(&p, &head).unwrap();
        assert_eq!(first_cwd(p.to_str().unwrap()).as_deref(), Some("/split"));
    }

    #[rstest]
    #[case::absent(b"{\"type\":\"mode\"}\n")]
    #[case::escape_json_lacks(b"{\"cwd\":\"\\x\"}\n")]
    fn first_cwd_none_when_absent_or_malformed(#[case] content: &[u8]) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        fs::write(&p, content).unwrap();
        assert_eq!(first_cwd(p.to_str().unwrap()), None);
    }

    #[test]
    fn first_cwd_none_when_unreadable() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            first_cwd(d.path().join("missing.jsonl").to_str().unwrap()),
            None
        );
    }

    #[test]
    fn first_cwd_ignores_a_cwd_inside_a_string() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        let fake = serde_json::json!({"text": "echo {\"cwd\":\"/fake\"}"});
        fs::write(&p, format!("{fake}\n{{\"cwd\": \"/real\"}}\n")).unwrap();
        assert_eq!(first_cwd(p.to_str().unwrap()).as_deref(), Some("/real"));
    }

    // --- folder_and_main, decidable ---

    #[rstest]
    #[case("/p/-srv-app/S.jsonl", ("-srv-app", "/p/-srv-app/S.jsonl"))]
    #[case("/p/-srv-app/S/subagents/agent-1.jsonl", ("-srv-app", "/p/-srv-app/S.jsonl"))]
    #[case("subagents/agent-1.jsonl", ("subagents", "subagents/agent-1.jsonl"))]
    #[case("t.jsonl", ("", "t.jsonl"))]
    fn folder_and_main_cases(#[case] path: &str, #[case] want: (&str, &str)) {
        let (folder, main) = folder_and_main(path);
        assert_eq!((folder.as_str(), main.as_str()), want);
    }

    #[rstest]
    #[case("-srv-app", true)]
    #[case::override_name("shared", false)]
    #[case::cut_and_hashed(&format!("-{}", "a".repeat(NAME_MAX)), false)]
    fn decidable_cases(#[case] name: &str, #[case] want: bool) {
        assert_eq!(decidable(name), want);
    }

    // --- CwdFilter ---

    #[test]
    fn empty_filter_is_inactive() {
        assert!(!filter(&[], &[]).is_active());
        assert!(filter(&[], &["/x"]).is_active());
    }

    #[rstest]
    #[case::no_include_can_match(&["/srv/app"], &[], "-srv-api", true)]
    #[case(&["/srv/app"], &[], "-srv-app-web", false)]
    #[case(&["/srv/*"], &[], "-srv-api", false)]
    #[case::literal_exclude_takes_folder(&[], &["/srv/app"], "-srv-app", true)]
    #[case::wildcard_exclude_needs_read(&[], &["/srv/*"], "-srv-app", false)]
    #[case(&[], &["/srv/app"], "-srv-api", false)]
    #[case::override_never_by_name(&["/srv/app"], &[], "shared", false)]
    fn prunable(
        #[case] includes: &[&str],
        #[case] excludes: &[&str],
        #[case] name: &str,
        #[case] want: bool,
    ) {
        assert_eq!(filter(includes, excludes).prunable(name), want);
    }

    #[rstest]
    #[case::literal_takes_collided_folder(&["/srv/a.b"], &[], &["S1.jsonl", "S2.jsonl"])]
    #[case::wildcard_reads_a_b_from_a_b(&["/srv/?.b"], &[], &["S1.jsonl"])]
    #[case::wildcard(&["/srv/*/web"], &[], &["S3.jsonl", "S5.jsonl", "agent-a.jsonl"])]
    #[case::orphan_subagent_uses_its_own(&["/srv/g*"], &[], &["agent-b.jsonl"])]
    #[case::hashed_folder_by_read(&["{long}"], &[], &["S6.jsonl"])]
    #[case::exclude_by_name(&["/srv/x"], &["/srv/x/api"], &["S3.jsonl", "S5.jsonl", "agent-a.jsonl"])]
    #[case::exclude_by_read(&["/srv/x"], &["/srv/*/web"], &["S4.jsonl"])]
    #[case::exclude_only(&[], &["/srv"], &[])]
    fn selects(#[case] includes: &[&str], #[case] excludes: &[&str], #[case] want: &[&str]) {
        let d = tempfile::tempdir().unwrap();
        layout(d.path());
        let long = long_dir();
        let includes: Vec<&str> = includes
            .iter()
            .map(|&g| if g == "{long}" { long.as_str() } else { g })
            .collect();
        let got = files(
            d.path(),
            &mut filter(&includes, excludes),
            true,
            &mut Vec::new(),
        );
        assert_eq!(got, want);
    }

    #[rstest]
    #[case::literal_reads_only_undecidable("/srv/x/web", 2)]
    #[case::wildcard_once_per_conversation("/srv/*/web", 3)]
    fn reads_only_what_names_cannot_decide(#[case] glob: &str, #[case] reads: usize) {
        let d = tempfile::tempdir().unwrap();
        layout(d.path());
        let mut f = filter(&[glob], &[]);
        files(d.path(), &mut f, true, &mut Vec::new());
        assert_eq!(f.reads(), reads);
    }

    /// A real directory `work/app` and folders for it, its child, a sibling
    /// sharing its prefix, an unrelated directory and an override name, each
    /// with a main transcript and a subagent. Returns (projects root, work
    /// dir, folder name).
    fn app_tree(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
        let work = tmp.join("work");
        fs::create_dir_all(work.join("app/web")).unwrap();
        let s =
            sanitize_path(&canonical_path(work.join("app").to_str().unwrap(), &env(&[])).unwrap());
        let root = tmp.join("projects");
        let folders = [
            ("app", s.clone()),
            ("child", format!("{s}-web")),
            ("sibling", format!("{s}le")),
            ("other", "-srv-app".to_owned()),
            ("override", "shared".to_owned()),
        ];
        for (key, folder) in &folders {
            write(&root, &format!("{folder}/{key}.jsonl"), &user("/work"));
            write(
                &root,
                &format!("{folder}/{key}/subagents/agent-{key}.jsonl"),
                &user("/work"),
            );
        }
        (root, work, s)
    }

    #[test]
    fn keeps_dir_and_descendants_with_subagents() {
        let d = tempfile::tempdir().unwrap();
        let (root, work, _) = app_tree(d.path());
        let mut f = filter(&[work.join("app").to_str().unwrap()], &[]);
        let got = files(&root, &mut f, true, &mut Vec::new());
        assert_eq!(
            got,
            [
                "agent-app.jsonl",
                "agent-child.jsonl",
                "app.jsonl",
                "child.jsonl"
            ]
        );
    }

    #[test]
    fn never_lists_a_folder_that_cannot_match() {
        let d = tempfile::tempdir().unwrap();
        let (root, work, s) = app_tree(d.path());
        let mut f = filter(&[work.join("app").to_str().unwrap()], &[]);
        let mut listed = Vec::new();
        files(&root, &mut f, false, &mut listed);
        assert!(listed.contains(&s));
        assert!(!listed.iter().any(|n| n == "-srv-app"));
        assert!(!listed.contains(&format!("{s}le")));
    }

    #[test]
    fn root_glob_keeps_every_folder() {
        let f = filter(&["/"], &[]);
        assert!(!["-", "-srv-app", "shared"].iter().any(|n| f.prunable(n)));
    }

    #[test]
    fn hashed_folder_names_are_never_pruned() {
        let long_dir = format!("/srv/{}", "d".repeat(250));
        let f = filter(&[&long_dir], &[]);
        assert!(
            !f.prunable(&sanitize_path(&long_dir)),
            "cut and hashed: read instead"
        );
        assert!(!f.prunable(&sanitize_path(&format!("{long_dir}/x"))));
        assert!(f.prunable(&format!("-srv-{}", "e".repeat(40))));
    }

    #[test]
    fn transcript_without_a_cwd_is_never_included() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "shared/S.jsonl",
            "{\"type\": \"mode\", \"mode\": \"normal\"}\n",
        );
        let none = files(
            d.path(),
            &mut filter(&["/srv/*"], &[]),
            false,
            &mut Vec::new(),
        );
        assert_eq!(none, Vec::<String>::new());
        let kept = files(
            d.path(),
            &mut filter(&[], &["/srv/*"]),
            false,
            &mut Vec::new(),
        );
        assert_eq!(kept, ["S.jsonl"]);
    }
}
