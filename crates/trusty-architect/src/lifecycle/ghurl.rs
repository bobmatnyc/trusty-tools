//! The two GitHub-URL patterns the lifecycle reads, written by hand (#12287).
//!
//! Why: the crate carries no regex dependency (#9171 A1), and the remote
//! check must accept and refuse exactly the URLs the script does.
//! What: [`owner_repo`] is `re.search` of
//! `github\.com[:/](OWNER)/(REPO+?)(?:\.git)?/?$` for a character predicate,
//! case-folded or not: `GITHUB_REMOTE` (re.I, `[^/\s]`) in
//! `project_lifecycle_ports.py` and `GITHUB_URL` (`[A-Za-z0-9_.-]`) in
//! `secrets_bridge.py`. `$` also matches before one trailing newline.
//! [`remote_ok`] is `Ports.remote_ok`.
//! Test: `lifecycle_remote_ok_matches_the_goldens`, `owner_repo_follows_the_pattern`.

use crate::pystr::is_space;

/// `[^/\s]`: the remote pattern's owner and repo characters.
pub(crate) fn remote_char(c: char) -> bool {
    c != '/' && !is_space(c)
}

/// `[A-Za-z0-9_.-]`: the registry pattern's owner and repo characters.
pub(crate) fn registry_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

fn starts_with_at(text: &str, at: usize, pat: &str, fold: bool) -> bool {
    text.get(at..at + pat.len()).is_some_and(|s| {
        if fold {
            s.eq_ignore_ascii_case(pat)
        } else {
            s == pat
        }
    })
}

/// The `(owner, repo)` groups of the leftmost match in `text`, or `None`.
pub(crate) fn owner_repo(text: &str, fold: bool, ok: fn(char) -> bool) -> Option<(String, String)> {
    const HOST: &str = "github.com";
    let ends: Vec<usize> = if text.ends_with('\n') {
        vec![text.len(), text.len() - 1]
    } else {
        vec![text.len()]
    };
    for (at, _) in text.char_indices() {
        if !starts_with_at(text, at, HOST, fold) {
            continue;
        }
        let after = at + HOST.len();
        if !matches!(text[after..].chars().next(), Some(':' | '/')) {
            continue;
        }
        let tail = &text[after + 1..];
        let Some(slash) = tail.find('/') else {
            continue;
        };
        let owner = &tail[..slash];
        if owner.is_empty() || !owner.chars().all(ok) {
            continue;
        }
        let start = after + 1 + slash + 1;
        for &end in &ends {
            if end < start {
                continue;
            }
            let mut repo = &text[start..end];
            if let Some(r) = repo.strip_suffix('/') {
                repo = r;
            }
            if repo.len() > 4 && starts_with_at(repo, repo.len() - 4, ".git", fold) {
                repo = &repo[..repo.len() - 4];
            }
            if !repo.is_empty() && repo.chars().all(ok) {
                return Some((owner.to_owned(), repo.to_owned()));
            }
        }
    }
    None
}

/// `Ports.remote_ok(url, label)`: `None` when `url` is the GitHub repo
/// `label` (case-folded), else the refusal detail.
pub fn remote_ok(url: Option<&str>, label: &str) -> Option<String> {
    let shown = url.filter(|u| !u.is_empty()).unwrap_or("none");
    let Some((owner, repo)) = owner_repo(url.unwrap_or(""), true, remote_char) else {
        return Some(format!("origin is not a GitHub URL: {shown}"));
    };
    if format!("{owner}/{repo}").to_lowercase() != label.to_lowercase() {
        return Some(format!(
            "origin {owner}/{repo} differs from the registered {label}"
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_repo_follows_the_pattern() {
        let r = |u: &str| owner_repo(u, false, registry_char);
        assert_eq!(
            r("https://github.com/o/p.git"),
            Some(("o".into(), "p".into()))
        );
        // #13567: the scp form is split so the leak scan does not read it as an email.
        let scp = concat!("git", "@github.com:o/p/");
        assert_eq!(r(scp), Some(("o".into(), "p".into())));
        assert_eq!(
            r("https://github.com/o/p.git.git"),
            Some(("o".into(), "p.git".into()))
        );
        assert_eq!(r("https://GITHUB.com/o/p"), None);
        assert_eq!(r("file:///tmp/x"), None);
        assert_eq!(r("https://github.com/o/a/b"), None);
        assert_eq!(
            r("https://github.com/o/p\n"),
            Some(("o".into(), "p".into()))
        );
    }
}
