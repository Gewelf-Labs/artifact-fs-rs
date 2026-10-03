use regex::Regex;
use std::{net::IpAddr, sync::LazyLock};
use url::Url;

const MAX_LOG_STRING_BYTES: usize = 16 << 10;
const LOG_STRING_TRUNCATED_LABEL: &str = "[diagnostic truncated]";
static TOKEN_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(access_token|token|password|passwd|secret|key|authorization|x-token-auth)=([^&\s]+)",
    )
    .expect("valid redaction expression")
});

pub fn redact_remote_url(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if Url::parse(raw).is_err()
        || scheme_less_userinfo_start(raw).is_some()
        || Url::parse(raw)
            .ok()
            .is_some_and(|url| is_malformed_http_userinfo(raw, &url))
    {
        return redact_malformed_url(raw);
    }
    redact_url_parts(raw)
}

fn redact_url_parts(raw: &str) -> String {
    let mut end = raw.len();
    let query = raw.find('?');
    let fragment = raw.find('#');
    if let Some(i) = query.into_iter().chain(fragment).min() {
        end = i;
    }
    let mut prefix = raw[..end].to_owned();
    if let Some(authority_start) = raw.find("://").map(|i| i + 3) {
        let authority_end = raw[authority_start..end]
            .find('/')
            .map(|i| authority_start + i)
            .unwrap_or(end);
        let authority = &raw[authority_start..authority_end];
        if let Some(at) = authority.rfind('@') {
            let userinfo = &authority[..at];
            if !userinfo.is_empty() {
                prefix.replace_range(authority_start..authority_start + at, "REDACTED");
            }
        }
    }
    if raw.contains('?') {
        prefix.push_str("?REDACTED");
    }
    if raw.contains('#') {
        prefix.push_str("#REDACTED");
    }
    prefix
}

fn redact_malformed_url(raw: &str) -> String {
    let mut safe = raw.to_owned();
    if let Some(start) = malformed_authority_start(raw) {
        let end = raw[start..]
            .find(['?', '#'])
            .map(|i| start + i)
            .unwrap_or(raw.len());
        if let Some(at) = raw[start..end].rfind('@') {
            safe.replace_range(start..start + at, "REDACTED");
        } else if end < raw.len()
            && raw[end..].contains('@')
            && userinfo_like_before_path(&raw[start..end])
        {
            safe.replace_range(start..end, "REDACTED");
        }
    }
    safe = redact_token_pairs(&safe);
    redact_query_fragment(&safe)
}

fn redact_query_fragment(raw: &str) -> String {
    match (raw.find('?'), raw.find('#')) {
        (Some(q), Some(f)) if q < f => format!("{}?REDACTED#REDACTED", &raw[..q]),
        (Some(q), _) => format!("{}?REDACTED", &raw[..q]),
        (None, Some(f)) => format!("{}#REDACTED", &raw[..f]),
        (None, None) => raw.to_owned(),
    }
}

pub fn has_inline_credentials(raw: &str) -> bool {
    if raw.contains(['?', '#']) {
        return true;
    }
    if TOKEN_LIKE.is_match(raw) {
        return true;
    }
    if scheme_less_userinfo_start(raw).is_some() {
        return true;
    }
    if let Ok(parsed) = Url::parse(raw) {
        if is_malformed_http_userinfo(raw, &parsed) {
            return true;
        }
        let username = parsed.username();
        let has_password = parsed.password().is_some();
        if username.is_empty() && !has_password {
            return false;
        }
        match parsed.scheme().to_ascii_lowercase().as_str() {
            "http" | "https" => true,
            "ssh" => has_password || token_like_username(username),
            _ => true,
        }
    } else {
        malformed_authority_start(raw).is_some_and(|start| raw[start..].contains('@'))
            || (raw.contains("://") && raw.contains('@'))
            || scheme_less_userinfo_start(raw).is_some()
    }
}

pub fn redact_string(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut redacted = input.to_owned();
    if input.contains("://") || input.contains(['?', '#', '@']) {
        redacted = input
            .split(' ')
            .map(|part| {
                if should_redact_remote_token(part) {
                    redact_remote_token(part)
                } else {
                    part.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    redact_token_pairs(&redacted)
}

pub fn redact_log_string(input: &str, sensitive_values: &[&str]) -> String {
    let mut value = input.to_owned();
    let mut sorted = sensitive_values.to_vec();
    sorted.sort_by_key(|v| std::cmp::Reverse(v.len()));
    for secret in sorted.into_iter().filter(|v| !v.is_empty()) {
        value = value.replace(secret, "REDACTED_REMOTE");
        value = redact_truncated_sensitive_prefix(&value, secret);
    }
    value = redact_string(&value);
    if value.contains("://") || value.contains(['@', '?', '#']) {
        value = value
            .split(' ')
            .map(|token| {
                if !should_redact_remote_token(token) {
                    return token.to_owned();
                }
                let (start, end) = token_bounds(token);
                if start >= end {
                    return token.to_owned();
                }
                let core = &token[start..end];
                let remote_start = remote_start_index(core);
                format!(
                    "{}{}REDACTED_REMOTE{}",
                    &token[..start],
                    &core[..remote_start],
                    &token[end..]
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    if value.len() > MAX_LOG_STRING_BYTES {
        let mut boundary = MAX_LOG_STRING_BYTES;
        while !value.is_char_boundary(boundary) {
            boundary -= 1;
        }
        value.truncate(boundary);
        value.push('\n');
        value.push_str(LOG_STRING_TRUNCATED_LABEL);
    }
    value
}

fn token_bounds(token: &str) -> (usize, usize) {
    let start = token
        .char_indices()
        .find(|(_, c)| !"'\"([{<".contains(*c))
        .map(|(i, _)| i)
        .unwrap_or(token.len());
    let end = token
        .char_indices()
        .rev()
        .find(|(_, c)| !"'\")]}>,.:".contains(*c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    (start, end)
}

fn redact_truncated_sensitive_prefix(input: &str, sensitive: &str) -> String {
    let (body, suffix) = input
        .rfind("\n[")
        .filter(|_| input.ends_with(']'))
        .map(|i| (&input[..i], &input[i..]))
        .unwrap_or((input, ""));
    for end in (1..sensitive.len()).rev() {
        if !sensitive.is_char_boundary(end) {
            continue;
        }
        if let Some(prefix) = body.strip_suffix(&sensitive[..end]) {
            return format!("{prefix}REDACTED_REMOTE{suffix}");
        }
    }
    input.to_owned()
}

fn redact_token_pairs(input: &str) -> String {
    TOKEN_LIKE.replace_all(input, "$1=REDACTED").into_owned()
}
fn token_like_username(username: &str) -> bool {
    let lower = username.to_ascii_lowercase();
    [
        "ghp_",
        "github_pat_",
        "glpat-",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
        || lower == "x-token-auth"
        || lower == "oauth2"
}
fn is_real_host(host: &str) -> bool {
    host.contains('.') || host == "localhost" || host.parse::<IpAddr>().is_ok()
}
fn is_user_like_host(host: &str) -> bool {
    matches!(host, "user" | "user.name" | "first.last")
}
fn known_single_label_git_host(host: &str) -> bool {
    matches!(host, "git" | "ghe")
}
fn is_http_remote_like(raw: &str, scheme: &str) -> bool {
    matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || (scheme.is_empty() && malformed_authority_start(raw).is_some())
}
fn is_malformed_http_userinfo(raw: &str, url: &Url) -> bool {
    if !is_http_remote_like(raw, url.scheme()) {
        return false;
    }
    if malformed_authority_start(raw) == Some(0) && raw.contains('@') {
        return true;
    }
    let host = url.host_str().unwrap_or("");
    let path = url.path();
    if host.is_empty() || path.starts_with("/@") || raw_username_before_delimiter(raw) {
        return true;
    }
    if path.contains('@') {
        if slash_after_path_at(path) {
            return !(is_real_host(host)
                && !is_user_like_host(host)
                && path_before_at_segment_count(path) > 1);
        }
        return !valid_parsed_host_port(raw, url);
    }
    if raw_userinfo_candidate_has_password(raw) {
        let before_at = path.split('@').next().unwrap_or(path);
        if before_at.trim_matches('/').matches('/').count() > 0
            && is_real_host(host)
            && !is_user_like_host(host)
            && !slash_after_path_at(path)
        {
            return false;
        }
        return true;
    }
    false
}
fn valid_parsed_host_port(raw: &str, url: &Url) -> bool {
    let host = url.host_str().unwrap_or("");
    if host.is_empty() || is_user_like_host(host) {
        return false;
    }
    if url.path().contains('@') && !is_real_host(host) && !known_single_label_git_host(host) {
        return false;
    }
    if let Some(start) = raw.find("://").map(|i| i + 3) {
        let end = raw[start..]
            .find(['/', '?', '#'])
            .map(|i| start + i)
            .unwrap_or(raw.len());
        let authority = &raw[start..end];
        if authority.starts_with('[') {
            return true;
        }
        if authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| !port.is_empty())
        {
            return is_real_host(host) || known_single_label_git_host(host);
        }
        if authority.contains(':') {
            return false;
        }
    }
    true
}
fn raw_username_before_delimiter(raw: &str) -> bool {
    let Some(start) = malformed_authority_start(raw) else {
        return false;
    };
    let Some(at) = raw[start..].rfind('@').map(|i| start + i) else {
        return false;
    };
    raw[start..at]
        .find(['?', '#'])
        .is_some_and(|cut| userinfo_like_before_path(&raw[start..start + cut]))
}
fn raw_userinfo_candidate_has_password(raw: &str) -> bool {
    let Some(start) = malformed_authority_start(raw) else {
        return false;
    };
    let end = raw[start..]
        .find(['?', '#'])
        .map(|i| start + i)
        .unwrap_or(raw.len());
    raw[start..end]
        .rfind('@')
        .is_some_and(|at| raw[start..start + at].contains(':'))
}
fn slash_after_path_at(path: &str) -> bool {
    path.find('@').is_some_and(|at| path[at..].contains('/'))
}
fn path_before_at_segment_count(path: &str) -> usize {
    path.split('@')
        .next()
        .unwrap_or(path)
        .split('/')
        .filter(|s| !s.is_empty())
        .count()
}
fn malformed_authority_start(raw: &str) -> Option<usize> {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(i) = lower.find("://") {
        return Some(i + 3);
    }
    if let Some(_) = scheme_less_userinfo_start(raw) {
        return Some(0);
    }
    [
        "https://", "http://", "ssh://", "git://", "https:/", "http:/", "ssh:/", "git:/",
        "https//", "http//", "ssh//", "git//", "https:", "http:", "ssh:", "git:",
    ]
    .iter()
    .find(|prefix| lower.starts_with(**prefix))
    .map(|prefix| prefix.len())
}
fn userinfo_like_before_path(candidate: &str) -> bool {
    if candidate.is_empty() {
        return false;
    }
    if let Some((before, _)) = candidate.split_once('/') {
        before.contains(':') || !is_real_host(before)
    } else {
        true
    }
}
fn scheme_less_userinfo_start(raw: &str) -> Option<usize> {
    if raw.contains("://") || is_scp_style_remote(raw) {
        return None;
    }
    let end = raw.find(['/', '?', '#']).unwrap_or(raw.len());
    if end == 0 {
        return None;
    }
    let prefix = &raw[..end];
    let at = prefix.rfind('@');
    let colon = prefix.find(':');
    if colon.is_some_and(|c| at.is_some_and(|a| a > c) || raw[end..].contains('@')) {
        Some(0)
    } else {
        None
    }
}
fn is_scp_style_remote(raw: &str) -> bool {
    if raw.contains("://") {
        return false;
    }
    let end = raw.find(['/', '?', '#']).unwrap_or(raw.len());
    let prefix = &raw[..end];
    prefix
        .find('@')
        .is_some_and(|at| at > 0 && prefix.find(':').is_some_and(|colon| colon > at))
}
fn should_redact_remote_token(token: &str) -> bool {
    token.contains("://")
        || contains_remote_marker(token)
        || scheme_less_userinfo_start(token).is_some()
        || is_scp_style_remote(token)
}
fn contains_remote_marker(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    [
        "https:/", "http:/", "ssh:/", "git:/", "https//", "http//", "ssh//", "git//", "https:",
        "http:", "ssh:", "git:",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}
fn redact_remote_token(token: &str) -> String {
    let (start, end) = token_bounds(token);
    if start >= end {
        return token.to_owned();
    }
    let core = &token[start..end];
    let mut prefix = String::new();
    let mut rest = core;
    loop {
        let sep = rest.find([',', ';']);
        let Some(sep) = sep else {
            prefix.push_str(&redact_single_remote_core(rest));
            break;
        };
        let next = rest[sep + 1..].trim_start_matches(' ');
        if separator_inside_userinfo(rest, sep) || !has_split_remote_marker(next) {
            prefix.push_str(&redact_single_remote_core(rest));
            break;
        }
        prefix.push_str(&redact_single_remote_core(&rest[..sep]));
        prefix.push(rest.as_bytes()[sep] as char);
        rest = &rest[sep + 1..];
    }
    format!("{}{}{}", &token[..start], prefix, &token[end..])
}
fn redact_single_remote_core(core: &str) -> String {
    let start = remote_start_index(core);
    format!("{}{}", &core[..start], redact_remote_url(&core[start..]))
}
fn separator_inside_userinfo(core: &str, sep: usize) -> bool {
    let remote_start = remote_start_index(&core[..sep]);
    if core[remote_start..sep].contains('@') {
        return false;
    }
    let Some(authority_start) = authority_start_in_core(core, remote_start) else {
        return false;
    };
    let candidate = &core[authority_start..sep];
    if !userinfo_like_before_path(candidate) {
        return false;
    }
    if complete_url_before_separator(&core[remote_start..sep]) {
        return false;
    }
    let next_end = core[sep + 1..]
        .find(' ')
        .map(|i| sep + 1 + i)
        .unwrap_or(core.len());
    core[sep + 1..next_end].contains('@')
}
fn authority_start_in_core(core: &str, remote_start: usize) -> Option<usize> {
    let rest = core[remote_start..].to_ascii_lowercase();
    ["://", ":/", "//", ":"]
        .iter()
        .filter_map(|marker| rest.find(marker).map(|i| remote_start + i + marker.len()))
        .min()
}
fn complete_url_before_separator(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if url.scheme().is_empty()
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let host = url.host_str().unwrap_or("");
    host.starts_with('[') || is_real_host(host) || known_single_label_git_host(host)
}
fn has_split_remote_marker(s: &str) -> bool {
    has_separate_remote_marker(s)
        || contains_remote_marker(s)
        || scheme_less_userinfo_start(s).is_some()
        || is_scp_style_remote(s)
}
fn has_separate_remote_marker(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    ["https://", "http://", "ssh://", "git://"]
        .iter()
        .any(|marker| lower.starts_with(marker))
}
fn remote_start_index(s: &str) -> usize {
    let lower = s.to_ascii_lowercase();
    let markers = [
        "https://", "http://", "ssh://", "git://", "https:/", "http:/", "ssh:/", "git:/",
        "https//", "http//", "ssh//", "git//", "https:", "http:", "ssh:", "git:",
    ];
    if let Some(index) = markers.iter().filter_map(|marker| lower.find(marker)).min() {
        return index;
    }
    if let Some(at) = s.find('@').filter(|at| s[*at..].contains(['?', '#'])) {
        if let Some(eq) = s[..at].rfind('=') {
            return eq + 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redaction_vectors_preserved() {
        let vectors = [
            (
                "https://user:pass@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "https://example.com/org/repo.git?token=abc#fragment",
                "https://example.com/org/repo.git?REDACTED#REDACTED",
            ),
            (
                "ssh://user@example.com/org/repo.git",
                "ssh://REDACTED@example.com/org/repo.git",
            ),
            ("file:///tmp/repo@2026.git", "file:///tmp/repo@2026.git"),
            (
                "https://git.example.com/team/repo@2026/archive.git",
                "https://git.example.com/team/repo@2026/archive.git",
            ),
        ];
        for (raw, expected) in vectors {
            assert_eq!(redact_remote_url(raw), expected, "{raw}");
        }
        assert!(has_inline_credentials("https://user:pass@example.com/repo"));
        assert!(has_inline_credentials(
            "https://example.com/repo?private=true"
        ));
        assert!(!has_inline_credentials("git@example.com:org/repo.git"));
    }
    #[test]
    fn log_redaction_bounds_and_masks_remote_references() {
        let secret = "https://credential-user:super-secret@example.com/org/repo.git";
        let redacted = redact_log_string(&format!("failed {secret}"), &[]);
        assert!(!redacted.contains("credential-user") && !redacted.contains("super-secret"));
        let long = redact_log_string(&"x".repeat(MAX_LOG_STRING_BYTES * 2), &[]);
        assert!(long.len() <= MAX_LOG_STRING_BYTES + LOG_STRING_TRUNCATED_LABEL.len() + 1);
        assert!(long.ends_with(LOG_STRING_TRUNCATED_LABEL));
    }

    #[test]
    fn log_redaction_removes_private_remote_references_and_supplied_paths() {
        for input in [
            "fatal: repository 'https://github.example.com/private/repo.git' not found",
            "clone https://user:secret@example.com/org/repo.git failed",
            "fetch git@example.com:private/repo.git failed",
        ] {
            let got = redact_log_string(input, &[]);
            assert!(got.contains("REDACTED_REMOTE"), "{input} -> {got}");
            for secret in [
                "github.example.com",
                "private/repo.git",
                "user",
                "secret",
                "example.com",
                "org/repo.git",
            ] {
                assert!(!got.contains(secret), "{input} leaked {secret}: {got}");
            }
        }
        for remote in [
            "/private/customer/repo.git",
            "github.example.com:private/repo.git",
        ] {
            let got =
                redact_log_string(&format!("fatal: repository {remote} not found"), &[remote]);
            assert!(
                !got.contains(remote) && got.contains("REDACTED_REMOTE"),
                "exact {remote}: {got}"
            );
            let partial = &remote[..remote.len() - 4];
            let got = redact_log_string(
                &format!("fatal: repository {partial}\n[git stderr truncated]"),
                &[remote],
            );
            assert!(
                !got.contains(partial) && got.contains("REDACTED_REMOTE"),
                "partial {partial}: {got}"
            );
            assert!(got.contains("[git stderr truncated]"));
        }
    }
}

#[cfg(test)]
mod source_compatibility {
    use super::*;
    #[test]
    fn go_auth_inline_compatibility_vectors() {
        let cases: &[(&str, bool, &str)] = &[
            (
                "https://token@example.com/org/repo.git",
                true,
                "https userinfo",
            ),
            (
                "https://github.com/org/repo.git?access_token=secret",
                true,
                "token query parameter",
            ),
            (
                "https://github.com/org/repo.git?x-token-auth=secret",
                true,
                "token-like query parameter",
            ),
            (
                "https://github.com/org/repo.git?sig=s3cr3t",
                true,
                "unrecognized query secret",
            ),
            (
                "https://github.com/org/repo.git?ref=main",
                true,
                "benign-looking query",
            ),
            (
                "https://github.com/org/repo.git#access_token=secret",
                true,
                "fragment secret",
            ),
            (
                "https://github.com/org/repo.git#",
                true,
                "empty fragment marker",
            ),
            (
                "https://ghp_secret/@github.com/org/repo.git",
                true,
                "malformed https userinfo path split",
            ),
            (
                "https://ghp_secret/part@example.com/org/repo.git",
                true,
                "malformed https username path continuation",
            ),
            (
                "https://ghp_secret/part?x@example.com/org/repo.git",
                true,
                "malformed https username query continuation",
            ),
            (
                "https://ghp_secret/part@example.com",
                true,
                "malformed https username single-label path",
            ),
            (
                "https://ghp_secret:8443/part@example.com",
                true,
                "malformed https username ported single-label path",
            ),
            (
                "https:/user:ghp_secret@github.com/org/repo.git",
                true,
                "malformed https userinfo missing slash",
            ),
            (
                "https://user:123/ss@example.com/org/repo.git",
                true,
                "malformed https userinfo numeric prefix",
            ),
            (
                "https//ghp_secret@github.com/org/repo.git",
                true,
                "malformed https userinfo missing colon",
            ),
            (
                "https//ghp_secret%zz@github.com/org/repo.git",
                true,
                "malformed https parse error missing colon",
            ),
            (
                "https://github.com/org/repo.git?",
                true,
                "empty query marker",
            ),
            (
                "https://user%zz@github.com/org/repo.git",
                true,
                "malformed userinfo",
            ),
            (
                "https://github.com/org/%zz.git?sig=s3cr3t",
                true,
                "malformed query secret",
            ),
            ("git@github.com:org/repo.git", false, "scp-style ssh"),
            (
                "alice:ghp_secret@github.com:org/repo.git",
                true,
                "scheme-less malformed userinfo",
            ),
            (
                "x-token-auth:secret@bitbucket.org/org/repo.git",
                true,
                "scheme-less bitbucket token userinfo",
            ),
            (
                "git@github.com:org/repo.git?sig=s3cr3t",
                true,
                "scp-style ssh with query",
            ),
            (
                "git@github.com:org/repo.git#access_token=secret",
                true,
                "scp-style ssh with fragment",
            ),
            (
                "git@example.com:repo:v1@2026.git",
                false,
                "scp-style root path with at sign",
            ),
            (
                "ssh://git@github.com/org/repo.git",
                false,
                "ssh username only",
            ),
            (
                "ssh://ghp_abcdefghijklmnopqrstuvwxyz@github.com/org/repo.git",
                true,
                "ssh token username",
            ),
            (
                "ssh://token-admin@git.example.com/org/repo.git",
                false,
                "ssh username containing token",
            ),
            (
                "git://ghp_secret@github.com/org/repo.git",
                true,
                "git protocol username only",
            ),
            (
                "ssh://git@github.com/org/repo.git?ref=main",
                true,
                "ssh username with query",
            ),
            (
                "ssh://git:secret@github.com/org/repo.git",
                true,
                "ssh password",
            ),
            (
                "https://github.com/org/repo.git",
                false,
                "plain https remote",
            ),
            (
                "file:///tmp/repo@2026.git",
                false,
                "file URL path with at sign",
            ),
            (
                "https://git.example.com/team/repo@2026.git",
                false,
                "https path with at sign",
            ),
            (
                "https://git.example.com:8443/team/repo@2026.git",
                false,
                "https ported path with at sign",
            ),
            (
                "https://git.example.com/team/repo:v1@2026.git",
                false,
                "https path with colon and at sign",
            ),
            (
                "https://user.example.com/team/repo:v1@2026.git",
                false,
                "user subdomain path with colon and at sign",
            ),
            (
                "https://git.example.com/repo:v1@2026.git",
                false,
                "root https path with colon and at sign",
            ),
            (
                "https://git/repo:v1@2026.git",
                false,
                "single label https path with colon and at sign",
            ),
            (
                "https://git:8443/team/repo@2026.git",
                false,
                "single label ported https path with at sign",
            ),
            (
                "https://git:8443/repo@2026.git",
                false,
                "single label ported root https path with at sign",
            ),
            (
                "https://ghe:8443/team/repo@2026.git",
                false,
                "ghe ported https path with at sign",
            ),
            (
                "https://git.example.com/team/repo@2026/archive.git",
                false,
                "real host path with at sign continuation",
            ),
            (
                "https://git.example.com:8443/team/repo@2026/archive.git",
                false,
                "real host ported path with at sign continuation",
            ),
            (
                "https://localhost/team/repo:v1@2026.git",
                false,
                "localhost path with colon and at sign",
            ),
        ];
        for (raw, expected, name) in cases {
            assert_eq!(has_inline_credentials(raw), *expected, "{name}: {raw}");
        }
    }
}

#[cfg(test)]
mod go_redaction_outputs {
    use super::*;
    #[test]
    fn matches_go_redaction_outputs() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "redact_remote_url",
                "https://github.com/org/repo.git?sig=s3cr3t",
                "https://github.com/org/repo.git?REDACTED",
            ),
            (
                "redact_remote_url",
                "https://github.com/org/repo.git#access_token=ghp_secret",
                "https://github.com/org/repo.git#REDACTED",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret%zz@github.com/org/repo.git",
                "https://REDACTED@github.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://user:pa#ss@example.com/org/repo.git",
                "https://REDACTED#REDACTED",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret#@github.com/org/repo.git",
                "https://REDACTED#REDACTED",
            ),
            (
                "redact_remote_url",
                "https://user:pa/ss@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret%zz:password=abc@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "git@github.com:org/repo.git?sig=s3cr3t",
                "git@github.com:org/repo.git?REDACTED",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret/@github.com/org/repo.git",
                "https://REDACTED@github.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https:/user:ghp_secret@github.com/org/repo.git",
                "REDACTED@github.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://user:123/ss@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://user:123/dir/ss@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://user.name:pa/ss@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://user.name:123/dir/ss@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://first.last:123/dir/ss@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://john.doe:123/ghp_secret@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret/part@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret/part?x@example.com/org/repo.git",
                "https://REDACTED?REDACTED",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret/part@example.com",
                "https://REDACTED@example.com",
            ),
            (
                "redact_remote_url",
                "https://ghp_secret:8443/part@example.com",
                "https://REDACTED@example.com",
            ),
            (
                "redact_remote_url",
                "https://git.example.com/team/repo@2026/archive.git",
                "https://git.example.com/team/repo@2026/archive.git",
            ),
            (
                "redact_remote_url",
                "file:///tmp/repo@2026.git",
                "file:///tmp/repo@2026.git",
            ),
            (
                "redact_remote_url",
                "https://ghp.secret/part@example.com/org/repo.git",
                "https://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_remote_url",
                "https//ghp_secret@github.com/org/repo.git",
                "https//REDACTED@github.com/org/repo.git",
            ),
            (
                "redact_string",
                "fatal: https://ghp_secret%zz:password=abc@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: unable to access 'https://user:pass@example.com/org/repo.git/': failed",
                "fatal: unable to access 'https://REDACTED@example.com/org/repo.git/': failed",
            ),
            (
                "redact_string",
                "fatal: git@github.com:org/repo.git?sig=s3cr3t failed",
                "fatal: git@github.com:org/repo.git?REDACTED failed",
            ),
            (
                "redact_remote_url",
                "ssh://git:sec%zzret@example.com/org/repo.git",
                "ssh://REDACTED@example.com/org/repo.git",
            ),
            (
                "redact_string",
                "fatal: ssh:/git:pa/ss@github.com/org/repo.git failed",
                "fatal: REDACTED@github.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: remote=ssh:/git:pa/ss@github.com/org/repo.git failed",
                "fatal: remote=REDACTED@github.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https:/user:ghp_secret@github.com/org/repo.git failed",
                "fatal: REDACTED@github.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: remote=https:/user:ghp_secret@github.com/org/repo.git failed",
                "fatal: remote=REDACTED@github.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: remote=https//ghp_secret@github.com/org/repo.git failed",
                "fatal: remote=https//REDACTED@github.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "remotes=ssh://git@github.com/org/repo.git,https://ghp_secret@example.com/private.git",
                "remotes=ssh://REDACTED@github.com/org/repo.git,https://REDACTED@example.com/private.git",
            ),
            (
                "redact_string",
                "remotes=https://git.example.com:8443/team/repo.git,https://ghp_secret@example.com/private.git",
                "remotes=https://git.example.com:8443/team/repo.git,https://REDACTED@example.com/private.git",
            ),
            (
                "redact_string",
                "remotes=https://git:8443/team/repo.git,https://ghp_secret@example.com/private.git",
                "remotes=https://git:8443/team/repo.git,https://REDACTED@example.com/private.git",
            ),
            (
                "redact_string",
                "remotes=https://git.example.com/repo.git,alice:ghp_secret@github.com:org/repo.git",
                "remotes=https://git.example.com/repo.git,REDACTED@github.com:org/repo.git",
            ),
            (
                "redact_string",
                "remotes=https://git.example.com/repo.git;alice:ghp_secret@github.com:org/repo.git",
                "remotes=https://git.example.com/repo.git;REDACTED@github.com:org/repo.git",
            ),
            (
                "redact_string",
                "fatal: https://github.com/org/repo.git?sig=abc,def failed",
                "fatal: https://github.com/org/repo.git?REDACTED failed",
            ),
            (
                "redact_string",
                "fatal: https://user:pa,ss@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://user:pa;http:ss@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://user:pa,http:ss?x@example.com/org/repo.git failed",
                "fatal: https://REDACTED?REDACTED failed",
            ),
            (
                "redact_string",
                "fatal: https://user:pa,https://ss@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://user:pa/ss,https://x@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://user:pa/ss;https://x@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://use,r:pass@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://use;r:pass@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://user:pa;http:ss#x@example.com/org/repo.git failed",
                "fatal: https://REDACTED#REDACTED failed",
            ),
            (
                "redact_remote_url",
                "https://user:pa/ss?x@example.com/org/repo.git",
                "https://REDACTED?REDACTED",
            ),
            (
                "redact_remote_url",
                "https://user:pa/ss#x@example.com/org/repo.git",
                "https://REDACTED#REDACTED",
            ),
            (
                "redact_string",
                "fatal: https://user:8443/ss,https://x@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: https://user:8443/ss;https://x@example.com/org/repo.git failed",
                "fatal: https://REDACTED@example.com/org/repo.git failed",
            ),
            (
                "redact_string",
                "fatal: what? failed issue#123",
                "fatal: what? failed issue#123",
            ),
            (
                "redact_string",
                "contact dev@example.com? issue#123",
                "contact dev@example.com? issue#123",
            ),
            (
                "redact_string",
                "fatal: https//ghp_secret,http:ss?x@example.com/org/repo.git failed",
                "fatal: https//REDACTED?REDACTED failed",
            ),
            (
                "redact_string",
                "fatal: https//ghp_secret;http:ss#x@example.com/org/repo.git failed",
                "fatal: https//REDACTED#REDACTED failed",
            ),
            (
                "redact_remote_url",
                "https://github.com/%zz?access_token=abc@def",
                "https://github.com/%zz?REDACTED",
            ),
            (
                "redact_remote_url",
                "alice:ghp_secret@github.com:org/repo.git",
                "REDACTED@github.com:org/repo.git",
            ),
            (
                "redact_remote_url",
                "x-token-auth:secret@bitbucket.org/org/repo.git",
                "REDACTED@bitbucket.org/org/repo.git",
            ),
            (
                "redact_remote_url",
                "alice:ghp_secret#@github.com:org/repo.git",
                "REDACTED#REDACTED",
            ),
        ];
        for (function, input, expected) in cases {
            let actual = if *function == "redact_remote_url" {
                redact_remote_url(input)
            } else {
                redact_string(input)
            };
            assert_eq!(actual, *expected, "{function}({input:?})");
        }
    }
}
