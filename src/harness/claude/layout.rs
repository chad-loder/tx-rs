//! Where Claude Code keeps its transcripts, resolved the way Claude Code
//! resolves it.
//!
//! Each function here mirrors one in the Claude Code CLI (traced from 2.1.299) and must keep its edge cases, including
//! the ones that look like mistakes:
//!
//! - The config directory treats an empty `CLAUDE_CONFIG_DIR` as set (JS
//!   `??`), while the global config file treats it as unset (JS `||`).
//! - Folder names are computed over UTF-16 code units, because the JS regex
//!   that builds them has no `u` flag: a character outside the BMP becomes
//!   `--`.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::paths::{Env, home, join, nfc};

/// Folder names longer than this are cut and given a hash suffix.
pub const NAME_MAX: usize = 200;

const BMP_MAX: u32 = 0xFFFF;
const BASE36: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// `$CLAUDE_CONFIG_DIR` when set, even to "", else `~/.claude`; NFC.
pub fn config_dir(env: &impl Env) -> String {
    let d = env
        .var("CLAUDE_CONFIG_DIR")
        .unwrap_or_else(|| join(&home(env), ".claude"));
    nfc(&d)
}

/// The directory holding one folder of transcripts per project.
pub fn projects_dir(env: &impl Env) -> String {
    join(&config_dir(env), "projects")
}

/// The global config file (`~/.claude.json` by default).
///
/// A legacy `<config dir>/.config.json` wins when it is a regular file that
/// is non-empty, or writable while the current file does not exist. Claude
/// Code skips that check for diskless host launches, which tx cannot see.
pub fn global_config_file(env: &impl Env) -> String {
    let base = env
        .var("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| home(env));
    let oauth = env
        .var("CLAUDE_CODE_CUSTOM_OAUTH_URL")
        .is_some_and(|v| !v.is_empty());
    let current = join(
        &base,
        if oauth {
            ".claude-custom-oauth.json"
        } else {
            ".claude.json"
        },
    );
    let legacy = join(&config_dir(env), ".config.json");
    let Ok(st) = std::fs::metadata(&legacy) else {
        return current;
    };
    let writable_unused = st.mode() & 0o222 != 0 && !Path::new(&current).exists();
    if st.is_file() && (st.len() > 0 || writable_unused) {
        legacy
    } else {
        current
    }
}

/// `(h << 5) - h + code unit`, over UTF-16 code units, as a signed int32.
#[must_use]
pub fn js_string_hash(s: &str) -> i32 {
    let h = s.encode_utf16().fold(0u32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(u32::from(unit))
    });
    h.cast_signed()
}

fn base36(mut n: u32) -> String {
    let mut out = Vec::new();
    loop {
        out.push(BASE36[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.iter().rev().map(|&b| char::from(b)).collect()
}

/// Claude Code's folder name for a directory, ignoring any override.
///
/// Every UTF-16 code unit that is not an ASCII letter or digit becomes "-";
/// a result over [`NAME_MAX`] is cut to that length and suffixed with
/// `-<base-36 hash of the original path>`.
#[must_use]
pub fn sanitize_path(path: &str) -> String {
    let mut name = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if u32::from(c) > BMP_MAX {
            name.push_str("--");
        } else {
            name.push('-');
        }
    }
    if name.len() <= NAME_MAX {
        return name;
    }
    name.truncate(NAME_MAX);
    format!("{name}-{}", base36(js_string_hash(path).unsigned_abs()))
}

/// `$CLAUDE_CODE_PROJECT_DIR_NAME`, honored only with `$CLAUDE_CONFIG_DIR`
/// set and non-empty, and only when it is a safe single path component.
pub fn dir_name_override(env: &impl Env) -> Option<String> {
    env.var("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty())?;
    let name = env.var("CLAUDE_CODE_PROJECT_DIR_NAME")?;
    let safe = (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    (safe && !is_reserved(&name)).then_some(name)
}

/// A Windows device name: `con`, `prn`, `aux`, `nul`, `com0`-`com9` or
/// `lpt0`-`lpt9`, in any case.
fn is_reserved(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || (lower.len() == 4
            && (lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.as_bytes()[3].is_ascii_digit())
}

/// The folder name Claude Code files a session started in `cwd` under.
///
/// `cwd` is the absolute, symlink-resolved directory, as transcripts record
/// it; it is NFC-normalized here, as Claude Code normalizes its original cwd.
pub fn project_dir_name(cwd: &str, env: &impl Env) -> String {
    dir_name_override(env).unwrap_or_else(|| sanitize_path(&nfc(cwd)))
}

/// The folder of transcripts for sessions started in `cwd`.
pub fn project_dir(cwd: &str, env: &impl Env) -> String {
    join(&projects_dir(env), &project_dir_name(cwd, env))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use rstest::rstest;

    use super::*;
    use crate::paths::tests::{env, s};

    #[rstest]
    #[case::plain("/home/user/dev/app", "-home-user-dev-app")]
    #[case::dot("/home/user/dev/a.b", "-home-user-dev-a-b")]
    #[case::nfc("/srv/caf\u{e9}", "-srv-caf-")]
    #[case::nfd("/srv/cafe\u{301}", "-srv-cafe-")]
    #[case::astral("/srv/\u{1f600}x", "-srv---x")]
    #[case::long(&format!("/{}", "d".repeat(250)), &format!("-{}-bagbv5", "d".repeat(199)))]
    #[case::long_wide(
        &format!("/{}{}", "\u{e9}".repeat(120), "/\u{1f600}".repeat(30)),
        &format!("{}-6nyypb", "-".repeat(200)),
    )]
    #[case::empty("", "")]
    #[case::root("/", "-")]
    #[case::name_max(&format!("/{}", "a".repeat(199)), &format!("-{}", "a".repeat(199)))]
    #[case::one_over(&format!("/{}", "a".repeat(200)), &format!("-{}-b6ymvl", "a".repeat(199)))]
    #[case::cut_splits_dashes(
        &format!("/{}\u{1f600}", "a".repeat(198)),
        &format!("-{}--b5wpam", "a".repeat(198)),
    )]
    #[case::windows("C:\\Users\\dev\\app", "C--Users-dev-app")]
    #[case::long_tail(&format!("/srv/x{}", "y".repeat(400)), &format!("-srv-x{}-c4vgj3", "y".repeat(194)))]
    fn sanitize_path_matches_claude_code(#[case] path: &str, #[case] name: &str) {
        assert_eq!(sanitize_path(path), name);
    }

    #[rstest]
    #[case("a", 97)]
    #[case("/home/user/dev/app", 278_550_980)]
    #[case("\u{1f600}", 1_772_899)]
    #[case("", 0)]
    #[case("/", 47)]
    #[case::wraps(&format!("/{}", "a".repeat(200)), -676_821_585)]
    fn js_string_hash_matches_claude_code(#[case] s: &str, #[case] h: i32) {
        assert_eq!(js_string_hash(s), h);
    }

    #[test]
    fn project_dir_name_normalizes_to_nfc() {
        assert_eq!(project_dir_name("/srv/cafe\u{301}", &env(&[])), "-srv-caf-");
    }

    #[test]
    fn config_dir_defaults_and_empty_value() {
        assert_eq!(config_dir(&env(&[("HOME", "/h")])), "/h/.claude");
        assert_eq!(
            config_dir(&env(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "/c")])),
            "/c"
        );
        // `??` in Claude Code: an empty value is used as is.
        assert_eq!(
            config_dir(&env(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "")])),
            ""
        );
        assert_eq!(projects_dir(&env(&[("HOME", "/h")])), "/h/.claude/projects");
    }

    #[test]
    fn config_dir_is_nfc_and_home_falls_back_to_passwd() {
        assert_eq!(
            config_dir(&env(&[("CLAUDE_CONFIG_DIR", "/c/cafe\u{301}")])),
            "/c/caf\u{e9}"
        );
        assert!(config_dir(&env(&[])).ends_with("/.claude"));
        assert_eq!(config_dir(&env(&[("HOME", "")])), ".claude");
    }

    #[rstest]
    #[case(&"x".repeat(64), true)]
    #[case("a_b-c", true)]
    #[case("lpt9", false)]
    #[case("Con", false)]
    #[case("a.b", false)]
    #[case(&"x".repeat(65), false)]
    fn override_name_rules(#[case] name: &str, #[case] ok: bool) {
        let e = env(&[
            ("CLAUDE_CONFIG_DIR", "/c"),
            ("CLAUDE_CODE_PROJECT_DIR_NAME", name),
        ]);
        assert_eq!(dir_name_override(&e).as_deref() == Some(name), ok);
    }

    #[test]
    fn override_ignored_with_empty_config_dir() {
        let e = env(&[
            ("CLAUDE_CONFIG_DIR", ""),
            ("CLAUDE_CODE_PROJECT_DIR_NAME", "shared"),
        ]);
        assert_eq!(dir_name_override(&e), None);
    }

    #[test]
    fn override_needs_config_dir_and_a_safe_name() {
        let base = [("HOME", "/h"), ("CLAUDE_CODE_PROJECT_DIR_NAME", "shared")];
        assert_eq!(project_dir_name("/x/y", &env(&base)), "-x-y");
        let mut with_dir = env(&base);
        with_dir.insert("CLAUDE_CONFIG_DIR".into(), "/c".into());
        assert_eq!(project_dir_name("/x/y", &with_dir), "shared");
        assert_eq!(project_dir("/x/y", &with_dir), "/c/projects/shared");
        for bad in ["nul", "COM1", "a/b", "", &"x".repeat(65)] {
            let mut e = with_dir.clone();
            e.insert("CLAUDE_CODE_PROJECT_DIR_NAME".into(), bad.into());
            assert_eq!(project_dir_name("/x/y", &e), "-x-y");
        }
    }

    #[test]
    fn global_config_file_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir(&home).unwrap();
        let e = env(&[("HOME", &s(&home))]);
        assert_eq!(global_config_file(&e), s(&home.join(".claude.json")));
        let mut oauth = e.clone();
        oauth.insert("CLAUDE_CODE_CUSTOM_OAUTH_URL".into(), "https://x".into());
        assert_eq!(
            global_config_file(&oauth),
            s(&home.join(".claude-custom-oauth.json"))
        );
        // `||` in Claude Code: an empty CLAUDE_CONFIG_DIR falls back to home here.
        let mut empty = e.clone();
        empty.insert("CLAUDE_CONFIG_DIR".into(), String::new());
        assert_eq!(global_config_file(&empty), s(&home.join(".claude.json")));

        let cfg = tmp.path().join("cfg");
        fs::create_dir(&cfg).unwrap();
        let mut e_cfg = e.clone();
        e_cfg.insert("CLAUDE_CONFIG_DIR".into(), s(&cfg));
        assert_eq!(global_config_file(&e_cfg), s(&cfg.join(".claude.json")));

        let legacy = cfg.join(".config.json");
        fs::write(&legacy, "{}").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&legacy));

        fs::write(&legacy, "").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&legacy)); // writable, no current file
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&cfg.join(".claude.json"))); // empty, read-only
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(cfg.join(".claude.json"), "{}").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&cfg.join(".claude.json")));
        fs::write(&legacy, "{}").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&legacy)); // non-empty legacy wins anyway
    }

    #[test]
    fn legacy_config_that_is_a_directory_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".config.json")).unwrap();
        let e = env(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", &s(tmp.path()))]);
        assert_eq!(global_config_file(&e), s(&tmp.path().join(".claude.json")));
    }
}
