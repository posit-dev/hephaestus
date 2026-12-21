//! The freedesktop thumbnailer for `.hep` plot documents.
//!
//! On Linux, integrating with a file manager's thumbnails is a *data file*
//! naming a *command line* — no plugin ABI, no registration, no signing. A
//! file in `/usr/share/thumbnailers/` says:
//!
//! ```text
//! Exec=hephaestus-thumbnailer -s %s -i %i -o %o
//! ```
//!
//! and the file manager runs it. `%s` is the largest edge the thumbnail may
//! have, `%i` the input and `%o` where to write a PNG. That is the whole
//! contract, and it is why this is by far the cheapest of the three shell
//! integrations.
//!
//! Read by GNOME Files (through gnome-desktop's thumbnail factory) and by
//! Thunar (through tumbler). **Not** by KDE's Dolphin, which uses its own
//! C++ KIO plugins — see `AGENTS.md`.
//!
//! Exits non-zero with a message on stderr when it cannot produce a
//! thumbnail, which is what tells the factory to fall back to a generic icon
//! rather than cache an empty file.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

/// Default when the caller names no size. 512 is the largest of the standard
/// freedesktop directories most file managers ask for.
const DEFAULT_SIZE: u32 = 512;

fn main() -> ExitCode {
    let options = match Options::parse(std::env::args_os().skip(1)) {
        Ok(Some(options)) => options,
        // `--help` is a success, not a failure.
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("hephaestus-thumbnailer: {message}");
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };

    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("hephaestus-thumbnailer: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(options: &Options) -> Result<(), String> {
    let document = std::fs::read(&options.input)
        .map_err(|error| format!("cannot read {}: {error}", options.input.display()))?;

    let thumbnail = hephaestus_thumbnailer::render(&document, options.size)
        .map_err(|error| format!("{}: {error}", options.input.display()))?;

    let png = hephaestus_thumbnailer::encode_png(&thumbnail)
        .map_err(|error| format!("cannot encode a PNG: {error}"))?;

    std::fs::write(&options.output, &png)
        .map_err(|error| format!("cannot write {}: {error}", options.output.display()))?;

    Ok(())
}

const USAGE: &str = "\
usage: hephaestus-thumbnailer -s <size> -i <input.hep> -o <output.png>

  -s, --size <px>     largest edge of the thumbnail (default 512)
  -i, --input <path>  the plot document; a file:// URI is also accepted
  -o, --output <path> where to write the PNG
  -h, --help          this message

Shaped for the freedesktop thumbnailer spec, where a `.thumbnailer` file
supplies %s, %i and %o.";

/// What the command line asked for.
struct Options {
    size: u32,
    input: PathBuf,
    output: PathBuf,
}

impl Options {
    /// Parse arguments, or `Ok(None)` for `--help`.
    ///
    /// Hand-rolled rather than pulling an argument parser: there are three
    /// flags, this is on a file manager's critical path, and the dependency
    /// would be larger than the program.
    fn parse<A>(args: A) -> Result<Option<Self>, String>
    where
        A: IntoIterator<Item = OsString>,
    {
        let mut size = None;
        let mut input = None;
        let mut output = None;

        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            let flag = flag.to_string_lossy().into_owned();
            let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
            match flag.as_str() {
                "-h" | "--help" => return Ok(None),
                "-s" | "--size" => {
                    let raw = value()?;
                    size = Some(
                        raw.to_str()
                            .and_then(|raw| raw.parse::<u32>().ok())
                            .ok_or_else(|| format!("{raw:?} is not a size in pixels"))?,
                    );
                }
                "-i" | "--input" => input = Some(path_from(value()?)),
                "-o" | "--output" => output = Some(PathBuf::from(value()?)),
                other => return Err(format!("unexpected argument {other:?}")),
            }
        }

        Ok(Some(Self {
            size: size.unwrap_or(DEFAULT_SIZE),
            input: input.ok_or("no input file (-i)")?,
            output: output.ok_or("no output file (-o)")?,
        }))
    }
}

/// A path from either a plain path or a `file://` URI.
///
/// The spec offers both `%i` and `%u`, and a `.thumbnailer` may be edited to
/// use either — so accepting both costs a few lines and removes a way for this
/// to fail confusingly. A plain path is kept as the raw bytes it arrived as.
fn path_from(value: OsString) -> PathBuf {
    let Some(text) = value.to_str() else {
        // Not UTF-8, so not a URI: a file manager's raw filename.
        return PathBuf::from(value);
    };
    let Some(rest) = text.strip_prefix("file://") else {
        return PathBuf::from(value);
    };
    // A URI's authority is empty for local files: `file:///home/…`.
    let encoded = rest.strip_prefix("localhost").unwrap_or(rest);
    bytes_to_path(percent_decode(encoded))
}

/// A path holding exactly these bytes where the platform allows it.
fn bytes_to_path(bytes: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Decode `%XX` escapes to bytes. Anything malformed is left as written,
/// since a path that genuinely contains a stray `%` is likelier than a bad URI.
fn percent_decode(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if let Some(byte) = escape_at(bytes, index) {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

/// The byte encoded by a well-formed `%XX` escape starting at `index`.
fn escape_at(bytes: &[u8], index: usize) -> Option<u8> {
    if bytes.get(index) != Some(&b'%') {
        return None;
    }
    let high = hex_value(*bytes.get(index + 1)?)?;
    let low = hex_value(*bytes.get(index + 2)?)?;
    Some(high << 4 | low)
}

/// The value of one hexadecimal digit, or `None` for any other byte.
fn hex_value(digit: u8) -> Option<u8> {
    (digit as char).to_digit(16).map(|value| value as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_spec_form_parses() {
        // Exactly what a `.thumbnailer` Exec line expands to.
        let options = Options::parse(args(&["-s", "128", "-i", "/tmp/a.hep", "-o", "/tmp/a.png"]))
            .expect("parses")
            .expect("not help");
        assert_eq!(options.size, 128);
        assert_eq!(options.input, PathBuf::from("/tmp/a.hep"));
        assert_eq!(options.output, PathBuf::from("/tmp/a.png"));
    }

    #[test]
    fn a_file_uri_is_accepted_too() {
        for (given, expected) in [
            ("file:///tmp/a.hep", "/tmp/a.hep"),
            ("file://localhost/tmp/a.hep", "/tmp/a.hep"),
            ("file:///tmp/my%20plot.hep", "/tmp/my plot.hep"),
            ("/tmp/plain.hep", "/tmp/plain.hep"),
            // A literal percent that is not an escape stays put.
            ("/tmp/100%.hep", "/tmp/100%.hep"),
        ] {
            assert_eq!(
                path_from(OsString::from(given)),
                PathBuf::from(expected),
                "{given}"
            );
        }
    }

    #[test]
    fn percent_decoding_survives_malformed_input() {
        for (given, expected) in [
            ("a%20b", &b"a b"[..]),
            ("%2Fetc%2f", b"/etc/"),
            ("100%", b"100%"),
            ("100%2", b"100%2"),
            ("%zz", b"%zz"),
            ("%+f", b"%+f"),
            ("%%20", b"% "),
            ("%\u{e9}", "%\u{e9}".as_bytes()),
            ("", b""),
        ] {
            assert_eq!(percent_decode(given), expected, "{given}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_path_is_kept_byte_for_byte() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let raw = OsString::from_vec(b"/tmp/\xff\xfe.hep".to_vec());
        assert_eq!(
            path_from(raw.clone()).as_os_str().as_bytes(),
            raw.as_bytes()
        );
        let options = Options::parse([
            OsString::from("-i"),
            raw.clone(),
            OsString::from("-o"),
            OsString::from("/tmp/a.png"),
        ])
        .expect("parses")
        .expect("not help");
        assert_eq!(options.input, PathBuf::from(raw));
    }

    #[test]
    fn a_missing_input_or_output_is_refused() {
        assert!(Options::parse(args(&["-s", "128"])).is_err());
        assert!(Options::parse(args(&["-i", "/tmp/a.hep"])).is_err());
        assert!(Options::parse(args(&["-s", "big", "-i", "a", "-o", "b"])).is_err());
        assert!(Options::parse(args(&["--nonsense"])).is_err());
        assert!(Options::parse(args(&["-s"])).is_err());
    }

    #[test]
    fn help_is_not_a_failure() {
        assert!(Options::parse(args(&["--help"])).expect("ok").is_none());
    }
}
