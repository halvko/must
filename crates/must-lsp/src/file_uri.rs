//! `file:` URIs and the absolute paths they name, both ways (RFC 8089).
//!
//! A URI always separates with `/` and percent-encodes; a Windows path has a
//! drive (`file:///C:/x` is `C:\x`) or a server (`file://srv/share/x` is
//! `\\srv\share\x`). Both directions do their work in a private function
//! that takes the platform as an argument, so the tests check both
//! platforms' rules wherever they run.

use std::path::{Path, PathBuf};

/// The absolute path a `file:` URI names. `None` for any other scheme (an
/// unsaved buffer, say), for a URI with a user or port, and for one naming
/// no absolute path on this platform: a server's file on Unix, a path with
/// no drive on Windows.
pub(crate) fn to_path(uri: &lsp_types::Uri) -> Option<PathBuf> {
    to_path_on(uri, cfg!(windows)).map(PathBuf::from)
}

/// The `file:` URI naming the absolute path `path`; `None` for a path that
/// is not absolute, or not UTF-8.
pub fn from_path(path: &Path) -> Option<lsp_types::Uri> {
    from_path_on(path.to_str()?, cfg!(windows))?.parse().ok()
}

fn to_path_on(uri: &lsp_types::Uri, windows: bool) -> Option<String> {
    if !uri.scheme()?.as_str().eq_ignore_ascii_case("file") {
        return None;
    }
    let host = match uri.authority() {
        Some(authority) if authority.userinfo().is_some() || authority.port().is_some() => {
            return None;
        }
        Some(authority) => authority.host().as_str(),
        None => "",
    };
    let host = if host.eq_ignore_ascii_case("localhost") {
        ""
    } else {
        host
    };
    let path = uri.path().as_estr().decode().into_string().ok()?;
    if !windows {
        return (host.is_empty() && path.starts_with('/')).then(|| path.into_owned());
    }
    let path = path.replace('/', "\\");
    if !host.is_empty() {
        // `\\srv\share`: a server's path needs a share.
        return (path.len() > 1).then(|| format!(r"\\{host}{path}"));
    }
    // `\C:\x`: the drive's path, without the slash a URI path starts with.
    let drive = path.strip_prefix('\\')?;
    has_drive(drive).then(|| drive.to_owned())
}

fn from_path_on(path: &str, windows: bool) -> Option<String> {
    let (host, path) = if windows {
        let path = path.replace('/', "\\");
        // What `std::fs::canonicalize` returns: `\\?\C:\x`, `\\?\UNC\srv\x`.
        let path = match path.strip_prefix(r"\\?\") {
            Some(unc) if unc.starts_with(r"UNC\") => format!(r"\{}", &unc[3..]),
            Some(local) => local.to_owned(),
            None => path,
        };
        if let Some(unc) = path.strip_prefix(r"\\") {
            let (host, rest) = unc.split_once('\\')?;
            (host.to_owned(), format!("/{}", rest.replace('\\', "/")))
        } else if has_drive(&path) {
            (String::new(), format!("/{}", path.replace('\\', "/")))
        } else {
            return None;
        }
    } else if path.starts_with('/') {
        (String::new(), path.to_owned())
    } else {
        return None;
    };
    Some(format!("file://{}{}", encode(&host), encode(&path)))
}

/// Whether `path` starts with a drive's root, as `C:\` does.
fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

/// Percent-encodes every byte but the unreserved ones, `/` and `:`.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(uri: &str) -> Option<String> {
        to_path_on(&uri.parse().unwrap(), false)
    }

    fn windows(uri: &str) -> Option<String> {
        to_path_on(&uri.parse().unwrap(), true)
    }

    #[test]
    fn a_unix_path_is_the_decoded_uri_path() {
        assert_eq!(
            unix("file:///home/a%20b/x.must").as_deref(),
            Some("/home/a b/x.must")
        );
        assert_eq!(unix("FILE://localhost/tmp/x").as_deref(), Some("/tmp/x"));
        assert_eq!(unix("file:/tmp/x?q#f").as_deref(), Some("/tmp/x"));
    }

    #[test]
    fn a_unix_path_has_no_server() {
        assert_eq!(unix("file://server/share/x"), None);
        assert_eq!(unix("file://user@localhost/tmp/x"), None);
        assert_eq!(unix("file://localhost:8080/tmp/x"), None);
    }

    #[test]
    fn other_schemes_name_no_path() {
        assert_eq!(unix("untitled:Untitled-1"), None);
        assert_eq!(windows("untitled:Untitled-1"), None);
    }

    #[test]
    fn a_windows_path_has_a_drive_or_a_server() {
        assert_eq!(
            windows("file:///C:/Users/x.must").as_deref(),
            Some(r"C:\Users\x.must")
        );
        // VS Code's spelling.
        assert_eq!(
            windows("file:///c%3A/Users/a%20b.must").as_deref(),
            Some(r"c:\Users\a b.must")
        );
        assert_eq!(windows("file://localhost/C:/x").as_deref(), Some(r"C:\x"));
        assert_eq!(
            windows("file://server/share/x.must").as_deref(),
            Some(r"\\server\share\x.must")
        );
        assert_eq!(windows("file://server"), None);
        assert_eq!(windows("file:///Users/x.must"), None);
    }

    #[test]
    fn an_escaped_slash_separates() {
        assert_eq!(unix("file:///a%2Fb").as_deref(), Some("/a/b"));
        assert_eq!(windows("file:///C:/a%2Fb").as_deref(), Some(r"C:\a\b"));
    }

    #[test]
    fn a_unix_uri_escapes_what_a_path_may_hold() {
        let uri = |path| from_path_on(path, false);
        assert_eq!(
            uri("/tmp/a b#c.must").as_deref(),
            Some("file:///tmp/a%20b%23c.must")
        );
        assert_eq!(uri("/tmp/æ").as_deref(), Some("file:///tmp/%C3%A6"));
        assert_eq!(uri("tmp/x"), None);
        assert_eq!(
            unix(&uri("/tmp/a b#c%.must").unwrap()).as_deref(),
            Some("/tmp/a b#c%.must")
        );
    }

    #[test]
    fn a_windows_uri_names_the_drive_or_server() {
        let uri = |path| from_path_on(path, true);
        assert_eq!(
            uri(r"C:\Users\a b.must").as_deref(),
            Some("file:///C:/Users/a%20b.must")
        );
        assert_eq!(
            uri(r"\\server\share\x").as_deref(),
            Some("file://server/share/x")
        );
        assert_eq!(uri(r"Users\x"), None);
        assert_eq!(uri(r"\\server"), None);
        assert_eq!(uri(r"\Users\x"), None);
        assert_eq!(
            windows(&uri(r"C:\a b\x.must").unwrap()).as_deref(),
            Some(r"C:\a b\x.must")
        );
    }

    #[test]
    fn a_windows_uri_drops_the_verbatim_prefix() {
        let uri = |path| from_path_on(path, true);
        assert_eq!(
            uri(r"\\?\C:\Users\x").as_deref(),
            Some("file:///C:/Users/x")
        );
        assert_eq!(
            uri(r"\\?\UNC\server\share\x").as_deref(),
            Some("file://server/share/x")
        );
    }

    #[test]
    fn this_platform_round_trips() {
        let path = std::env::temp_dir().join("a b").join("x.must");
        let uri = from_path(&path).unwrap();
        assert_eq!(to_path(&uri), Some(path));
    }
}
