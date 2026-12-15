use super::*;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

/// Like GTK's default `gtk-cursor-blink-timeout`, the caret stops blinking and
/// stays visible this long after the last key in the field. Each blink repaints
/// the whole window, so an open but idle field would otherwise keep drawing
/// two frames a second (docs/PERFORMANCE.md, "Human interface responsiveness").
const BLINK_TIMEOUT: Duration = Duration::from_secs(10);

/// Use the actual glyph positions and horizontal scroll from the last paint.
/// A click on a wide character does not line up with a byte or column count.
#[derive(Clone, Default)]
pub(super) struct FieldHit(Rc<RefCell<Option<(Pixels, ShapedLine)>>>);

pub(super) struct Edit {
    cursor: usize,
    anchor: usize,
    epoch: Instant,
    pub visible: bool,
}
impl Default for Edit {
    fn default() -> Self {
        Self {
            cursor: 0,
            anchor: 0,
            epoch: Instant::now(),
            visible: true,
        }
    }
}
impl Edit {
    pub fn focus(&mut self, text: &str) {
        self.cursor = text.len();
        self.anchor = self.cursor;
        self.reset();
    }
    /// Focuses with all of `text` selected, so typing replaces it.
    pub fn select_all(&mut self, text: &str) {
        self.anchor = 0;
        self.cursor = text.len();
        self.reset();
    }
    fn select_word(&mut self, text: &str, index: usize) {
        if let Some((start, word)) = text
            .split_word_bound_indices()
            .find(|(start, word)| index < *start + word.len())
        {
            self.anchor = start;
            self.cursor = start + word.len();
            self.reset();
        } else {
            self.focus(text);
        }
    }
    pub(super) fn click(&mut self, text: &str, hit: &FieldHit, event: &ClickEvent) {
        if event.click_count() >= 3 {
            self.select_all(text);
            return;
        }
        let rendered = hit.0.borrow();
        let Some((origin, line)) = rendered.as_ref() else {
            return self.focus(text);
        };
        if event.mouse_position().is_none() || line.text.as_ref() != text {
            return self.focus(text);
        }
        let x = event.position().x - *origin;
        if event.click_count() == 2 {
            self.select_word(text, line.index_for_x(x).unwrap_or(text.len()));
        } else {
            self.cursor = boundary(text, line.closest_index_for_x(x));
            self.anchor = self.cursor;
            self.reset();
        }
    }
    #[cfg(test)]
    pub fn caret(&self) -> usize {
        self.cursor
    }
    fn reset(&mut self) {
        self.epoch = Instant::now();
        self.visible = true;
    }
    pub fn blink(&mut self) -> bool {
        let elapsed = self.epoch.elapsed();
        let visible = elapsed >= BLINK_TIMEOUT || elapsed.as_millis() % 1000 < 500;
        let changed = visible != self.visible;
        self.visible = visible;
        changed
    }
    fn range(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
    /// Replaces the selection (or inserts at the caret) as if typed.
    pub fn insert(&mut self, text: &mut String, value: &str) {
        self.cursor = boundary(text, self.cursor);
        self.anchor = boundary(text, self.anchor);
        self.replace(text, value);
        self.reset();
    }
    fn replace(&mut self, text: &mut String, insert: &str) {
        let range = self.range();
        self.cursor = range.start + insert.len();
        text.replace_range(range, insert);
        self.anchor = self.cursor;
    }
    pub fn key(&mut self, text: &mut String, event: &KeyDownEvent, cx: &mut App) -> bool {
        self.cursor = boundary(text, self.cursor);
        self.anchor = boundary(text, self.anchor);
        let before = text.clone();
        let m = event.keystroke.modifiers;
        let primary = m.control || m.platform;
        let key = event.keystroke.key.as_str();
        match key {
            "a" if primary => {
                self.anchor = 0;
                self.cursor = text.len();
            }
            "c" | "x" if primary => {
                let range = self.range();
                if !range.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text[range].into()));
                    if key == "x" {
                        self.replace(text, "");
                    }
                }
            }
            "v" if primary => {
                if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.replace(text, &value.replace(['\r', '\n'], ""));
                }
            }
            "left" | "right" | "home" | "end" => {
                self.cursor = match key {
                    "home" => 0,
                    "end" => text.len(),
                    "left" if !m.shift && !self.range().is_empty() => self.range().start,
                    "right" if !m.shift && !self.range().is_empty() => self.range().end,
                    "left" => previous(text, self.cursor),
                    _ => next(text, self.cursor),
                };
                if !m.shift {
                    self.anchor = self.cursor;
                }
            }
            "backspace" | "delete" => {
                if self.range().is_empty() {
                    self.anchor = if key == "backspace" {
                        previous(text, self.cursor)
                    } else {
                        next(text, self.cursor)
                    };
                }
                self.replace(text, "");
            }
            _ if !primary && !m.alt => {
                if let Some(value) = &event.keystroke.key_char {
                    if !value.chars().any(char::is_control) {
                        self.replace(text, value);
                    }
                }
            }
            _ => {}
        }
        self.reset();
        *text != before
    }
}
fn boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}
fn previous(text: &str, index: usize) -> usize {
    text[..index]
        .char_indices()
        .next_back()
        .map_or(0, |(i, _)| i)
}
fn next(text: &str, index: usize) -> usize {
    text[index..]
        .chars()
        .next()
        .map_or(index, |c| index + c.len_utf8())
}

impl Workspace {
    /// A field edited through the shared `text_edit` state (import form).
    /// Its caret hides while an overlay (palette, Preferences, …) owns the
    /// keyboard; the field stays active and resumes when the overlay closes.
    pub(super) fn input_text(
        &self,
        text: &str,
        placeholder: &str,
        active: bool,
        hit: Option<FieldHit>,
    ) -> AnyElement {
        let focused = active && self.top_overlay().is_none();
        self.paint_field(&self.text_edit, text, placeholder, active, focused, hit)
    }
    /// Paints `text` with `edit`'s caret and selection. `active` marks the
    /// field's own current input (selection and scroll); `focused` is false
    /// while another overlay owns the keyboard, which hides the caret.
    pub(super) fn input_field(
        &self,
        edit: &Edit,
        text: &str,
        placeholder: &str,
        active: bool,
        focused: bool,
    ) -> AnyElement {
        self.paint_field(edit, text, placeholder, active, focused, None)
    }
    fn paint_field(
        &self,
        edit: &Edit,
        text: &str,
        placeholder: &str,
        active: bool,
        focused: bool,
        hit: Option<FieldHit>,
    ) -> AnyElement {
        let color = if text.is_empty() {
            self.muted()
        } else {
            self.text()
        };
        let shown: SharedString = if text.is_empty() { placeholder } else { text }
            .to_string()
            .into();
        let cursor = boundary(text, edit.cursor);
        let range =
            boundary(text, edit.anchor).min(cursor)..boundary(text, edit.anchor).max(cursor);
        let caret = active && focused && edit.visible;
        let accent = self.accent();
        canvas(
            move |bounds, window, _| {
                let style = window.text_style();
                let run = TextRun {
                    len: shown.len(),
                    font: style.font(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    shown,
                    style.font_size.to_pixels(window.rem_size()),
                    &[run],
                    None,
                );
                let shift = if active {
                    (line.x_for_index(cursor) - bounds.size.width + px(3.)).max(px(0.))
                } else {
                    px(0.)
                };
                (line, shift)
            },
            move |bounds, (line, shift), window, cx| {
                // The field container's clip includes its padding and border.
                // Keep horizontally scrolled text and selection inside the
                // actual text area instead of painting over those edges.
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    let origin = point(bounds.left() - shift, bounds.top());
                    if let Some(hit) = hit {
                        hit.0.replace(Some((origin.x, line.clone())));
                    }
                    if active && !range.is_empty() {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(origin.x + line.x_for_index(range.start), bounds.top()),
                                size(
                                    line.x_for_index(range.end) - line.x_for_index(range.start),
                                    bounds.size.height,
                                ),
                            ),
                            accent.opacity(0.3),
                        ));
                    }
                    let _ = line.paint(origin, bounds.size.height, window, cx);
                    if caret {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(origin.x + line.x_for_index(cursor), bounds.top()),
                                size(px(2.), bounds.size.height),
                            ),
                            accent,
                        ));
                    }
                });
            },
        )
        .h(px(ui::scaled(ui::TEXT_LINE_HEIGHT)))
        .w_full()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Edit, boundary, next, previous};
    use std::time::{Duration, Instant};
    #[test]
    fn word_selection_handles_utf8_combining_marks_and_separator_runs() {
        let mut edit = Edit::default();
        let mut text = String::from("Autumn  O'Neil cafe\u{301}-2026 📷");
        for word in ["Autumn", "  ", "O'Neil", "cafe\u{301}", "-", "2026", "📷"] {
            let offset = text.find(word).unwrap();
            for index in offset..offset + word.len() {
                edit.select_word(&text, index);
                assert_eq!(&text[edit.range()], word);
            }
        }
        edit.select_word(&text, text.find("Neil").unwrap());
        edit.insert(&mut text, "Arun");
        assert_eq!(text, "Autumn  Arun cafe\u{301}-2026 📷");
        edit.select_all(&text);
        edit.insert(&mut text, "Trip");
        assert_eq!(text, "Trip");
        edit.select_word("", 0);
        assert!(edit.range().is_empty());
    }

    #[test]
    fn selection_replacement_and_unicode_positions_are_safe() {
        let mut text = "Aα📷Z".to_string();
        let mut edit = Edit::default();
        edit.focus(&text);
        assert_eq!(previous(&text, text.len()), 7);
        assert_eq!(next(&text, 3), 7);
        assert_eq!(boundary(&text, 5), 3);
        edit.anchor = 1;
        edit.cursor = 7;
        edit.replace(&mut text, "猫");
        assert_eq!(text, "A猫Z");
        assert_eq!(edit.cursor, 4);
        assert!(edit.range().is_empty());
    }

    #[test]
    fn focus_transfer_discards_the_old_selection_and_restarts_the_caret() {
        let mut edit = Edit::default();
        edit.focus("previous field");
        edit.anchor = 0;
        edit.visible = false;
        edit.focus("猫");
        assert_eq!(edit.cursor, 3);
        assert!(edit.range().is_empty());
        assert!(edit.visible);
        let mut replacement = "猫".to_string();
        edit.replace(&mut replacement, "A");
        assert_eq!(replacement, "猫A");
        edit.epoch = Instant::now() - Duration::from_millis(600);
        assert!(edit.blink());
        assert!(!edit.visible);
        edit.reset();
        assert!(edit.visible);
        assert!(!edit.blink());
    }

    #[test]
    fn caret_rests_visible_after_the_blink_timeout() {
        let mut edit = Edit::default();
        edit.focus("query");
        edit.visible = false;
        edit.epoch = Instant::now() - super::BLINK_TIMEOUT - Duration::from_millis(600);
        assert!(edit.blink());
        assert!(edit.visible);
        assert!(!edit.blink());
    }
}
