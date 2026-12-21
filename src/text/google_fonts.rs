//! Google Fonts auto-lookup. Gated behind the `google-fonts` feature.
//!
//! On cache miss, hits the Google Fonts CSS2 API, downloads each
//! face's TTF blob, writes the blobs to the platform cache directory,
//! and registers them with the global font context via
//! [`crate::text::register_font_bytes`]. Cache hits register directly
//! from disk via [`crate::text::register_font_dir`].

use std::io;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use directories::ProjectDirs;

use crate::text::{register_font_bytes, register_font_dir};

const GOOGLE_CSS_API: &str = "https://fonts.googleapis.com/css2";
/// Bunny Fonts mirrors the Google Fonts CSS API on one host.
const BUNNY_CSS_API: &str = "https://fonts.bunny.net/css";
const HTTP_TIMEOUT_SECS: u64 = 30;

/// Error type returned by [`fetch_google_font`].
#[derive(thiserror::Error, Debug)]
pub enum GoogleFontError {
    /// Couldn't determine a platform cache directory for this user.
    #[error("could not resolve a platform cache directory")]
    NoCacheDir,
    /// Network transport / HTTP error from the Google Fonts API.
    #[error("google fonts network error: {0}")]
    Network(#[from] Box<ureq::Error>),
    /// Local I/O error reading or writing the cache directory.
    #[error("google fonts io error: {0}")]
    Io(#[from] io::Error),
    /// The font service's CSS response did not contain any `url(...)`
    /// entries — typically means the family name was misspelled or
    /// is not in that service's catalogue.
    #[error("{service} has no family named {family:?}; check the spelling and capitalisation against its catalogue")]
    NoFontUrls {
        /// The family that was requested.
        family: String,
        /// The service asked: `"Google Fonts"` or `"Bunny Fonts"`.
        service: &'static str,
    },
    /// Every face the CSS named downloaded, but none registered — the
    /// payloads were nothing the shaper could read (e.g. a wrapped
    /// format the transcoder could not decode).
    #[error("no usable faces in the fonts downloaded for family {0:?}")]
    NoUsableFaces(String),
}

impl From<ureq::Error> for GoogleFontError {
    fn from(e: ureq::Error) -> Self {
        GoogleFontError::Network(Box::new(e))
    }
}

/// Fetch a Google Fonts family by name. On a cold cache, hits the
/// Google Fonts CSS2 API, downloads each TTF face, writes them to the
/// platform cache directory, and registers them with the global font
/// context. On a warm cache, registers directly from disk. Returns
/// the number of font faces registered.
///
/// Subsequent [`crate::text::TextRun::new`] calls referencing the
/// family by name pick up the newly-registered faces.
///
/// `family` is the human-readable Google Fonts family name (e.g.
/// `"Inter"`, `"Open Sans"`). Names are case-sensitive against the
/// Google Fonts catalogue. Multi-word names use literal spaces.
pub fn fetch_google_font(family: &str) -> Result<usize, GoogleFontError> {
    let n = fetch_web_font(
        &family_css_url(GOOGLE_CSS_API, family),
        family,
        "google",
        "Google Fonts",
    )?;
    note_fetched(family);
    Ok(n)
}

/// Fetch a Bunny Fonts family by name — the same flow as
/// [`fetch_google_font`] against fonts.bunny.net, which mirrors the
/// Google Fonts CSS API (and much of its catalogue) without the
/// tracking. Cached under a `bunny` directory beside the Google one.
///
/// Not recorded in [`google_fetched_families`]: that set answers
/// which families a `@import` from Google would resolve, and Bunny's
/// catalogue is a different one.
pub fn fetch_bunny_font(family: &str) -> Result<usize, GoogleFontError> {
    fetch_web_font(
        &family_css_url(BUNNY_CSS_API, family),
        family,
        "bunny",
        "Bunny Fonts",
    )
}

/// Fetch a family from a Google-style CSS API: register from the warm
/// cache if there is one, else download every face the CSS names,
/// cache the blobs and register them. `source` names the cache
/// directory, `service` the provider in error messages.
fn fetch_web_font(
    css_url: &str,
    family: &str,
    source: &str,
    service: &'static str,
) -> Result<usize, GoogleFontError> {
    let family_dir = web_font_cache_dir()?.join(source).join(family_slug(family));
    if family_dir.is_dir() {
        let n = register_font_dir(&family_dir)?;
        if n > 0 {
            return Ok(n);
        }
    }
    let css = http_get_string(css_url)?;
    let urls = parse_font_urls(&css);
    if urls.is_empty() {
        return Err(GoogleFontError::NoFontUrls {
            family: family.to_string(),
            service,
        });
    }
    std::fs::create_dir_all(&family_dir)?;
    let mut total = 0;
    for (i, url) in urls.iter().enumerate() {
        let bytes = http_get_bytes(url)?;
        // Google serves TTF to a UA-less client; Bunny serves WOFF2
        // whatever the headers, and the shaper's reader takes sfnt
        // only — so a wrapped face is transcoded before registration
        // and cached in its sfnt form.
        let bytes = unwrap_webfont(bytes);
        let file = family_dir.join(face_filename(i, url, &bytes));
        std::fs::write(&file, &bytes)?;
        total += register_font_bytes(bytes);
    }
    if total == 0 {
        return Err(GoogleFontError::NoUsableFaces(family.to_string()));
    }
    Ok(total)
}

/// Decode a downloaded face to plain sfnt: WOFF / WOFF2 payloads are
/// decompressed, anything else passes through unchanged.
fn unwrap_webfont(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.starts_with(b"wOF2") {
        wuff::decompress_woff2(&bytes).unwrap_or(bytes)
    } else if bytes.starts_with(b"wOFF") {
        wuff::decompress_woff1(&bytes).unwrap_or(bytes)
    } else {
        bytes
    }
}

/// Families this process resolved through [`fetch_google_font`].
///
/// A vector backend emitting a `@import` needs to know which families
/// a viewer could actually fetch from Google, and guessing from the
/// name is not an option: it would send the font names of every plot
/// anyone exports to Google, and would mostly 400. This answers from
/// what actually happened, costs no network call, and is empty in a
/// build without this feature — which is the right degradation.
pub fn google_fetched_families() -> Vec<String> {
    fetched()
        .lock()
        .map(|set| set.iter().cloned().collect())
        .unwrap_or_default()
}

/// The process-global record behind [`google_fetched_families`].
fn fetched() -> &'static std::sync::Mutex<std::collections::BTreeSet<String>> {
    static FETCHED: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeSet<String>>> =
        std::sync::OnceLock::new();
    FETCHED.get_or_init(Default::default)
}

/// Note that `family` resolved through Google Fonts.
fn note_fetched(family: &str) {
    if let Ok(mut set) = fetched().lock() {
        set.insert(family.to_string());
    }
}

/// Resolved on-disk cache directory for Google-Fonts-sourced font
/// files. One subdirectory per family slug; each holds the family's
/// downloaded TTF blobs. Public so callers that want to pre-warm the
/// cache (offline prep, CI fixtures) can write directly to it.
pub fn google_font_cache_dir() -> Result<PathBuf, GoogleFontError> {
    Ok(web_font_cache_dir()?.join("google"))
}

/// The root the per-source cache directories (`google`, `bunny`)
/// live under.
fn web_font_cache_dir() -> Result<PathBuf, GoogleFontError> {
    let dirs =
        ProjectDirs::from("org", "hephaestus", "hephaestus").ok_or(GoogleFontError::NoCacheDir)?;
    Ok(dirs.cache_dir().join("fonts"))
}

fn family_slug(family: &str) -> String {
    family
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn family_css_url(api: &str, family: &str) -> String {
    let encoded: String = family
        .chars()
        .map(|c| if c == ' ' { '+' } else { c })
        .collect();
    format!("{}?family={}", api, encoded)
}

fn parse_font_urls(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut s = css;
    while let Some(start) = s.find("url(") {
        let after = &s[start + 4..];
        if let Some(end) = after.find(')') {
            let url = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
            out.push(url.to_string());
            s = &after[end..];
        } else {
            break;
        }
    }
    out
}

/// The cache filename for one downloaded face. The extension is
/// sniffed from the bytes — plain sfnt, or a WOFF / WOFF2 payload still
/// in its wrapper when the transcoder could not decode it — since after
/// transcoding the URL's extension names the wrapping the payload
/// arrived in, not what it now holds. The URL's extension serves only
/// for bytes that read as neither.
fn face_filename(i: usize, url: &str, bytes: &[u8]) -> String {
    let sniffed = match bytes.get(..4) {
        Some(b"OTTO") => Some("otf"),
        Some(b"ttcf") => Some("ttc"),
        Some([0, 1, 0, 0]) | Some(b"true") => Some("ttf"),
        Some(b"wOF2") => Some("woff2"),
        Some(b"wOFF") => Some("woff"),
        _ => None,
    };
    if let Some(ext) = sniffed {
        return format!("face-{i:03}.{ext}");
    }
    face_filename_from_url(i, url)
}

fn face_filename_from_url(i: usize, url: &str) -> String {
    let tail = url.rsplit('/').next().unwrap_or("");
    let no_query = tail.split('?').next().unwrap_or(tail);
    let ext = no_query
        .rfind('.')
        .map(|p| &no_query[p + 1..])
        .unwrap_or("");
    let ext_clean: String = ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(5)
        .collect();
    let ext_final = if ext_clean.is_empty() {
        "ttf".to_string()
    } else {
        ext_clean
    };
    format!("face-{:03}.{}", i, ext_final)
}

/// Send no `User-Agent` header. Empirically, the Google Fonts CSS2
/// API serves direct TTF `src: url(...)` entries to clients without
/// a UA, and falls back to WOFF2 (which fontique can't ingest
/// directly) for any modern-browser UA. ureq does not add a default
/// User-Agent, so simply omitting `set("User-Agent", _)` keeps the
/// header out of the request.
fn http_get_string(url: &str) -> Result<String, GoogleFontError> {
    let resp = ureq::get(url)
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .call()?;
    Ok(resp.into_string()?)
}

fn http_get_bytes(url: &str) -> Result<Vec<u8>, GoogleFontError> {
    let resp = ureq::get(url)
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .call()?;
    let mut bytes = Vec::new();
    resp.into_reader().read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_slug_normalises_spaces_and_case() {
        assert_eq!(family_slug("Open Sans"), "open-sans");
        assert_eq!(family_slug("Inter"), "inter");
        assert_eq!(family_slug("Noto Sans CJK JP"), "noto-sans-cjk-jp");
    }

    #[test]
    fn family_css_url_encodes_spaces_as_plus() {
        assert_eq!(
            family_css_url(GOOGLE_CSS_API, "Open Sans"),
            "https://fonts.googleapis.com/css2?family=Open+Sans"
        );
    }

    #[test]
    fn parse_font_urls_extracts_each_src_entry() {
        let css = r#"
            @font-face {
              font-family: 'Inter';
              src: url(https://fonts.gstatic.com/s/inter/v1/foo.ttf) format('truetype');
            }
            @font-face {
              font-family: 'Inter';
              src: url("https://fonts.gstatic.com/s/inter/v1/bar.ttf") format('truetype');
            }
        "#;
        let urls = parse_font_urls(css);
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0], "https://fonts.gstatic.com/s/inter/v1/foo.ttf");
        assert_eq!(urls[1], "https://fonts.gstatic.com/s/inter/v1/bar.ttf");
    }

    /// Live network test against the actual Google Fonts CSS2 API.
    /// Hits the network — `#[ignore]`d by default. Run with
    /// `cargo test --features google-fonts -- --ignored
    /// google_fonts::tests::live_fetch_inter`.
    #[test]
    #[ignore]
    fn live_fetch_inter() {
        let n = fetch_google_font("Inter").expect("fetch");
        assert!(n > 0, "expected at least one face for Inter; got {n}");
    }

    /// The Bunny Fonts twin of `live_fetch_inter` — same live-fetch
    /// caveat, run with `--ignored`. Worth re-running when parley's
    /// fontdb changes: Bunny serves WOFF2 where Google serves TTF to a
    /// UA-less client, so this is what pins the ingest path.
    #[test]
    #[ignore]
    fn live_fetch_bunny_inter() {
        let n = fetch_bunny_font("Inter").expect("fetch");
        assert!(n > 0, "expected at least one face for Inter; got {n}");
    }

    #[test]
    fn face_filename_sniffs_the_bytes_before_the_url() {
        // Bare sfnt: the content tag wins, whatever the URL says —
        // a transcoded WOFF2 URL still ends in .woff2.
        assert_eq!(
            face_filename(0, "https://x/y/a.woff2", &[0, 1, 0, 0, 0]),
            "face-000.ttf"
        );
        assert_eq!(
            face_filename(0, "https://x/y/a.woff2", b"OTTO\x00"),
            "face-000.otf"
        );
        // A still-wrapped payload is named for its wrapper, whatever
        // the URL says.
        assert_eq!(
            face_filename(1, "https://x/y/b.otf?v=2", b"wOF2"),
            "face-001.woff2"
        );
        assert_eq!(
            face_filename(1, "https://x/y/b.ttf", b"wOFF"),
            "face-001.woff"
        );
        // Anything unrecognised falls back to the URL's own extension,
        // in full.
        assert_eq!(
            face_filename(1, "https://x/y/b.woff2", b"????"),
            "face-001.woff2"
        );
        assert_eq!(face_filename(2, "https://x/y/nothing", b""), "face-002.ttf");
    }
}
