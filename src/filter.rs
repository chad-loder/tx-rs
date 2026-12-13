//! The one include/exclude rule every repeatable filter option follows.
//!
//! Each filter option `--X` repeats to add includes, and its `--exclude-X`
//! twin adds excludes. A subject is selected when it matches at least one
//! include, or none were given, and matches no exclude. Order never matters,
//! as with `tar --exclude` and git's `:!` pathspecs.

use std::fmt;

/// Whether one compiled value names a subject.
type Test<T, S> = Box<dyn Fn(&T, &S) -> bool + Send + Sync>;

/// Includes and excludes compiled once by a parse function, tested against
/// subjects of type `S` by a test function.
pub struct Filter<T, S: ?Sized> {
    includes: Vec<T>,
    excludes: Vec<T>,
    test: Test<T, S>,
}

impl<T, S: ?Sized> Filter<T, S> {
    /// Compiles `includes` and `excludes` with `parse`; `test` says whether
    /// one compiled value names a subject.
    ///
    /// # Errors
    ///
    /// The first error `parse` returns.
    pub fn new<I, E, P, F, Err>(
        includes: I,
        excludes: E,
        mut parse: P,
        test: F,
    ) -> Result<Self, Err>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
        E: IntoIterator,
        E::Item: AsRef<str>,
        P: FnMut(&str) -> Result<T, Err>,
        F: Fn(&T, &S) -> bool + Send + Sync + 'static,
    {
        let includes = includes
            .into_iter()
            .map(|v| parse(v.as_ref()))
            .collect::<Result<_, _>>()?;
        let excludes = excludes
            .into_iter()
            .map(|v| parse(v.as_ref()))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            includes,
            excludes,
            test: Box::new(test),
        })
    }

    /// The compiled includes, in the order given.
    #[must_use]
    pub fn includes(&self) -> &[T] {
        &self.includes
    }

    /// The compiled excludes, in the order given.
    #[must_use]
    pub fn excludes(&self) -> &[T] {
        &self.excludes
    }

    /// Whether any include or exclude was given.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.includes.is_empty() || !self.excludes.is_empty()
    }

    /// Whether an include names `subject` (false when there are none).
    pub fn included(&self, subject: &S) -> bool {
        self.includes.iter().any(|p| (self.test)(p, subject))
    }

    /// Whether `subject` is selected.
    pub fn matches(&self, subject: &S) -> bool {
        self.matches_any(&[subject])
    }

    /// Whether something known by each of `subjects` is selected: one of
    /// them matches an include, or none were given, and none matches an
    /// exclude.
    pub fn matches_any(&self, subjects: &[&S]) -> bool {
        let hit = |tests: &[T]| {
            tests
                .iter()
                .any(|p| subjects.iter().any(|s| (self.test)(p, s)))
        };
        (self.includes.is_empty() || hit(&self.includes)) && !hit(&self.excludes)
    }
}

impl<T: fmt::Debug, S: ?Sized> fmt::Debug for Filter<T, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Filter")
            .field("includes", &self.includes)
            .field("excludes", &self.excludes)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use rstest::rstest;

    use super::*;

    fn prefix(includes: &[&str], excludes: &[&str]) -> Filter<String, str> {
        Filter::new(
            includes,
            excludes,
            |v| Ok::<_, Infallible>(v.to_owned()),
            |p: &String, s: &str| s.starts_with(p.as_str()),
        )
        .unwrap()
    }

    #[rstest]
    #[case::no_rules(&[], &[], "abc", true)]
    #[case::included(&["a"], &[], "abc", true)]
    #[case::not_included(&["x"], &[], "abc", false)]
    #[case::any_include(&["x", "ab"], &[], "abc", true)]
    #[case::excluded(&[], &["ab"], "abc", false)]
    #[case::not_excluded(&[], &["x"], "abc", true)]
    #[case::exclude_beats_include(&["a"], &["abc"], "abc", false)]
    #[case::include_and_exclude(&["a"], &["x"], "abc", true)]
    fn selects(
        #[case] inc: &[&str],
        #[case] exc: &[&str],
        #[case] subject: &str,
        #[case] want: bool,
    ) {
        assert_eq!(prefix(inc, exc).matches(subject), want);
    }

    #[test]
    fn included_is_false_without_includes() {
        assert!(!prefix(&[], &["x"]).included("abc"));
        assert!(prefix(&["a"], &["abc"]).included("abc"));
    }

    #[test]
    fn active_when_any_rule_given() {
        assert!(!prefix(&[], &[]).is_active());
        assert!(prefix(&["a"], &[]).is_active());
        assert!(prefix(&[], &["a"]).is_active());
    }

    #[test]
    fn keeps_compiled_values() {
        let f = prefix(&["a", "b"], &["c"]);
        assert_eq!(f.includes(), ["a", "b"]);
        assert_eq!(f.excludes(), ["c"]);
    }

    #[test]
    fn parse_error_stops_construction() {
        let f: Result<Filter<i32, i32>, String> = Filter::new(
            ["1"],
            ["x"],
            |v| v.parse().map_err(|_| format!("bad: {v}")),
            |p: &i32, s: &i32| p == s,
        );
        assert_eq!(f.unwrap_err(), "bad: x");
    }
}
