//! Named raster images, keyed by whatever string a caller names them with.
//!
//! An [`ImageRegistry`] is a name-keyed in-memory map from a string to a
//! decoded [`Image`]. An [`ImageGeom`](crate::plot::geom::ImageGeom)'s
//! `"image"` channel carries names rather than pixels, so a discrete scale can
//! map a category to an image the same way it maps one to a colour, and one
//! registry entry reused across many rows is one image as far as a backend's
//! texture atlas is concerned. A markdown `![](name)` tag resolves the same
//! way, which is what puts images in rich text.
//!
//! # Registered names and locations
//!
//! [`ImageRegistry::get`] answers for registered entries alone.
//! [`ImageRegistry::resolve`] falls back to reading the name as a location —
//! a filesystem path, or an `http(s)` URL with the `image-url` feature — and
//! caches what it finds, so `![](logo.png)` needs no registration at all.
//! A relative path joins onto the registry's [base
//! directory](ImageRegistry::set_base_dir) when one is set, which is how a
//! document reader makes locations mean "next to the document".
//! Which files that can read follows from the codecs compiled in: a name this
//! build cannot decode resolves to nothing.
//!
//! Registration wins over the location, which is what lets a build with no
//! filesystem — a plot rebuilt from a document in a browser — serve the same
//! names a native build read from disk.
//!
//! # Example
//!
//! ```
//! use hephaestus::brush::{Image, ImageAlphaType, ImageFormat};
//! use hephaestus::plot::ImageRegistry;
//!
//! // A 1x1 opaque red pixel.
//! let px = Image {
//!     data: hephaestus::brush::Blob::new(std::sync::Arc::new(vec![255, 0, 0, 255])),
//!     format: ImageFormat::Rgba8,
//!     alpha_type: ImageAlphaType::Alpha,
//!     width: 1,
//!     height: 1,
//! };
//!
//! let mut registry = ImageRegistry::new();
//! registry.insert("red", px);
//! assert!(registry.contains("red"));
//! ```

use std::collections::HashMap;
use std::sync::Mutex;

use crate::brush::Image;

/// In-memory map from name to [`Image`].
///
/// Typical usage: build one at setup, register every image the plot needs,
/// hand it to [`Plot::image_registry`](crate::plot::Plot::image_registry), and
/// let the geom look names up at draw time. Names that are locations need no
/// setup at all — see [`Self::resolve`].
///
/// [`Image`] is blob-backed, so cloning a registry — or an entry out of one —
/// shares the pixels rather than copying them.
#[derive(Debug, Default)]
pub struct ImageRegistry {
    images: HashMap<String, Image>,
    /// Names already read from a location, with `None` recording one that
    /// could not be read. Separate from `images` so registration stays the
    /// only thing [`ImageRegistry::get`] and [`ImageRegistry::len`] report,
    /// and behind a lock so resolution works through a shared borrow.
    loaded: Mutex<HashMap<String, Option<Image>>>,
    /// Directory a relative location joins onto before it is read — what
    /// lets `![](logo.png)` mean "next to the document" rather than "next
    /// to the process". `None` reads relative names against the
    /// process's working directory.
    base_dir: Option<std::path::PathBuf>,
}

impl Clone for ImageRegistry {
    fn clone(&self) -> Self {
        Self {
            images: self.images.clone(),
            loaded: Mutex::new(self.loaded.lock().map(|m| m.clone()).unwrap_or_default()),
            base_dir: self.base_dir.clone(),
        }
    }
}

impl ImageRegistry {
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shared registry, built once per process. Draw contexts that no caller
    /// supplied a registry to read from this rather than allocating one per
    /// call. It holds no registered entries, so a name only resolves through
    /// it if it names a location.
    pub fn shared_empty() -> &'static ImageRegistry {
        static SHARED: std::sync::OnceLock<ImageRegistry> = std::sync::OnceLock::new();
        SHARED.get_or_init(ImageRegistry::new)
    }

    /// Insert an image under the given name. Returns the previous image if one
    /// existed.
    pub fn insert(&mut self, name: impl Into<String>, image: Image) -> Option<Image> {
        self.images.insert(name.into(), image)
    }

    /// Look up a registered image by name. Locations are not consulted — use
    /// [`Self::resolve`] for that.
    pub fn get(&self, name: &str) -> Option<&Image> {
        self.images.get(name)
    }

    /// Look up an image by name, reading it from the location the name spells
    /// if nothing is registered under it.
    ///
    /// A registered entry always wins. Otherwise the name is read as a
    /// filesystem path — or, with the `image-url` feature, fetched when it
    /// starts with `http://` or `https://` — and decoded with whichever
    /// codecs this build has. Both the image and the failure to find one are
    /// remembered, so a name costs at most one read per process.
    pub fn resolve(&self, name: &str) -> Option<Image> {
        if let Some(image) = self.images.get(name) {
            return Some(image.clone());
        }
        let mut loaded = self.loaded.lock().expect("image registry poisoned");
        if let Some(hit) = loaded.get(name) {
            return hit.clone();
        }
        let image = load::load(&self.location_of(name));
        loaded.insert(name.to_string(), image.clone());
        image
    }

    /// The location `name` reads from: itself when it is a URL (`http(s)`
    /// or `data:`, the latter unreadable) or an absolute path, the path a `file://` URL spells,
    /// and joined onto the [base directory](Self::set_base_dir)
    /// otherwise. The registry's own bookkeeping keeps the name as given,
    /// so a document still writes the portable relative spelling.
    fn location_of(&self, name: &str) -> String {
        if let Some(path) = file_url_path(name) {
            return path;
        }
        let relative = !name.starts_with("http://")
            && !name.starts_with("https://")
            && !name.starts_with("data:")
            && std::path::Path::new(name).is_relative();
        match (&self.base_dir, relative) {
            (Some(dir), true) => dir.join(name).to_string_lossy().into_owned(),
            _ => name.to_string(),
        }
    }

    /// Set the directory relative locations resolve against. Clears the
    /// resolved-location cache, since a name that gave nothing under the
    /// old base may give pixels under the new one.
    ///
    /// Text shaped through this register keeps the images it resolved
    /// while the register stays where it is in memory; a register that has
    /// already been drawn from changes base through
    /// [`Plot::set_image_base_dir`](crate::plot::Plot::set_image_base_dir)
    /// or [`PlotComposition::set_image_base_dir`](crate::plot::PlotComposition::set_image_base_dir),
    /// which re-resolve those too.
    pub fn set_base_dir(&mut self, dir: Option<std::path::PathBuf>) {
        self.base_dir = dir;
        self.loaded.lock().expect("image registry poisoned").clear();
    }

    /// The directory relative locations resolve against, if one is set.
    pub fn base_dir(&self) -> Option<&std::path::Path> {
        self.base_dir.as_deref()
    }

    /// Whether an image with the given name is registered. Locations are not
    /// consulted.
    pub fn contains(&self, name: &str) -> bool {
        self.images.contains_key(name)
    }

    /// Remove and return the image with the given name, if any.
    pub fn remove(&mut self, name: &str) -> Option<Image> {
        self.images.remove(name)
    }

    /// Iterate over the registered image names. Order is unspecified.
    pub fn names(&self) -> impl Iterator<Item = &str> + '_ {
        self.images.keys().map(|s| s.as_str())
    }

    /// Names [`Self::resolve`] has read from a location, in unspecified order.
    /// Names it failed to read are not reported.
    ///
    /// Owned rather than borrowed because the entries live behind a lock. What
    /// consumes it is the document writer, which embeds these alongside the
    /// registered entries so a reader without the original files still has
    /// the pixels.
    pub fn loaded_names(&self) -> Vec<String> {
        let loaded = self.loaded.lock().expect("image registry poisoned");
        loaded
            .iter()
            .filter(|(_, image)| image.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Number of registered images.
    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// Whether the registry has no registered entries.
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }
}

/// The filesystem path a `file://` URL names — `file:///a/b.png` and
/// `file://localhost/a/b.png` both give `/a/b.png`, with `%XX` escapes
/// decoded — or `None` when `name` is not such a URL. A Windows drive
/// path (`file:///C:/a.png`) drops the slash before its drive letter, and
/// any other host (`file://server/a.png`) names a network share.
fn file_url_path(name: &str) -> Option<String> {
    let rest = name.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    let path = match path.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => path[1..].to_string(),
        [b'/', ..] => path.to_string(),
        // A host other than `localhost` names a network share.
        _ => format!("//{path}"),
    };
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1), bytes.get(i + 2)) {
            (b'%', Some(&h), Some(&l)) if hex(h).is_some() && hex(l).is_some() => {
                out.push((hex(h)? * 16 + hex(l)?) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// An empty register behind an `Arc`, for tests that have to pass one
/// but name no images.
#[cfg(test)]
pub(crate) fn no_images() -> std::sync::Arc<ImageRegistry> {
    std::sync::Arc::new(ImageRegistry::new())
}

/// Reading a name that spells a location, with a process-global memo so two
/// registries naming one file read and decode it once.
mod load {
    use super::*;

    /// Every name already read this process, `None` for one that could not
    /// be. Global rather than per-registry so the six plots of a composition
    /// naming one logo share the decode and the pixels.
    fn cache() -> &'static Mutex<HashMap<String, Option<Image>>> {
        static CACHE: std::sync::OnceLock<Mutex<HashMap<String, Option<Image>>>> =
            std::sync::OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Read `name` as a location, or return the memoized outcome of having
    /// tried before.
    pub(super) fn load(name: &str) -> Option<Image> {
        let mut cache = cache().lock().expect("image cache poisoned");
        if let Some(hit) = cache.get(name) {
            return hit.clone();
        }
        let image = read(name);
        cache.insert(name.to_string(), image.clone());
        image
    }

    /// The read itself: a URL fetch when the name is one and this build can,
    /// otherwise a filesystem path.
    #[cfg(any(feature = "png", feature = "jpeg", feature = "tiff", feature = "webp"))]
    fn read(name: &str) -> Option<Image> {
        // An inline `data:` URI is not a location this build reads; it
        // resolves to nothing rather than to a failed filesystem lookup.
        if name.starts_with("data:") {
            return None;
        }
        if is_url(name) {
            return fetch(name).and_then(|bytes| crate::image::decode_image(&bytes).ok());
        }
        crate::image::read_image(name).ok()
    }

    /// Nothing is readable in a build with no codec, so every name that isn't
    /// registered resolves to nothing.
    #[cfg(not(any(feature = "png", feature = "jpeg", feature = "tiff", feature = "webp")))]
    fn read(_name: &str) -> Option<Image> {
        None
    }

    /// Whether the name is an `http(s)` URL rather than a path.
    // A build with no codec cannot decode what a location holds, so its
    // `read` never asks either of these anything.
    #[allow(dead_code)]
    fn is_url(name: &str) -> bool {
        name.starts_with("http://") || name.starts_with("https://")
    }

    /// Fetch a URL's bytes. Synchronous, like the `google-fonts` lookup this
    /// mirrors.
    #[cfg(feature = "image-url")]
    #[allow(dead_code)]
    fn fetch(url: &str) -> Option<Vec<u8>> {
        use std::io::Read;

        const HTTP_TIMEOUT_SECS: u64 = 30;
        /// Ceiling on a fetched image, so a wrong URL cannot exhaust memory.
        const MAX_BYTES: u64 = 64 * 1024 * 1024;

        let response = ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(HTTP_TIMEOUT_SECS))
            .build()
            .get(url)
            .call()
            .ok()?;
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        Some(bytes)
    }

    /// Without the `image-url` feature a URL is simply not a location this
    /// build can read.
    #[cfg(not(feature = "image-url"))]
    #[allow(dead_code)]
    fn fetch(_url: &str) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brush::{Blob, ImageAlphaType, ImageFormat};
    use std::sync::Arc;

    fn pixel(r: u8, g: u8, b: u8) -> Image {
        Image {
            data: Blob::new(Arc::new(vec![r, g, b, 255])),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: 1,
            height: 1,
        }
    }

    #[test]
    fn a_new_registry_is_empty() {
        let r = ImageRegistry::new();
        assert!(r.is_empty());
        assert_eq!(r.len(), 0);
        assert!(r.get("anything").is_none());
    }

    #[test]
    fn insert_then_get_round_trips() {
        let mut r = ImageRegistry::new();
        assert!(r.insert("red", pixel(255, 0, 0)).is_none());
        assert!(r.contains("red"));
        assert_eq!(r.len(), 1);
        assert_eq!(r.get("red").expect("registered").width, 1);
    }

    #[test]
    fn insert_returns_the_displaced_image() {
        let mut r = ImageRegistry::new();
        r.insert("k", pixel(255, 0, 0));
        let previous = r.insert("k", pixel(0, 255, 0)).expect("displaced");
        assert_eq!(previous.data.as_ref()[0], 255);
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn remove_takes_the_entry_out() {
        let mut r = ImageRegistry::new();
        r.insert("k", pixel(1, 2, 3));
        assert!(r.remove("k").is_some());
        assert!(r.remove("k").is_none());
        assert!(r.is_empty());
    }

    #[test]
    fn names_lists_every_key() {
        let mut r = ImageRegistry::new();
        r.insert("a", pixel(0, 0, 0));
        r.insert("b", pixel(0, 0, 0));
        let mut got: Vec<&str> = r.names().collect();
        got.sort_unstable();
        assert_eq!(got, vec!["a", "b"]);
    }

    #[test]
    fn url_names_are_never_joined_onto_the_base_directory() {
        let mut r = ImageRegistry::new();
        r.set_base_dir(Some(std::path::PathBuf::from("/docs")));
        assert_eq!(
            r.location_of("logo.png"),
            std::path::Path::new("/docs")
                .join("logo.png")
                .to_string_lossy()
        );
        let data = "data:image/png;base64,iVBORw0KGgo=";
        assert_eq!(r.location_of(data), data);
        assert_eq!(r.location_of("file:///tmp/a%20b.png"), "/tmp/a b.png");
        assert_eq!(r.location_of("file://localhost/tmp/a.png"), "/tmp/a.png");
        assert_eq!(r.location_of("file:///C:/img/a.png"), "C:/img/a.png");
        assert_eq!(
            r.location_of("file://server/share/a.png"),
            "//server/share/a.png"
        );
    }

    #[test]
    fn the_shared_empty_registry_is_one_allocation() {
        let a = ImageRegistry::shared_empty();
        let b = ImageRegistry::shared_empty();
        assert!(std::ptr::eq(a, b));
        assert!(a.is_empty());
    }

    #[test]
    #[cfg(feature = "png")]
    fn a_relative_location_resolves_against_the_base_directory() {
        let dir =
            std::env::temp_dir().join(format!("hephaestus-registry-{}-base", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("pixel.png"),
            crate::image::encode_png(
                1,
                1,
                &[7, 8, 9, 255],
                crate::image::PngCompression::Balanced,
                None,
            )
            .expect("encodes"),
        )
        .expect("written");

        let mut r = ImageRegistry::new();
        r.set_base_dir(Some(dir.clone()));
        let image = r
            .resolve("pixel.png")
            .expect("resolved through the base dir");
        assert_eq!(image.data.as_ref()[..3], [7, 8, 9]);
        // The carried name stays the relative spelling a document ships.
        assert_eq!(r.loaded_names(), vec!["pixel.png".to_string()]);
        assert_eq!(r.base_dir(), Some(dir.as_path()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloning_an_entry_shares_the_pixels() {
        let mut r = ImageRegistry::new();
        r.insert("k", pixel(9, 9, 9));
        let a = r.get("k").expect("registered").clone();
        let b = r.get("k").expect("registered").clone();
        assert_eq!(a.data.id(), b.data.id());
    }
}
