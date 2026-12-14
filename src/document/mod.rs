//! Plot documents — capture a [`PlotComposition`] to a self-contained
//! byte string and rebuild it elsewhere.
//!
//! A plot exists only as live Rust objects, and
//! [`PlotComposition::render`] turns one into drawing operations for a
//! single pixel size. A document is the durable form: the plot's
//! *configuration* — layout tree, geoms and their columns, scales,
//! theme, shapes, fonts — with nothing size-dependent baked in. A
//! consumer reads it back into a live `PlotComposition` and calls
//! `render` itself, so resizing reflows exactly as it would have on the
//! machine that wrote it.
//!
//! Nothing shaped or measured is written. Shaped text runs, axis and
//! legend measures, solved layouts and every cache are functions of the
//! output size, so they are rebuilt on load; text travels as source
//! strings plus style descriptors.
//!
//! # Directions are separate features
//!
//! [`document-read`] and [`document-write`] gate the two halves
//! independently, because a consumer — a wasm build serving a website,
//! typically — only ever reads. `document` enables both.
//!
//! [`document-read`]: https://docs.rs/hephaestus
//! [`document-write`]: https://docs.rs/hephaestus
//! [`PlotComposition`]: crate::plot::PlotComposition
//! [`PlotComposition::render`]: crate::plot::PlotComposition::render

pub(crate) mod codec;
pub(crate) mod fonts;
pub(crate) mod images;
pub(crate) mod impls_core;
pub(crate) mod impls_filter;
pub(crate) mod impls_plot;
pub(crate) mod impls_scale;
pub(crate) mod impls_table;
pub(crate) mod impls_theme;
pub(crate) mod intern;
#[cfg(feature = "document-read")]
mod read;
pub(crate) mod shapes;
pub(crate) mod wire;
#[cfg(feature = "document-write")]
mod write;

#[cfg(feature = "document-read")]
pub use read::{GeomFactory, ReadContext};
#[cfg(feature = "document-write")]
pub use write::{unsupported_items, unsupported_items_for, UnsupportedItem, WriteOptions};

/// Major version of the document format this build speaks.
///
/// A reader refuses a document whose major differs — the check is equality,
/// not a floor — so this is a hard compatibility boundary rather than a hint.
/// A consumer pinned to one build of this crate can only read documents
/// written at the same major, which is worth surfacing to whatever chooses
/// the two versions: a wasm client on a website and the process writing its
/// documents have to agree, and nothing at runtime can paper over a mismatch.
pub const FORMAT_VERSION_MAJOR: u16 = wire::VERSION_MAJOR;

/// Minor version this build writes. Readers accept any minor, which is what
/// makes an additive change additive.
#[cfg(feature = "document-write")]
pub const FORMAT_VERSION_MINOR: u16 = wire::VERSION_MINOR;

/// Why a document could not be read or written.
///
/// Non-exhaustive: a new reason is not a breaking change, so match with a
/// wildcard arm.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DocumentError {
    /// The bytes don't start with the document magic.
    #[error("not a hephaestus plot document (bad magic)")]
    BadMagic,

    /// The document's major version differs from this build's. A minor
    /// bump reads fine — a record grows at its tail and an ancillary
    /// chunk is skippable — so only a major mismatch lands here.
    #[error(
        "plot document format version {found} is not the version this build reads ({supported})"
    )]
    UnsupportedVersion {
        /// Major version found in the document.
        found: u16,
        /// The one major version this build reads.
        supported: u16,
    },

    /// The container's flags word has a bit this build doesn't know.
    /// Every bit is reserved, so a set one means the body is encoded in
    /// a way this reader cannot interpret.
    #[error("plot document sets unknown container flags {bits:#06x}")]
    UnsupportedFlags {
        /// The bits that were set and not recognised.
        bits: u16,
    },

    /// A chunk this build doesn't know is tagged critical — an
    /// uppercase initial — so skipping it would rebuild a plot that
    /// silently differs from the one written.
    #[error("plot document holds unknown critical chunk {tag:?}")]
    UnknownCriticalChunk {
        /// The tag that couldn't be resolved.
        tag: String,
    },

    /// A tag appears more than once. Every tag the format defines is
    /// written at most once, so this is a corrupt or hand-edited
    /// document.
    #[error("plot document repeats the {tag:?} chunk")]
    DuplicateChunk {
        /// The tag that appeared twice.
        tag: String,
    },

    /// A value ran past the end of the input.
    #[error("plot document ended mid-value at offset {offset}: wanted {wanted} more bytes, {available} left")]
    UnexpectedEof {
        /// Offset the read started at.
        offset: usize,
        /// Bytes the value needed.
        wanted: usize,
        /// Bytes actually remaining.
        available: usize,
    },

    /// An enum tag names no variant this build knows. Distinct from
    /// [`Self::UnsupportedVersion`]: the version was acceptable, so
    /// this is a corrupt or mislabelled document rather than a newer
    /// one.
    #[error("plot document has invalid {type_name} discriminant {tag} at offset {offset}")]
    BadDiscriminant {
        /// Name of the type whose tag failed to resolve.
        type_name: &'static str,
        /// The tag that was read.
        tag: u64,
        /// Offset the tag was read from.
        offset: usize,
    },

    /// A record's fields read past the length the record declared.
    /// Distinct from a newer document, which declares a *longer* record
    /// and is read by skipping the tail this build doesn't know.
    #[error(
        "plot document {type_name} record overran its length by {overran} bytes at offset {offset}"
    )]
    BadRecord {
        /// Name of the record whose fields overran.
        type_name: &'static str,
        /// Offset the record was declared to end at.
        offset: usize,
        /// How far past that end the fields read.
        overran: usize,
    },

    /// A length-prefixed string wasn't valid UTF-8.
    #[error("plot document has invalid UTF-8 in a string at offset {offset}")]
    BadUtf8 {
        /// Offset the string started at.
        offset: usize,
    },

    /// A varint ran past its maximum encoded width.
    #[error("plot document has a malformed varint at offset {offset}")]
    BadVarint {
        /// Offset the varint started at.
        offset: usize,
    },

    /// The document names a geom kind this reader has no constructor
    /// for. Either it was written by a build with geoms this one lacks,
    /// or the host needs to register its own through
    /// [`ReadContext::with_geom`].
    #[error("plot document holds a geom of unknown kind {kind:?}")]
    UnknownGeom {
        /// The kind tag that couldn't be resolved.
        kind: String,
    },

    /// The document is missing a chunk the format requires.
    #[error("plot document is missing its {tag} chunk")]
    MissingChunk {
        /// Tag of the absent chunk.
        tag: &'static str,
    },

    /// The plot holds things a document can't carry, and the write
    /// wasn't asked to degrade them. Every problem is listed, not just
    /// the first.
    #[cfg(feature = "document-write")]
    #[error("plot cannot be written as a document: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Unsupported(Vec<UnsupportedItem>),

    /// A decoded value was well-formed on the wire but violates an
    /// invariant the live type enforces — non-increasing bin edges, a
    /// misaligned dash pattern, a channel column of the wrong length.
    #[error("plot document holds an invalid {what}: {why}")]
    Invalid {
        /// What was being rebuilt.
        what: &'static str,
        /// Why the live type rejected it.
        why: String,
    },
}

// ─── Entry points ────────────────────────────────────────────────────────────

/// Capture `comp` as a self-contained document.
///
/// Returns [`DocumentError::Unsupported`] listing everything the plot
/// carries that a document can't, unless
/// [`WriteOptions::lossy`] is set — see [`unsupported_items`] to check
/// ahead of time.
#[cfg(feature = "document-write")]
pub fn write_composition(
    comp: &crate::plot::PlotComposition,
    opts: &WriteOptions,
) -> Result<Vec<u8>, DocumentError> {
    use codec::{Encode, Writer};

    let problems = write::unsupported_items_for(comp, opts);
    if !problems.is_empty() && !opts.lossy {
        return Err(DocumentError::Unsupported(problems));
    }

    let mut w = Writer::new();

    // Encoded first, in dependency order, because encoding these is what
    // discovers what belongs in the tables the reader needs *before*
    // them. `detached` keeps the tables while producing a separate body.
    let theme = w.detached(|w| comp.theme.as_ref().encode(w));
    let scales = w.detached(|w| comp.scales.encode(w));
    let composition = w.detached(|w| {
        comp.template.encode(w);
        let mut ids: Vec<&String> = comp.chrome.keys().collect();
        ids.sort_unstable();
        w.varint(ids.len() as u64);
        for id in ids {
            id.encode(w);
            comp.chrome[id].encode(w);
        }
        comp.chrome_order.encode(w);
        comp.filter_ref().encode(w);
    });
    let plots = w.detached(|w| {
        w.varint(comp.plot_order.len() as u64);
        for patch in &comp.plot_order {
            patch.encode(w);
            let list = comp.plots.get(patch).map(Vec::as_slice).unwrap_or(&[]);
            w.varint(list.len() as u64);
            for plot in list {
                plot.encode(w);
            }
        }
    });
    let table_bytes = w.detached(|w| {
        // Only ordered patches that hold a table, so the count written
        // always matches the entries that follow it.
        let entries: Vec<(&String, &crate::plot::Table)> = comp
            .table_order
            .iter()
            .filter_map(|patch| comp.tables.get(patch).map(|table| (patch, table)))
            .collect();
        w.varint(entries.len() as u64);
        for (patch, table) in entries {
            patch.encode(w);
            table.encode(w);
        }
    });

    // Sheets can add strings (a `StyleDelta` border pattern names a
    // marker shape), so they are encoded before the string table is
    // taken. Geometry adds neither, so it can follow.
    let sheets = w.detached(|w| {
        let table = w.tables().sheets().to_vec();
        w.varint(table.len() as u64);
        for sheet in &table {
            impls_theme::encode_sheet(sheet, w);
        }
    });
    let geometry = w.detached(|w| {
        let table = w.tables().geometries().to_vec();
        w.varint(table.len() as u64);
        for g in &table {
            g.as_ref().encode(w);
        }
    });
    // Brushes reference nothing interned, so they can follow geometry.
    let brushes = w.detached(|w| {
        let table = w.tables().brushes().to_vec();
        w.varint(table.len() as u64);
        for b in &table {
            b.as_ref().encode(w);
        }
    });
    // Marker shapes a caller registered or replaced. Encoded before the
    // string table because a glyph shape's style names font families.
    let shape_bytes = w.detached(|w| {
        shapes::collect(comp).encode(w);
    });
    // Raster images, PNG-encoded. Off by default and gated on a codec,
    // so the common shape of this chunk is an empty table.
    let image_bytes = w.detached(|w| {
        images::collect_if(comp, opts.embed_images).encode(w);
    });
    let strings = w.detached(|w| {
        let table = w.tables().strings().to_vec();
        w.varint(table.len() as u64);
        for s in &table {
            // Written inline: this *is* the table the interned
            // references resolve against.
            w.str(s);
        }
    });

    // Font files, so a consumer with no fonts of its own — a browser,
    // typically — resolves the same faces the writer shaped against.
    // Encoded before the string table, since a family name is a string.
    let font_bytes = w.detached(|w| {
        let embedded = if opts.embed_fonts {
            let (named, generics) = fonts::referenced_families(comp);
            fonts::collect(&named, &generics)
        } else {
            fonts::EmbeddedFonts::default()
        };
        embedded.encode(w);
    });

    let head = w.detached(|w| {
        comp.root_id.encode(w);
        opts.background.encode(w);
        opts.size_hint.encode(w);
        opts.dpi_hint.encode(w);
        // Provenance, and the worked example of a chunk body growing at
        // its tail: a reader that stops after the hints skips this, which
        // is what made adding it a minor bump rather than a major one.
        env!("CARGO_PKG_VERSION").to_string().encode(w);
    });

    wire::assemble(
        &mut w,
        &[
            (wire::CHUNK_HEAD, head),
            (wire::CHUNK_FONTS, font_bytes),
            (wire::CHUNK_STRINGS, strings),
            (wire::CHUNK_GEOMETRY, geometry),
            (wire::CHUNK_BRUSHES, brushes),
            (wire::CHUNK_SHEETS, sheets),
            (wire::CHUNK_THEME, theme),
            (wire::CHUNK_SCALES, scales),
            (wire::CHUNK_COMPOSITION, composition),
            (wire::CHUNK_PLOTS, plots),
            (wire::CHUNK_TABLES, table_bytes),
            (wire::CHUNK_SHAPES, shape_bytes),
            (wire::CHUNK_IMAGES, image_bytes),
        ],
    );
    Ok(w.finish())
}

/// The render hints a document carries.
///
/// Advisory: a document describes a plot, not a frame, so a consumer is free
/// to render it at any size. These say what the writer had in mind, which is
/// what a consumer needs when it has to choose a size before it has laid
/// anything out — an aspect ratio for a container, or a background to clear to.
#[cfg(feature = "document-read")]
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct DocumentHints {
    /// Color the writer expected the scene to be rasterised over.
    pub background: Option<crate::color::Color>,
    /// Width and height, in points, the writer rendered at.
    pub size: Option<(f64, f64)>,
    /// Dots per inch the writer rendered at.
    pub dpi: Option<f64>,
}

/// Read just the hints a document carries, without rebuilding it.
///
/// Decodes only the head, so this is cheap enough to call before deciding
/// what size to render at. [`read_composition`] is what builds the plot.
#[cfg(feature = "document-read")]
pub fn read_hints(bytes: &[u8]) -> Result<DocumentHints, DocumentError> {
    let chunks = wire::parse(bytes)?;
    let body = wire::chunk(&chunks, wire::CHUNK_HEAD)
        .ok_or(DocumentError::MissingChunk { tag: "HEAD" })?;
    decode_head(body, read::default_context()).map(|(_, hints, _)| hints)
}

/// Decode the head chunk: the root composition's id, plus the hints.
#[cfg(feature = "document-read")]
fn decode_head(
    body: &[u8],
    ctx: &ReadContext,
) -> Result<(String, DocumentHints, Option<String>), DocumentError> {
    use codec::{Decode, Reader};

    let mut r = Reader::with_context(body, ctx);
    let root_id = String::decode(&mut r)?;
    let hints = DocumentHints {
        background: Option::<crate::color::Color>::decode(&mut r)?,
        size: Option::<(f64, f64)>::decode(&mut r)?,
        dpi: Option::<f64>::decode(&mut r)?,
    };
    // Anything past the hints is a later addition. Reading it when it is
    // there and stopping when it is not is the tolerance that makes a
    // chunk body tail-extensible — see `wire`'s module docs.
    let writer_version = if r.is_empty() {
        None
    } else {
        Some(String::decode(&mut r)?)
    };
    Ok((root_id, hints, writer_version))
}

/// Rebuild the composition a document holds.
///
/// The result is a live [`PlotComposition`](crate::plot::PlotComposition):
/// call `render` on it at whatever size the output happens to be, and it
/// solves its layout and shapes its text for that size, exactly as the
/// composition that was captured would have.
///
/// [`read_document`] is this plus the hints, for a caller that wants both.
#[cfg(feature = "document-read")]
pub fn read_composition(
    bytes: &[u8],
    ctx: &ReadContext,
) -> Result<crate::plot::PlotComposition, DocumentError> {
    read_document(bytes, ctx).map(|doc| doc.composition)
}

/// A document read in one pass.
#[cfg(feature = "document-read")]
#[non_exhaustive]
pub struct ReadDocument {
    /// The live composition, ready to render at any size.
    pub composition: crate::plot::PlotComposition,
    /// What the writer had in mind, for a consumer that has to choose a size
    /// or a clear color before it has laid anything out.
    pub hints: DocumentHints,
    /// Version of this crate that wrote the document.
    ///
    /// Provenance rather than configuration — nothing about rebuilding the
    /// plot consults it. It is here because a client and the process writing
    /// its documents have to agree on the format major, and a mismatch is
    /// otherwise reported with nothing to say which build produced the bytes.
    /// `None` only for a head that ends before the field.
    pub writer_version: Option<String>,
}

/// Rebuild a document's composition and return its hints alongside.
///
/// [`read_composition`] and [`read_hints`] are each this with one half
/// discarded. A consumer that wants both — a renderer seeding a surface from
/// the hints before it draws — should call this rather than both, since
/// `read_hints` is only cheap in isolation and calling it beside
/// `read_composition` decodes the head twice.
#[cfg(feature = "document-read")]
pub fn read_document(bytes: &[u8], ctx: &ReadContext) -> Result<ReadDocument, DocumentError> {
    use codec::{Decode, Reader};

    let chunks = wire::parse(bytes)?;
    let mut interned = intern::ReadTables::default();

    /// A chunk the format requires. Absence is a corrupt document: every
    /// writer of this major emits each of them.
    fn required<'a>(
        chunks: &[wire::Chunk<'a>],
        tag: &'static [u8; 4],
    ) -> Result<&'a [u8], DocumentError> {
        wire::chunk(chunks, tag).ok_or(DocumentError::MissingChunk {
            tag: std::str::from_utf8(tag).unwrap_or("????"),
        })
    }

    // Fonts first of all: registration has to happen before anything
    // shapes, and `Theme` decoding is the first thing that could. A
    // document written with `embed_fonts` off simply has none.
    if let Some(body) = wire::chunk(&chunks, wire::CHUNK_FONTS) {
        let mut r = Reader::with_context(body, ctx);
        fonts::register(&fonts::EmbeddedFonts::decode(&mut r)?);
    }

    // The interning tables next: everything after them may hold
    // references into them.
    {
        let body = required(&chunks, wire::CHUNK_STRINGS)?;
        let mut r = Reader::with_context(body, ctx);
        let n = r.count()?;
        let mut strings = Vec::with_capacity(n);
        for _ in 0..n {
            strings.push(std::sync::Arc::from(r.str()?));
        }
        interned.set_strings(strings);
    }
    {
        let body = required(&chunks, wire::CHUNK_GEOMETRY)?;
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        let n = r.count()?;
        let mut geometries = Vec::with_capacity(n);
        for _ in 0..n {
            geometries.push(std::sync::Arc::new(
                crate::scales::geometry::Geometry::decode(&mut r)?,
            ));
        }
        interned.set_geometries(geometries);
    }
    {
        let body = required(&chunks, wire::CHUNK_SHEETS)?;
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        let n = r.count()?;
        let mut sheets = Vec::with_capacity(n);
        for _ in 0..n {
            sheets.push(std::sync::Arc::new(impls_theme::decode_sheet(&mut r)?));
        }
        interned.set_sheets(sheets);
    }
    // Ancillary, and read tolerantly: absence means an empty table.
    if let Some(body) = wire::chunk(&chunks, wire::CHUNK_BRUSHES) {
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        let n = r.count()?;
        let mut brushes = Vec::with_capacity(n);
        for _ in 0..n {
            brushes.push(std::sync::Arc::new(crate::brush::Brush::decode(&mut r)?));
        }
        interned.set_brushes(brushes);
    }

    let (root_id, hints, writer_version) = decode_head(required(&chunks, wire::CHUNK_HEAD)?, ctx)?;

    let theme = {
        let body = required(&chunks, wire::CHUNK_THEME)?;
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        decode_theme(&mut r)?
    };
    let scales = {
        let body = required(&chunks, wire::CHUNK_SCALES)?;
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        crate::plot::ScaleRegistry::decode(&mut r)?
    };

    let (template, chrome, chrome_order, figure_filter) = {
        let body = required(&chunks, wire::CHUNK_COMPOSITION)?;
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        let template = crate::plot::composition::CompositionTemplate::decode(&mut r)?;
        let n = r.count()?;
        let mut chrome = std::collections::HashMap::with_capacity(n);
        for _ in 0..n {
            let id = String::decode(&mut r)?;
            chrome.insert(
                id,
                crate::plot::composition::CompositionChrome::decode(&mut r)?,
            );
        }
        let order = Vec::<String>::decode(&mut r)?;
        // The figure filter trails the section; a pre-filter document
        // ends the chunk here and reads as unfiltered.
        let filter = if r.is_empty() {
            None
        } else {
            Option::<agalma::filter::Filter>::decode(&mut r)?
        };
        (template, chrome, order, filter)
    };

    // The bare composition exists only so each plot's patch id can be
    // validated the way `Plot::new` would.
    let bare = template.bare();
    let (plots, plot_order) = {
        let body = required(&chunks, wire::CHUNK_PLOTS)?;
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        decode_plots(&mut r, &bare)?
    };
    let (tables_out, table_order) = {
        let body = required(&chunks, wire::CHUNK_TABLES)?;
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        decode_tables(&mut r, &bare)?
    };

    let mut composition = crate::plot::PlotComposition::from_document(
        template,
        root_id,
        scales,
        theme,
        plots,
        plot_order,
        tables_out,
        table_order,
        chrome,
        chrome_order,
    );
    if let Some(filter) = figure_filter {
        composition = composition.filter(filter);
    }

    // Shapes come last: every registry they add to already holds the
    // built-ins, so this inserts rather than replaces. An absent chunk
    // reads as no customisation.
    if let Some(body) = wire::chunk(&chunks, wire::CHUNK_SHAPES) {
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        let embedded = shapes::EmbeddedShapes::decode(&mut r)?;
        shapes::apply(&embedded, &mut composition);
    }
    if let Some(body) = wire::chunk(&chunks, wire::CHUNK_IMAGES) {
        let mut r = Reader::with_tables(body, ctx, interned.clone());
        let embedded = images::EmbeddedImages::decode(&mut r)?;
        images::apply_if_supported(&embedded, &mut composition);
    }

    Ok(ReadDocument {
        composition,
        hints,
        writer_version,
    })
}

// The three decoders below each get a frame of their own. A `Theme`,
// `Plot` or `Table` is tens of kB inline, and a debug build gives every
// by-value call site in a function slots of its own, so decoding all
// three inside `read_document` would hold them all at once.

/// Decode the `THEM` chunk straight into the `Arc` the composition shares.
#[cfg(feature = "document-read")]
fn decode_theme(
    r: &mut codec::Reader<'_>,
) -> Result<std::sync::Arc<crate::plot::theme::Theme>, DocumentError> {
    use codec::Decode;
    Ok(std::sync::Arc::new(crate::plot::theme::Theme::decode(r)?))
}

/// Each patch's plots, and the order the patches were written in.
#[cfg(feature = "document-read")]
type DecodedPlots = (
    std::collections::HashMap<String, Vec<crate::plot::Plot>>,
    Vec<String>,
);

/// Each patch's table, and the order the patches were written in.
#[cfg(feature = "document-read")]
type DecodedTables = (
    std::collections::HashMap<String, crate::plot::Table>,
    Vec<String>,
);

/// Decode the `PLOT` chunk: each patch's plots, and the order the
/// patches were written in.
#[cfg(feature = "document-read")]
fn decode_plots(
    r: &mut codec::Reader<'_>,
    bare: &crate::composition::Composition,
) -> Result<DecodedPlots, DocumentError> {
    use codec::Decode;
    let n = r.count()?;
    let mut plots = std::collections::HashMap::with_capacity(n);
    let mut order = Vec::with_capacity(n);
    for _ in 0..n {
        let patch = String::decode(r)?;
        let count = r.count()?;
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            list.push(*impls_plot::decode_plot(r, bare)?);
        }
        order.push(patch.clone());
        plots.insert(patch, list);
    }
    Ok((plots, order))
}

/// Decode the `TABL` chunk: each patch's table, and the order the
/// patches were written in.
#[cfg(feature = "document-read")]
fn decode_tables(
    r: &mut codec::Reader<'_>,
    bare: &crate::composition::Composition,
) -> Result<DecodedTables, DocumentError> {
    use codec::Decode;
    let n = r.count()?;
    let mut tables = std::collections::HashMap::with_capacity(n);
    let mut order = Vec::with_capacity(n);
    for _ in 0..n {
        let patch = String::decode(r)?;
        // A patch holds at most one table, so a repeated key is a
        // corrupt document rather than a second table to keep.
        if tables.contains_key(&patch) {
            return Err(DocumentError::Invalid {
                what: "table",
                why: format!("patch `{patch}` holds more than one table"),
            });
        }
        let table = impls_table::decode_table_for(r, bare, patch.clone())?;
        order.push(patch.clone());
        tables.insert(patch, table);
    }
    Ok((tables, order))
}

#[cfg(all(test, feature = "document-read", feature = "document-write"))]
mod tests {
    use super::*;
    use crate::composition::{beside, Patch};
    use crate::plot::table::{TableCell, TableCellKind};
    use crate::plot::{PlotComposition, Table};

    /// A patch holds at most one table, so a `TABL` body naming the
    /// same patch twice is refused rather than read as two entries.
    #[test]
    fn a_repeated_table_patch_is_refused() {
        let layout = || beside(Patch::new("t"), Patch::new("u"));
        let table =
            Table::new(&layout(), "t").cells([TableCell::new(TableCellKind::Title, 0, 0, "x")]);
        let comp = PlotComposition::new(&layout()).with_table(table);
        let bytes = write_composition(&comp, &WriteOptions::new()).expect("writable");

        let chunks = wire::parse(&bytes).expect("parseable");
        let rebuilt: Vec<([u8; 4], Vec<u8>)> = chunks
            .iter()
            .map(|c| {
                let body = if c.tag == *wire::CHUNK_TABLES {
                    // One entry, so the count is the single byte 1.
                    assert_eq!(c.body[0], 1);
                    let entry = &c.body[1..];
                    let mut doubled = vec![2];
                    doubled.extend_from_slice(entry);
                    doubled.extend_from_slice(entry);
                    doubled
                } else {
                    c.body.to_vec()
                };
                (c.tag, body)
            })
            .collect();
        let borrowed: Vec<(&[u8; 4], Vec<u8>)> =
            rebuilt.iter().map(|(t, b)| (t, b.clone())).collect();
        let mut w = codec::Writer::new();
        wire::assemble(&mut w, &borrowed);

        assert!(matches!(
            read_composition(&w.finish(), ReadContext::builtin()),
            Err(DocumentError::Invalid { what: "table", .. })
        ));
    }
}
