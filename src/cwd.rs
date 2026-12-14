//! `--cwd` and `--exclude-cwd`: conversations by the directory they started
//! in.
//!
//! Each harness says where its conversations started (its
//! [`crate::harness::Launch`]), which may be several directories;
//! what it says is read once and kept. A harness that names a transcript's
//! folder for that directory lets the name decide what it can, so most
//! transcripts are never opened:
//!
//! - A folder whose name the glob's folder regex rejects cannot hold a match,
//!   and is skipped unlisted.
//! - A literal glob's folder regex stands for exactly the directories it
//!   names, provided no two directories share a folder name, so a matching
//!   folder is taken whole.
//! - Everything else (a wildcard or class, or a name that is not a converted
//!   path) is decided by where the harness says the conversation started.

use std::collections::HashMap;

use regex::Regex;

use crate::error::Result;
use crate::glob::{PathGlob, canonical_globs, is_literal};
use crate::harness::{self, Harness, Source, Started};
use crate::paths::{Env, LocalPath, RecordedPath};

#[derive(Debug)]
struct Glob {
    path: PathGlob,
    /// The folder names it can select, for each harness that names folders
    /// for directories.
    folders: HashMap<&'static str, Regex>,
    literal: bool,
}

impl Glob {
    fn new(g: &str) -> Result<Self> {
        let folders = harness::ALL
            .iter()
            .filter_map(|h| Some((h.name, h.launch.folders.as_ref()?)))
            .map(|(name, folders)| Ok((name, (folders.names)(g)?)))
            .collect::<Result<_>>()?;
        Ok(Self {
            path: PathGlob::new(g)?,
            folders,
            literal: is_literal(g),
        })
    }

    /// Whether a folder `harness` named `name` for a directory can hold a
    /// conversation this selects.
    fn admits(&self, harness: &Harness, name: &str) -> bool {
        self.folders[harness.name].is_match(name)
    }
}

/// The harness that named a folder `name` for the directory its conversations
/// started in, if the name can decide a glob.
fn namer(name: &str) -> Option<&'static Harness> {
    harness::ALL.into_iter().find(|h| decides(h, name))
}

/// Whether `name` is a folder name of `harness`'s that can decide a glob.
fn decides(harness: &Harness, name: &str) -> bool {
    harness
        .launch
        .folders
        .as_ref()
        .is_some_and(|f| (f.decides)(name))
}

/// What a harness's record of where its conversations started lists: each
/// conversation's directories, by its key there.
type Listed = HashMap<String, Vec<RecordedPath>>;

/// Include and exclude globs over a conversation's starting directory.
#[derive(Debug, Default)]
pub struct CwdFilter {
    includes: Vec<Glob>,
    excludes: Vec<Glob>,
    /// Each record read, by where it is.
    read: HashMap<LocalPath, Listed>,
}

impl CwdFilter {
    /// Compiles `includes` and `excludes`, each a `--cwd` glob.
    ///
    /// # Errors
    ///
    /// When a glob is relative and the working directory cannot be read, or
    /// its regex exceeds the `regex` crate's size limit.
    pub fn new<S: AsRef<str>>(includes: &[S], excludes: &[S], env: &impl Env) -> Result<Self> {
        // Any form of a directory selects it, as any include or exclude does.
        let compile = |gs: &[S]| -> Result<Vec<Glob>> {
            let mut out = Vec::new();
            for g in gs {
                for form in canonical_globs(g.as_ref(), env)? {
                    out.push(Glob::new(&form)?);
                }
            }
            Ok(out)
        };
        Ok(Self {
            includes: compile(includes)?,
            excludes: compile(excludes)?,
            read: HashMap::new(),
        })
    }

    /// Whether any include or exclude was given.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.includes.is_empty() || !self.excludes.is_empty()
    }

    /// How many records of where conversations started have been read.
    #[must_use]
    pub fn reads(&self) -> usize {
        self.read.len()
    }

    /// Whether no transcript in folder `name` can be selected, from its name
    /// alone; such a folder need not be listed. `known` is the harness that
    /// keeps the folder, when the place it is in tells.
    #[must_use]
    pub fn prunable(&self, known: Option<&'static Harness>, name: &str) -> bool {
        let namer = known.map_or_else(|| namer(name), |h| decides(h, name).then_some(h));
        let Some(harness) = namer else {
            return false;
        };
        let admits = |g: &Glob| g.admits(harness, name);
        if !self.includes.is_empty() && !self.includes.iter().any(admits) {
            return true;
        }
        self.excludes.iter().any(|g| g.literal && admits(g))
    }

    /// Whether transcript `path` belongs to a selected conversation.
    pub fn matches(&mut self, source: &Source) -> bool {
        let Self {
            includes,
            excludes,
            read,
        } = self;
        let (harness, path) = (source.harness, source.path.as_str());
        let launch = &harness.launch;
        let folder = launch
            .folders
            .as_ref()
            .map(|f| (f.of)(path))
            .filter(|name| decides(harness, name));
        let mut started: Option<Vec<RecordedPath>> = None;
        let mut selects = |g: &Glob| {
            if let Some(name) = &folder {
                if !g.admits(harness, name) {
                    return false;
                }
                if g.literal {
                    return true;
                }
            }
            started
                .get_or_insert_with(|| directories(read, source))
                .iter()
                .any(|dir| g.path.is_match(dir))
        };
        (includes.is_empty() || includes.iter().any(&mut selects))
            && !excludes.iter().any(&mut selects)
    }
}

/// The directories the conversation of `source` started in, as its harness
/// tells; none when nothing says. `read` keeps each record read.
fn directories(read: &mut HashMap<LocalPath, Listed>, source: &Source) -> Vec<RecordedPath> {
    match source.harness.launch.started {
        Started::Itself => source.opening().started.iter().cloned().collect(),
        Started::Recorded { entry, read: list } => {
            let Some((place, key)) = entry(&source.path) else {
                return Vec::new();
            };
            read.entry(place)
                .or_insert_with_key(list)
                .get(&key)
                .cloned()
                .unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use rstest::rstest;

    use super::*;
    use crate::harness::claude::SUBAGENT_DIR;
    use crate::harness::claude::layout::sanitize_path;
    use crate::paths::canonical_path;
    use crate::paths::tests::{at, env};

    /// An absolute path, or the folder name of one, as it is on this
    /// machine: on Windows `/x` is `C:/x` and `-x` is `C--x`.
    fn here(text: &str) -> String {
        match text.as_bytes().first() {
            Some(b'/') if cfg!(windows) => format!("C:{text}"),
            Some(b'-') if cfg!(windows) => format!("C-{text}"),
            _ => text.to_owned(),
        }
    }

    fn long_dir() -> String {
        here(&format!("/srv/{}", "l".repeat(250)))
    }

    fn user(cwd: &str) -> String {
        serde_json::json!({"type": "user", "message": "hi", "cwd": here(cwd)}).to_string()
    }

    /// A transcript whose first `cwd` is `start_dir`, after `lead` lines.
    fn started_in(start_dir: &str, lead: &[&str]) -> String {
        let mut lines: Vec<String> = lead.iter().map(|&l| l.to_owned()).collect();
        lines.push(user(start_dir));
        lines.push(user("/elsewhere"));
        lines.join("\n") + "\n"
    }

    fn write(root: &Path, rel: &str, content: &str) {
        let p = root.join(here(rel));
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
                if !(filter.is_active() && filter.prunable(None, &name)) {
                    walk(&path, filter, subagents, list, out);
                }
                continue;
            }
            let path = path.to_str().unwrap();
            let jsonl = Path::new(&name).extension().is_some_and(|e| e == "jsonl");
            if !jsonl || (filter.is_active() && !filter.matches(&Source::named(at(path)))) {
                continue;
            }
            if !subagents && path.split(['/', '\\']).any(|p| p == SUBAGENT_DIR) {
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
        let here = |globs: &[&str]| -> Vec<String> { globs.iter().map(|g| here(g)).collect() };
        CwdFilter::new(&here(includes), &here(excludes), &env(&[])).unwrap()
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
        assert_eq!(filter(includes, excludes).prunable(None, &here(name)), want);
    }

    #[rstest]
    #[case::literal_takes_collided_folder(&["/srv/a.b"], &[], &["S1.jsonl", "S2.jsonl"])]
    #[case::wildcard_reads_a_b_from_a_b(&["/srv/?.b"], &[], &["S1.jsonl"])]
    #[case::wildcard(&["/srv/*/web"], &[], &["S3.jsonl", "S5.jsonl", "agent-a.jsonl"])]
    #[case::orphan_subagent_uses_its_own(&["/srv/g*"], &[], &["agent-b.jsonl"])]
    #[case::hashed_folder_by_read(&["{long}"], &[], &["S6.jsonl"])]
    #[case::exclude_by_name(&["/srv/x"], &["/srv/x/api"], &["S3.jsonl", "S5.jsonl", "agent-a.jsonl"])]
    #[case::exclude_by_read(&["/srv/x"], &["/srv/*/web"], &["S4.jsonl"])]
    #[case::trailing_slash(&["/srv/x/web/"], &[], &["S3.jsonl", "S5.jsonl", "agent-a.jsonl"])]
    #[case::exclude_trailing_slash(&["/srv/x"], &["/srv/x/web/"], &["S4.jsonl"])]
    #[case::only_beneath(&["/srv/x/web/**"], &[], &[])]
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
        let app = canonical_path(work.join("app").to_str().unwrap(), &env(&[])).unwrap();
        let s = sanitize_path(app.as_str());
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
        assert!(!listed.contains(&here("-srv-app")));
        assert!(!listed.contains(&format!("{s}le")));
    }

    #[test]
    fn root_glob_keeps_every_folder() {
        let f = filter(&["/"], &[]);
        assert!(
            !["-", "-srv-app", "shared"]
                .iter()
                .any(|n| f.prunable(None, &here(n)))
        );
    }

    #[test]
    fn hashed_folder_names_are_never_pruned() {
        let long_dir = here(&format!("/srv/{}", "d".repeat(250)));
        let f = filter(&[&long_dir], &[]);
        assert!(
            !f.prunable(None, &sanitize_path(&long_dir)),
            "cut and hashed: read instead"
        );
        assert!(!f.prunable(None, &sanitize_path(&format!("{long_dir}/x"))));
        assert!(f.prunable(None, &here(&format!("-srv-{}", "e".repeat(40)))));
    }

    #[test]
    fn a_folder_is_pruned_by_the_naming_of_the_harness_that_keeps_it() {
        let f = filter(&["/srv/app"], &[]);
        let name = here("-srv-other");
        assert!(f.prunable(None, &name));
        assert!(f.prunable(Some(&harness::claude::HARNESS), &name));
        assert!(!f.prunable(Some(&harness::antigravity::HARNESS), &name));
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
