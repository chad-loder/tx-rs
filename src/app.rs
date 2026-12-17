//! One run: options checked against each other in a fixed order, the first
//! conflict reported, then the subcommand.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Map, Value};

use crate::bounds;
use crate::cli::args::{Args, Format, VERBS};
use crate::context::{self, Style};
use crate::cwd::CwdFilter;
use crate::encode::quote;
use crate::error::{Error, Result};
use crate::harness::{self, Harness, Root, Source};
use crate::kinds;
use crate::paths::Env;
use crate::pattern::{self, Patterns};
use crate::render::{self, Line, Output, Row};
use crate::scan::Prefilters;
use crate::search::{self, Found, Mode, Scan, SessionFilter};
use crate::tools;
use crate::toon;
use crate::verbs::{self, Query, Verb};

/// Subcommands that total tool use rather than search text.
const TOOLING: &[&str] = &["stats", "reads", "errors", "denied"];

/// The world a run reads: environment, clock and zone.
pub struct World<'a, E: Env> {
    /// Environment variables.
    pub env: &'a E,
    /// The current instant.
    pub now: Timestamp,
    /// The zone plain output shows times in.
    pub local: TimeZone,
    /// `-j` when not given.
    pub jobs: usize,
}

/// Runs the subcommand `a` names, reading piped citations from `input`,
/// writing results to `out` and notes to `err`; returns the exit status, 0
/// on hits and 1 on none.
///
/// # Errors
///
/// A usage error, printed by the caller as `tx: <message>` with status 2.
pub fn main<E: Env>(
    mut a: Args,
    w: &World<'_, E>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let sub = a.sub.clone();
    let sub = sub.as_str();
    if let Some(c) = a.context {
        a.after = c;
        a.before = c;
    }
    if (a.after != 0 || a.before != 0)
        && a.after >= 0
        && a.before >= 0
        && (TOOLING.contains(&sub) || matches!(sub, "when" | "files" | "span"))
    {
        return usage(format!("-A/-B/-C do not apply to {sub}"));
    }
    if a.after < 0 || a.before < 0 {
        return usage("-A/-B/-C take a non-negative count");
    }
    if a.by.iter().any(|b| b != "transcript") && !matches!(sub, "stats" | "denied") {
        return usage("--by applies to stats and denied");
    }
    let verb_name = if sub == "when" { "heard" } else { sub };
    for (i, v) in VERBS.iter().enumerate() {
        if (!a.more[i].is_empty() || !a.fewer[i].is_empty()) && verb_name != *v {
            let also = if *v == "heard" { " and when" } else { "" };
            return usage(format!("--{v}/--exclude-{v} apply to {v}{also}"));
        }
    }
    if a.no_attachments && verb_name != "heard" {
        return usage("--no-attachments applies to heard and when");
    }
    let (since, until) = bounds::resolve(a.since.as_deref(), a.until.as_deref(), w.now, &w.local)?;
    if !since.is_empty() && !until.is_empty() && since > until {
        return usage("--since is after --until");
    }
    if a.lo < 0 || a.hi < 0 {
        return usage("--from-line/--to-line take a non-negative line number");
    }
    if a.lo != 0 && a.hi != 0 && a.lo > a.hi {
        return usage("--from-line is past --to-line");
    }
    let machine = a.format != Format::Plain;
    let width = if machine {
        1 << 30
    } else {
        usize::try_from(a.width).unwrap_or(0)
    };
    let tslen = if a.time { 19 } else { 10 };
    if sub == "stats" && !a.pos.is_empty() {
        let mut roots = std::mem::take(&mut a.pos);
        roots.extend(a.root.take().unwrap_or_default());
        a.root = Some(roots);
    }
    let mut harnesses = harnesses(&a)?;
    if a.this_session {
        let (harness, id) = this_session(&harnesses, w.env)?;
        // Its own harness's transcripts are the only ones that can be it.
        harnesses = vec![harness];
        a.session.push(id);
    }
    let roots = roots(&a, &harnesses, w.env);
    let filters = build_filters(&mut a, w.env)?;
    let ctx = Ctx {
        a: &a,
        w,
        roots: &roots,
        harnesses: &harnesses,
        session: &filters.session,
        cwd: RefCell::new(filters.cwd),
        width,
        tslen,
        since: &since,
        until: &until,
    };
    match sub {
        "files" => {
            let mut found = ctx.discover()?;
            found.sort_by(|a, b| a.path.as_str().cmp(b.path.as_str()));
            for p in &found {
                writeln!(out, "{}", p.path).map_err(write_err)?;
            }
            Ok(u8::from(found.is_empty()))
        }
        "stats" | "reads" | "errors" | "denied" => tooling(&ctx, filters.tools.as_ref(), out, err),
        "cite" if !a.pos.is_empty() => ctx.cite_all(input, out, err),
        "records" => {
            if a.pos.len() > 2 {
                return usage("records takes a KIND and a REGEX; quote a pattern that has spaces");
            }
            ctx.records(out, err)
        }
        _ => {
            let (includes, fewer) = verb_patterns(&a, verb_name, filters.tools.is_some())?;
            if sub == "span" {
                let target = a.pos.first().map_or("", String::as_str);
                return ctx.span(target, filters.tools.as_ref(), out, err);
            }
            ctx.search(&includes, fewer, filters.tools, out, err)
        }
    }
}

/// A search verb's include patterns, its positional first, and its
/// excludes.
fn verb_patterns<'a>(
    a: &'a Args,
    verb_name: &str,
    tools: bool,
) -> Result<(Vec<String>, &'a [String])> {
    let sub = a.sub.as_str();
    if a.pos.len() > 1 {
        return usage(format!(
            "{sub} takes one argument; quote a pattern that has spaces"
        ));
    }
    let (more, fewer): (&[String], &[String]) = match VERBS.iter().position(|v| *v == verb_name) {
        Some(i) => (&a.more[i], &a.fewer[i]),
        None => (&[], &[]),
    };
    let calls = Verb::of(sub).is_some_and(Verb::is_call);
    let bare = !more.is_empty() || !fewer.is_empty() || (tools && calls);
    let Some(arg) = a.pos.first().cloned().or_else(|| bare.then(String::new)) else {
        let what = match sub {
            "cite" => "FILE:LINE",
            "span" => "[FILE:]LO-HI",
            _ => "a REGEX",
        };
        return usage(format!("{sub} needs {what}"));
    };
    let mut includes: Vec<String> = Vec::new();
    if !arg.is_empty() {
        includes.push(arg);
    }
    includes.extend(more.iter().cloned());
    Ok((includes, fewer))
}

fn usage<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::usage(msg))
}

fn write_err(e: io::Error) -> Error {
    Error::Io {
        path: "<stdout>".into(),
        source: e,
    }
}

/// The harnesses `--harness` names; every one when it names none.
fn harnesses(a: &Args) -> Result<Vec<&'static Harness>> {
    if a.harness.is_empty() {
        return Ok(harness::ALL.to_vec());
    }
    a.harness
        .iter()
        .map(|name| {
            harness::named(name).ok_or_else(|| {
                Error::usage(format!(
                    "harness {}: not one of {}",
                    quote(name),
                    harness::names()
                ))
            })
        })
        .collect()
}

/// Where transcripts are looked for: each `--root`; else `TX_ROOT`; else
/// where each of `harnesses` keeps its own. In a place the user names, each
/// transcript says whose it is.
fn roots(a: &Args, harnesses: &[&'static Harness], env: &impl Env) -> Vec<Root> {
    let named = a.root.clone().or_else(|| Some(vec![env.var("TX_ROOT")?]));
    if let Some(paths) = named {
        let harness = None;
        return paths
            .into_iter()
            .map(|path| Root { path, harness })
            .collect();
    }
    harnesses
        .iter()
        .flat_map(|&h| {
            (h.roots)(env).into_iter().map(move |path| Root {
                path,
                harness: Some(h),
            })
        })
        .collect()
}

struct Filters {
    session: SessionFilter,
    tools: Option<verbs::NameFilter>,
    cwd: Option<CwdFilter>,
}

/// The filter options' values as filters, after the checks on where they
/// apply.
fn build_filters(a: &mut Args, env: &impl Env) -> Result<Filters> {
    let sub = a.sub.as_str();
    let takes_tool = TOOLING.contains(&sub) || matches!(sub, "ran" | "called" | "span");
    if (!a.tool.is_empty() || !a.exclude_tool.is_empty()) && !takes_tool {
        return usage(
            "--tool/--exclude-tool apply to called, ran, span, stats, reads, errors and denied",
        );
    }
    if !a.exclude_path.is_empty() && sub != "reads" {
        return usage("--exclude-path applies to reads");
    }
    let given: &[String] = if sub == "reads" { &a.pos } else { &[] };
    for (vals, twin) in [
        (given, "--exclude-path"),
        (&a.tool[..], "--exclude-tool"),
        (&a.session[..], "--exclude-session"),
        (&a.cwd[..], "--exclude-cwd"),
    ] {
        if let Some(bang) = vals.iter().find_map(|v| v.strip_prefix('!')) {
            return usage(format!(
                "to exclude {}, use {twin} {}",
                quote(bang),
                quote(bang)
            ));
        }
    }
    let tools = verbs::tool_filter(&a.tool, &a.exclude_tool)?;
    let cwd = CwdFilter::new(&a.cwd, &a.exclude_cwd, env)?;
    Ok(Filters {
        session: search::session_filter(&a.session, &a.exclude_session),
        tools: tools.is_active().then_some(tools),
        cwd: cwd.is_active().then_some(cwd),
    })
}

/// The session `--this-session` means: the one tx runs in, of one of
/// `harnesses`.
///
/// # Errors
///
/// When tx runs in no session of theirs, or in more than one: an agent
/// started from another's session is in both, and only `--harness` says
/// which is meant.
fn this_session(
    harnesses: &[&'static Harness],
    env: &impl Env,
) -> Result<(&'static Harness, String)> {
    let mut here = harness::here(env);
    here.retain(|(h, _)| harnesses.contains(h));
    if here.len() > 1 {
        let names: Vec<&str> = here.iter().map(|(h, _)| h.name).collect();
        return usage(format!(
            "--this-session: tx runs inside a session of each of {}; say which with --harness",
            names.join(", ")
        ));
    }
    here.pop().map_or_else(
        || {
            let vars: Vec<&str> = harnesses.iter().map(|h| h.session_var).collect();
            usage(format!(
                "--this-session works only inside an agent's session; none of {} is set",
                vars.join(", ")
            ))
        },
        Ok,
    )
}

struct Ctx<'a, E: Env> {
    a: &'a Args,
    w: &'a World<'a, E>,
    roots: &'a [Root],
    /// The harnesses whose transcripts are kept.
    harnesses: &'a [&'static Harness],
    session: &'a SessionFilter,
    cwd: RefCell<Option<CwdFilter>>,
    width: usize,
    tslen: usize,
    since: &'a str,
    until: &'a str,
}

impl<E: Env> Ctx<'_, E> {
    fn discover(&self) -> Result<Vec<Source>> {
        let mut cwd = self.cwd.borrow_mut();
        let mut files = search::discover(
            self.roots,
            self.session,
            self.a.subagents,
            cwd.as_mut(),
            self.w.env,
        )?;
        files.retain(|f| self.harnesses.contains(&f.harness));
        Ok(files)
    }

    /// Every hit for `mode` across the roots; none, with a note on `err`,
    /// when the roots hold no transcript.
    fn run(
        &self,
        mode: Mode,
        query: &Query,
        pre: &Prefilters,
        tslen: usize,
        err: &mut dyn Write,
    ) -> Result<Vec<Found>> {
        let files = self.discover()?;
        if files.is_empty() {
            let msg = search::no_transcripts(self.roots, self.session);
            writeln!(err, "tx: {msg}").map_err(write_err)?;
            return Ok(Vec::new());
        }
        let labels = search::labels(&files);
        let pending = search::pending_here(&files, &harness::here(self.w.env));
        let scan = Scan {
            mode,
            query,
            pre,
            width: self.width,
            lo: u64::try_from(self.a.lo).unwrap_or(0),
            hi: u64::try_from(self.a.hi).unwrap_or(0),
            tslen,
            since: self.since,
            until: self.until,
            format: self.a.format,
            local: &self.w.local,
            labels: &labels,
            pending: &pending,
        };
        let jobs = usize::try_from(self.a.jobs).unwrap_or(1);
        Ok(scan.run(&files, if jobs == 0 { self.w.jobs } else { jobs }))
    }

    fn search(
        &self,
        includes: &[String],
        fewer: &[String],
        tools: Option<verbs::NameFilter>,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<u8> {
        let a = self.a;
        let compile = |ps: &[String]| -> Result<Vec<_>> {
            ps.iter().map(|p| pattern::compile(p, a.word)).collect()
        };
        let query = Query {
            patterns: Patterns {
                includes: compile(includes)?,
                excludes: compile(fewer)?,
            },
            tools,
            attachments: !a.no_attachments,
            kinds: None,
        };
        let verb = Verb::of(&a.sub).unwrap_or(Verb::Heard);
        let named = pattern::prefilter_all(includes);
        let pre = Prefilters::new(|h| {
            let mut literals = named.clone();
            if literals.is_none() && includes.is_empty() && verb.is_call() {
                literals = Some(vec![h.lines.call.to_vec()]);
            }
            // A file kept outside a transcript can match what its line does
            // not.
            if let (Some(literals), Verb::Heard, true) = (&mut literals, verb, query.attachments) {
                literals.extend(h.lines.attached.map(<[u8]>::to_vec));
            }
            literals
        })?;
        if a.sub == "when" {
            let hits = self.run(Mode::When, &query, &pre, 10, err)?;
            let mut days: BTreeMap<String, usize> = BTreeMap::new();
            for f in &hits {
                if let Found::Key(d) = f {
                    *days.entry(d.clone()).or_default() += 1;
                }
            }
            for (d, n) in &days {
                writeln!(out, "{n:7} {d}").map_err(write_err)?;
            }
            return Ok(u8::from(hits.is_empty()));
        }
        let hits = self.run(Mode::Verb(verb), &query, &pre, self.tslen, err)?;
        let mut lines = render::dedupe_echo(sorted_rows(hits), ECHO_WINDOW);
        let mut refine = String::from("--this-session or -s <id>, --from-line/--to-line");
        if !a.word {
            refine.push_str(", -w");
        }
        if a.after != 0 || a.before != 0 {
            lines = render::dedupe_echo(self.with_context(&lines)?, ECHO_WINDOW);
            refine.insert_str(0, "-C 0, ");
        }
        self.emit(&lines, &refine, out, err)?;
        Ok(u8::from(lines.is_empty()))
    }

    fn style(&self) -> Style<'_> {
        Style {
            width: self.width,
            tslen: self.tslen,
            format: self.a.format,
            local: &self.w.local,
        }
    }

    fn count(n: i64) -> u64 {
        u64::try_from(n).unwrap_or(0)
    }

    fn with_context(&self, lines: &[Line]) -> Result<Vec<Line>> {
        let paths = context::label_paths(&self.discover()?);
        Ok(context::with_context(
            lines,
            Self::count(self.a.before),
            Self::count(self.a.after),
            &self.style(),
            render::schema(&self.a.sub),
            &paths,
        ))
    }

    /// Each citation in turn, blank-line separated; `-` stands for those
    /// piped in. Fails if any fails, after printing the rest.
    fn cite_all(
        &self,
        input: &mut dyn BufRead,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<u8> {
        let mut targets = Vec::new();
        for p in &self.a.pos {
            if p != "-" {
                targets.push(p.clone());
                continue;
            }
            let piped =
                context::citations(input, render::TEXT.fields.len()).map_err(|e| Error::Io {
                    path: "<stdin>".into(),
                    source: e,
                })?;
            if piped.is_empty() {
                writeln!(err, "tx: no FILE:LINE citations on stdin").map_err(write_err)?;
                return Ok(1);
            }
            targets.extend(piped);
        }
        let mut discover = || {
            let mut cwd = self.cwd.borrow_mut();
            let none = search::session_filter([""; 0], [""; 0]);
            search::discover(self.roots, &none, true, cwd.as_mut(), self.w.env)
        };
        let mut cite = context::Cite {
            roots: self.roots,
            discover: &mut discover,
            env: self.w.env,
            before: Self::count(self.a.before),
            after: Self::count(self.a.after),
            style: self.style(),
        };
        let mut rc = 0;
        for (i, t) in targets.iter().enumerate() {
            if i > 0 {
                writeln!(out).map_err(write_err)?;
            }
            match cite.one(t, out) {
                Ok(_) => {}
                Err(Error::Usage(msg)) => {
                    out.flush().map_err(write_err)?;
                    writeln!(err, "tx: {msg}").map_err(write_err)?;
                    rc = 2;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(rc)
    }

    fn span(
        &self,
        target: &str,
        tools: Option<&verbs::NameFilter>,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<u8> {
        let timed = !(self.since.is_empty() && self.until.is_empty());
        let (fname, lo, hi) = context::span_range(target, timed)?;
        let files = if fname.is_empty() {
            self.discover()?
        } else {
            let mut discover = || {
                let mut cwd = self.cwd.borrow_mut();
                search::discover(self.roots, self.session, true, cwd.as_mut(), self.w.env)
            };
            context::resolve_transcript(&fname, self.roots, &mut discover, self.w.env)?
        };
        let path = match files.as_slice() {
            [] => {
                let what = if fname.is_empty() {
                    "the filters"
                } else {
                    &fname
                };
                return usage(format!("no transcript matching {what}"));
            }
            [one] => one,
            many => {
                return usage(format!(
                    "span needs one transcript, and {} match; narrow with -s or --this-session",
                    many.len()
                ));
            }
        };
        let base = if fname.is_empty() {
            let shown = path.logical();
            shown.rsplit('/').next().unwrap_or(&shown).to_owned()
        } else {
            fname
        };
        let span = context::Span {
            since: self.since,
            until: self.until,
            tools,
            style: self.style(),
        };
        let rows = render::dedupe_echo(span.rows(path, &base, lo, hi), ECHO_WINDOW);
        self.emit(&rows, "a shorter LO-HI", out, err)?;
        Ok(u8::from(rows.is_empty()))
    }

    fn records(&self, out: &mut dyn Write, err: &mut dyn Write) -> Result<u8> {
        let a = self.a;
        let kind = a.pos.first();
        let mut query = Query::default();
        let mut pre = Prefilters::default();
        if let Some(kind) = kind {
            let includes: Vec<String> = a.pos.get(1).into_iter().cloned().collect();
            query.patterns.includes = includes
                .iter()
                .map(|p| pattern::compile(p, a.word))
                .collect::<Result<_>>()?;
            query.kinds = Some(verbs::name_filter([kind], [""; 0])?);
            // A kind's name is in the raw line only where records are read
            // as they are written.
            let named = kinds::literal(kind);
            pre = Prefilters::new(|h| match &named {
                Some(lit) if h.lines.types.is_empty() => Some(vec![lit.clone().into_bytes()]),
                _ if !includes.is_empty() => pattern::prefilter_all(&includes),
                _ => None,
            })?;
        }
        let mode = if kind.is_some() {
            Mode::Records
        } else {
            Mode::Kinds
        };
        let hits = self.run(mode, &query, &pre, self.tslen, err)?;
        if let Some(kind) = kind
            && hits.is_empty()
            && !kind.contains(['*', '?', '['])
            && !kinds::listed().any(|(k, _)| k == kind)
        {
            writeln!(
                err,
                "tx: no record is of kind {}; `tx records` names the kinds in scope",
                quote(kind)
            )
            .map_err(write_err)?;
        }
        if mode == Mode::Records {
            let found = !hits.is_empty();
            let mut lines = sorted_rows(hits);
            if a.after != 0 || a.before != 0 {
                lines = self.with_context(&lines)?;
            }
            self.emit(&lines, "--this-session or -s <id>, a REGEX", out, err)?;
            return Ok(u8::from(!found));
        }
        self.kinds_table(&hits, out)?;
        Ok(u8::from(hits.is_empty()))
    }

    fn kinds_table(&self, hits: &[Found], out: &mut dyn Write) -> Result<()> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for f in hits {
            if let Found::Key(k) = f {
                *counts.entry(k).or_default() += 1;
            }
        }
        let mut table: Vec<(&str, usize)> = counts.into_iter().collect();
        table.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(y.0)));
        let rows: Vec<Map<String, Value>> = table
            .iter()
            .map(|&(k, n)| {
                let mut m = Map::new();
                m.insert("kind".into(), k.into());
                m.insert("records".into(), n.into());
                m.insert("class".into(), kind_class(k).into());
                m.insert("about".into(), kinds::kind(k).about.into());
                m
            })
            .collect();
        let w = |e| write_err(e);
        match self.a.format {
            Format::Json => {
                for r in rows {
                    writeln!(out, "{}", Value::Object(r)).map_err(w)?;
                }
            }
            Format::Toon => writeln!(out, "{}", toon::table("kinds", &rows)).map_err(w)?,
            Format::Tsv => {
                for &(k, n) in &table {
                    let about = kinds::kind(k).about;
                    writeln!(out, "{k}\t{n}\t{}\t{about}", kind_class(k)).map_err(w)?;
                }
            }
            Format::Plain => {
                for &(k, n) in &table {
                    let about = kinds::kind(k).about;
                    writeln!(out, "{n:9}  {k:<26} {:<12} {about}", kind_class(k)).map_err(w)?;
                }
            }
        }
        Ok(())
    }

    fn emit(
        &self,
        lines: &[Line],
        refine: &str,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<()> {
        let schema = render::schema(&self.a.sub);
        let o = Output {
            format: self.a.format,
            schema,
        };
        o.emit(lines, self.a.limit, refine, out, err)
            .map_err(write_err)
    }
}

/// Lines a typed message's queued and delivered copies can lie apart.
const ECHO_WINDOW: u64 = 60;

/// Rows once each, in transcript order.
fn sorted_rows(hits: Vec<Found>) -> Vec<Line> {
    let mut rows: Vec<Row> = hits
        .into_iter()
        .filter_map(|f| match f {
            Found::Row(r) => Some(r),
            Found::Key(_) => None,
        })
        .collect();
    rows.sort();
    rows.dedup();
    rows.into_iter().map(Line::Row).collect()
}

/// `stats`, `reads`, `errors` or `denied`: every selected transcript's tool
/// calls, reported.
fn tooling<E: Env>(
    ctx: &Ctx<'_, E>,
    keep: Option<&verbs::NameFilter>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let (a, w) = (ctx.a, ctx.w);
    let sub = a.sub.as_str();
    if sub == "errors" && !a.pos.is_empty() {
        return usage("errors takes no argument; narrow it with --tool, --since or -s");
    }
    if sub == "denied" && a.pos.len() > 1 {
        return usage("denied takes one argument; quote a pattern that has spaces");
    }
    let input = Patterns {
        includes: a
            .pos
            .iter()
            .filter(|p| sub == "denied" && !p.is_empty())
            .map(|p| pattern::compile(p, a.word))
            .collect::<Result<_>>()?,
        excludes: Vec::new(),
    };
    let mut files = ctx.discover()?;
    if files.is_empty() {
        let msg = search::no_transcripts(ctx.roots, ctx.session);
        writeln!(err, "tx: {msg}").map_err(write_err)?;
        return Ok(1);
    }
    files.sort_by(|a, b| a.path.as_str().cmp(b.path.as_str()));
    let bounds = tools::Bounds {
        since: ctx.since,
        until: ctx.until,
        lo: u64::try_from(a.lo).unwrap_or(0),
        hi: u64::try_from(a.hi).unwrap_or(0),
        keep,
        calls_only: sub != "stats",
    };
    let jobs = usize::try_from(a.jobs).unwrap_or(1);
    let ts = bounds.scan_all(&files, if jobs == 0 { w.jobs } else { jobs });
    let report = tools::Report {
        env: w.env,
        format: a.format,
        local: &w.local,
        tslen: ctx.tslen,
        width: a.width,
        cut: ctx.width,
        limit: a.limit,
        labels: &search::labels(&files),
    };
    match sub {
        "stats" => report.stats(ts, a.by.last().map_or("transcript", String::as_str), out),
        "reads" => report.reads(ts, &a.pos, &a.exclude_path, out, err),
        "denied" => report.denied(&ts, &input, &a.by, out, err),
        _ => report.errors(&ts, out, err),
    }
}

fn kind_class(name: &str) -> &'static str {
    let k = kinds::kind(name);
    if k.conversation {
        "conversation"
    } else if !kinds::listed().any(|(n, _)| n == name) {
        "unlisted"
    } else if k.marker {
        "marker"
    } else {
        "harness"
    }
}
