//! Refuse message bodies that look like they carry credentials. A best-effort net: the tool
//! descriptions also tell agents never to share secrets.

fn run_after(s: &str, prefix: &str, min: usize, ok: fn(char) -> bool) -> bool {
    let mut rest = s;
    while let Some(i) = rest.find(prefix) {
        let tail = &rest[i + prefix.len()..];
        if tail.chars().take_while(|c| ok(*c)).count() >= min {
            return true;
        }
        rest = &rest[i + prefix.len()..];
    }
    false
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn upper_alnum(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

/// Name of the first credential pattern found, if any.
pub fn find(body: &str) -> Option<&'static str> {
    if body.contains("-----BEGIN") && body.contains("PRIVATE KEY") {
        return Some("private key block");
    }
    let checks: [(&str, usize, fn(char) -> bool, &'static str); 9] = [
        ("sk-ant-", 20, token_char, "Anthropic API key"),
        ("sk-proj-", 20, token_char, "OpenAI API key"),
        ("sk-", 32, token_char, "API secret key"),
        ("ghp_", 30, token_char, "GitHub token"),
        ("github_pat_", 30, token_char, "GitHub token"),
        ("glpat-", 20, token_char, "GitLab token"),
        ("xoxb-", 20, token_char, "Slack token"),
        ("AKIA", 16, upper_alnum, "AWS access key"),
        ("AIza", 35, token_char, "Google API key"),
    ];
    checks.iter().find(|(p, n, f, _)| run_after(body, p, *n, *f)).map(|c| c.3)
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn flags_keys() {
        assert_eq!(find("use sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123"), Some("Anthropic API key"));
        assert_eq!(find("AKIAABCDEFGHIJKLMNOP"), Some("AWS access key"));
        assert!(find("-----BEGIN OPENSSH PRIVATE KEY-----").is_some());
    }

    #[test]
    fn ignores_normal_text() {
        assert_eq!(find("the risk-taking ask- grading at 00:08, see /tmp/x.md"), None);
        assert_eq!(find("AKIA is a prefix"), None);
    }
}
