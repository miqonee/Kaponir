//! Client-facing startup hints, never a listener, upstream, probe or browser target.
use anyhow::{Result, anyhow, ensure};

const INVALID: &str = "KAPONIR_PUBLIC_URL must be an absolute http(s) origin, with no credentials, path, query or fragment";

pub(super) fn from_env(listen: &str) -> String {
    if let Some(value) = std::env::var_os("KAPONIR_PUBLIC_URL")
        && !value.is_empty()
    {
        if let Some(origin) = value.to_str().and_then(|raw| parse(raw).ok()) {
            return origin;
        }
        // Never echo a mistaken URL containing a token or terminal controls.
        eprintln!(
            "kaponir: ignoring invalid KAPONIR_PUBLIC_URL; expected an HTTP(S) origin without credentials or a path"
        );
    }
    format!("http://{}", super::ui_host(listen))
}

fn parse(raw: &str) -> Result<String> {
    // Validate the original spelling as well: URL parsers normalize slashes,
    // whitespace and dot segments. Only output a shell-safe HTTP(S) origin.
    let authority = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .ok_or_else(|| anyhow!(INVALID))?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    ensure!(
        !authority.is_empty()
            && authority.bytes().all(|b| b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'.' | b'_' | b':' | b'[' | b']'))
            && !authority.ends_with(':'),
        INVALID
    );
    let url = reqwest::Url::parse(raw).map_err(|_| anyhow!(INVALID))?;
    ensure!(
        url.host().is_some() && url.port_or_known_default().is_some_and(|p| p != 0),
        INVALID
    );
    Ok(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_origins() {
        for (input, expected) in [
            ("https://Example.test:443/", "https://example.test"),
            ("http://[::1]:8787/", "http://[::1]:8787"),
            ("http://0.0.0.0:8787", "http://0.0.0.0:8787"),
        ] {
            assert_eq!(parse(input).unwrap(), expected);
        }
    }
    #[test]
    fn invalid_input_is_never_echoed() {
        for input in [
            "ftp://a",
            "http://",
            "https:///x",
            "https://x/root",
            "https://x/..",
            "https://x?key",
            "https://x#",
            "https://user:password@x",
            "https://x:0",
            "https://x:",
            "https://x:65536",
            "https://x//",
            "https://x\\a",
            "https://x\n",
            "https://x$(cmd)",
            "http://x;cmd",
            "http://x%0A",
            "http://[::bad",
        ] {
            assert_eq!(parse(input).unwrap_err().to_string(), INVALID, "{input:?}");
        }
    }
}
