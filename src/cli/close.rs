//! The "maybe you meant" suggestion added to an invalid choice: the closest
//! choice by matching-block ratio, cutoff 0.6.

/// The choice closest to `word` with a matching-block ratio of at least
/// 0.6; on a tie, the choice that sorts last.
#[must_use]
pub fn closest<'a>(word: &str, choices: &[&'a str]) -> Option<&'a str> {
    let w: Vec<char> = word.chars().collect();
    let mut best: Option<(Ratio, &str)> = None;
    for &c in choices {
        let r = ratio(&w, &c.chars().collect::<Vec<_>>());
        // At least 0.6, which is 3/5.
        if r.cmp(Ratio(3, 5)).is_ge() && best.is_none_or(|(b, bc)| r.cmp(b).then(c.cmp(bc)).is_gt())
        {
            best = Some((r, c));
        }
    }
    best.map(|(_, c)| c)
}

/// A similarity score as an exact fraction, so equal scores compare equal.
#[derive(Clone, Copy)]
struct Ratio(usize, usize);

impl Ratio {
    fn cmp(self, other: Self) -> std::cmp::Ordering {
        (self.0 * other.1).cmp(&(other.0 * self.1))
    }
}

/// `SequenceMatcher(None, a, b).ratio()`: twice the matched characters over
/// the total length. Junk heuristics apply only from 200 characters, so they
/// play no part for option values.
fn ratio(a: &[char], b: &[char]) -> Ratio {
    match a.len() + b.len() {
        0 => Ratio(1, 1),
        total => Ratio(2 * matched(a, b), total),
    }
}

/// Characters in the matching blocks of `a` and `b`: the longest common run
/// (leftmost in `a`, then in `b`), then the same on each side of it.
fn matched(a: &[char], b: &[char]) -> usize {
    let (mut best_i, mut best_j, mut best_n) = (0, 0, 0);
    for i in 0..a.len() {
        for j in 0..b.len() {
            let n = a[i..]
                .iter()
                .zip(&b[j..])
                .take_while(|(x, y)| x == y)
                .count();
            if n > best_n {
                (best_i, best_j, best_n) = (i, j, n);
            }
        }
    }
    if best_n == 0 {
        return 0;
    }
    best_n
        + matched(&a[..best_i], &b[..best_j])
        + matched(&a[best_i + best_n..], &b[best_j + best_n..])
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const SUBCOMMANDS: &[&str] = &[
        "called", "cite", "denied", "errors", "files", "heard", "ran", "reads", "records", "said",
        "span", "stats", "when",
    ];

    #[rstest]
    #[case::typo("herd", SUBCOMMANDS, Some("heard"))]
    #[case::verb("deny", SUBCOMMANDS, Some("denied"))]
    #[case::kind("hooks", &["classifier", "no-verdict", "safety-check", "user", "hook"], Some("hook"))]
    #[case::none_close("zz", SUBCOMMANDS, None)]
    #[case::by("tol", &["transcript", "tool", "file"], Some("tool"))]
    #[case::output("t", &["plain", "tsv", "json", "toon"], None)]
    fn suggests_the_closest_choice(
        #[case] word: &str,
        #[case] choices: &[&str],
        #[case] want: Option<&str>,
    ) {
        assert_eq!(closest(word, choices), want);
    }
}
