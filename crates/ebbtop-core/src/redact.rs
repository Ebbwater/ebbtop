//! Best-effort redaction of secret-shaped values in command lines.
//!
//! The agent redacts before sending, and the client redacts again on decode so
//! an older agent cannot put a secret-shaped value into the detail inspector.
//! This is a display filter, not a guarantee.

const REDACTED: &str = "[redacted]";

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "access_key",
    "private_key",
    "credential",
    "authorization",
];

fn is_sensitive_key(key: &str) -> bool {
    let k = key.trim_start_matches('-').to_ascii_lowercase();
    SENSITIVE_KEYS.iter().any(|s| k.contains(s))
}

fn is_sensitive_flag(tok: &str) -> bool {
    let t = tok.trim_matches('"').trim_matches('\'');
    if !t.starts_with('-') {
        return false;
    }
    // Only the flag name is sensitive. Matching the whole token would treat
    // `--url=postgres://user:secret@host` as a password flag because the
    // value contains "secret".
    let name = t.split('=').next().unwrap_or(t);
    is_sensitive_key(name)
}

fn redact_url(tok: &str) -> Option<String> {
    let scheme_end = tok.find("://")? + 3;
    let at = tok[scheme_end..].find('@')? + scheme_end;
    if at == scheme_end {
        return None;
    }
    Some(format!("{}[redacted]{}", &tok[..scheme_end], &tok[at..]))
}

/// Return `input` with secret-shaped values replaced by `[redacted]`.
pub fn redact_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len());
    let mut redact_next = false;
    for (i, tok) in input.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if redact_next {
            out.push_str(REDACTED);
            redact_next = false;
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if let Some(pos) = lower.find("authorization:") {
            out.push_str(&tok[..pos + "authorization:".len()]);
            out.push_str(REDACTED);
            return out;
        }
        if let Some(eq) = tok.find('=') {
            let (key, _) = tok.split_at(eq);
            if is_sensitive_key(key) {
                out.push_str(key);
                out.push('=');
                out.push_str(REDACTED);
                continue;
            }
        }
        if is_sensitive_flag(tok) {
            out.push_str(tok);
            redact_next = true;
            continue;
        }
        match redact_url(tok) {
            Some(v) => out.push_str(&v),
            None => out.push_str(tok),
        }
    }
    if redact_next {
        out.push(' ');
        out.push_str(REDACTED);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_equals_form() {
        assert_eq!(
            redact_secrets("nginx --password=hunter2 --port=8080"),
            "nginx --password=[redacted] --port=8080"
        );
    }

    #[test]
    fn redacts_space_form() {
        assert_eq!(
            redact_secrets("app --token abc123 --verbose"),
            "app --token [redacted] --verbose"
        );
    }

    #[test]
    fn redacts_environment_secrets() {
        assert_eq!(
            redact_secrets("env AWS_SECRET_ACCESS_KEY=abc GITHUB_TOKEN=xyz"),
            "env AWS_SECRET_ACCESS_KEY=[redacted] GITHUB_TOKEN=[redacted]"
        );
    }

    #[test]
    fn redacts_url_userinfo() {
        assert_eq!(
            redact_secrets("psql postgres://user:pass@db.local/app"),
            "psql postgres://[redacted]@db.local/app"
        );
    }

    #[test]
    fn redacts_authorization_header() {
        assert_eq!(
            redact_secrets("curl -H Authorization: Bearer abc.def https://x"),
            "curl -H Authorization:[redacted]"
        );
    }

    #[test]
    fn leaves_ordinary_arguments_alone() {
        let cmd = "sleep 30 --port 8080 -p 5432 --user=svc-user";
        assert_eq!(redact_secrets(cmd), cmd);
    }

    #[test]
    fn trailing_flag_is_redacted() {
        assert_eq!(
            redact_secrets("app --password"),
            "app --password [redacted]"
        );
    }
}
