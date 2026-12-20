//! Updating the app from its GitHub releases: the latest release's exe,
//! checked against the SHA-256 published beside it, takes the running exe's
//! place, which is kept aside until the next start. On macOS the app is not
//! replaced: the release page is opened to take its disk image by hand.
//!
//! The latest release is told by where its web page redirects to (`/releases/latest`
//! -> `/releases/tag/vX.Y.Z`), avoiding API rate limits and requiring no token.

use std::{fmt::Write as _, io::Read as _, path::PathBuf};

use sha2::{Digest, Sha256};

/// The default repository web address: `/releases/latest` redirects to the latest
/// release's tag (`/releases/tag/v0.3.64`), or to `/releases` (or HTTP 404) when
/// there is none, and its files lie at `/releases/download/<tag>/<name>`.
const REPOSITORY: &str = "https://github.com/miyabisun/bluearchive-aoi";
/// Environment variable that overrides `REPOSITORY` (trailing `/` normalized).
const UPDATE_URL_ENV: &str = "BLUEARCHIVE_AOI_UPDATE_URL";
/// The release's file for this OS, and its SHA-256 beside it with this suffix.
#[cfg(windows)]
const ASSET: &str = "bluearchive-aoi-x86_64-pc-windows-msvc.exe";
#[cfg(not(windows))]
const ASSET: &str = "bluearchive-aoi-universal-apple-darwin.dmg";
const SHA: &str = ".sha256";
/// The release exe is about 20 MB; a download past this is no release exe.
const MAX_EXE: u64 = 200 * 1024 * 1024;

/// An update to take: its version ("v0.1.30") and where its exe and the
/// exe's SHA-256 are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub exe: String,
    pub sha: String,
}

fn normalize_repository(url: &str) -> Option<&str> {
    let normalized = url.trim().trim_end_matches('/');
    (!normalized.is_empty()).then_some(normalized)
}

fn resolve_repository(override_url: Option<&str>) -> String {
    override_url
        .and_then(normalize_repository)
        .unwrap_or(REPOSITORY)
        .to_owned()
}

/// The repository web address: `BLUEARCHIVE_AOI_UPDATE_URL` when set to a
/// non-empty value (with trailing slashes stripped), otherwise `REPOSITORY`.
pub fn repository_url() -> String {
    let override_url = std::env::var(UPDATE_URL_ENV).ok();
    resolve_repository(override_url.as_deref())
}

/// A version's numbers ("v0.1.30" or "0.1.30" is [0, 1, 30]).
fn numbers(version: &str) -> Option<Vec<u64>> {
    version
        .trim_start_matches('v')
        .split('.')
        .map(|n| n.parse().ok())
        .collect()
}

/// The tag of the release whose page `address` is (where `/releases/latest`
/// redirected to) under `repository`, if it belongs to `repository`.
pub fn tag_of_for<'a>(repository: &str, address: &'a str) -> Option<&'a str> {
    let repo = normalize_repository(repository)?;
    let tag = address.strip_prefix(repo)?.strip_prefix("/releases/tag/")?;
    (tag.starts_with('v') && numbers(tag).is_some()).then_some(tag)
}

/// The tag of the release whose page `address` is (where `/releases/latest`
/// sent to) under the default repository, if it is one.
pub fn tag_of(address: &str) -> Option<&str> {
    tag_of_for(REPOSITORY, address)
}

/// The update the release `tag` under `repository` brings to the app at `current`,
/// if it is newer: where its exe and the exe's SHA-256 are.
pub fn update_of_for(repository: &str, tag: &str, current: &str) -> Option<Update> {
    let repo = normalize_repository(repository)?;
    if numbers(tag)? <= numbers(current)? {
        return None;
    }
    let files = format!("{repo}/releases/download/{tag}");
    Some(Update {
        version: tag.to_owned(),
        exe: format!("{files}/{ASSET}"),
        sha: format!("{files}/{ASSET}{SHA}"),
    })
}

/// The update the release `tag` brings to the app at `current`, if it is newer:
/// where its exe and the exe's SHA-256 are.
pub fn update_of(tag: &str, current: &str) -> Option<Update> {
    update_of_for(&repository_url(), tag, current)
}

/// Whether `bytes` are what the SHA-256 file `published` names (its first
/// word, the hash in hex).
pub fn verified(bytes: &[u8], published: &str) -> bool {
    let hash = Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
    published
        .split_whitespace()
        .next()
        .is_some_and(|want| want.eq_ignore_ascii_case(&hash))
}

fn get(url: &str) -> Result<ureq::Response, String> {
    ureq::get(url)
        .set("User-Agent", "bluearchive-aoi")
        .call()
        .map_err(|e| e.to_string())
}

fn is_releases_index(repository: &str, address: &str) -> bool {
    let Some(repo) = normalize_repository(repository) else {
        return false;
    };
    address.trim_end_matches('/') == format!("{repo}/releases")
}

fn resolve_latest_url<'a>(repository: &str, url: &'a str) -> Result<Option<&'a str>, String> {
    if let Some(tag) = tag_of_for(repository, url) {
        return Ok(Some(tag));
    }
    if is_releases_index(repository, url) {
        return Ok(None);
    }
    Err(format!(
        "公開されたリリースが見つかりません（{url} へ転送）"
    ))
}

/// The latest release's tag at `repository`, from where its `/releases/latest` page
/// redirects to. Returns `Ok(None)` when no release is published yet (redirect to
/// `/releases` or HTTP 404).
pub fn latest_from(repository: &str) -> Result<Option<String>, String> {
    let repo = normalize_repository(repository)
        .ok_or_else(|| "アップデート元の URL が空です".to_owned())?;
    let page = format!("{repo}/releases/latest");
    match ureq::head(&page)
        .set("User-Agent", "bluearchive-aoi")
        .call()
    {
        Ok(response) => {
            resolve_latest_url(repo, response.get_url()).map(|tag| tag.map(str::to_owned))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The latest release's tag at the configured repository, or `Ok(None)` when no
/// release is published yet.
pub fn latest() -> Result<Option<String>, String> {
    latest_from(&repository_url())
}

/// Where the running exe is kept aside while its update takes its place.
fn aside(exe: &std::path::Path) -> PathBuf {
    exe.with_extension("old")
}

/// Downloads `update`'s exe, checks it against its SHA-256, and puts it where
/// the running exe is, which is kept aside (see `clean_up`).
pub fn install(update: &Update) -> Result<(), String> {
    let published = get(&update.sha)?.into_string().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    get(&update.exe)?
        .into_reader()
        .take(MAX_EXE)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if !verified(&bytes, &published) {
        return Err("ダウンロードした実行ファイルの SHA-256 がリリースと一致しません".to_owned());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new = exe.with_extension("new");
    std::fs::write(&new, &bytes).map_err(|e| e.to_string())?;
    let old = aside(&exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        // Put the running exe back where it was.
        let _ = std::fs::rename(&old, &exe);
        return Err(e.to_string());
    }
    Ok(())
}

/// Opens the latest release's page, where the app cannot replace itself.
#[cfg(not(windows))]
pub fn open_page() -> Result<(), String> {
    let page = format!("{}/releases/latest", repository_url());
    let status = std::process::Command::new("open")
        .arg(&page)
        .status()
        .map_err(|e| e.to_string())?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("リリースのページを開けませんでした（{status}）"))
}

/// Removes the exe an update kept aside, once the updated one runs.
pub fn clean_up() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = aside(&exe);
    // The version that started this one may still be ending, its exe in use: try for a while.
    std::thread::spawn(move || {
        for _ in 0..60 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, net::TcpListener};

    use super::*;

    fn spawn_http_server(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local test listener");
        let addr = listener.local_addr().expect("read local test address");
        let handle = std::thread::spawn(move || {
            for (expected_path, response) in responses {
                let (mut stream, _) = listener.accept().expect("accept test connection");
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut chunk).expect("read test HTTP request");
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf);
                let first_line = head.lines().next().unwrap_or("");
                let got_path = first_line.split_whitespace().nth(1).unwrap_or("");
                assert_eq!(
                    got_path, expected_path,
                    "unexpected request path in mock release server"
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("write test HTTP response");
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}/miyabisun/bluearchive-aoi"), handle)
    }

    #[test]
    fn the_latest_tag_is_where_the_latest_release_page_sends_to() {
        let page =
            |rest: &str| format!("https://github.com/miyabisun/bluearchive-aoi/releases{rest}");
        assert_eq!(
            tag_of(&page("/tag/v0.3.64")),
            Some("v0.3.64"),
            "valid GitHub release tag URL"
        );
        // No release published: the list of releases.
        assert_eq!(tag_of(&page("")), None, "releases index has no tag");
        assert_eq!(tag_of(&page("/latest")), None, "unredirected latest URL");
        assert_eq!(tag_of(&page("/tag/")), None, "empty tag segment");
        assert_eq!(tag_of(&page("/tag/nightly")), None, "non-semver tag");
        assert_eq!(
            tag_of(&page("/tag/v0.3.64/extra")),
            None,
            "extra path segment after tag"
        );
        assert_eq!(
            tag_of("https://github.com/someone/else/releases/tag/v9.0.0"),
            None,
            "different repository on GitHub is rejected"
        );
        assert_eq!(
            tag_of("https://github.com/miyabisun/bluearchive-aoi-other/releases/tag/v9.0.0"),
            None,
            "repository prefix collision is rejected"
        );
        assert_eq!(
            tag_of("https://example.com/miyabisun/bluearchive-aoi/releases/tag/v0.3.64"),
            None,
            "different host is rejected"
        );
        assert_eq!(
            tag_of_for(
                "https://example.local/miyabisun/bluearchive-aoi///",
                "https://example.local/miyabisun/bluearchive-aoi/releases/tag/v0.3.64",
            ),
            Some("v0.3.64"),
            "trailing slashes on override repository URL are normalized"
        );
        assert_eq!(
            tag_of_for(
                "https://example.local/miyabisun/bluearchive-aoi",
                "https://example.local/other/repo/releases/tag/v0.3.64",
            ),
            None,
            "foreign repository is rejected for override URL too"
        );
    }

    #[test]
    fn repository_override_normalizes_trailing_slashes_and_falls_back() {
        assert_eq!(
            resolve_repository(None),
            REPOSITORY,
            "unset override uses default GitHub repository"
        );
        assert_eq!(
            resolve_repository(Some("")),
            REPOSITORY,
            "empty override falls back to default"
        );
        assert_eq!(
            resolve_repository(Some("  ///  ")),
            REPOSITORY,
            "whitespace/slash-only override falls back to default"
        );
        assert_eq!(
            resolve_repository(Some("http://127.0.0.1:8080/miyabisun/bluearchive-aoi///")),
            "http://127.0.0.1:8080/miyabisun/bluearchive-aoi",
            "override strips trailing slashes"
        );
    }

    #[test]
    fn a_newer_release_is_an_update_from_its_download_addresses() {
        let update = update_of_for(REPOSITORY, "v0.1.30", "0.1.29").expect("newer release");
        assert_eq!(update.version, "v0.1.30", "version matches tag");
        let files = "https://github.com/miyabisun/bluearchive-aoi/releases/download/v0.1.30";
        assert_eq!(update.exe, format!("{files}/{ASSET}"), "exe download URL");
        assert_eq!(
            update.sha,
            format!("{files}/{ASSET}.sha256"),
            "sha256 download URL"
        );
        let overridden = update_of_for(
            "http://127.0.0.1:8080/miyabisun/bluearchive-aoi/",
            "v0.3.64",
            "0.3.60",
        )
        .expect("override newer release");
        assert_eq!(
            overridden.exe,
            format!(
                "http://127.0.0.1:8080/miyabisun/bluearchive-aoi/releases/download/v0.3.64/{ASSET}"
            ),
            "override exe URL has no double slash"
        );
        // Numbers compare as numbers, not text.
        assert!(
            update_of_for(REPOSITORY, "v0.1.100", "0.1.99").is_some(),
            "100 > 99 numerically"
        );
        // The same or an older version is none.
        assert_eq!(
            update_of_for(REPOSITORY, "v0.1.29", "0.1.29"),
            None,
            "same version has no update"
        );
        assert_eq!(
            update_of_for(REPOSITORY, "v0.1.28", "0.1.29"),
            None,
            "older version has no update"
        );
    }

    #[test]
    fn a_download_is_taken_only_as_its_published_hash() {
        // SHA-256 of "abc".
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(
            verified(b"abc", &format!("{hash}  {ASSET}\n")),
            "matching sha256sum line verifies"
        );
        assert!(
            verified(b"abc", &hash.to_uppercase()),
            "uppercase hex hash verifies"
        );
        assert!(!verified(b"abd", hash), "mismatched bytes are rejected");
        assert!(!verified(b"abc", ""), "empty sha file is rejected");
    }

    #[test]
    fn latest_from_treats_releases_index_redirect_as_no_published_release() {
        let (repo, handle) = spawn_http_server(vec![
            (
                "/miyabisun/bluearchive-aoi/releases/latest",
                "HTTP/1.1 302 Found\r\nLocation: /miyabisun/bluearchive-aoi/releases\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            (
                "/miyabisun/bluearchive-aoi/releases",
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        ]);
        let result = latest_from(&format!("{repo}/"));
        handle.join().expect("mock server thread finished cleanly");
        assert_eq!(
            result,
            Ok(None),
            "redirect from /releases/latest to /releases means no release published, not an error"
        );
    }

    #[test]
    fn latest_from_treats_http_404_as_no_published_release() {
        let (repo, handle) = spawn_http_server(vec![(
            "/miyabisun/bluearchive-aoi/releases/latest",
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )]);
        let result = latest_from(&format!("{repo}/"));
        handle.join().expect("mock server thread finished cleanly");
        assert_eq!(
            result,
            Ok(None),
            "HTTP 404 from /releases/latest means no release published, not an error"
        );
    }

    #[test]
    fn latest_from_follows_redirect_to_release_tag() {
        let (repo, handle) = spawn_http_server(vec![
            (
                "/miyabisun/bluearchive-aoi/releases/latest",
                "HTTP/1.1 302 Found\r\nLocation: /miyabisun/bluearchive-aoi/releases/tag/v0.3.64\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            (
                "/miyabisun/bluearchive-aoi/releases/tag/v0.3.64",
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        ]);
        let result = latest_from(&repo);
        handle.join().expect("mock server thread finished cleanly");
        assert_eq!(
            result,
            Ok(Some("v0.3.64".to_owned())),
            "302 redirect to release tag URL yields the tag"
        );
    }

    #[test]
    fn latest_from_rejects_redirect_to_another_repository() {
        let (repo, handle) = spawn_http_server(vec![
            (
                "/miyabisun/bluearchive-aoi/releases/latest",
                "HTTP/1.1 302 Found\r\nLocation: /someone/else/releases/tag/v9.0.0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            (
                "/someone/else/releases/tag/v9.0.0",
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        ]);
        let result = latest_from(&repo);
        handle.join().expect("mock server thread finished cleanly");
        assert!(
            result.is_err(),
            "redirect to another repository must be rejected"
        );
    }

    #[test]
    fn latest_from_rejects_redirect_to_another_repositorys_releases_index() {
        let (repo, handle) = spawn_http_server(vec![
            (
                "/miyabisun/bluearchive-aoi/releases/latest",
                "HTTP/1.1 302 Found\r\nLocation: /someone/else/releases\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            (
                "/someone/else/releases",
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        ]);
        let result = latest_from(&repo);
        handle.join().expect("mock server thread finished cleanly");
        assert!(
            result.is_err(),
            "redirect to another repository's releases index must be rejected"
        );
    }

    #[test]
    fn latest_from_reports_non_404_http_errors() {
        let (repo, handle) = spawn_http_server(vec![(
            "/miyabisun/bluearchive-aoi/releases/latest",
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )]);
        let result = latest_from(&repo);
        handle.join().expect("mock server thread finished cleanly");
        assert!(result.is_err(), "HTTP 500 must remain an error");
    }
}
