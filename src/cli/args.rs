//! The command line.
//!
//! Options and positionals intermix in any order, with no abbreviated
//! option names: `--opt=value` and `-nVALUE` attached forms, single-letter
//! flags bundled as `-wT`, `--` ending the options, and a word like `-1`
//! read as a positional. Scripts and agents match on the error messages, so
//! their wording must not change.

use crate::cli::close::closest;
use crate::encode::quote;
use crate::tools::denied::KINDS;

/// The subcommands, in the order an error lists them.
pub const SUBCOMMANDS: &[&str] = &[
    "called", "cite", "denied", "errors", "files", "heard", "ran", "reads", "records", "said",
    "span", "stats", "when",
];

/// The search verbs, each of which has `--VERB` and `--exclude-VERB` options.
pub const VERBS: &[&str] = &["heard", "said", "ran", "called"];

const OUTPUTS: &[&str] = &["plain", "tsv", "json", "toon"];
const BY: &[&str] = &["transcript", "tool", "file"];

/// Output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Grouped columns for reading.
    Plain,
    /// One tab-separated row per record.
    Tsv,
    /// One JSON object per line.
    Json,
    /// One TOON table.
    Toon,
}

impl Format {
    /// The format `-o` and `TX_FORMAT` name: `plain`, `tsv`, `json` or `toon`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "plain" => Some(Self::Plain),
            "tsv" => Some(Self::Tsv),
            "json" => Some(Self::Json),
            "toon" => Some(Self::Toon),
            _ => None,
        }
    }
}

/// Everything the command line says, before validation across options.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "one field per command-line flag"
)]
pub struct Args {
    /// The subcommand.
    pub sub: String,
    /// Positionals after the subcommand.
    pub pos: Vec<String>,
    /// `--tool`.
    pub tool: Vec<String>,
    /// `--exclude-tool`.
    pub exclude_tool: Vec<String>,
    /// `--exclude-path`.
    pub exclude_path: Vec<String>,
    /// `--by`, each value checked against the subcommand's choices.
    pub by: Vec<String>,
    /// `-W/--width`.
    pub width: i64,
    /// `-j/--jobs`.
    pub jobs: i64,
    /// `--harness`.
    pub harness: Vec<String>,
    /// `--root`, `None` when not given.
    pub root: Option<Vec<String>>,
    /// `-s/--session`.
    pub session: Vec<String>,
    /// `--exclude-session`.
    pub exclude_session: Vec<String>,
    /// `--this-session`.
    pub this_session: bool,
    /// `--cwd`.
    pub cwd: Vec<String>,
    /// `--exclude-cwd`.
    pub exclude_cwd: Vec<String>,
    /// `--subagents`.
    pub subagents: bool,
    /// `--since`.
    pub since: Option<String>,
    /// `--until`.
    pub until: Option<String>,
    /// `--from-line`.
    pub lo: i64,
    /// `--to-line`.
    pub hi: i64,
    /// `--VERB` patterns, indexed as [`VERBS`].
    pub more: [Vec<String>; 4],
    /// `--exclude-VERB` patterns, indexed as [`VERBS`].
    pub fewer: [Vec<String>; 4],
    /// `--no-attachments`.
    pub no_attachments: bool,
    /// `-w/--word`.
    pub word: bool,
    /// `-T/--time`.
    pub time: bool,
    /// `-n/--limit`.
    pub limit: i64,
    /// The output format, from `-o` or one of its shorthands.
    pub format: Format,
    /// `-A/--after`.
    pub after: i64,
    /// `-B/--before`.
    pub before: i64,
    /// `-C/--context`.
    pub context: Option<i64>,
    /// `-h/--help`.
    pub help: bool,
    /// `--version`.
    pub version: bool,
}

/// Values an option falls back to: `TX_WIDTH`, `TX_JOBS`, `TX_LIMIT` and
/// `TX_FORMAT`, or their own defaults.
#[derive(Debug, Clone, Copy)]
pub struct Defaults {
    /// The format when no format option is given.
    pub format: Format,
    /// `-W` when not given.
    pub width: i64,
    /// `-j` when not given.
    pub jobs: i64,
    /// `-n` when not given.
    pub limit: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Takes {
    Flag,
    Int,
    Str,
    Choice(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dest {
    Tool,
    ExcludeTool,
    ExcludePath,
    By,
    Width,
    Jobs,
    Harness,
    Root,
    Session,
    ExcludeSession,
    ThisSession,
    Cwd,
    ExcludeCwd,
    Subagents,
    Since,
    Until,
    Lo,
    Hi,
    More(usize),
    Fewer(usize),
    NoAttachments,
    Word,
    Time,
    Limit,
    Output,
    Tsv,
    Json,
    Toon,
    After,
    Before,
    Context,
    Help,
    Version,
}

struct Opt {
    names: &'static [&'static str],
    takes: Takes,
    dest: Dest,
}

const fn opt(names: &'static [&'static str], takes: Takes, dest: Dest) -> Opt {
    Opt { names, takes, dest }
}

/// Every option, in declaration order; `names` in the order error messages
/// print them.
static OPTIONS: &[Opt] = &[
    opt(&["-h", "--help"], Takes::Flag, Dest::Help),
    opt(&["--version"], Takes::Flag, Dest::Version),
    opt(&["--tool"], Takes::Str, Dest::Tool),
    opt(&["--exclude-tool"], Takes::Str, Dest::ExcludeTool),
    opt(&["--exclude-path"], Takes::Str, Dest::ExcludePath),
    // Its choices depend on the subcommand, so `parse` checks them.
    opt(&["--by"], Takes::Str, Dest::By),
    opt(&["-W", "--width"], Takes::Int, Dest::Width),
    opt(&["-j", "--jobs"], Takes::Int, Dest::Jobs),
    opt(&["--harness"], Takes::Str, Dest::Harness),
    opt(&["--root"], Takes::Str, Dest::Root),
    opt(&["-s", "--session"], Takes::Str, Dest::Session),
    opt(&["--exclude-session"], Takes::Str, Dest::ExcludeSession),
    opt(&["--this-session"], Takes::Flag, Dest::ThisSession),
    opt(&["--cwd"], Takes::Str, Dest::Cwd),
    opt(&["--exclude-cwd"], Takes::Str, Dest::ExcludeCwd),
    opt(&["--subagents"], Takes::Flag, Dest::Subagents),
    opt(&["--since"], Takes::Str, Dest::Since),
    opt(&["--until"], Takes::Str, Dest::Until),
    opt(&["--from-line"], Takes::Int, Dest::Lo),
    opt(&["--to-line"], Takes::Int, Dest::Hi),
    opt(&["--heard"], Takes::Str, Dest::More(0)),
    opt(&["--exclude-heard"], Takes::Str, Dest::Fewer(0)),
    opt(&["--said"], Takes::Str, Dest::More(1)),
    opt(&["--exclude-said"], Takes::Str, Dest::Fewer(1)),
    opt(&["--ran"], Takes::Str, Dest::More(2)),
    opt(&["--exclude-ran"], Takes::Str, Dest::Fewer(2)),
    opt(&["--called"], Takes::Str, Dest::More(3)),
    opt(&["--exclude-called"], Takes::Str, Dest::Fewer(3)),
    opt(&["--no-attachments"], Takes::Flag, Dest::NoAttachments),
    opt(&["-w", "--word"], Takes::Flag, Dest::Word),
    opt(&["-T", "--time"], Takes::Flag, Dest::Time),
    opt(&["-n", "--limit"], Takes::Int, Dest::Limit),
    opt(&["-o", "--output"], Takes::Choice(OUTPUTS), Dest::Output),
    opt(&["--tsv"], Takes::Flag, Dest::Tsv),
    opt(&["--json", "-oj"], Takes::Flag, Dest::Json),
    opt(&["--toon", "-on"], Takes::Flag, Dest::Toon),
    opt(&["-A", "--after"], Takes::Int, Dest::After),
    opt(&["-B", "--before"], Takes::Int, Dest::Before),
    opt(&["-C", "--context"], Takes::Int, Dest::Context),
];

/// The four ways to set the output format; a command line allows one of
/// them.
const FORMAT_GROUP: &[Dest] = &[Dest::Output, Dest::Tsv, Dest::Json, Dest::Toon];

fn find(name: &str) -> Option<&'static Opt> {
    OPTIONS.iter().find(|o| o.names.contains(&name))
}

fn display(o: &Opt) -> String {
    o.names.join("/")
}

/// Whether `s` reads as a negative number, and so as a positional
/// or an option's value rather than an option.
fn negative_number(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('-') else {
        return false;
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    match rest.split_once('.') {
        None => digits(rest),
        Some((whole, frac)) => whole.bytes().all(|b| b.is_ascii_digit()) && digits(frac),
    }
}

/// Whether `s` reads as an option string.
fn looks_like_option(s: &str) -> bool {
    s.starts_with('-') && s != "-" && !negative_number(s) && !(s.contains(' ') && find(s).is_none())
}

/// Parses `argv` (without the program name).
///
/// # Errors
///
/// The message for the first problem, which tx prints after `tx: `
/// and exits 2 on.
pub fn parse(argv: &[String], defaults: Defaults) -> Result<Args, String> {
    let mut a = Args::new(defaults);
    let mut positionals: Vec<String> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    let mut format_by: Option<&'static Opt> = None;
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        i += 1;
        if arg == "--" {
            positionals.extend(argv[i..].iter().cloned());
            break;
        }
        if !looks_like_option(arg) {
            positionals.push(arg.clone());
            continue;
        }
        let Some(steps) = steps(arg)? else {
            unknown.push(arg.clone());
            continue;
        };
        for (o, attached) in steps {
            if FORMAT_GROUP.contains(&o.dest) {
                if let Some(prev) = format_by
                    && !std::ptr::eq(prev, o)
                {
                    return Err(format!(
                        "argument {}: not allowed with argument {}",
                        display(o),
                        display(prev)
                    ));
                }
                format_by = Some(o);
            }
            let value = match (o.takes, attached) {
                (Takes::Flag, Some(v)) => {
                    return Err(format!(
                        "argument {}: ignored explicit argument {}",
                        display(o),
                        quote(&v)
                    ));
                }
                (Takes::Flag, None) => None,
                (_, Some(v)) => Some(v),
                (_, None) => match argv.get(i) {
                    Some(next) if !looks_like_option(next) => {
                        i += 1;
                        Some(next.clone())
                    }
                    _ => return Err(format!("argument {}: expected one argument", display(o))),
                },
            };
            apply(&mut a, o, value)?;
        }
    }
    if a.help || a.version {
        return Ok(a);
    }
    let mut positionals = positionals.into_iter();
    match positionals.next() {
        None => return Err("the following arguments are required: SUBCOMMAND".into()),
        Some(sub) if !SUBCOMMANDS.contains(&sub.as_str()) => {
            return Err(invalid_choice("SUBCOMMAND", &sub, SUBCOMMANDS));
        }
        Some(sub) => a.sub = sub,
    }
    let by = if a.sub == "denied" { KINDS } else { BY };
    if let Some(v) = a.by.iter().find(|v| !by.contains(&v.as_str())) {
        return Err(invalid_choice("--by", v, by));
    }
    a.pos = positionals.collect();
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(a)
}

/// The options an option-looking word sets, each with its attached value if
/// any; `Ok(None)` when it names no option.
fn steps(arg: &str) -> Result<Option<Steps>, String> {
    if let Some(o) = find(arg) {
        return Ok(Some(vec![(o, None)]));
    }
    if let Some((name, value)) = arg.split_once('=')
        && let Some(o) = find(name)
    {
        return Ok(Some(vec![(o, Some(value.to_owned()))]));
    }
    if !arg.starts_with("--") && arg.len() > 2 {
        return bundle(arg);
    }
    Ok(None)
}

impl Args {
    fn new(defaults: Defaults) -> Self {
        Self {
            sub: String::new(),
            pos: Vec::new(),
            tool: Vec::new(),
            exclude_tool: Vec::new(),
            exclude_path: Vec::new(),
            by: Vec::new(),
            width: defaults.width,
            jobs: defaults.jobs,
            harness: Vec::new(),
            root: None,
            session: Vec::new(),
            exclude_session: Vec::new(),
            this_session: false,
            cwd: Vec::new(),
            exclude_cwd: Vec::new(),
            subagents: false,
            since: None,
            until: None,
            lo: 0,
            hi: 0,
            more: Default::default(),
            fewer: Default::default(),
            no_attachments: false,
            word: false,
            time: false,
            limit: defaults.limit,
            format: defaults.format,
            after: 0,
            before: 0,
            context: None,
            help: false,
            version: false,
        }
    }
}

/// A single-dash word that is not itself an option: `-n5` (an option and
/// its value) or `-wT` (bundled flags, the last of which may take the rest).
/// `Ok(None)` when the first letter names no option.
type Steps = Vec<(&'static Opt, Option<String>)>;

fn bundle(arg: &str) -> Result<Option<Steps>, String> {
    let mut steps: Steps = Vec::new();
    let mut rest = &arg[1..];
    loop {
        let mut chars = rest.chars();
        let Some(c) = chars.next() else {
            return Ok(Some(steps));
        };
        let tail = chars.as_str();
        let Some(o) = find(&format!("-{c}")) else {
            return match steps.last() {
                None => Ok(None),
                Some((prev, _)) => Err(format!(
                    "argument {}: ignored explicit argument {}",
                    display(prev),
                    quote(rest)
                )),
            };
        };
        if o.takes != Takes::Flag {
            steps.push((o, (!tail.is_empty()).then(|| tail.to_owned())));
            return Ok(Some(steps));
        }
        steps.push((o, None));
        rest = tail;
    }
}

fn invalid_choice(name: &str, value: &str, choices: &[&str]) -> String {
    let listed: Vec<String> = choices.iter().map(|c| quote(c)).collect();
    let hint = closest(value, choices)
        .map(|c| format!(", maybe you meant {}?", quote(c)))
        .unwrap_or_default();
    format!(
        "argument {name}: invalid choice: {}{hint} (choose from {})",
        quote(value),
        listed.join(", ")
    )
}

fn int(o: &Opt, v: &str) -> Result<i64, String> {
    // Surrounding whitespace, a sign and single underscores between digits
    // are accepted.
    let t = v.trim();
    let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
    let clean = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_');
    let parsed = clean
        .then(|| t.replace('_', "").parse::<i64>().ok())
        .flatten();
    parsed.ok_or_else(|| format!("argument {}: invalid int value: {}", display(o), quote(v)))
}

fn apply(a: &mut Args, o: &Opt, value: Option<String>) -> Result<(), String> {
    let v = value.unwrap_or_default();
    if let Takes::Choice(choices) = o.takes
        && !choices.contains(&v.as_str())
    {
        return Err(invalid_choice(&display(o), &v, choices));
    }
    match o.dest {
        Dest::Help => a.help = true,
        Dest::Version => a.version = true,
        Dest::Tool => a.tool.push(v),
        Dest::ExcludeTool => a.exclude_tool.push(v),
        Dest::ExcludePath => a.exclude_path.push(v),
        Dest::By => a.by.push(v),
        Dest::Width => a.width = int(o, &v)?,
        Dest::Jobs => a.jobs = int(o, &v)?,
        Dest::Harness => a.harness.push(v),
        Dest::Root => a.root.get_or_insert_with(Vec::new).push(v),
        Dest::Session => a.session.push(v),
        Dest::ExcludeSession => a.exclude_session.push(v),
        Dest::ThisSession => a.this_session = true,
        Dest::Cwd => a.cwd.push(v),
        Dest::ExcludeCwd => a.exclude_cwd.push(v),
        Dest::Subagents => a.subagents = true,
        Dest::Since => a.since = Some(v),
        Dest::Until => a.until = Some(v),
        Dest::Lo => a.lo = int(o, &v)?,
        Dest::Hi => a.hi = int(o, &v)?,
        Dest::More(k) => a.more[k].push(v),
        Dest::Fewer(k) => a.fewer[k].push(v),
        Dest::NoAttachments => a.no_attachments = true,
        Dest::Word => a.word = true,
        Dest::Time => a.time = true,
        Dest::Limit => a.limit = int(o, &v)?,
        Dest::Output => a.format = Format::named(&v).unwrap_or(Format::Plain),
        Dest::Tsv => a.format = Format::Tsv,
        Dest::Json => a.format = Format::Json,
        Dest::Toon => a.format = Format::Toon,
        Dest::After => a.after = int(o, &v)?,
        Dest::Before => a.before = int(o, &v)?,
        Dest::Context => a.context = Some(int(o, &v)?),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const D: Defaults = Defaults {
        format: Format::Plain,
        width: 130,
        jobs: 8,
        limit: 40,
    };

    fn args(line: &str) -> Result<Args, String> {
        let argv: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        parse(&argv, D)
    }

    #[rstest]
    #[case::none("", "the following arguments are required: SUBCOMMAND")]
    #[case::typo(
        "herd x",
        "argument SUBCOMMAND: invalid choice: 'herd', maybe you meant 'heard'? (choose from 'called', 'cite', 'denied', 'errors', 'files', 'heard', 'ran', 'reads', 'records', 'said', 'span', 'stats', 'when')"
    )]
    #[case::unknown("heard x --foo", "unrecognized arguments: --foo")]
    #[case::no_abbrev("heard x --ra y", "unrecognized arguments: --ra")]
    #[case::short_unknown("heard -x", "unrecognized arguments: -x")]
    #[case::missing_value("heard x -n", "argument -n/--limit: expected one argument")]
    #[case::value_is_option("heard x -s -Users", "argument -s/--session: expected one argument")]
    #[case::bad_int("heard x -n q", "argument -n/--limit: invalid int value: 'q'")]
    #[case::exclusive(
        "heard x --tsv -oj",
        "argument --json/-oj: not allowed with argument --tsv"
    )]
    #[case::exclusive_toon(
        "heard x -on --json",
        "argument --json/-oj: not allowed with argument --toon/-on"
    )]
    #[case::exclusive_output(
        "heard x -o json --json",
        "argument --json/-oj: not allowed with argument -o/--output"
    )]
    #[case::bad_output(
        "heard x -o t",
        "argument -o/--output: invalid choice: 't' (choose from 'plain', 'tsv', 'json', 'toon')"
    )]
    #[case::bad_by(
        "stats --by tol",
        "argument --by: invalid choice: 'tol', maybe you meant 'tool'? (choose from 'transcript', 'tool', 'file')"
    )]
    #[case::bad_denied_by(
        "denied --by users",
        "argument --by: invalid choice: 'users', maybe you meant 'user'? (choose from 'classifier', 'no-verdict', 'safety-check', 'user', 'hook')"
    )]
    #[case::stats_by_is_not_denied_by(
        "stats --by user",
        "argument --by: invalid choice: 'user' (choose from 'transcript', 'tool', 'file')"
    )]
    #[case::choice_before_unknown(
        "zz --foo",
        "argument SUBCOMMAND: invalid choice: 'zz' (choose from 'called', 'cite', 'denied', 'errors', 'files', 'heard', 'ran', 'reads', 'records', 'said', 'span', 'stats', 'when')"
    )]
    fn errors_keep_their_wording(#[case] line: &str, #[case] want: &str) {
        assert_eq!(args(line).unwrap_err(), want);
    }

    #[test]
    fn bundled_flags_and_attached_values() {
        let a = args("heard x -wT -n5 -otsv -s=-Users --limit=3").unwrap();
        assert!(a.word && a.time);
        assert_eq!(a.limit, 3);
        assert_eq!(a.format, Format::Tsv);
        assert_eq!(a.session, ["-Users"]);
    }

    #[test]
    fn negative_numbers_are_values_and_positionals() {
        let a = args("heard -1 x -C -1").unwrap();
        assert_eq!(a.pos, ["-1", "x"]);
        assert_eq!(a.context, Some(-1));
    }

    #[test]
    fn double_dash_ends_options() {
        let a = args("heard x -- -y").unwrap();
        assert_eq!(a.pos, ["x", "-y"]);
    }

    #[test]
    fn repeated_options_append() {
        let a = args("called --tool Bash --tool Read --called a --exclude-called b").unwrap();
        assert_eq!(a.tool, ["Bash", "Read"]);
        assert_eq!(a.more[3], ["a"]);
        assert_eq!(a.fewer[3], ["b"]);
        let a = args("denied --by user --by hook").unwrap();
        assert_eq!(a.by, ["user", "hook"]);
    }

    #[test]
    fn help_needs_no_subcommand() {
        assert!(args("-h").unwrap().help);
        assert!(args("heard x --help").unwrap().help);
    }

    #[test]
    fn repeated_format_flag_is_allowed() {
        assert_eq!(args("heard x --tsv --tsv").unwrap().format, Format::Tsv);
    }

    #[rstest]
    #[case::default("heard x", Format::Toon)]
    #[case::flag("heard x --json", Format::Json)]
    #[case::output("heard x -o plain", Format::Plain)]
    fn format_default_yields_to_an_explicit_option(#[case] line: &str, #[case] want: Format) {
        let d = Defaults {
            format: Format::Toon,
            ..D
        };
        let argv: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        assert_eq!(parse(&argv, d).unwrap().format, want);
    }
}
