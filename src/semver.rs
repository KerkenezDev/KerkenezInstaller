use std::cmp::Ordering;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrereleaseId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PrereleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PrereleaseId::Numeric(a), PrereleaseId::Numeric(b)) => a.cmp(b),
            // Per SemVer 2.0.0: numeric identifiers always have lower precedence than non-numeric.
            (PrereleaseId::Numeric(_), PrereleaseId::AlphaNumeric(_)) => Ordering::Less,
            (PrereleaseId::AlphaNumeric(_), PrereleaseId::Numeric(_)) => Ordering::Greater,
            (PrereleaseId::AlphaNumeric(a), PrereleaseId::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PrereleaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrereleaseId::Numeric(n) => write!(f, "{n}"),
            PrereleaseId::AlphaNumeric(s) => write!(f, "{s}"),
        }
    }
}

#[derive(Debug, Clone, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub revision: u64,
    pub prerelease: Vec<PrereleaseId>,
}

impl SemVer {
    /// Parses a version string such as `"1.3.2"`, `"v1.3.2"`, `"1.3.0.0"`,
    /// `"1.2"`, `"1.0.0-beta.2"`, or `"1.0.0+build.42"`.
    /// Returns `None` if the string cannot be parsed as a valid version.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }

        // Strip a single leading 'v' or 'V' only if followed by a digit.
        let stripped = match trimmed.as_bytes() {
            [b'v' | b'V', next, ..] if next.is_ascii_digit() => &trimmed[1..],
            _ => trimmed,
        };

        // Strip build metadata (+...).
        let without_build = match stripped.split_once('+') {
            Some((before, _)) => before,
            None => stripped,
        };

        // Split optional prerelease suffix (-...).
        let (core, pre_str) = match without_build.split_once('-') {
            Some((c, p)) => {
                if p.is_empty() {
                    return None;
                }
                (c, Some(p))
            }
            None => (without_build, None),
        };

        let parts: Vec<&str> = core.split('.').collect();
        if !(2..=4).contains(&parts.len()) {
            return None;
        }

        let mut nums = [0u64; 4];
        for (idx, part) in parts.iter().enumerate() {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            nums[idx] = part.parse::<u64>().ok()?;
        }

        let prerelease = match pre_str {
            Some(p) => {
                let mut ids = Vec::new();
                for token in p.split('.') {
                    if token.is_empty()
                        || !token
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    {
                        return None;
                    }
                    if token.bytes().all(|b| b.is_ascii_digit()) {
                        match token.parse::<u64>() {
                            Ok(n) => ids.push(PrereleaseId::Numeric(n)),
                            Err(_) => ids.push(PrereleaseId::AlphaNumeric(token.to_string())),
                        }
                    } else {
                        ids.push(PrereleaseId::AlphaNumeric(token.to_string()));
                    }
                }
                ids
            }
            None => Vec::new(),
        };

        Some(SemVer {
            major: nums[0],
            minor: nums[1],
            patch: nums[2],
            revision: nums[3],
            prerelease,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }
}

impl PartialEq for SemVer {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        let core_cmp = (self.major, self.minor, self.patch, self.revision).cmp(&(
            other.major,
            other.minor,
            other.patch,
            other.revision,
        ));
        if core_cmp != Ordering::Equal {
            return core_cmp;
        }

        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            // Per SemVer 2.0.0: a normal version has higher precedence than a pre-release.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => self.prerelease.cmp(&other.prerelease),
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.revision != 0 {
            write!(
                f,
                "{}.{}.{}.{}",
                self.major, self.minor, self.patch, self.revision
            )?;
        } else {
            write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        }
        if !self.prerelease.is_empty() {
            write!(f, "-")?;
            for (i, id) in self.prerelease.iter().enumerate() {
                if i > 0 {
                    write!(f, ".")?;
                }
                write!(f, "{id}")?;
            }
        }
        Ok(())
    }
}

/// Strictly returns `true` only when both versions parse and `remote > local`.
/// Never reports an update when `local >= remote` or either version is malformed.
pub fn is_remote_newer(remote: &str, local: &str) -> bool {
    match (SemVer::parse(remote), SemVer::parse(local)) {
        (Some(r), Some(l)) => r > l,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v_prefix_and_compares_numerically() {
        let v1_9 = SemVer::parse("v1.9.0").unwrap();
        let v1_10 = SemVer::parse("1.10.0").unwrap();
        assert!(v1_10 > v1_9);
        assert!(is_remote_newer("v1.10.0", "1.9.0"));
        assert!(!is_remote_newer("1.9.0", "v1.10.0"));
        assert!(!is_remote_newer("V1.9.0", "1.9.0"));
    }

    #[test]
    fn handles_four_part_windows_versions() {
        let a = SemVer::parse("1.3.0.0").unwrap();
        let b = SemVer::parse("1.3.0").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), Ordering::Equal);
        assert!(!is_remote_newer("1.3.0", "1.3.0.0"));
        assert!(is_remote_newer("1.3.0.1", "1.3.0"));
        assert_eq!(SemVer::parse("1.2").unwrap(), SemVer::parse("1.2.0").unwrap());
    }

    #[test]
    fn handles_prerelease_ordering_per_semver() {
        let beta1 = SemVer::parse("1.0.0-beta.1").unwrap();
        let beta2 = SemVer::parse("1.0.0-beta.2").unwrap();
        let beta10 = SemVer::parse("1.0.0-beta.10").unwrap();
        let rc1 = SemVer::parse("1.0.0-rc.1").unwrap();
        let release = SemVer::parse("1.0.0").unwrap();
        let alpha_num = SemVer::parse("1.0.0-1").unwrap();
        let alpha_str = SemVer::parse("1.0.0-alpha").unwrap();

        assert!(alpha_num < alpha_str);
        assert!(beta1 < beta2);
        assert!(beta2 < beta10);
        assert!(beta10 < rc1);
        assert!(rc1 < release);
        assert!(is_remote_newer("1.0.0", "1.0.0-rc.1"));
        assert!(!is_remote_newer("1.0.0-beta.1", "1.0.0"));
    }

    #[test]
    fn strips_build_metadata() {
        let a = SemVer::parse("1.3.2+abc123").unwrap();
        let b = SemVer::parse("v1.3.2+def456").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn rejects_malformed_versions() {
        for bad in ["", " ", "abc", "1", "1.2.3.4.5", "v", "vv1.0.0", "1.0.0-", "1..0"] {
            assert!(SemVer::parse(bad).is_none(), "expected None for {bad:?}");
        }
        assert!(!is_remote_newer("not-a-ver", "1.0.0"));
        assert!(!is_remote_newer("1.0.0", "not-a-ver"));
    }

    #[test]
    fn local_ahead_of_remote_is_not_update() {
        assert!(!is_remote_newer("0.2.0", "0.2.1"));
        assert!(!is_remote_newer("1.3.2", "1.4.0"));
    }
}
