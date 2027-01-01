//! The web links that a guest's programs open, which the host opens in the user's default browser.
//!
//! Only `http` and `https` links cross. Each step checks a link again, because the host hands it to
//! its shell, and a shell that is given a file's path or another scheme runs a program on the host.

/// The longest link that crosses, in bytes.
///
/// The host's shell gives the link to the browser on its command line, and a Windows command
/// line holds at most 32767 characters. A link this long leaves room for the browser's own
/// path and options; no real page needs a longer one.
pub const MAX_BYTES: usize = 32_000;

/// Checks that `url` is a web link the host may open, and returns it without the spaces
/// around it. The scheme is `http` or `https` (in any case), a host follows `//`, and the link
/// has no whitespace or control character, which a correctly encoded link never has.
pub fn checked(url: &str) -> Result<&str, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("the link is empty".into());
    }
    if url.len() > MAX_BYTES {
        return Err(format!(
            "the link is {} bytes long, longer than the {MAX_BYTES} the host opens",
            url.len()
        ));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("the link contains a space or a control character".into());
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return Err("the link has no scheme".into());
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(format!(
            "only http and https links open on the host, not {:?}",
            scheme.chars().take(32).collect::<String>()
        ));
    }
    let Some(rest) = rest.strip_prefix("//") else {
        return Err("the link has no host after its scheme".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if host.is_empty() || host.starts_with(':') || host.contains('\\') {
        return Err("the link names no host".into());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_fr24_only_http_and_https_links_are_accepted() {
        assert_eq!(
            checked(" https://example.com/a?b=c#d ").unwrap(),
            "https://example.com/a?b=c#d"
        );
        assert!(checked("HTTP://example.com").is_ok());
        assert!(checked("http://user@example.com:8080/").is_ok());
        for bad in [
            "",
            "file:///C:/Windows/System32/calc.exe",
            "C:\\Windows\\System32\\calc.exe",
            "calc.exe",
            "javascript:alert(1)",
            "ms-settings:",
            "mailto:a@example.com",
            "intent://example.com#Intent;end",
            "https:example.com",
            "https://",
            "http:///etc/passwd",
            "https://exa mple.com",
            "https://example.com/a\nb",
            "http://\\\\server\\share",
        ] {
            assert!(checked(bad).is_err(), "{bad:?} was accepted");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_BYTES));
        assert!(checked(&long).is_err());
    }
}
