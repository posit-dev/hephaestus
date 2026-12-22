//! In-render label editing session.
//!
//! One session edits one label slot: it owns a working copy of the
//! slot's markdown source and a selection (as source byte offsets, so
//! the selection survives the re-parse every edit triggers), and after
//! each frame it re-acquires the very [`RichTextRun`] the composition
//! drew for the slot — retained by the pick scene via
//! `SceneBuilder::record_rich_label` — so cursor hit-testing and
//! geometry run against what is on screen, not a replica.
//!
//! Mutations are string surgery on the source. The session never
//! renders a preview: the caller writes each edit through to the
//! document's labels (the same path the sidebar uses), so the next
//! frame *is* the preview. Cursor and selection painting happens at
//! draw time from [`LabelSession::selection_rects_device`] and
//! [`LabelSession::cursor_rect_device`].

use std::ops::Range;
use std::rc::Rc;

use hephaestus::geometry::{Affine, Rect};
use hephaestus::text::rich::{css_color, EditMove, InlineStyleFlags, RichTextPos, RichTextRun};

/// Inline formatting a toolbar button applies. The sigils are the
/// marquee-flavoured markdown the parser recognises.
///
/// Deserializing validates the carried values (see
/// [`FormatKind::validate`]), so a malformed request from the frontend
/// fails at the command boundary with a message naming the value
/// rather than reaching the source as broken markup.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case", try_from = "wire::FormatKind")]
pub enum FormatKind {
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Code,
    Superscript,
    Subscript,
    /// Text colour, as `#RGB` / `#RRGGBB` or a CSS colour name — a
    /// `{#… body}` span for a hex code, a `{.name body}` class span for
    /// a name (the cascade's colour-keyword fallback).
    Color(String),
    /// Text size in points — a `{.… body}` span.
    Size(f32),
    /// Remove the colour span at the selection/caret — the
    /// colour equivalent of toggling underline off.
    ClearColor,
    /// Remove the size span at the selection/caret — the size
    /// equivalent of `ClearColor`.
    ClearSize,
    /// A custom class from the style sheet — a `{.name …}` span.
    Class(String),
    /// A custom class as a block container — `:::name` fences around
    /// the lines the selection touches.
    BlockClass(String),
    /// Heading of level 1–6.
    Heading(u8),
    /// Fenced code block.
    CodeBlock,
    /// Horizontal rule (`---`).
    HorizontalRule,
    /// Bullet (`-`) list items.
    BulletList,
    /// Numbered (`1.`) list items.
    OrderedList,
    /// Block quote.
    Quote,
}

/// The frontend's spelling of [`FormatKind`], before validation.
mod wire {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FormatKind {
        Bold,
        Italic,
        Underline,
        Strikethrough,
        Code,
        Superscript,
        Subscript,
        Color(String),
        Size(f32),
        ClearColor,
        ClearSize,
        Class(String),
        BlockClass(String),
        Heading(u8),
        CodeBlock,
        HorizontalRule,
        BulletList,
        OrderedList,
        Quote,
    }
}

impl TryFrom<wire::FormatKind> for FormatKind {
    type Error = String;

    fn try_from(w: wire::FormatKind) -> Result<Self, String> {
        use wire::FormatKind as W;
        let kind = match w {
            W::Bold => FormatKind::Bold,
            W::Italic => FormatKind::Italic,
            W::Underline => FormatKind::Underline,
            W::Strikethrough => FormatKind::Strikethrough,
            W::Code => FormatKind::Code,
            W::Superscript => FormatKind::Superscript,
            W::Subscript => FormatKind::Subscript,
            W::Color(c) => FormatKind::Color(c),
            W::Size(v) => FormatKind::Size(v),
            W::ClearColor => FormatKind::ClearColor,
            W::ClearSize => FormatKind::ClearSize,
            W::Class(name) => FormatKind::Class(name),
            W::BlockClass(name) => FormatKind::BlockClass(name),
            W::Heading(level) => FormatKind::Heading(level),
            W::CodeBlock => FormatKind::CodeBlock,
            W::HorizontalRule => FormatKind::HorizontalRule,
            W::BulletList => FormatKind::BulletList,
            W::OrderedList => FormatKind::OrderedList,
            W::Quote => FormatKind::Quote,
        };
        kind.validate()?;
        Ok(kind)
    }
}

/// The largest text size a size span may carry, in points.
const MAX_SIZE_PT: f32 = 1000.0;

impl FormatKind {
    /// Check the value a kind carries is one the source can spell: a
    /// size that is a positive, finite number of points (at most
    /// 1000), a heading level of 1–6, a colour the parser recognises as
    /// a colour, and class names made of the characters a selector
    /// allows. The error names the offending value.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            FormatKind::Size(v) if !(v.is_finite() && *v > 0.0 && *v <= MAX_SIZE_PT) => {
                Err(format!(
                    "text size must be a positive number of points up to {MAX_SIZE_PT}, got {v}"
                ))
            }
            FormatKind::Heading(level) if !(1..=6).contains(level) => {
                Err(format!("heading level must be 1–6, got {level}"))
            }
            FormatKind::Color(spelling) if !is_color_head(&color_head_token(spelling)) => Err(
                format!("not a colour: {spelling:?} (want #rgb, #rrggbb, @palette or a CSS name)"),
            ),
            FormatKind::Class(name) | FormatKind::BlockClass(name) if !is_class_name(name) => Err(
                format!("not a class name: {name:?} (want ASCII letters, digits, '-' or '_')"),
            ),
            // A numeric class head is a size span, not a class.
            FormatKind::Class(name) if is_size_head(&format!(".{name}")) => {
                Err(format!("not a class name: {name:?} reads as a text size"))
            }
            _ => Ok(()),
        }
    }

    /// The class-span head token this kind wears in the source —
    /// `.strong`, `#c0392b`. `None` for block kinds and `ClearColor`.
    fn head(&self) -> Option<String> {
        match self {
            FormatKind::Bold => Some(".strong".to_string()),
            FormatKind::Italic => Some(".em".to_string()),
            FormatKind::Underline => Some(".underline".to_string()),
            FormatKind::Strikethrough => Some(".del".to_string()),
            FormatKind::Code => Some(".code".to_string()),
            FormatKind::Superscript => Some(".sup".to_string()),
            FormatKind::Subscript => Some(".sub".to_string()),
            // A hex code or palette reference is its own head; a
            // colour name heads a class span, where the cascade's
            // keyword fallback resolves it.
            FormatKind::Color(spelling) => Some(color_head_token(spelling)),
            // Display prints 17.0 as "17", matching the `.17` shortcut.
            FormatKind::Size(v) if *v > 0.0 => Some(format!(".{v}")),
            FormatKind::Class(name) => Some(format!(".{name}")),
            _ => None,
        }
    }
}

/// A mouse selection gesture's granularity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectMode {
    /// Caret from a point (mouse down, drag).
    Char,
    /// Whole word (double-click).
    Word,
    /// Whole line (triple-click).
    Line,
}

/// Cursor movement as the frontend reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveKind {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    LineStart,
    LineEnd,
    DocumentStart,
    DocumentEnd,
}

impl From<MoveKind> for EditMove {
    fn from(k: MoveKind) -> Self {
        match k {
            MoveKind::Left => EditMove::Left,
            MoveKind::Right => EditMove::Right,
            MoveKind::WordLeft => EditMove::WordLeft,
            MoveKind::WordRight => EditMove::WordRight,
            MoveKind::Up => EditMove::Up,
            MoveKind::Down => EditMove::Down,
            MoveKind::LineStart => EditMove::LineStart,
            MoveKind::LineEnd => EditMove::LineEnd,
            MoveKind::DocumentStart => EditMove::DocumentStart,
            MoveKind::DocumentEnd => EditMove::DocumentEnd,
        }
    }
}

/// What the frontend needs after every op: the working text, the caret
/// rect (CSS px, for the hidden input and its IME popup), and the
/// style at the caret (for toolbar toggles).
#[derive(serde::Serialize)]
pub struct SessionState {
    pub text: String,
    /// `[x, y, w, h]` caret rect in CSS px, `None` between frames.
    pub cursor: Option<[f64; 4]>,
    /// Collapsed selection = caret.
    pub has_selection: bool,
    pub style: InlineStyleFlags,
    /// An inline-code span encloses the caret — `InlineStyleFlags`
    /// carries no flag for code since the resolved style cannot tell
    /// a `.code` span from any other monospace face.
    pub code: bool,
    /// A link tag encloses the caret, so the toolbar's link button
    /// can light up and offer removal instead of insertion.
    pub link: bool,
    /// The explicit size at the caret in points, from a `{.N …}`
    /// span or a pending size. `None` reads as "auto".
    pub size: Option<f32>,
    /// The colour at the caret as the source carries it (`#rgb` /
    /// `#rrggbb`), from an enclosing span or a pending colour. Lets
    /// the toolbar's swatch adopt the caret's colour rather than
    /// re-applying a stale one.
    pub color_value: Option<String>,
    /// Custom style-sheet classes worn at the caret — `{.name …}`
    /// spans enclosing it plus any pending class — so the class menu
    /// can mark them active.
    pub classes: Vec<String>,
    /// The block context of the paragraph the caret sits in.
    pub block: BlockFlags,
}

/// The block formatting of the caret's paragraph, flattened to what
/// the toolbar's block controls toggle. A multi-line selection
/// reports its first line — the same line a block toggle rewrites
/// first.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct BlockFlags {
    /// Heading level (1–6), `None` for a plain paragraph.
    pub heading: Option<u8>,
    /// A `- ` bullet-list line.
    pub bullet_list: bool,
    /// A `1. ` ordered-list line.
    pub ordered_list: bool,
    /// A `> ` quote line.
    pub quote: bool,
    /// Inside a fenced code block.
    pub code_block: bool,
    /// `:::name` div classes enclosing the caret, outermost first.
    pub classes: Vec<String>,
}

/// One editing operation, as the frontend reports it.
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LabelOp {
    /// Insert text at the selection (typing, paste, IME commit).
    InsertText {
        /// The text to insert.
        text: String,
    },
    /// Backspace.
    DeleteBackward,
    /// Delete-forward.
    DeleteForward,
    /// Move the caret; `extend` grows the selection.
    Move {
        /// Direction/granularity.
        dir: MoveKind,
        /// Grow the selection rather than collapse-and-move.
        #[serde(default)]
        extend: bool,
    },
    /// Mouse selection at a CSS-px point over the canvas.
    Select {
        /// CSS px over the canvas.
        x: f64,
        /// CSS px over the canvas.
        y: f64,
        /// Granularity: char (click/drag), word, line.
        mode: SelectMode,
        /// Extend an existing selection (shift-click, drag).
        #[serde(default)]
        extend: bool,
    },
    /// Enter: paragraph break, continuing a list/quote prefix.
    InsertParagraph,
    /// Insert a link: a non-empty selection becomes the link's text, a
    /// collapsed caret gets a placeholder text selected for overtyping.
    InsertLink {
        /// The destination URL.
        dest: String,
    },
    /// Remove the link the caret sits in, keeping its text.
    RemoveLink,
    /// Insert an image at the caret (replacing any selection), with an
    /// alt-text placeholder selected for overtyping.
    InsertImage {
        /// The image's location, verbatim in the tag.
        dest: String,
    },
    /// Toggle inline formatting on the selection.
    Format {
        /// Which format.
        format: FormatKind,
    },
    /// IME composition update; commit arrives as `InsertText`.
    Preedit {
        /// The marked string; empty ends the composition.
        text: String,
    },
    /// Replace the working source wholesale — undo/redo resyncs the
    /// session with the restored document text. `original` is kept:
    /// cancel still rolls back to what the session opened with.
    SetText {
        /// The restored text.
        text: String,
    },
}

/// One open editing session.
pub struct LabelSession {
    /// Owning scope: `None` for the document, `Some` for a patch id.
    pub scope: Option<String>,
    /// The Labels-JSON path being edited — `["title"]`,
    /// `["axis","left"]`, `["legends",2,"title"]`.
    pub field: Vec<serde_json::Value>,
    /// Working markdown source.
    source: String,
    /// Selection anchor and focus, source byte offsets.
    anchor: usize,
    focus: usize,
    /// The drawn layout + placement, refreshed after every frame.
    run: Option<Rc<RichTextRun>>,
    to_device: Affine,
    /// Device px per CSS px of the frame the run came from.
    device_per_css: f64,
    /// IME preedit string, drawn but not yet committed to the source.
    preedit: String,
    /// Inline formats toggled at a collapsed caret, applied to the
    /// next inserted text. Keeps markup out of the source until there
    /// is text for it to format.
    pending: Vec<FormatKind>,
    /// The source as the session found it — what cancel restores.
    original: String,
    /// Last keystroke/click — the caret blink restarts from here.
    activity: std::time::Instant,
    /// The run-local x a run of Up/Down presses keeps returning to, so
    /// a caret crossing a short line comes back to its column after.
    /// Any other op ends the run.
    goal_x: Option<f32>,
}

impl LabelSession {
    pub fn new(scope: Option<String>, field: Vec<serde_json::Value>, source: String) -> Self {
        let end = source.len();
        let original = source.clone();
        LabelSession {
            scope,
            field,
            source,
            // Select-all on open: the common gesture after clicking a
            // label is to retype or restyle it wholesale.
            anchor: 0,
            focus: end,
            run: None,
            to_device: Affine::IDENTITY,
            device_per_css: 1.0,
            preedit: String::new(),
            pending: Vec::new(),
            original: original.clone(),
            activity: std::time::Instant::now(),
            goal_x: None,
        }
    }

    /// The working text — what the document's label should carry.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The source as the session found it — what cancel restores.
    pub fn original(&self) -> &str {
        &self.original
    }

    /// Restore the original text (cancel).
    pub fn revert(&mut self) {
        self.source = self.original.clone();
        self.preedit.clear();
        self.pending.clear();
        self.collapse_to(self.source.len());
    }

    /// Apply one operation. Offsets stay on character boundaries of
    /// the working source whatever the op, and a value the source
    /// cannot spell (see [`FormatKind::validate`], [`valid_dest`]) is
    /// ignored rather than written.
    pub fn apply(&mut self, op: LabelOp) {
        self.activity = std::time::Instant::now();
        if !matches!(
            op,
            LabelOp::Move {
                dir: MoveKind::Up | MoveKind::Down,
                ..
            }
        ) {
            self.goal_x = None;
        }
        self.snap_selection();
        match op {
            LabelOp::InsertText { text } => {
                self.preedit.clear();
                self.insert_text(&text);
            }
            LabelOp::DeleteBackward => self.delete_backward(),
            LabelOp::DeleteForward => self.delete_forward(),
            LabelOp::Move { dir, extend } => self.move_cursor(dir, extend),
            LabelOp::Select { x, y, mode, extend } => self.select_from_point(x, y, mode, extend),
            LabelOp::InsertParagraph => self.insert_paragraph(),
            LabelOp::InsertLink { dest } if valid_dest(&dest) => self.insert_link(&dest),
            LabelOp::InsertImage { dest } if valid_dest(&dest) => self.insert_image(&dest),
            LabelOp::InsertLink { .. } | LabelOp::InsertImage { .. } => {}
            LabelOp::RemoveLink => self.remove_link(),
            LabelOp::Format { format } => self.format(format),
            LabelOp::Preedit { text } => self.set_preedit(&text),
            LabelOp::SetText { text } => {
                self.source = text;
                self.preedit.clear();
                self.pending.clear();
                self.collapse_to(self.source.len());
            }
        }
        self.snap_selection();
    }

    /// Clamp the selection into the working source and back onto
    /// character boundaries — the invariant every slice of the source
    /// relies on, whichever layout an offset was mapped through.
    fn snap_selection(&mut self) {
        self.anchor = snap_to_char(&self.source, self.anchor);
        self.focus = snap_to_char(&self.source, self.focus);
    }

    /// True when the retained layout was shaped from the working
    /// source. Between an edit and the frame that redraws it the run is
    /// one edit behind, and its positions no longer describe the
    /// source.
    fn run_is_current(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.edit_source() == self.source)
    }

    /// Re-acquire the drawn layout after a frame. Returns false when
    /// the slot vanished from the frame (the edit removed it, a reload
    /// reshaped the document) — the caller ends the session then.
    pub fn refresh(&mut self, run: Rc<RichTextRun>, to_device: Affine, device_per_css: f64) {
        self.run = Some(run);
        self.to_device = to_device;
        self.device_per_css = device_per_css;
        self.snap_selection();
    }

    /// True once a frame has supplied the drawn layout.
    pub fn has_layout(&self) -> bool {
        self.run.is_some()
    }

    /// The run, when a frame has supplied it.
    pub fn run(&self) -> Option<&Rc<RichTextRun>> {
        self.run.as_ref()
    }

    /// Device-px transform of the retained run.
    pub fn to_device(&self) -> Affine {
        self.to_device
    }

    /// Device px per CSS px — for the caret rect the frontend reads.
    pub fn device_per_css(&self) -> f64 {
        self.device_per_css
    }

    fn selection_range(&self) -> Range<usize> {
        self.anchor.min(self.focus)..self.anchor.max(self.focus)
    }

    fn collapse_to(&mut self, offset: usize) {
        self.anchor = offset;
        self.focus = offset;
    }

    fn focus_pos(&self) -> RichTextPos {
        match &self.run {
            Some(run) => pos_at_source(run, self.focus),
            None => RichTextPos {
                block: 0,
                offset: 0,
            },
        }
    }

    // ── Editing ops ────────────────────────────────────────────────────

    /// Insert text at the selection (replacing it). Pending formats
    /// wrap the text in their sigils; the caret lands inside the
    /// closing sigils so typing continues formatted.
    pub fn insert_text(&mut self, text: &str) {
        let range = self.selection_range();
        if !self.pending.is_empty() && !text.is_empty() {
            let (open, close) = pending_wrappers(&self.pending);
            let wrapped = format!("{open}{text}{close}");
            self.source.replace_range(range.clone(), &wrapped);
            self.collapse_to(range.start + open.len() + text.len());
            self.pending.clear();
            return;
        }
        self.source.replace_range(range.clone(), text);
        self.collapse_to(range.start + text.len());
    }

    /// Insert a link to `dest`. A non-empty selection becomes the
    /// link's text, with the caret landing past the closer; a
    /// collapsed caret inserts a placeholder text selected for
    /// overtyping.
    pub fn insert_link(&mut self, dest: &str) {
        self.pending.clear();
        let range = self.selection_range();
        if range.is_empty() {
            let placeholder = "link text";
            self.source
                .replace_range(range.clone(), &format!("[{placeholder}]({dest})"));
            self.anchor = range.start + 1;
            self.focus = self.anchor + placeholder.len();
        } else {
            let selected = range.end - range.start;
            self.source.insert_str(range.end, &format!("]({dest})"));
            self.source.insert(range.start, '[');
            self.collapse_to(range.start + selected + dest.len() + 4);
        }
    }

    /// Remove the link the caret sits in: the tag unwraps to its
    /// text, the caret keeping its place within it. A caret outside a
    /// link changes nothing. Images are exempt — unwrapping one is
    /// not the link button's gesture.
    pub fn remove_link(&mut self) {
        self.pending.clear();
        let caret = self.focus;
        let Some(tag) = link_tag_enclosing(&self.source, caret) else {
            return;
        };
        let text = self.source[tag.text.clone()].to_string();
        self.source.replace_range(tag.whole.clone(), &text);
        // A caret in the text keeps its offset; one in the markup
        // lands at the text's end.
        let within = caret.saturating_sub(tag.text.start).min(text.len());
        self.collapse_to(tag.whole.start + within);
    }

    /// Insert an image naming `dest` at the caret (replacing any
    /// selection), its alt-text placeholder selected for overtyping.
    pub fn insert_image(&mut self, dest: &str) {
        self.pending.clear();
        let range = self.selection_range();
        let placeholder = "alt text";
        self.source
            .replace_range(range.clone(), &format!("![{placeholder}]({dest})"));
        self.anchor = range.start + 2;
        self.focus = self.anchor + placeholder.len();
    }

    /// Backspace: the selection, else the previous *visible* char.
    /// A caret just past a closing sigil deletes the last char inside
    /// the span, keeping the formatting; an emptied span's sigil pair
    /// collapses in one stroke. Sigils are never deleted directly.
    ///
    /// Char (not grapheme) granularity: deleting into a multi-char
    /// cluster splits it. Acceptable for label text; grapheme-aware
    /// deletion wants a segmentation table the workspace doesn't
    /// carry yet.
    pub fn delete_backward(&mut self) {
        let range = self.selection_range();
        if range.is_empty() {
            if range.start == 0 {
                return;
            }
            self.pending.clear();
            if self.remove_empty_span_at(range.start) {
                return;
            }
            if self.remove_empty_link_tag_at(range.start) {
                return;
            }
            // An emptied span just behind the caret is invisible: it
            // goes, and the stroke carries on to the visible char
            // before it rather than eating the span's closer.
            if let Some((open, _, close)) =
                self.empty_span_where(|_, close| close + 1 == range.start)
            {
                self.source.replace_range(open..close + 1, "");
                self.collapse_to(open);
                self.delete_backward();
                return;
            }
            // A caret just past a tag's closer: an image goes whole —
            // its markup is not visible text — while a link loses the
            // last char of its visible text, keeping the markup; a
            // one-char text collapses the tag with it.
            if let Some(tag) = link_tag_ending_at(&self.source, range.start) {
                if tag.image || at_most_one_char(&self.source[tag.text.clone()]) {
                    let start = tag.whole.start;
                    self.source.replace_range(tag.whole.clone(), "");
                    self.collapse_to(start);
                } else {
                    let mut start = tag.text.end - 1;
                    while !self.source.is_char_boundary(start) {
                        start -= 1;
                    }
                    self.source.replace_range(start..tag.text.end, "");
                    self.collapse_to(start);
                }
                return;
            }
            if let Some(content_end) = closing_span_before(&self.source, range.start) {
                let mut start = content_end - 1;
                while !self.source.is_char_boundary(start) {
                    start -= 1;
                }
                self.source.replace_range(start..content_end, "");
                self.collapse_to(start);
                return;
            }
            if let Some(content_end) = closing_sigil_before(&self.source, range.start) {
                // Delete the last char of the span's content, not the
                // sigil itself.
                let mut start = content_end - 1;
                while !self.source.is_char_boundary(start) {
                    start -= 1;
                }
                self.source.replace_range(start..content_end, "");
                self.collapse_to(start);
                return;
            }
            let mut start = range.start - 1;
            while !self.source.is_char_boundary(start) {
                start -= 1;
            }
            self.source.replace_range(start..range.start, "");
            self.collapse_to(start);
        } else {
            self.pending.clear();
            self.source.replace_range(range.clone(), "");
            self.collapse_to(range.start);
            // Deleting exactly a link's text leaves an empty tag,
            // which collapses with it.
            self.remove_empty_link_tag_at(range.start);
        }
    }

    /// Delete-forward: the selection, else the next *visible* char.
    /// A caret just before an opening sigil deletes the first char
    /// inside the span, keeping the formatting.
    pub fn delete_forward(&mut self) {
        let range = self.selection_range();
        if range.is_empty() {
            if range.end == self.source.len() {
                return;
            }
            self.pending.clear();
            if self.remove_empty_span_at(range.start) {
                return;
            }
            if self.remove_empty_link_tag_at(range.start) {
                return;
            }
            // An emptied span just ahead of the caret goes, and the
            // stroke carries on to the visible char after it rather
            // than eating the span's opener.
            if let Some((open, _, close)) = self.empty_span_where(|open, _| open == range.start) {
                self.source.replace_range(open..close + 1, "");
                self.collapse_to(open);
                self.delete_forward();
                return;
            }
            // A caret on a tag's opener mirrors backspace past its
            // closer: an image goes whole, a link loses the first
            // char of its visible text.
            if let Some(tag) = link_tag_starting_at(&self.source, range.start) {
                if tag.image || at_most_one_char(&self.source[tag.text.clone()]) {
                    let start = tag.whole.start;
                    self.source.replace_range(tag.whole.clone(), "");
                    self.collapse_to(start);
                } else {
                    let mut end = tag.text.start + 1;
                    while !self.source.is_char_boundary(end) {
                        end += 1;
                    }
                    self.source.replace_range(tag.text.start..end, "");
                    self.collapse_to(range.start);
                }
                return;
            }
            if let Some(content_start) = opening_span_after(&self.source, range.start) {
                let mut end = content_start + 1;
                while !self.source.is_char_boundary(end) {
                    end += 1;
                }
                self.source.replace_range(content_start..end, "");
                self.collapse_to(range.start);
                return;
            }
            if let Some(content_start) = opening_sigil_after(&self.source, range.start) {
                // Delete the first char of the span's content, not the
                // sigil itself.
                let mut end = content_start + 1;
                while !self.source.is_char_boundary(end) {
                    end += 1;
                }
                self.source.replace_range(content_start..end, "");
                self.collapse_to(range.start);
                return;
            }
            let mut end = range.end + 1;
            while !self.source.is_char_boundary(end) {
                end += 1;
            }
            self.source.replace_range(range.start..end, "");
            self.collapse_to(range.start);
        } else {
            self.pending.clear();
            self.source.replace_range(range.clone(), "");
            self.collapse_to(range.start);
            // Deleting exactly a link's text leaves an empty tag,
            // which collapses with it.
            self.remove_empty_link_tag_at(range.start);
        }
    }

    /// When the caret sits in an emptied span — between the sigils of
    /// `**|`, or at the body of a `{.em |}` class span — drop it
    /// whole. Returns true when it did.
    fn remove_empty_span_at(&mut self, caret: usize) -> bool {
        // Class span with an empty body, caret where the body was.
        let emptied = spans_in(&self.source)
            .into_iter()
            .any(|(open, body, close)| body == close && close == caret && open < caret);
        if emptied {
            let (open, ..) = spans_in(&self.source)
                .into_iter()
                .find(|(open, body, close)| body == close && *close == caret && *open < caret)
                .expect("checked above");
            let close = caret;
            self.source.replace_range(open..close + 1, "");
            self.collapse_to(open);
            return true;
        }
        for s in SIGILS {
            let n = s.len();
            // The whole source is one empty span; clear it.
            if self.source == s.repeat(2) {
                self.source.clear();
                self.collapse_to(0);
                return true;
            }
            if caret >= n
                && self.source[..caret].ends_with(s)
                && self.source[caret..].starts_with(s)
            {
                self.source.replace_range(caret..caret + n, "");
                self.source.replace_range(caret - n..caret, "");
                self.collapse_to(caret - n);
                return true;
            }
        }
        false
    }

    /// The innermost recognised span with an empty body whose
    /// `(open, close)` satisfy `at`, as `(open, body, close)`.
    fn empty_span_where(&self, at: impl Fn(usize, usize) -> bool) -> Option<(usize, usize, usize)> {
        spans_in(&self.source)
            .into_iter()
            .filter(|&(open, body, close)| body == close && at(open, close))
            .max_by_key(|&(open, ..)| open)
    }

    /// When the caret sits where a link's text was — `[](dest)`
    /// emptied by deletion — drop the whole tag, as an emptied span
    /// collapses in one stroke. Images are exempt: an empty alt still
    /// draws the image. Returns true when it did.
    fn remove_empty_link_tag_at(&mut self, caret: usize) -> bool {
        let bytes = self.source.as_bytes();
        if bytes.get(caret.wrapping_sub(1)) != Some(&b'[')
            || bytes.get(caret) != Some(&b']')
            || bytes.get(caret + 1) != Some(&b'(')
        {
            return false;
        }
        let Some(tag) = parse_link_tag(&self.source, caret - 1) else {
            return false;
        };
        if tag.image || !tag.text.is_empty() {
            return false;
        }
        self.source.replace_range(tag.whole.clone(), "");
        self.collapse_to(tag.whole.start);
        true
    }

    /// Move the caret; `extend` grows the selection instead. A run of
    /// Up/Down presses keeps the column it started from.
    ///
    /// Movement reads the drawn layout, which lags the source by one
    /// frame after an edit; until the frame lands, horizontal and
    /// line-edge moves step through the source itself rather than
    /// through positions that no longer describe it.
    pub fn move_cursor(&mut self, kind: MoveKind, extend: bool) {
        self.pending.clear();
        let Some(run) = self.run.clone() else { return };
        let offset = if self.run_is_current() {
            let (pos, goal) = run.edit_move_with_goal(self.focus_pos(), kind.into(), self.goal_x);
            self.goal_x = goal;
            // The moved position maps back through the current run's
            // source map; valid because movement doesn't change the
            // text.
            self.source_offset_at(&run, pos)
        } else {
            match source_move(&self.source, self.focus, kind) {
                Some(offset) => offset,
                None => return,
            }
        };
        self.focus = offset;
        if !extend {
            self.anchor = offset;
        }
    }

    /// Mouse down / drag in the label: caret or word/line selection
    /// from a CSS-px point over the canvas.
    pub fn select_from_point(&mut self, x_css: f64, y_css: f64, mode: SelectMode, extend: bool) {
        self.pending.clear();
        let Some(run) = self.run.clone() else { return };
        let x = x_css * self.device_per_css;
        let y = y_css * self.device_per_css;
        let inv = self.to_device.inverse();
        let local = inv * hephaestus::geometry::Point::new(x, y);
        let Some(pos) = run.edit_pos_from_point(local.x as f32, local.y as f32) else {
            return;
        };
        if mode != SelectMode::Char {
            let (a, b) = match mode {
                SelectMode::Word => run.edit_word_range(pos),
                SelectMode::Line => run.edit_line_range(pos),
                SelectMode::Char => unreachable!(),
            }
            .unwrap_or((pos, pos));
            let a = self.source_offset_at(&run, a);
            let b = self.source_offset_at(&run, b);
            if extend {
                self.focus = b;
            } else {
                self.anchor = a;
                self.focus = b;
            }
            return;
        }
        let off = self.source_offset_at(&run, pos);
        if extend {
            self.focus = off;
        } else {
            self.collapse_to(off);
        }
    }

    /// The working-source offset of a layout position, on a character
    /// boundary — the layout may have been shaped from an older source.
    fn source_offset_at(&self, run: &RichTextRun, pos: RichTextPos) -> usize {
        snap_to_char(&self.source, run.edit_source_range(pos, pos).start)
    }

    /// Toggle formatting on the selection. Inline kinds are class
    /// spans (`{.em …}`, `{#c0392b …}`): selections wrap or unwrap;
    /// at a collapsed caret the format toggles the state for *future*
    /// text — pending when nothing is typed yet, exiting or splitting
    /// the enclosing span otherwise, never stripping typed text.
    /// Block kinds rewrite the prefixes of the lines the selection
    /// touches.
    pub fn format(&mut self, kind: FormatKind) {
        if kind.validate().is_err() {
            return;
        }
        if matches!(kind, FormatKind::ClearColor | FormatKind::ClearSize) {
            self.clear_family(&kind);
        } else if span_wrapper(&kind).is_some() {
            self.format_span(kind);
        } else {
            self.pending.clear();
            self.format_block(kind);
        }
        self.activity = std::time::Instant::now();
    }

    /// Remove the value-carrying span (colour for `ClearColor`, size
    /// for `ClearSize`) overlapping the selection or enclosing the
    /// caret — head and closer go, the content stays. A pending
    /// format of the family simply drops.
    fn clear_family(&mut self, kind: &FormatKind) {
        let in_family = |k: &FormatKind| {
            matches!(
                (kind, k),
                (FormatKind::ClearColor, FormatKind::Color(_))
                    | (FormatKind::ClearSize, FormatKind::Size(_))
            )
        };
        if let Some(i) = self.pending.iter().position(in_family) {
            self.pending.remove(i);
            return;
        }
        let range = self.selection_range();
        if let Some((open, body, close)) = self.family_span_at(&range, kind) {
            self.strip_span(open, body, close);
        }
    }

    /// The innermost span of `kind`'s family overlapping `range` — or
    /// enclosing it when the range is a caret — as `(open, body,
    /// close)` source offsets.
    fn family_span_at(
        &self,
        range: &Range<usize>,
        kind: &FormatKind,
    ) -> Option<(usize, usize, usize)> {
        let caret_only = range.is_empty();
        spans_in(&self.source)
            .into_iter()
            .filter(|&(open, body, close)| {
                head_matches(kind, span_head_token(&self.source, open, body))
                    && if caret_only {
                        open < range.start && range.start <= close
                    } else {
                        open < range.end && close >= range.start
                    }
            })
            .max_by_key(|&(open, ..)| open)
    }

    /// Remove a span's head and closer, keeping its content, and
    /// shift the selection past the removed bytes.
    fn strip_span(&mut self, open: usize, body: usize, close: usize) {
        let head = body - open;
        self.source.replace_range(close..close + 1, "");
        self.source.replace_range(open..body, "");
        let shift = |off: usize| {
            off - usize::from(off > close) - if off > open { head.min(off - open) } else { 0 }
        };
        self.anchor = shift(self.anchor);
        self.focus = shift(self.focus);
    }

    /// Rewrite a span's head in place (recolouring), keeping its
    /// content and closer, and shift the selection by the length
    /// change.
    fn rehead_span(&mut self, open: usize, body: usize, new_head: &str) {
        let delta = new_head.len() as isize - (body - open) as isize;
        self.source.replace_range(open..body, new_head);
        let shift = |off: usize| {
            if off > open {
                (off as isize + delta).max((open + new_head.len()) as isize) as usize
            } else {
                off
            }
        };
        self.anchor = shift(self.anchor);
        self.focus = shift(self.focus);
    }

    /// Span formats (`{.em …}`, `{#c0392b …}`, `{.17 …}`).
    ///
    /// Over a selection: wrap, or unwrap when the selection already
    /// wears the span (span heads and closers are invisible on screen,
    /// so each side of the selection is grown independently to catch a
    /// hugging head/closer). Colour and size alter in place: a
    /// different value rewrites the overlapping span's head rather
    /// than nesting a second span, and an identical colour strips it
    /// (an identical size leaves it — the number field can re-commit
    /// the value it shows).
    ///
    /// At a collapsed caret the toggle changes the state for *future*
    /// text only: with nothing typed yet it pends (a second colour or
    /// size replaces the pending value); inside an enclosing span it
    /// steps out — past the closer at the span's end, before the
    /// opener at its start, splitting the span around the caret in
    /// between — leaving typed text formatted. Just past a same-kind
    /// closer, toggling back on re-enters the span instead of opening
    /// a new sibling.
    fn format_span(&mut self, kind: FormatKind) {
        let Some((wrap_open, wrap_close)) = span_wrapper(&kind) else {
            return;
        };
        let range = self.selection_range();
        if range.is_empty() {
            match self
                .pending
                .iter()
                .position(|k| k == &kind || same_family(k, &kind))
            {
                Some(i) if self.pending[i] == kind => {
                    self.pending.remove(i);
                    return;
                }
                Some(i) => {
                    self.pending[i] = kind;
                    return;
                }
                None => {}
            }
            let caret = range.start;
            if let Some((open, body, close)) = self.enclosing_span(&kind, caret) {
                // A colour/size toggle carrying a *different* value
                // also pends the new value, so typed text recolours
                // from the caret on.
                if !same_value(&kind, span_head_token(&self.source, open, body)) {
                    self.pending.push(kind.clone());
                }
                if body == close {
                    // An emptied span holds nothing to keep formatted:
                    // stepping out of it removes it, rather than
                    // leaving invisible markup beside the caret.
                    self.source.replace_range(open..close + 1, "");
                    self.collapse_to(open);
                } else if caret == close {
                    self.collapse_to(close + 1);
                } else if caret == body {
                    self.collapse_to(open);
                } else {
                    let head = self.source[open..body].to_string();
                    self.source.insert_str(caret, &head);
                    self.source.insert(caret, '}');
                    self.collapse_to(caret + 1);
                }
                return;
            }
            // Just past a same-kind closer, toggling back on re-enters
            // the span — the caret steps inside the closer so typing
            // continues formatted — rather than pending a new sibling.
            let just_closed = (caret > 0)
                .then(|| {
                    spans_in(&self.source)
                        .into_iter()
                        .find(|&(open, body, close)| {
                            close == caret - 1
                                && head_matches(&kind, span_head_token(&self.source, open, body))
                        })
                })
                .flatten();
            if let Some((.., close)) = just_closed {
                self.collapse_to(close);
            } else {
                self.pending.push(kind);
            }
            return;
        }
        // A value-carrying span (colour, size) the selection overlaps
        // is rewritten in place rather than nested: a different value
        // reheads it, keeping its content and closer. Reapplying the
        // worn value strips a colour (the toggle) but leaves a size,
        // so committing the field's current number is not an
        // accidental unsize.
        if matches!(&kind, FormatKind::Color(_) | FormatKind::Size(_)) {
            if let Some((open, body, close)) = self.family_span_at(&range, &kind) {
                let current = span_head_token(&self.source, open, body).to_string();
                if same_value(&kind, &current) {
                    if matches!(&kind, FormatKind::Color(_)) {
                        self.strip_span(open, body, close);
                    }
                } else {
                    self.rehead_span(open, body, &wrap_open);
                }
                return;
            }
        }
        self.toggle_span_over(&kind, range, &wrap_open, wrap_close);
    }

    /// Toggle a unit span kind over a non-empty selection: off when
    /// every visible character of it already wears the kind, on
    /// otherwise.
    ///
    /// The selection is first grown over invisible markup hugging its
    /// edges, then made *balanced* — every span it cuts is closed at
    /// the cut and reopened across it, so the selection holds whole
    /// spans only and new braces can never cross old ones. Off then
    /// strips every span of the kind inside it (an enclosing one is cut
    /// on both sides first); on strips them too and wraps the whole
    /// selection in one span, so `{.em x} and {.em z}` merges into
    /// `{.em x and z}` rather than nesting.
    fn toggle_span_over(
        &mut self,
        kind: &FormatKind,
        range: Range<usize>,
        wrap_open: &str,
        wrap_close: &str,
    ) {
        let spans = spans_in(&self.source);
        let (a, b) = grow_over_markup(&spans, range.start, range.end);
        if a >= b {
            return;
        }
        let same = |&(open, body, _): &(usize, usize, usize)| {
            head_matches(kind, span_head_token(&self.source, open, body))
        };
        // Whether each visible byte of the selection sits in a span of
        // the kind. Heads and closers are markup, not text.
        let markup = |p: usize| {
            spans
                .iter()
                .any(|&(open, body, close)| (open <= p && p < body) || p == close)
        };
        let mut visible = (a..b).filter(|&p| !markup(p)).peekable();
        if visible.peek().is_none() {
            return;
        }
        let off = visible.all(|p| spans.iter().any(|sp| same(sp) && sp.1 <= p && p < sp.2));
        // Cut the spans that cross one edge only, and — turning the
        // kind off — those of the kind enclosing the selection whole.
        let must_cut = |sp: &(usize, usize, usize)| {
            let crosses_a = crosses(*sp, a);
            let crosses_b = crosses(*sp, b);
            crosses_a != crosses_b || (off && crosses_a && crosses_b && same(sp))
        };
        let cut_b = cut_at(&self.source, &spans, b, &must_cut);
        let cut_a = cut_at(&self.source, &spans, a, &must_cut);
        self.source.insert_str(b, &cut_b.text);
        self.source.insert_str(a, &cut_a.text);
        let start = a + cut_a.closers;
        let mut end = b + cut_a.text.len() + cut_b.closers;
        // Strip the kind's spans the balanced selection holds whole.
        while let Some((open, body, close)) = spans_in(&self.source)
            .into_iter()
            .filter(|&(open, body, close)| {
                open >= start
                    && close < end
                    && head_matches(kind, span_head_token(&self.source, open, body))
            })
            .max_by_key(|&(open, ..)| open)
        {
            self.source.replace_range(close..close + 1, "");
            self.source.replace_range(open..body, "");
            end -= body - open + 1;
        }
        if off {
            self.anchor = start;
            self.focus = end;
            return;
        }
        self.source.insert_str(end, wrap_close);
        self.source.insert_str(start, wrap_open);
        self.anchor = start;
        // Land the caret on the closer, not past it: just past the
        // closer is the span's outside (toggling there re-enters), so
        // the state reported for the span just applied would read off.
        self.focus = end + wrap_open.len() + wrap_close.len() - 1;
    }

    /// The innermost span of `kind`'s family enclosing `caret`
    /// (caret before the closer counts as inside), as `(open, body,
    /// close)` source offsets.
    fn enclosing_span(&self, kind: &FormatKind, caret: usize) -> Option<(usize, usize, usize)> {
        spans_in(&self.source)
            .into_iter()
            .filter(|&(open, body, close)| {
                head_matches(kind, span_head_token(&self.source, open, body))
                    && open < caret
                    && caret <= close
            })
            .max_by_key(|&(open, ..)| open)
    }

    /// Block formatting: rewrite the prefix of every line the
    /// selection touches. Headings and list/quote markers toggle: a
    /// line already wearing the kind's prefix loses it.
    fn format_block(&mut self, kind: FormatKind) {
        let range = self.selection_range();
        let line_start = self.source[..range.start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = self.source[range.end..]
            .find('\n')
            .map_or(self.source.len(), |i| range.end + i);
        match &kind {
            FormatKind::CodeBlock => {
                let region = &self.source[line_start..line_end];
                // Fenced already — toggle off by keeping the body.
                let replacement = match region
                    .strip_prefix("```\n")
                    .and_then(|r| r.strip_suffix("\n```"))
                {
                    Some(body) => body.to_string(),
                    None => format!("```\n{region}\n```"),
                };
                self.source
                    .replace_range(line_start..line_end, &replacement);
                self.anchor = line_start;
                self.focus = line_start + replacement.len();
                return;
            }
            FormatKind::BlockClass(name) => {
                let fence = format!(":::{name}");
                // Already wrapped — the lines immediately around the
                // range are this class's fences: lift them off,
                // keeping the body. A range sitting *inside* a larger
                // div without reaching its fences nests a new one.
                let open = (line_start > 0).then(|| {
                    let s = self.source[..line_start - 1]
                        .rfind('\n')
                        .map_or(0, |i| i + 1);
                    (s, line_start - 1)
                });
                let close = (line_end < self.source.len()).then(|| {
                    let s = line_end + 1;
                    let e = self.source[s..]
                        .find('\n')
                        .map_or(self.source.len(), |i| s + i);
                    (s, e)
                });
                let wrapped = open.is_some_and(|(s, e)| self.source[s..e].trim() == fence)
                    && close.is_some_and(|(s, e)| self.source[s..e].trim() == ":::");
                if wrapped {
                    let (cs, ce) = close.expect("checked above");
                    let (os, oe) = open.expect("checked above");
                    // Each fence line goes with its adjoining newline.
                    self.source.replace_range(cs - 1..ce, "");
                    self.source.replace_range(os..oe + 1, "");
                    let shift = |off: usize| {
                        off - usize::from(off > os) * (oe + 1 - os)
                            - usize::from(off >= cs) * (ce + 1 - cs)
                    };
                    self.anchor = shift(self.anchor);
                    self.focus = shift(self.focus);
                } else {
                    let body_len = line_end - line_start;
                    let replacement = {
                        let body = &self.source[line_start..line_end];
                        format!("{fence}\n{body}\n:::")
                    };
                    self.source
                        .replace_range(line_start..line_end, &replacement);
                    self.anchor = line_start + fence.len() + 1;
                    self.focus = self.anchor + body_len;
                }
                return;
            }
            FormatKind::HorizontalRule => {
                // Insert the rule at the caret (replacing any
                // selection), keeping the surrounding text and
                // enforcing a blank line on each side — a `---` glued
                // to a text line parses as a setext heading, and a
                // rule at the document's end needs a paragraph after
                // it or there is nowhere to continue typing.
                let before = &self.source[..range.start];
                let mut replacement = String::new();
                if !before.is_empty() {
                    if before.ends_with("\n\n") {
                        // Already separated.
                    } else if before.ends_with('\n') {
                        replacement.push('\n');
                    } else {
                        replacement.push_str("\n\n");
                    }
                }
                replacement.push_str("---");
                let after = &self.source[range.end..];
                // Mid-line or at the document's end a fresh paragraph
                // follows the rule; an existing newline run only needs
                // topping up to a blank line.
                let post = if after.starts_with("\n\n") {
                    ""
                } else if after.starts_with('\n') {
                    "\n"
                } else {
                    "\n\n"
                };
                let caret = range.start + replacement.len() + post.len();
                replacement.push_str(post);
                self.source.replace_range(range.clone(), &replacement);
                self.collapse_to(caret);
                return;
            }
            _ => {}
        }
        let lines: Vec<&str> = self.source[line_start..line_end].split('\n').collect();
        let mut out: Vec<String> = Vec::with_capacity(lines.len());
        let mut ordinal = 1u64;
        for line in &lines {
            out.push(match &kind {
                FormatKind::Heading(level) => {
                    let stripped = strip_heading(line);
                    if heading_level(line) == Some(*level) {
                        // Same level again — toggle off.
                        stripped.to_string()
                    } else {
                        // A plain line gains the heading; a heading of
                        // another level changes to this one.
                        format!("{} {stripped}", "#".repeat(*level as usize))
                    }
                }
                FormatKind::BulletList => {
                    if let Some(rest) = line.strip_prefix("- ") {
                        rest.to_string()
                    } else {
                        format!("- {}", strip_list_marker(line))
                    }
                }
                FormatKind::OrderedList => {
                    let body = strip_list_marker(line);
                    if body.len() != line.len() && !line.starts_with("- ") {
                        // Already ordered — toggle off.
                        body.to_string()
                    } else {
                        let n = ordinal;
                        ordinal += 1;
                        format!("{n}. {body}")
                    }
                }
                FormatKind::Quote => {
                    if let Some(rest) = line.strip_prefix("> ") {
                        rest.to_string()
                    } else {
                        format!("> {line}")
                    }
                }
                _ => line.to_string(),
            });
        }
        let replacement = out.join("\n");
        self.source
            .replace_range(line_start..line_end, &replacement);
        self.anchor = line_start;
        self.focus = line_start + replacement.len();
    }

    /// Enter: paragraph break, continuing a list/quote prefix — or, on
    /// an empty item, dropping the marker instead of opening another.
    pub fn insert_paragraph(&mut self) {
        // A paragraph break never carries pending inline formatting.
        self.pending.clear();
        let range = self.selection_range();
        if !range.is_empty() {
            self.insert_text("\n\n");
            return;
        }
        let line_start = self.source[..range.start].rfind('\n').map_or(0, |i| i + 1);
        let before = &self.source[line_start..range.start];
        let prefix = continuation_prefix(before);
        if !prefix.is_empty() && before == prefix {
            // An empty item (just the marker): Enter outdents to a
            // plain paragraph.
            self.source.replace_range(line_start..range.start, "");
            self.collapse_to(line_start);
            self.activity = std::time::Instant::now();
            return;
        }
        if prefix.is_empty() {
            self.insert_text("\n\n");
        } else {
            self.insert_text(&format!("\n{prefix}"));
        }
        self.activity = std::time::Instant::now();
    }

    // ── IME preedit ────────────────────────────────────────────────────

    /// Set the in-progress composition string (drawn underlined; not
    /// part of the source until committed).
    pub fn set_preedit(&mut self, text: &str) {
        self.preedit = text.to_string();
    }

    /// The active preedit string, if any.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    // ── Geometry for painting and for the frontend ─────────────────────

    /// Selection rectangles in device px, for painting into the scene.
    pub fn selection_rects_device(&self) -> Vec<Rect> {
        let Some(run) = &self.run else {
            return Vec::new();
        };
        let range = self.selection_range();
        if range.is_empty() {
            return Vec::new();
        }
        let a = pos_at_source(run, range.start);
        let b = pos_at_source(run, range.end);
        run.edit_selection_rects(a, b)
            .unwrap_or_default()
            .into_iter()
            .map(|r| rect_to_device(self.to_device, r))
            .collect()
    }

    /// Whether the caret is in the visible phase of its blink. Restarts
    /// on every operation; ~530 ms on / off, matching the platform.
    pub fn cursor_visible(&self) -> bool {
        let ms = self.activity.elapsed().as_millis();
        ms < 530 || (ms % 1060) < 530
    }

    /// Caret rectangle in device px, for painting. `width_px` device.
    pub fn cursor_rect_device(&self, width_px: f32) -> Option<Rect> {
        let run = self.run.as_ref()?;
        let at = snap_to_char(run.edit_source(), self.focus);
        let pos = pos_at_source(run, at);
        let rect = if pos == run.edit_pos_at_source(at) {
            run.edit_cursor_rect_at_source(at, width_px)?
        } else {
            run.edit_cursor_rect(pos, width_px)?
        };
        Some(rect_to_device(self.to_device, rect))
    }

    /// Caret rectangle in CSS px — what the frontend positions its
    /// hidden input and IME popup by.
    pub fn cursor_rect_css(&self) -> Option<[f64; 4]> {
        let r = self.cursor_rect_device(1.0)?;
        let s = self.device_per_css;
        Some([r.x0 / s, r.y0 / s, (r.x1 - r.x0) / s, (r.y1 - r.y0) / s])
    }

    /// Snapshot for the frontend after an op.
    pub fn state(&self) -> SessionState {
        // The toolbar style is read from the *source*, not the drawn
        // layout: a caret is inside a format exactly when its offset
        // sits inside that span, which stays unambiguous at span
        // boundaries where glyph positions coincide. Theme-driven
        // styling (a heading's weight) doesn't light the toggles —
        // they reflect the markup the toggles control.
        let caret = snap_to_char(&self.source, self.focus);
        let inside = |kind: &FormatKind| self.enclosing_span(kind, caret).is_some();
        let mut style = InlineStyleFlags {
            bold: inside(&FormatKind::Bold),
            italic: inside(&FormatKind::Italic),
            underline: inside(&FormatKind::Underline),
            strikethrough: inside(&FormatKind::Strikethrough),
            superscript: inside(&FormatKind::Superscript),
            subscript: inside(&FormatKind::Subscript),
            color: inside(&FormatKind::Color(String::new())),
        };
        let mut code = inside(&FormatKind::Code);
        // Value-carrying spans report their value, so the swatch and
        // size field can adopt the caret's setting.
        let mut size =
            self.enclosing_span(&FormatKind::Size(0.0), caret)
                .and_then(|(open, body, _)| {
                    span_head_token(&self.source, open, body)
                        .strip_prefix('.')
                        .and_then(|num| num.parse::<f32>().ok())
                });
        let mut color_value = self
            .enclosing_span(&FormatKind::Color(String::new()), caret)
            .and_then(|(open, body, _)| {
                head_to_spelling(span_head_token(&self.source, open, body))
            });
        // Custom classes (any class head that isn't a toolbar builtin,
        // a size or a colour) enclosing the caret, so the class menu
        // can mark what the caret wears.
        let mut classes: Vec<String> = spans_in(&self.source)
            .into_iter()
            .filter(|&(open, _, close)| open < caret && caret <= close)
            .filter_map(|(open, body, _)| {
                custom_class_name(span_head_token(&self.source, open, body))
            })
            .collect();
        // Pending formats read as active so the toolbar lights up
        // before the first formatted keystroke lands.
        for kind in &self.pending {
            match kind {
                FormatKind::Bold => style.bold = true,
                FormatKind::Italic => style.italic = true,
                FormatKind::Underline => style.underline = true,
                FormatKind::Strikethrough => style.strikethrough = true,
                FormatKind::Superscript => style.superscript = true,
                FormatKind::Subscript => style.subscript = true,
                FormatKind::Code => code = true,
                FormatKind::Color(hex) => {
                    style.color = true;
                    color_value = Some(hex.clone());
                }
                FormatKind::Size(v) => size = Some(*v),
                FormatKind::Class(name) => classes.push(name.clone()),
                _ => {}
            }
        }
        SessionState {
            text: self.source.clone(),
            cursor: self.cursor_rect_css(),
            has_selection: !self.selection_range().is_empty(),
            style,
            code,
            link: link_tag_enclosing(&self.source, caret).is_some(),
            size,
            color_value,
            classes,
            block: self.block_at(caret),
        }
    }

    /// The block formatting of the paragraph `caret` sits in, read
    /// off its line's prefix (and the fence count for code blocks).
    fn block_at(&self, caret: usize) -> BlockFlags {
        let line_start = self.source[..caret].rfind('\n').map_or(0, |i| i + 1);
        let line_end = self.source[caret..]
            .find('\n')
            .map_or(self.source.len(), |i| caret + i);
        let line = &self.source[line_start..line_end];
        let heading = heading_level(line);
        let bullet_list = line.starts_with("- ");
        let ordered_list = !bullet_list && strip_list_marker(line).len() != line.len();
        // Inside a fence when an odd number of fences precede this
        // line, or the line is itself a fence.
        let fences = self.source[..line_start]
            .lines()
            .filter(|l| l.trim() == "```")
            .count();
        // Div fences enclosing the caret's line. A code fence swallows
        // div-looking lines, so the two are tracked together.
        let mut in_code = false;
        let mut divs: Vec<String> = Vec::new();
        for l in self.source[..line_start].lines() {
            let t = l.trim();
            if t == "```" {
                in_code = !in_code;
            } else if !in_code {
                if let Some(rest) = t.strip_prefix(":::") {
                    let name = rest.trim();
                    if name.is_empty() {
                        divs.pop();
                    } else {
                        divs.push(name.to_string());
                    }
                }
            }
        }
        BlockFlags {
            heading,
            bullet_list,
            ordered_list,
            quote: line.starts_with("> "),
            code_block: fences % 2 == 1 || line.trim() == "```",
            classes: divs,
        }
    }
}

/// Keep `comp`'s label-editing mode in step with `session`: on while a
/// session is open, so the edited label is shaped for in-place editing
/// — a trailing blank line keeps the empty paragraph the caret lands
/// on — and off once none is, so labels measure as displayed again.
/// Idempotent and cheap: the composition is only touched, and its
/// layout only re-solved, when the mode changes. Call it before each
/// draw of the composition a session edits.
pub fn sync_label_editing(
    session: Option<&LabelSession>,
    comp: &mut hephaestus::plot::PlotComposition,
) {
    comp.set_label_editing(session.is_some());
}

/// `offset` clamped into `s` and moved back to the start of the
/// character it falls in.
fn snap_to_char(s: &str, offset: usize) -> usize {
    let mut i = offset.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The layout position of source offset `off` in `run`. The facade
/// resolves an offset at a paragraph's end to the start of the next
/// one, which puts the caret — and every move from it — a block too
/// far; the end of the paragraph the offset closes wins instead.
fn pos_at_source(run: &RichTextRun, off: usize) -> RichTextPos {
    let off = snap_to_char(run.edit_source(), off);
    let pos = run.edit_pos_at_source(off);
    if pos.offset == 0 && pos.block > 0 {
        let block = pos.block - 1;
        let end = RichTextPos {
            block,
            offset: run.edit_block_text(block).len(),
        };
        if run.edit_source_range(end, end).start == off {
            return end;
        }
    }
    pos
}

/// Where `kind` moves a caret at `caret` when only the source is known
/// — a char at a time, a word by whitespace, a line by newlines. Up and
/// Down need the drawn lines and give `None`.
fn source_move(source: &str, caret: usize, kind: MoveKind) -> Option<usize> {
    let caret = snap_to_char(source, caret);
    let line_start = source[..caret].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[caret..]
        .find('\n')
        .map_or(source.len(), |i| caret + i);
    Some(match kind {
        MoveKind::Left => source[..caret]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i),
        MoveKind::Right => source[caret..]
            .chars()
            .next()
            .map_or(caret, |c| caret + c.len_utf8()),
        MoveKind::WordLeft => {
            let head = source[..caret].trim_end();
            head.rfind(char::is_whitespace).map_or(0, |i| {
                i + head[i..].chars().next().map_or(1, char::len_utf8)
            })
        }
        MoveKind::WordRight => {
            let rest = &source[caret..];
            let skip = rest.len() - rest.trim_start().len();
            let word = &rest[skip..];
            caret + skip + word.find(char::is_whitespace).unwrap_or(word.len())
        }
        MoveKind::LineStart => line_start,
        MoveKind::LineEnd => line_end,
        MoveKind::DocumentStart => 0,
        MoveKind::DocumentEnd => source.len(),
        MoveKind::Up | MoveKind::Down => return None,
    })
}

/// Whether a link or image destination fits its tag: no line break,
/// and parentheses that balance, so the tag's closing `)` stays the
/// one the session wrote.
fn valid_dest(dest: &str) -> bool {
    let mut depth = 0usize;
    for c in dest.chars() {
        match c {
            '\n' | '\r' => return false,
            '(' => depth += 1,
            ')' => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return false,
            },
            _ => {}
        }
    }
    depth == 0
}

fn rect_to_device(to_device: Affine, r: Rect) -> Rect {
    // Affine-transform the corners; the axis-aligned hull is exact for
    // the axis-preserving transforms chrome labels use (translate,
    // quarter-turn rotations).
    let p0 = to_device * hephaestus::geometry::Point::new(r.x0, r.y0);
    let p1 = to_device * hephaestus::geometry::Point::new(r.x1, r.y1);
    Rect::new(
        p0.x.min(p1.x),
        p0.y.min(p1.y),
        p0.x.max(p1.x),
        p0.y.max(p1.y),
    )
}

/// Inline sigils, longest first so `**` wins over `*` and `~~` over
/// `~`.
const SIGILS: [&str; 7] = ["**", "~~", "*", "_", "`", "^", "~"];

/// The `{selector ` opener and `}` closer for a span kind, or `None`
/// for block kinds and `ClearColor`. Every inline format is a class
/// span rather than a markdown sigil: spans style mid-word and nest
/// predictably where sigils need surrounding whitespace and interact
/// with the source's own punctuation.
fn span_wrapper(kind: &FormatKind) -> Option<(String, &'static str)> {
    Some((format!("{{{} ", kind.head()?), "}"))
}

/// Canonical nesting rank for span kinds (colour outermost).
fn span_rank(kind: &FormatKind) -> u8 {
    match kind {
        FormatKind::Color(_) => 0,
        FormatKind::Size(_) => 1,
        FormatKind::Class(_) => 2,
        FormatKind::Bold => 3,
        FormatKind::Italic => 4,
        FormatKind::Underline => 5,
        FormatKind::Strikethrough => 6,
        FormatKind::Code => 7,
        FormatKind::Superscript => 8,
        FormatKind::Subscript => 9,
        _ => 10,
    }
}

/// Whether a span's head token denotes `kind`'s family — `.em` for
/// italic, any `#hex` for colour, any `.N` size for size.
fn head_matches(kind: &FormatKind, token: &str) -> bool {
    match kind {
        FormatKind::Color(_) | FormatKind::ClearColor => is_color_head(token),
        FormatKind::Size(_) | FormatKind::ClearSize => is_size_head(token),
        _ => kind.head().is_some_and(|h| h == token),
    }
}

/// Whether a span wearing `token` carries the same value the toggle
/// requests — same colour, same size. Unit kinds have no value: an
/// enclosing span of their family always matches.
fn same_value(kind: &FormatKind, token: &str) -> bool {
    match kind {
        FormatKind::Color(spelling) => head_to_spelling(token).is_some_and(|s| {
            if spelling.starts_with('@') {
                s == *spelling
            } else {
                s.eq_ignore_ascii_case(spelling)
            }
        }),
        FormatKind::Size(v) => token == format!(".{v}"),
        _ => true,
    }
}

/// The class name a head token carries when it denotes a custom
/// style-sheet class — `.intro` gives `Some("intro")`. Toolbar
/// builtins (`.strong`, `.em`, …), sizes and colours give `None`.
fn custom_class_name(token: &str) -> Option<String> {
    const BUILTIN: [&str; 7] = ["strong", "em", "underline", "del", "code", "sup", "sub"];
    let name = token.strip_prefix('.')?;
    if BUILTIN.contains(&name) || is_size_head(token) || is_color_head(token) {
        return None;
    }
    Some(name.to_string())
}

/// Whether a selector token is a numeric size (`.17`, `.1.5`).
fn is_size_head(token: &str) -> bool {
    token.strip_prefix('.').is_some_and(|num| {
        !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && num.parse::<f32>().is_ok()
    })
}

/// Same format family — a pending colour replaces a pending colour,
/// rather than nesting or toggling.
fn same_family(a: &FormatKind, b: &FormatKind) -> bool {
    matches!(
        (a, b),
        (FormatKind::Color(_), FormatKind::Color(_)) | (FormatKind::Size(_), FormatKind::Size(_))
    )
}

/// The wrapping openers/closers for a set of pending formats, nested
/// in canonical order (colour outermost) regardless of toggle order.
fn pending_wrappers(pending: &[FormatKind]) -> (String, String) {
    let mut spans: Vec<&FormatKind> = pending
        .iter()
        .filter(|k| span_wrapper(k).is_some())
        .collect();
    spans.sort_by_key(|k| span_rank(k));
    let mut open = String::new();
    let mut close = String::new();
    for kind in spans {
        let (o, c) = span_wrapper(kind).expect("filtered to span kinds");
        open.push_str(&o);
        close.insert_str(0, c);
    }
    (open, close)
}

/// Where a span's body starts when `open_idx` is a `{` opening a
/// colour/size span (`{#c0392b `, `{.17 `), else `None`. Mirrors the
/// parser's `parse_selector_head`, restricted to the two selector
/// shortcuts the toolbar emits.
fn span_body_start(source: &str, open_idx: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if bytes.get(open_idx) != Some(&b'{') {
        return None;
    }
    let mut i = open_idx + 1;
    while i < source.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let start = i;
    while i < source.len() && !matches!(bytes[i], b' ' | b'\t' | b'}') {
        i += 1;
    }
    let token = &source[start..i];
    let recognised = is_color_head(token)
        || token.strip_prefix('.').is_some_and(|class| {
            // A numeric size (`.17`) or a class name (`.sup`, `.red`).
            !class.is_empty()
                && class
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        });
    if !recognised {
        return None;
    }
    if i < source.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    Some(i)
}

/// The head token a colour spelling wears: a hex code or palette
/// reference is its own head, while a colour name heads a class span,
/// where the cascade's keyword fallback resolves it.
fn color_head_token(spelling: &str) -> String {
    if spelling.starts_with('#') || spelling.starts_with('@') {
        spelling.to_string()
    } else {
        format!(".{spelling}")
    }
}

/// Whether `name` is a class name a `{.name …}` span head or a
/// `:::name` fence can carry — the parser's class-name rule.
fn is_class_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The trimmed selector token of a span head — `#f00`, `.17`, `.sup`.
fn span_head_token(source: &str, open: usize, body: usize) -> &str {
    source[open + 1..body].trim()
}

/// Whether a selector token sets a colour (`#rgb` / `#rrggbb`, a CSS
/// colour keyword, or an `@palette` reference).
fn is_color_head(token: &str) -> bool {
    // A palette reference resolves against the theme palette at render
    // time; the name follows graphe's class-name rule.
    if let Some(name) = token.strip_prefix('@') {
        return !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    }
    if token
        .strip_prefix('#')
        .is_some_and(|hex| matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return true;
    }
    // A class head naming a CSS colour: the cascade's keyword fallback
    // makes `{.red …}` a colour span. No unit class head (`.strong`,
    // `.em`, …) collides with the colour table, and a size head is
    // numeric.
    token
        .strip_prefix('.')
        .is_some_and(|name| css_color(name).is_some())
}

/// The spelling a colour head carries — `#f00` from a hex head, `red`
/// from a `.red` class head, `@ink` from a palette reference — in
/// lowercase, so state and comparisons speak one form (palette names
/// keep their case: the palette's named map is case-sensitive). `None`
/// for a non-colour head.
fn head_to_spelling(token: &str) -> Option<String> {
    if token.starts_with('@') {
        return is_color_head(token).then(|| token.to_string());
    }
    if token.starts_with('#') && is_color_head(token) {
        return Some(token.to_ascii_lowercase());
    }
    let name = token.strip_prefix('.')?;
    css_color(name).is_some().then(|| name.to_ascii_lowercase())
}

/// All recognised spans in `source` as `(open_idx, body_start,
/// close_idx)` — the bracketing structure `clear_color` rewrites.
fn spans_in(source: &str) -> Vec<(usize, usize, usize)> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < source.len() {
        match bytes[i] {
            b'{' => {
                if stack.is_empty() && bytes.get(i + 1) == Some(&b'{') {
                    i += 2;
                } else if let Some(body) = span_body_start(source, i) {
                    stack.push((i, body));
                    i = body;
                } else {
                    i += 1;
                }
            }
            b'}' => {
                if stack.is_empty() && bytes.get(i + 1) == Some(&b'}') {
                    i += 2;
                    continue;
                }
                if let Some((open, body)) = stack.pop() {
                    out.push((open, body, i));
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// Whether a cut between bytes at `x` falls inside span `sp` — in its
/// head or body, or just before its closer.
fn crosses((open, _, close): (usize, usize, usize), x: usize) -> bool {
    open < x && x <= close
}

/// Grow a selection `a..b` outward over invisible markup at its edges —
/// a head just inside the start or a closer just inside the end — and
/// inward past markup that would leave a span empty on one side of a
/// cut: a start sitting before a closer, an end sitting after a head.
/// Repeats until stable, so nested hugging spans are all caught.
fn grow_over_markup(spans: &[(usize, usize, usize)], mut a: usize, mut b: usize) -> (usize, usize) {
    loop {
        let (a0, b0) = (a, b);
        for &(open, body, close) in spans {
            if open < a && a <= body {
                a = open;
            } else if a == close && close < b {
                a = close + 1;
            }
            if b == close {
                b = close + 1;
            } else if open < b && b <= body && a <= open {
                b = open;
            }
        }
        if (a, b) == (a0, b0) {
            return (a, b);
        }
    }
}

/// The markup that splits spans at one cut point.
struct Cut {
    /// The closers and reopened heads, inserted at the cut.
    text: String,
    /// How many closers lead the text.
    closers: usize,
}

/// The [`Cut`] at `x` for `source`'s `spans`: a closer for each span it
/// splits, innermost first, then their heads again, outermost first.
/// Starting from the outermost span `must_cut` names, every span nested
/// inside it that crosses `x` is cut too, so braces stay properly
/// nested.
fn cut_at(
    source: &str,
    spans: &[(usize, usize, usize)],
    x: usize,
    must_cut: &dyn Fn(&(usize, usize, usize)) -> bool,
) -> Cut {
    let mut chain: Vec<(usize, usize, usize)> =
        spans.iter().copied().filter(|&sp| crosses(sp, x)).collect();
    chain.sort_by_key(|&(open, ..)| open);
    let Some(first) = chain.iter().position(must_cut) else {
        return Cut {
            text: String::new(),
            closers: 0,
        };
    };
    let cut = &chain[first..];
    let mut text = "}".repeat(cut.len());
    for &(open, body, _) in cut {
        text.push_str(&source[open..body]);
    }
    Cut {
        text,
        closers: cut.len(),
    }
}

/// When the char before `caret` is the `}` closing a colour/size span
/// with non-empty content, returns the content end (the `}`'s index).
fn closing_span_before(source: &str, caret: usize) -> Option<usize> {
    let before = &source[..caret];
    if !before.ends_with('}') {
        return None;
    }
    let bytes = before.as_bytes();
    // Forward scan, tracking open spans by their body-start offset.
    // `{{` / `}}` outside any span are literal braces.
    let mut stack: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < before.len() {
        match bytes[i] {
            b'{' => {
                if stack.is_empty() && bytes.get(i + 1) == Some(&b'{') {
                    i += 2;
                } else if let Some(body) = span_body_start(before, i) {
                    stack.push(body);
                    i = body;
                } else {
                    i += 1;
                }
            }
            b'}' => {
                if stack.is_empty() && bytes.get(i + 1) == Some(&b'}') {
                    i += 2;
                    continue;
                }
                if let Some(body) = stack.pop() {
                    if i == caret - 1 {
                        return (body < i).then_some(i);
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// When the char at `caret` is the `{` opening a colour/size span
/// with non-empty content, returns where the content starts (just
/// past the selector head).
fn opening_span_after(source: &str, caret: usize) -> Option<usize> {
    let body = span_body_start(source, caret)?;
    // Find the matching close, counting nested spans.
    let mut depth = 0usize;
    let mut i = body;
    let bytes = source.as_bytes();
    while i < source.len() {
        match bytes[i] {
            b'{' => {
                if let Some(inner) = span_body_start(source, i) {
                    depth += 1;
                    i = inner;
                } else {
                    i += 1;
                }
            }
            b'}' => {
                if depth == 0 {
                    return (body < i).then_some(body);
                }
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// When the source up to `caret` ends with a closing emphasis sigil,
/// returns the byte offset where the span's content ends (the sigil's
/// start). A matched opener and non-whitespace flanks are required —
/// rough CommonMark flanking rules, so a literal `2 * 3*` stays
/// plain text and its `*` deletes normally.
fn closing_sigil_before(source: &str, caret: usize) -> Option<usize> {
    let before = &source[..caret];
    for s in SIGILS {
        let n = s.len();
        let Some(content) = before.strip_suffix(s) else {
            continue;
        };
        let Some(open) = content.rfind(s) else {
            continue;
        };
        let body = &content[open + n..];
        if body.is_empty()
            || body.starts_with(char::is_whitespace)
            || body.ends_with(char::is_whitespace)
        {
            continue;
        }
        return Some(caret - n);
    }
    None
}

/// When the source from `caret` on starts with an opening emphasis
/// sigil, returns the byte offset where the span's content starts
/// (just past the sigil). Same flanking sanity as
/// [`closing_sigil_before`].
fn opening_sigil_after(source: &str, caret: usize) -> Option<usize> {
    let after = &source[caret..];
    for s in SIGILS {
        let n = s.len();
        let Some(rest) = after.strip_prefix(s) else {
            continue;
        };
        let Some(close) = rest.find(s) else {
            continue;
        };
        let body = &rest[..close];
        if body.is_empty()
            || body.starts_with(char::is_whitespace)
            || body.ends_with(char::is_whitespace)
        {
            continue;
        }
        return Some(caret + n);
    }
    None
}

/// A `[text](dest)` link or `![alt](dest)` image tag's layout in the
/// source.
struct LinkTag {
    /// Byte range of the visible text (a link) or the alt text (an
    /// image).
    text: Range<usize>,
    /// Byte range of the whole tag, the `!` included for an image.
    whole: Range<usize>,
    /// True for an image (a `!` leads the bracket pair).
    image: bool,
}

/// Parse the link or image tag opening at `start` — `!` or `[` — with
/// brackets and parens matched by nesting depth. `None` for a lone
/// bracket or a malformed tail, which deletion treats as plain text.
fn parse_link_tag(source: &str, start: usize) -> Option<LinkTag> {
    let bytes = source.as_bytes();
    let bracket = match bytes.get(start) {
        Some(b'!') if bytes.get(start + 1) == Some(&b'[') => start + 1,
        Some(b'[') => start,
        _ => return None,
    };
    // A `!` immediately before the bracket makes the tag an image,
    // whether the parse began on the `!` or the bracket.
    let image = bracket != start || (start > 0 && bytes[start - 1] == b'!');
    let whole_start = if image { bracket - 1 } else { bracket };
    let mut depth = 0usize;
    let mut i = bracket + 1;
    let text_end = loop {
        if i >= source.len() {
            return None;
        }
        match bytes[i] {
            b'[' => depth += 1,
            b']' => {
                if depth == 0 {
                    break i;
                }
                depth -= 1;
            }
            _ => {}
        }
        i += 1;
    };
    if bytes.get(text_end + 1) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut j = text_end + 2;
    let whole_end = loop {
        if j >= source.len() {
            return None;
        }
        match bytes[j] {
            b'(' => depth += 1,
            b')' => {
                if depth == 0 {
                    break j + 1;
                }
                depth -= 1;
            }
            _ => {}
        }
        j += 1;
    };
    Some(LinkTag {
        text: bracket + 1..text_end,
        whole: whole_start..whole_end,
        image,
    })
}

/// The link or image tag ending exactly at `caret` — the caret just
/// past the closing `)`.
fn link_tag_ending_at(source: &str, caret: usize) -> Option<LinkTag> {
    if !source[..caret].ends_with(')') {
        return None;
    }
    for (i, c) in source[..caret].char_indices().rev() {
        if c != '[' && c != '!' {
            continue;
        }
        if let Some(tag) = parse_link_tag(source, i) {
            if tag.whole.end == caret {
                return Some(tag);
            }
        }
    }
    None
}

/// The link or image tag opening exactly at `caret` — the caret on
/// its `!` or `[`.
fn link_tag_starting_at(source: &str, caret: usize) -> Option<LinkTag> {
    parse_link_tag(source, caret)
}

/// The link tag enclosing `caret` — anywhere inside it past the
/// opening bracket, markup included, as `enclosing_span` reads span
/// containment. Images don't count: a link's button has no business
/// unwrapping an image.
fn link_tag_enclosing(source: &str, caret: usize) -> Option<LinkTag> {
    for (i, c) in source.char_indices() {
        if c != '[' && c != '!' {
            continue;
        }
        if let Some(tag) = parse_link_tag(source, i) {
            if !tag.image && tag.whole.start < caret && caret <= tag.whole.end {
                return Some(tag);
            }
        }
    }
    None
}

/// The markdown line prefix a new line continues: any combination of
/// quote markers, then a list marker. Ordered markers increment.
fn continuation_prefix(before: &str) -> String {
    let mut rest = before;
    let mut prefix = String::new();
    while let Some(stripped) = rest.strip_prefix("> ") {
        prefix.push_str("> ");
        rest = stripped;
    }
    if let Some(stripped) = rest.strip_prefix("- ") {
        prefix.push_str("- ");
        let _ = stripped;
    } else {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && rest[digits.len()..].starts_with(". ") {
            let next = digits.parse::<u64>().unwrap_or(0) + 1;
            prefix.push_str(&format!("{next}. "));
        }
    }
    prefix
}

/// The level of a line's ATX heading marker (`### ` is 3), if it has
/// one.
fn heading_level(line: &str) -> Option<u8> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    ((1..=6).contains(&hashes) && line[hashes..].starts_with(' ')).then_some(hashes as u8)
}

/// Whether `text` holds no more than one character.
fn at_most_one_char(text: &str) -> bool {
    text.chars().nth(1).is_none()
}

/// Strip a leading heading marker (`### `), if any.
fn strip_heading(line: &str) -> &str {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
        &line[hashes + 1..]
    } else {
        line
    }
}

/// Strip a leading list marker (`- ` or `3. `), if any.
fn strip_list_marker(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("- ") {
        return rest;
    }
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && line[digits..].starts_with(". ") {
        return &line[digits + 2..];
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(text: &str) -> LabelSession {
        LabelSession::new(None, vec![serde_json::json!("title")], text.to_string())
    }

    #[test]
    fn format_wraps_and_unwraps_the_selection() {
        let mut s = session("hello world");
        s.apply(LabelOp::Select {
            x: 0.0,
            y: 0.0,
            mode: SelectMode::Char,
            extend: false,
        });
        // No layout bound (no frame), so Select is a no-op; set the
        // selection directly to "hello".
        s.anchor = 0;
        s.focus = 5;
        s.apply(LabelOp::Format {
            format: FormatKind::Bold,
        });
        assert_eq!(s.source(), "{.strong hello} world");
        // Selection now covers the span's contents; formatting again
        // unwraps.
        s.apply(LabelOp::Format {
            format: FormatKind::Bold,
        });
        assert_eq!(s.source(), "hello world");
    }

    #[test]
    fn collapsed_format_pends_and_wraps_the_next_input() {
        let mut s = session("ab");
        s.anchor = 1;
        s.focus = 1;
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        // No markup enters the source before there is text to format.
        assert_eq!(s.source(), "ab");
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "a{.em x}b");
        // The caret sits inside the closer, so typing continues
        // formatted.
        assert_eq!(s.selection_range(), 7..7);
        s.apply(LabelOp::InsertText {
            text: "y".to_string(),
        });
        assert_eq!(s.source(), "a{.em xy}b");
    }

    #[test]
    fn link_wraps_a_selection() {
        let mut s = session("see the docs");
        s.anchor = 4;
        s.focus = 12;
        s.apply(LabelOp::InsertLink {
            dest: "https://example.com".to_string(),
        });
        assert_eq!(s.source(), "see [the docs](https://example.com)");
        // The caret lands past the closer, ready to type on.
        assert_eq!(s.selection_range(), s.source().len()..s.source().len());
    }

    #[test]
    fn link_at_a_collapsed_caret_selects_its_placeholder() {
        let mut s = session("see ");
        s.anchor = 4;
        s.focus = 4;
        s.apply(LabelOp::InsertLink {
            dest: "https://example.com".to_string(),
        });
        assert_eq!(s.source(), "see [link text](https://example.com)");
        assert_eq!(s.selection_range(), 5..14);
        // Overtyping replaces the placeholder, keeping the link.
        s.apply(LabelOp::InsertText {
            text: "the docs".to_string(),
        });
        assert_eq!(s.source(), "see [the docs](https://example.com)");
    }

    #[test]
    fn image_inserts_with_its_alt_selected() {
        let mut s = session("a plot: ");
        s.anchor = 8;
        s.focus = 8;
        s.apply(LabelOp::InsertImage {
            dest: "fig.png".to_string(),
        });
        assert_eq!(s.source(), "a plot: ![alt text](fig.png)");
        assert_eq!(s.selection_range(), 10..18);
    }

    #[test]
    fn image_replaces_a_selection() {
        let mut s = session("a stale plot");
        s.anchor = 2;
        s.focus = 7;
        s.apply(LabelOp::InsertImage {
            dest: "fig.png".to_string(),
        });
        assert_eq!(s.source(), "a ![alt text](fig.png) plot");
    }

    #[test]
    fn backspace_past_an_image_drops_the_whole_tag() {
        let mut s = session("a ![alt text](fig.png) b");
        s.anchor = 22;
        s.focus = 22;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "a  b");
        assert_eq!(s.selection_range(), 2..2);
    }

    #[test]
    fn delete_forward_on_an_image_drops_the_whole_tag() {
        let mut s = session("a ![alt](fig.png) b");
        s.anchor = 2;
        s.focus = 2;
        s.apply(LabelOp::DeleteForward);
        assert_eq!(s.source(), "a  b");
    }

    #[test]
    fn backspace_past_a_link_deletes_visible_text_only() {
        let mut s = session("see [the docs](https://example.com) end");
        s.anchor = 35;
        s.focus = 35;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "see [the doc](https://example.com) end");
        // The caret lands inside the text, so the next stroke is an
        // ordinary char deletion.
        assert_eq!(s.selection_range(), 12..12);
    }

    #[test]
    fn backspace_on_a_one_char_link_drops_the_whole_tag() {
        let mut s = session("a [b](https://x) c");
        s.anchor = 16;
        s.focus = 16;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "a  c");
    }

    #[test]
    fn delete_forward_on_a_link_deletes_visible_text_only() {
        let mut s = session("[the docs](https://example.com).");
        s.anchor = 0;
        s.focus = 0;
        s.apply(LabelOp::DeleteForward);
        assert_eq!(s.source(), "[he docs](https://example.com).");
    }

    #[test]
    fn deleting_a_links_text_collapses_the_tag() {
        let mut s = session("see [the docs](https://example.com) end");
        s.anchor = 5;
        s.focus = 13;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "see  end");
        assert_eq!(s.selection_range(), 4..4);
    }

    #[test]
    fn deleting_an_images_alt_keeps_the_tag() {
        let mut s = session("a ![alt text](fig.png) b");
        s.anchor = 4;
        s.focus = 12;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "a ![](fig.png) b");
    }

    #[test]
    fn the_state_reports_a_link_at_the_caret() {
        let mut s = session("see [the docs](https://example.com) end");
        s.collapse_to(8);
        assert!(s.state().link, "a caret in the text wears the link");
        s.collapse_to(30);
        assert!(s.state().link, "a caret in the markup wears the link");
        s.collapse_to(4);
        assert!(!s.state().link, "a caret before the tag wears nothing");
        s.collapse_to(s.source().len());
        assert!(!s.state().link, "a caret past the tag wears nothing");
        // An image is not a link.
        let mut s = session("a ![alt](fig.png) b");
        s.collapse_to(5);
        assert!(!s.state().link, "an image does not light the link button");
    }

    #[test]
    fn remove_link_unwraps_the_tag_keeping_text_and_caret() {
        let mut s = session("see [the docs](https://example.com) end");
        s.collapse_to(10);
        s.apply(LabelOp::RemoveLink);
        assert_eq!(s.source(), "see the docs end");
        // The caret keeps its offset within the kept text.
        assert_eq!(s.selection_range(), 9..9);
        assert!(!s.state().link);
    }

    #[test]
    fn remove_link_from_the_markup_lands_at_the_texts_end() {
        let mut s = session("see [the docs](https://example.com) end");
        s.collapse_to(20);
        s.apply(LabelOp::RemoveLink);
        assert_eq!(s.source(), "see the docs end");
        assert_eq!(s.selection_range(), 12..12);
    }

    #[test]
    fn remove_link_outside_a_link_changes_nothing() {
        let mut s = session("see [the docs](https://example.com) end");
        s.collapse_to(0);
        s.apply(LabelOp::RemoveLink);
        assert_eq!(s.source(), "see [the docs](https://example.com) end");
        assert_eq!(s.selection_range(), 0..0);
        // Nor does a caret in an image.
        let mut s = session("a ![alt](fig.png) b");
        s.collapse_to(5);
        s.apply(LabelOp::RemoveLink);
        assert_eq!(s.source(), "a ![alt](fig.png) b");
    }

    #[test]
    fn backspace_through_plain_parens_is_unaffected() {
        let mut s = session("(note)");
        s.anchor = 6;
        s.focus = 6;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "(note");
    }

    #[test]
    fn collapsed_format_toggled_twice_pends_nothing() {
        let mut s = session("ab");
        s.anchor = 1;
        s.focus = 1;
        for _ in 0..2 {
            s.apply(LabelOp::Format {
                format: FormatKind::Italic,
            });
        }
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "axb");
    }

    #[test]
    fn pending_formats_nest_in_canonical_order() {
        let mut s = session("");
        s.anchor = 0;
        s.focus = 0;
        // Toggled italic-then-bold, the wrap is bold-outside-italic.
        for format in [FormatKind::Italic, FormatKind::Bold] {
            s.apply(LabelOp::Format { format });
        }
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "{.strong {.em x}}");
        assert_eq!(s.selection_range(), 15..15);
    }

    #[test]
    fn backspace_after_a_closing_sigil_deletes_inside_the_span() {
        let mut s = session("*foo*");
        s.anchor = 5;
        s.focus = 5;
        s.apply(LabelOp::DeleteBackward);
        // The visible char goes, the formatting stays.
        assert_eq!(s.source(), "*fo*");
        assert_eq!(s.selection_range(), 3..3);
        s.apply(LabelOp::DeleteBackward);
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "**");
        // One more stroke collapses the emptied span.
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "");
        assert_eq!(s.selection_range(), 0..0);
    }

    #[test]
    fn backspace_after_bolds_closing_sigil_keeps_bold() {
        let mut s = session("**foo**");
        s.anchor = 7;
        s.focus = 7;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "**fo**");
        assert_eq!(s.selection_range(), 4..4);
    }

    #[test]
    fn collapsed_superscript_and_subscript_wrap_the_next_input() {
        for (format, expected) in [
            (FormatKind::Superscript, "{.sup 2}"),
            (FormatKind::Subscript, "{.sub 2}"),
        ] {
            let mut s = session("");
            s.anchor = 0;
            s.focus = 0;
            s.apply(LabelOp::Format { format });
            s.apply(LabelOp::InsertText {
                text: "2".to_string(),
            });
            assert_eq!(s.source(), expected);
        }
    }

    #[test]
    fn backspace_after_a_subscript_span_deletes_inside_it() {
        // `~~` must win over `~` in delimiter detection, and `~` must
        // still be found when the span is subscript.
        let mut s = session("~foo~");
        s.anchor = 5;
        s.focus = 5;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "~fo~");
        let mut s = session("~~foo~~");
        s.anchor = 7;
        s.focus = 7;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "~~fo~~");
    }

    #[test]
    fn a_named_colour_is_a_class_span() {
        // The cascade's keyword fallback is what makes a name a colour,
        // so the session writes `{.red …}`, reports it as a colour, and
        // clears it like one.
        let mut s = session("hello");
        s.anchor = 0;
        s.focus = 5;
        let red = || LabelOp::Format {
            format: FormatKind::Color("red".to_string()),
        };
        s.apply(red());
        assert_eq!(s.source(), "{.red hello}");
        // State reports the spelling, not the raw head token.
        s.anchor = 3;
        s.focus = 3;
        assert_eq!(s.state().color_value.as_deref(), Some("red"));
        // Re-applying the identical name (any case) unwraps.
        s.anchor = 0;
        s.focus = 11;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("Red".to_string()),
        });
        assert_eq!(s.source(), "hello");
        // And ClearColor strips a named span too.
        let mut s = session("{.red hello}");
        s.anchor = 0;
        s.focus = 12;
        s.apply(LabelOp::Format {
            format: FormatKind::ClearColor,
        });
        assert_eq!(s.source(), "hello");
        // A unit class is not a colour: `.strong` survives ClearColor.
        let mut s = session("{.strong hello}");
        s.anchor = 0;
        s.focus = 14;
        s.apply(LabelOp::Format {
            format: FormatKind::ClearColor,
        });
        assert_eq!(s.source(), "{.strong hello}");
    }

    #[test]
    fn color_span_wraps_and_unwraps_the_selection() {
        let mut s = session("hello");
        s.anchor = 0;
        s.focus = 5;
        let red = || LabelOp::Format {
            format: FormatKind::Color("#f00".to_string()),
        };
        s.apply(red());
        assert_eq!(s.source(), "{#f00 hello}");
        // Re-applying the identical colour unwraps.
        s.apply(red());
        assert_eq!(s.source(), "hello");
    }

    #[test]
    fn color_toggles_off_and_recolors_in_place() {
        // Identical colour (case-insensitive) strips the span.
        let mut s = session("{#f00 ab}");
        s.anchor = 0;
        s.focus = 9;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#F00".to_string()),
        });
        assert_eq!(s.source(), "ab");
        // A different colour rewrites the head, keeping the content.
        let mut s = session("{#f00 ab}");
        s.anchor = 0;
        s.focus = 9;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#00ff00".to_string()),
        });
        assert_eq!(s.source(), "{#00ff00 ab}");
    }

    #[test]
    fn pending_color_and_size_wrap_the_next_input() {
        let mut s = session("");
        s.anchor = 0;
        s.focus = 0;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#3366cc".to_string()),
        });
        // A second colour replaces the pending one, not stacks.
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#c0392b".to_string()),
        });
        s.apply(LabelOp::Format {
            format: FormatKind::Size(17.0),
        });
        s.apply(LabelOp::InsertText {
            text: "big".to_string(),
        });
        assert_eq!(s.source(), "{#c0392b {.17 big}}");
    }

    #[test]
    fn backspace_after_a_span_closer_deletes_inside_the_span() {
        let mut s = session("{#f00 ab}");
        s.anchor = 9;
        s.focus = 9;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "{#f00 a}");
        assert_eq!(s.selection_range(), 7..7);
        // A literal-brace string is not a span: the `}` deletes.
        let mut s = session("{foo}");
        s.anchor = 5;
        s.focus = 5;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "{foo");
    }

    #[test]
    fn delete_forward_before_a_span_opener_deletes_inside_the_span() {
        let mut s = session("{.17 ab}");
        s.anchor = 0;
        s.focus = 0;
        s.apply(LabelOp::DeleteForward);
        assert_eq!(s.source(), "{.17 b}");
        assert_eq!(s.selection_range(), 0..0);
    }

    #[test]
    fn subscript_styles_within_a_word() {
        // The `{.sub …}` class span — unlike `~…~` — needs no
        // surrounding whitespace.
        let mut s = session("HO");
        s.anchor = 1;
        s.focus = 1;
        s.apply(LabelOp::Format {
            format: FormatKind::Subscript,
        });
        s.apply(LabelOp::InsertText {
            text: "2".to_string(),
        });
        assert_eq!(s.source(), "H{.sub 2}O");
    }

    #[test]
    fn a_palette_color_wraps_reheads_and_reports() {
        // A palette reference heads its span as-is — `{@ink …}` — and
        // the state reports the spelling for the swatch.
        let mut s = session("ab");
        s.anchor = 0;
        s.focus = 2;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("@ink".to_string()),
        });
        assert_eq!(s.source(), "{@ink ab}");
        assert_eq!(s.state().color_value.as_deref(), Some("@ink"));
        // A new colour reheads the span rather than nesting.
        s.anchor = 0;
        s.focus = 9;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#f00".to_string()),
        });
        assert_eq!(s.source(), "{#f00 ab}");
        // And back: the hex family reheads to a palette name too.
        s.anchor = 0;
        s.focus = 9;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("@accent".to_string()),
        });
        assert_eq!(s.source(), "{@accent ab}");
        // The same palette colour toggles off; a named palette entry
        // compares case-sensitively.
        s.anchor = 0;
        s.focus = 12;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("@accent".to_string()),
        });
        assert_eq!(s.source(), "ab");
        // ClearColor strips a palette span too.
        let mut s = session("{@brand ab}");
        s.anchor = 1;
        s.focus = 11;
        s.apply(LabelOp::Format {
            format: FormatKind::ClearColor,
        });
        assert_eq!(s.source(), "ab");
    }

    #[test]
    fn clear_color_strips_the_span_but_keeps_its_text() {
        // Over a selection.
        let mut s = session("{#f00 ab} and {#0f0 cd}");
        s.anchor = 0;
        s.focus = 9;
        s.apply(LabelOp::Format {
            format: FormatKind::ClearColor,
        });
        assert_eq!(s.source(), "ab and {#0f0 cd}");
        // At a caret nested inside colour and size spans, only the
        // colour layer goes.
        let mut s = session("{#f00 {.17 ab}}");
        s.anchor = 12;
        s.focus = 12;
        s.apply(LabelOp::Format {
            format: FormatKind::ClearColor,
        });
        assert_eq!(s.source(), "{.17 ab}");
        assert_eq!(s.selection_range(), 6..6);
        // With no colour anywhere, a pending colour drops instead.
        let mut s = session("ab");
        s.anchor = 1;
        s.focus = 1;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#f00".to_string()),
        });
        s.apply(LabelOp::Format {
            format: FormatKind::ClearColor,
        });
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "axb");
    }

    #[test]
    fn code_block_fences_and_unfences() {
        let mut s = session("x = 1");
        s.anchor = 0;
        s.focus = 5;
        s.apply(LabelOp::Format {
            format: FormatKind::CodeBlock,
        });
        assert_eq!(s.source(), "```\nx = 1\n```");
        s.apply(LabelOp::Format {
            format: FormatKind::CodeBlock,
        });
        assert_eq!(s.source(), "x = 1");
    }

    #[test]
    fn horizontal_rule_inserts_with_blank_lines_and_room_to_continue() {
        // At the document's end the rule keeps the line and opens a
        // paragraph after itself — somewhere to keep typing.
        let mut s = session("foo");
        s.anchor = 3;
        s.focus = 3;
        s.apply(LabelOp::Format {
            format: FormatKind::HorizontalRule,
        });
        assert_eq!(s.source(), "foo\n\n---\n\n");
        assert_eq!(s.selection_range(), 10..10);
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "foo\n\n---\n\nx");

        // Mid-document the surrounding text survives; an existing
        // newline is topped up to a blank line.
        let mut s = session("foo\nbar");
        s.anchor = 3;
        s.focus = 3;
        s.apply(LabelOp::Format {
            format: FormatKind::HorizontalRule,
        });
        assert_eq!(s.source(), "foo\n\n---\n\nbar");
        assert_eq!(s.selection_range(), 9..9);

        // Already separated: no doubling of the blank lines.
        let mut s = session("foo\n\nbar");
        s.anchor = 5;
        s.focus = 5;
        s.apply(LabelOp::Format {
            format: FormatKind::HorizontalRule,
        });
        assert_eq!(s.source(), "foo\n\n---\n\nbar");
        assert_eq!(s.selection_range(), 10..10);
    }

    #[test]
    fn delete_forward_before_an_opening_sigil_deletes_inside_the_span() {
        let mut s = session("*foo*");
        s.anchor = 0;
        s.focus = 0;
        s.apply(LabelOp::DeleteForward);
        assert_eq!(s.source(), "*oo*");
        assert_eq!(s.selection_range(), 0..0);
    }

    #[test]
    fn backspace_deletes_a_literal_asterisk_normally() {
        let mut s = session("2 * 3*");
        s.anchor = 6;
        s.focus = 6;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "2 * 3");
    }

    #[test]
    fn unwrap_tolerates_partial_span_selections() {
        // Span heads and closers are invisible on screen, so a mouse
        // drag across an underlined word may catch both, one, or
        // neither of them; every variant must unwrap, not wrap again.
        let underlined = "{.underline text}";
        let end = underlined.len();
        for (a, b) in [(0, end), (12, 16), (0, 16), (12, end)] {
            let mut s = session(underlined);
            s.anchor = a;
            s.focus = b;
            s.apply(LabelOp::Format {
                format: FormatKind::Underline,
            });
            assert_eq!(s.source(), "text", "selection {a}..{b}");
            assert_eq!(s.selection_range(), 0..4, "selection {a}..{b}");
        }
        // Plain text still wraps.
        let mut s = session("text");
        s.anchor = 0;
        s.focus = 4;
        s.apply(LabelOp::Format {
            format: FormatKind::Underline,
        });
        assert_eq!(s.source(), "{.underline text}");
    }

    #[test]
    fn caret_toggle_off_exits_or_splits_the_span() {
        // At the span's end the toggle steps past the closer; typed
        // text keeps its formatting, future text is plain.
        let mut s = session("{.em ab}");
        s.anchor = 7;
        s.focus = 7;
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        assert_eq!(s.source(), "{.em ab}");
        assert_eq!(s.selection_range(), 8..8);
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "{.em ab}x");

        // Mid-span the toggle splits the span around the caret.
        let mut s = session("{.em ab}");
        s.anchor = 6;
        s.focus = 6;
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        assert_eq!(s.source(), "{.em a}{.em b}");
        assert_eq!(s.selection_range(), 7..7);
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "{.em a}x{.em b}");

        // At the span's start the toggle steps before the opener.
        let mut s = session("{.em ab}");
        s.anchor = 5;
        s.focus = 5;
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        assert_eq!(s.source(), "{.em ab}");
        assert_eq!(s.selection_range(), 0..0);

        // Just past the closer, toggling back on re-enters the span
        // rather than pending a new sibling.
        let mut s = session("{.em ab}");
        s.anchor = 8;
        s.focus = 8;
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        assert_eq!(s.source(), "{.em ab}");
        assert_eq!(s.selection_range(), 7..7);
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "{.em abx}");
    }

    #[test]
    fn caret_recolor_splits_and_pends_the_new_colour() {
        let mut s = session("{#f00 ab}");
        s.anchor = 7;
        s.focus = 7;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#0f0".to_string()),
        });
        // The typed text keeps its colour; the new colour pends.
        assert_eq!(s.source(), "{#f00 a}{#f00 b}");
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "{#f00 a}{#0f0 x}{#f00 b}");
    }

    #[test]
    fn reported_style_follows_the_caret_across_span_boundaries() {
        let mut s = session("{.em ab}");
        s.collapse_to(6); // mid-span
        assert!(s.state().style.italic);
        s.collapse_to(7); // just before the closer — still inside
        assert!(s.state().style.italic);
        s.collapse_to(8); // just past the closer — off
        assert!(!s.state().style.italic);
        // Toggling off at the span's end reports off immediately,
        // without waiting for the next keystroke.
        s.collapse_to(7);
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        assert!(!s.state().style.italic);
        // A pending format lights its toggle before any text lands.
        s.apply(LabelOp::Format {
            format: FormatKind::Bold,
        });
        assert!(s.state().style.bold);
    }

    #[test]
    fn reported_state_carries_code_size_colour_and_block() {
        let mut s = session("{.code a}{.17 b}{#f00 c}\n## head\n- item\n> quote\n```\nx\n```");
        // Inline code span.
        s.collapse_to(8);
        assert!(s.state().code);
        // Size span reports its value.
        s.collapse_to(15);
        assert_eq!(s.state().size, Some(17.0));
        // Colour span reports its token.
        s.collapse_to(23);
        assert_eq!(s.state().color_value.as_deref(), Some("#f00"));
        assert!(s.state().style.color);
        // Heading line.
        let at = |s: &LabelSession, needle: &str| s.source().find(needle).unwrap() + 1;
        s.collapse_to(at(&s, "head"));
        assert_eq!(s.state().block.heading, Some(2));
        // Bullet list line.
        s.collapse_to(at(&s, "item"));
        let block = s.state().block;
        assert!(block.bullet_list && !block.ordered_list && block.heading.is_none());
        // Quote line.
        s.collapse_to(at(&s, "quote"));
        assert!(s.state().block.quote);
        // Inside the fenced block.
        s.collapse_to(at(&s, "x"));
        assert!(s.state().block.code_block);
        // A plain paragraph reports nothing.
        let mut p = session("plain");
        p.collapse_to(2);
        let state = p.state();
        assert_eq!(state.block, super::BlockFlags::default());
        assert!(!state.code && state.size.is_none() && state.color_value.is_none());
    }

    #[test]
    fn reported_state_reads_pending_values() {
        let mut s = session("ab");
        s.collapse_to(1);
        s.apply(LabelOp::Format {
            format: FormatKind::Size(12.0),
        });
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#0f0".to_string()),
        });
        let state = s.state();
        assert_eq!(state.size, Some(12.0));
        assert_eq!(state.color_value.as_deref(), Some("#0f0"));
    }

    #[test]
    fn a_new_size_reheads_the_span_rather_than_nesting() {
        let mut s = session("{.15 big}");
        s.anchor = 5;
        s.focus = 8;
        s.apply(LabelOp::Format {
            format: FormatKind::Size(17.0),
        });
        assert_eq!(s.source(), "{.17 big}");
        // A partial selection reheads the whole span too.
        let mut s = session("{.15 big}");
        s.anchor = 6;
        s.focus = 8;
        s.apply(LabelOp::Format {
            format: FormatKind::Size(17.0),
        });
        assert_eq!(s.source(), "{.17 big}");
        // Recommitting the worn size is not a toggle off.
        s.apply(LabelOp::Format {
            format: FormatKind::Size(17.0),
        });
        assert_eq!(s.source(), "{.17 big}");
    }

    #[test]
    fn a_custom_class_wraps_pends_and_reports() {
        // Over a selection the class wraps; applying it again unwraps.
        let mut s = session("plain");
        s.anchor = 0;
        s.focus = 5;
        s.apply(LabelOp::Format {
            format: FormatKind::Class("intro".to_string()),
        });
        assert_eq!(s.source(), "{.intro plain}");
        assert_eq!(s.state().classes, ["intro"]);
        s.anchor = 0;
        s.focus = s.source().len();
        s.apply(LabelOp::Format {
            format: FormatKind::Class("intro".to_string()),
        });
        assert_eq!(s.source(), "plain");
        // At a caret it pends: typed text arrives wrapped, and two
        // different classes stack rather than replacing.
        let mut s = session("ab");
        s.collapse_to(1);
        s.apply(LabelOp::Format {
            format: FormatKind::Class("intro".to_string()),
        });
        s.apply(LabelOp::Format {
            format: FormatKind::Class("shiny".to_string()),
        });
        assert_eq!(s.state().classes, ["intro", "shiny"]);
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "a{.intro {.shiny x}}b");
    }

    #[test]
    fn a_block_class_wraps_lines_in_div_fences() {
        let mut s = session("one\ntwo");
        s.anchor = 0;
        s.focus = 7;
        s.apply(LabelOp::Format {
            format: FormatKind::BlockClass("note".to_string()),
        });
        assert_eq!(s.source(), ":::note\none\ntwo\n:::");
        assert_eq!(s.state().block.classes, ["note"]);
        // The same class again lifts the fences off.
        s.apply(LabelOp::Format {
            format: FormatKind::BlockClass("note".to_string()),
        });
        assert_eq!(s.source(), "one\ntwo");
        assert!(s.state().block.classes.is_empty());
        // A caret on one line of a larger div wraps just that line.
        let mut s = session(":::note\none\ntwo\n:::");
        s.collapse_to(11);
        assert_eq!(s.state().block.classes, ["note"]);
    }

    #[test]
    fn clear_size_strips_the_span_and_pending() {
        let mut s = session("{.17 ab} {.12 cd}");
        s.anchor = 0;
        s.focus = 8;
        s.apply(LabelOp::Format {
            format: FormatKind::ClearSize,
        });
        assert_eq!(s.source(), "ab {.12 cd}");
        // A pending size simply drops.
        let mut p = session("ab");
        p.collapse_to(1);
        p.apply(LabelOp::Format {
            format: FormatKind::Size(9.0),
        });
        p.apply(LabelOp::Format {
            format: FormatKind::ClearSize,
        });
        p.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(p.source(), "axb");
    }

    #[test]
    fn emptying_a_class_span_collapses_it() {
        let mut s = session("{.em a}");
        s.anchor = 6;
        s.focus = 6;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "{.em }");
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "");
        assert_eq!(s.selection_range(), 0..0);
    }

    #[test]
    fn set_text_resyncs_without_touching_original() {
        // An undo lands mid-session: the working text follows the
        // restored document, the caret clamps inside it, and a
        // pending format doesn't survive.
        let mut s = session("typed text");
        s.apply(LabelOp::Format {
            format: FormatKind::Bold,
        });
        s.apply(LabelOp::SetText {
            text: "ab".to_string(),
        });
        assert_eq!(s.source(), "ab");
        assert_eq!(s.selection_range(), 2..2);
        assert!(s.pending.is_empty());
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        assert_eq!(s.source(), "abx");
        // Cancel still rolls back to what the session opened with.
        s.revert();
        assert_eq!(s.source(), "typed text");
    }

    #[test]
    fn delete_backward_removes_a_char() {
        let mut s = session("abc");
        s.anchor = 2;
        s.focus = 2;
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "ac");
    }

    #[test]
    fn heading_toggles_on_a_line() {
        let mut s = session("title");
        s.anchor = 0;
        s.focus = 5;
        s.apply(LabelOp::Format {
            format: FormatKind::Heading(2),
        });
        assert_eq!(s.source(), "## title");
        s.apply(LabelOp::Format {
            format: FormatKind::Heading(2),
        });
        assert_eq!(s.source(), "title");
    }

    #[test]
    fn bullet_list_marks_each_line() {
        let mut s = session("one\ntwo");
        s.anchor = 0;
        s.focus = 7;
        s.apply(LabelOp::Format {
            format: FormatKind::BulletList,
        });
        assert_eq!(s.source(), "- one\n- two");
    }

    #[test]
    fn enter_continues_and_outdents_a_list() {
        let mut s = session("- one");
        s.anchor = 5;
        s.focus = 5;
        s.apply(LabelOp::InsertParagraph);
        assert_eq!(s.source(), "- one\n- ");
        // Enter on the now-empty item drops its marker.
        s.apply(LabelOp::InsertParagraph);
        assert_eq!(s.source(), "- one\n");
    }

    #[test]
    fn ordered_list_numbers_up() {
        let mut s = session("- one\n- two");
        s.anchor = 0;
        s.focus = 11;
        s.apply(LabelOp::Format {
            format: FormatKind::OrderedList,
        });
        assert_eq!(s.source(), "1. one\n2. two");
    }
    #[test]
    fn state_reports_a_freshly_wrapped_span() {
        // Wrapping a selection leaves the caret one past the closer;
        // the boundary still reads as inside, or the toolbar would not
        // light up on the format just applied.
        let mut s = session("hello");
        s.anchor = 0;
        s.focus = 5;
        s.apply(LabelOp::Format {
            format: FormatKind::Color("#f00".to_string()),
        });
        assert_eq!(s.source(), "{#f00 hello}");
        // The caret lands on the closer — the span's inside, by the
        // reported-style boundary rule.
        assert_eq!(s.focus, s.source().len() - 1);
        let state = s.state();
        assert!(state.style.color);
        assert_eq!(state.color_value.as_deref(), Some("#f00"));
    }

    // ── Offsets across source and layout ──────────────────────────────

    /// A run shaped from `src` the way an editing session's label is,
    /// at natural width.
    fn editable_run(src: &str) -> Rc<RichTextRun> {
        use hephaestus::color::Color;
        use hephaestus::text::rich::{RichTextStyleSheet, RichTextWidth};
        let palette = hephaestus::Palette::new(
            Color::from_rgba8(255, 255, 255, 255),
            Color::from_rgba8(0, 0, 0, 255),
            Color::from_rgba8(51, 105, 232, 255),
        );
        Rc::new(RichTextRun::new_editable(
            src,
            &hephaestus::text::TextStyle::new(14.0),
            Color::from_rgba8(0, 0, 0, 255),
            None,
            &RichTextStyleSheet::new(),
            &palette,
            None,
            96.0,
            RichTextWidth::Natural,
            hephaestus::ImageRegistry::shared_empty(),
        ))
    }

    /// A session over `src` bound to a run shaped from it.
    fn laid_out(src: &str) -> LabelSession {
        let mut s = session(src);
        s.refresh(editable_run(src), Affine::IDENTITY, 1.0);
        s
    }

    fn mv(s: &mut LabelSession, dir: MoveKind) {
        s.apply(LabelOp::Move { dir, extend: false });
    }

    fn assert_on_boundaries(s: &LabelSession) {
        assert!(s.source().is_char_boundary(s.anchor), "anchor {}", s.anchor);
        assert!(s.source().is_char_boundary(s.focus), "focus {}", s.focus);
    }

    #[test]
    fn arrow_keys_through_multibyte_source_stay_on_char_boundaries() {
        for src in ["`日本`", "\\*é", "{.em 日本}語", "a 日本 b"] {
            let mut s = laid_out(src);
            s.collapse_to(src.len());
            for _ in 0..src.chars().count() + 2 {
                mv(&mut s, MoveKind::Left);
                assert_on_boundaries(&s);
                let _ = s.state();
            }
            let start = s.source_offset_at(
                &s.run().expect("run").clone(),
                RichTextPos {
                    block: 0,
                    offset: 0,
                },
            );
            assert_eq!(s.focus, start, "{src}: Left reaches the text's start");
            for dir in [MoveKind::Right, MoveKind::WordRight, MoveKind::LineEnd] {
                mv(&mut s, dir);
                assert_on_boundaries(&s);
                let _ = s.state();
            }
        }
    }

    #[test]
    fn a_mid_character_offset_snaps_before_any_op_slices_the_source() {
        let mut s = laid_out("日本");
        s.anchor = 1;
        s.focus = 4;
        let _ = s.state();
        s.apply(LabelOp::InsertText {
            text: "x".to_string(),
        });
        // The selection snapped to 0..3 — "日" — before the overtype.
        assert_eq!(s.source(), "x本");
        assert_on_boundaries(&s);
    }

    #[test]
    fn moving_before_the_frame_redraws_steps_through_the_source() {
        // The run is the last frame's: it has not seen the "日" just
        // typed, and its positions describe the old source.
        let mut s = laid_out("ab");
        s.collapse_to(2);
        s.apply(LabelOp::InsertText {
            text: "日".to_string(),
        });
        assert_eq!(s.focus, 5);
        mv(&mut s, MoveKind::Left);
        assert_eq!(s.focus, 2, "one char back, not into the middle of 日");
        mv(&mut s, MoveKind::Right);
        assert_eq!(s.focus, 5);
        mv(&mut s, MoveKind::LineStart);
        assert_eq!(s.focus, 0);
        // Up and Down need drawn lines; until the frame lands they wait.
        mv(&mut s, MoveKind::Down);
        assert_eq!(s.focus, 0);
    }

    #[test]
    fn clicks_across_a_cjk_line_land_on_char_boundaries() {
        let src = "日本語の{.strong テキスト}";
        let mut s = laid_out(src);
        let width = s.run().expect("run").natural_width();
        let mut x = -2.0;
        while x < width + 4.0 {
            for mode in [SelectMode::Char, SelectMode::Word, SelectMode::Line] {
                s.apply(LabelOp::Select {
                    x,
                    y: 6.0,
                    mode,
                    extend: false,
                });
                assert_on_boundaries(&s);
                let _ = s.state();
                let _ = s.selection_rects_device();
            }
            x += 0.7;
        }
        // A click mapped through a stale run snaps into the new source.
        s.source = "日".to_string();
        s.apply(LabelOp::Select {
            x: width,
            y: 6.0,
            mode: SelectMode::Char,
            extend: false,
        });
        assert_on_boundaries(&s);
    }

    #[test]
    fn up_and_down_keep_their_column_across_a_short_line() {
        let long = "日本語のテキストです";
        let src = format!("{long}\n\nab\n\n{long}");
        let mut s = laid_out(&src);
        s.collapse_to(long.len());
        mv(&mut s, MoveKind::Down);
        let short = s.focus;
        assert!(short <= long.len() + 4, "on the short line: {short}");
        mv(&mut s, MoveKind::Down);
        let third = src.len() - long.len();
        assert!(
            s.focus >= third + "日本語のテキス".len(),
            "back at the long column, not the short one's: {} vs line start {third}",
            s.focus
        );
        // Any other op ends the run of vertical moves.
        mv(&mut s, MoveKind::Left);
        assert_eq!(s.goal_x, None);
    }

    // ── Span structure ─────────────────────────────────────────────────

    fn toggle(src: &str, sel: Range<usize>, kind: FormatKind) -> LabelSession {
        let mut s = session(src);
        s.anchor = sel.start;
        s.focus = sel.end;
        s.apply(LabelOp::Format { format: kind });
        s
    }

    #[test]
    fn italic_across_two_spans_merges_instead_of_corrupting() {
        let src = "{.em x} and {.em z}";
        // The visible "x and z": from x to just before the last closer.
        let mut s = toggle(src, 5..18, FormatKind::Italic);
        assert_eq!(s.source(), "{.em x and z}");
        // Again, the whole selection is italic: it turns off.
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        assert_eq!(s.source(), "x and z");
        assert_eq!(s.selection_range(), 0..7);
    }

    #[test]
    fn italic_off_across_adjacent_spans_strips_both() {
        let s = toggle("{.em x}{.em z}", 5..13, FormatKind::Italic);
        assert_eq!(s.source(), "xz");
        assert_eq!(s.selection_range(), 0..2);
    }

    #[test]
    fn italic_off_inside_a_span_splits_it() {
        let s = toggle("{.em abc}", 6..7, FormatKind::Italic);
        assert_eq!(s.source(), "{.em a}b{.em c}");
        assert_eq!(&s.source()[s.selection_range()], "b");
        let s = toggle("{.em abc}", 6..8, FormatKind::Italic);
        assert_eq!(s.source(), "{.em a}bc");
    }

    #[test]
    fn a_selection_cutting_another_span_wraps_without_crossing_braces() {
        // "bc" straddles the strong span's end.
        let s = toggle("{.strong ab}c", 10..13, FormatKind::Italic);
        assert_eq!(s.source(), "{.strong a}{.em {.strong b}c}");
        // Off inside a nested span cuts the inner span too.
        let s = toggle("{.em {.strong abc}}", 15..16, FormatKind::Italic);
        assert_eq!(s.source(), "{.em {.strong a}}{.strong b}{.em {.strong c}}");
    }

    #[test]
    fn backspace_past_an_emptied_span_deletes_the_char_before_it() {
        let mut s = session("a{.strong }b");
        s.collapse_to(11);
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "b");
        assert_eq!(s.selection_range(), 0..0);
    }

    #[test]
    fn delete_forward_before_an_emptied_span_deletes_the_char_after_it() {
        let mut s = session("a{.strong }b");
        s.collapse_to(1);
        s.apply(LabelOp::DeleteForward);
        assert_eq!(s.source(), "a");
        assert_eq!(s.selection_range(), 1..1);
    }

    #[test]
    fn toggling_off_in_an_emptied_span_removes_it() {
        let mut s = session("{.em a}b");
        s.collapse_to(6);
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "{.em }b");
        s.apply(LabelOp::Format {
            format: FormatKind::Italic,
        });
        assert_eq!(s.source(), "b");
        assert_eq!(s.selection_range(), 0..0);
        // Nothing invisible is left for the next stroke to break.
        s.apply(LabelOp::DeleteForward);
        assert_eq!(s.source(), "");
    }

    // ── Frontend values ───────────────────────────────────────────────

    fn format_op(format: serde_json::Value) -> Result<LabelOp, String> {
        serde_json::from_value(serde_json::json!({ "kind": "format", "format": format }))
            .map_err(|e| e.to_string())
    }

    #[test]
    fn out_of_range_values_fail_at_the_boundary_with_a_message() {
        for (bad, says) in [
            (serde_json::json!({ "size": 0.0 }), "text size"),
            (serde_json::json!({ "size": -3.0 }), "text size"),
            (serde_json::json!({ "size": 5000.0 }), "text size"),
            (serde_json::json!({ "heading": 0 }), "heading level"),
            (serde_json::json!({ "heading": 7 }), "heading level"),
            (serde_json::json!({ "color": "" }), "not a colour"),
            (serde_json::json!({ "color": "#ggg" }), "not a colour"),
            (
                serde_json::json!({ "class": "two words" }),
                "not a class name",
            ),
            (serde_json::json!({ "class": "17" }), "text size"),
            (serde_json::json!({ "block_class": "" }), "not a class name"),
        ] {
            let Err(err) = format_op(bad.clone()) else {
                panic!("{bad} was accepted");
            };
            assert!(err.contains(says), "{bad}: {err}");
        }
        for good in [
            serde_json::json!({ "size": 17.5 }),
            serde_json::json!({ "heading": 6 }),
            serde_json::json!({ "color": "#c0392b" }),
            serde_json::json!({ "color": "red" }),
            serde_json::json!({ "color": "@accent" }),
            serde_json::json!({ "class": "intro" }),
            serde_json::json!("bold"),
        ] {
            if let Err(e) = format_op(good.clone()) {
                panic!("{good}: {e}");
            }
        }
    }

    #[test]
    fn an_invalid_value_applied_directly_changes_nothing() {
        for kind in [
            FormatKind::Size(0.0),
            FormatKind::Size(f32::NAN),
            FormatKind::Heading(0),
            FormatKind::Heading(9),
        ] {
            let s = toggle("title", 0..5, kind.clone());
            assert_eq!(s.source(), "title", "{kind:?}");
        }
        let mut s = session("see ");
        s.collapse_to(4);
        s.apply(LabelOp::InsertLink {
            dest: "a)b".to_string(),
        });
        assert_eq!(s.source(), "see ");
    }

    #[test]
    fn a_heading_changes_level_rather_than_toggling_off() {
        let s = toggle("### title", 0..9, FormatKind::Heading(2));
        assert_eq!(s.source(), "## title");
        let s = toggle("## title", 0..8, FormatKind::Heading(3));
        assert_eq!(s.source(), "### title");
        let s = toggle("### title", 0..9, FormatKind::Heading(3));
        assert_eq!(s.source(), "title");
    }

    #[test]
    fn a_one_character_multibyte_link_collapses_whole() {
        let mut s = session("[é](u)");
        s.collapse_to(s.source().len());
        s.apply(LabelOp::DeleteBackward);
        assert_eq!(s.source(), "");
        let mut s = session("[日](u)");
        s.collapse_to(0);
        s.apply(LabelOp::DeleteForward);
        assert_eq!(s.source(), "");
    }

    // ── Editing mode ───────────────────────────────────────────────────

    #[test]
    fn an_open_session_reserves_the_line_a_trailing_blank_opens() {
        use hephaestus::composition::{beside, Patch};
        use hephaestus::geometry::Size;
        use hephaestus::pick::PickIndexScene;
        use hephaestus::scene::recording::RecordingScene;

        let src = "Title\n\n";
        let mut theme = hephaestus::plot::theme::Theme::default();
        theme.text.markdown = Some(true);
        let mut comp =
            hephaestus::plot::PlotComposition::new(&beside(Patch::new("a"), Patch::new("b")))
                .theme(theme);
        comp.set_title(src);

        // Draw a frame and bind the session to the title's run.
        let frame = |comp: &mut hephaestus::plot::PlotComposition, s: &mut LabelSession| {
            let mut scene = PickIndexScene::new(RecordingScene::new(), true);
            comp.render(&mut scene, Size::new(600.0, 400.0), 96.0);
            let (_, run, to_device) = scene
                .rich_labels()
                .find(|(_, run, _)| run.edit_source() == src)
                .expect("the title's run is retained");
            s.refresh(run.clone(), to_device, 1.0);
        };
        let caret_drop = |s: &mut LabelSession| {
            s.collapse_to(0);
            let top = s.cursor_rect_device(1.0).expect("caret").y0;
            s.collapse_to(src.len());
            s.cursor_rect_device(1.0).expect("caret").y0 - top
        };

        let mut s = session(src);
        sync_label_editing(Some(&s), &mut comp);
        assert!(comp.label_editing());
        frame(&mut comp, &mut s);
        assert_eq!(s.run().expect("run").edit_block_count(), 2);
        assert!(
            caret_drop(&mut s) > 5.0,
            "the caret sits on the opened line"
        );

        // With no session the label measures as displayed again.
        sync_label_editing(None, &mut comp);
        assert!(!comp.label_editing());
        frame(&mut comp, &mut s);
        assert_eq!(s.run().expect("run").edit_block_count(), 1);
    }
}
