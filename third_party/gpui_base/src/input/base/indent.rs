use crate::input::{
    Indent, IndentInline, InputBaseState, InputModeKind, MultiLineMode, Outdent, OutdentInline,
    RopeExt as _, ToggleComment, mode::LayoutMode, undo_manager::EditIntent,
};
use gpui::{Context, EntityInputHandler as _, SharedString, Window};
use ropey::RopeSlice;

#[derive(Debug, Copy, Clone)]
pub struct TabSize {
    /// Default is 2
    pub tab_size: usize,
    /// Set true to use `\t` as tab indent, default is false
    pub hard_tabs: bool,
}

impl Default for TabSize {
    fn default() -> Self {
        Self {
            tab_size: 2,
            hard_tabs: false,
        }
    }
}

impl TabSize {
    pub(super) fn to_string(self) -> SharedString {
        if self.hard_tabs {
            "\t".into()
        } else {
            " ".repeat(self.tab_size).into()
        }
    }

    /// Count the indent size of the line in spaces.
    pub fn indent_count(&self, line: &RopeSlice) -> usize {
        let mut count = 0;
        for ch in line.chars() {
            match ch {
                '\t' => count += self.tab_size,
                ' ' => count += 1,
                _ => break,
            }
        }
        count
    }
}

impl LayoutMode {
    /// Whether this layout indents blocks.
    ///
    /// Callers gate this on the input being multi-line: indenting a one-line
    /// text field has nothing to indent.
    #[inline]
    pub(super) fn is_indentable(&self) -> bool {
        matches!(self, LayoutMode::PlainText { .. })
    }

    #[inline]
    pub(super) fn tab_size(&self) -> TabSize {
        match self {
            LayoutMode::PlainText { tab, .. } => *tab,
            _ => TabSize::default(),
        }
    }
}

impl<M: InputModeKind> InputBaseState<M> {
    pub(super) fn indent_inline(
        &mut self,
        _: &IndentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.indent(false, window, cx);
    }

    pub(super) fn indent_block(&mut self, _: &Indent, window: &mut Window, cx: &mut Context<Self>) {
        self.indent(true, window, cx);
    }

    pub(super) fn outdent_inline(
        &mut self,
        _: &OutdentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.outdent(false, window, cx);
    }

    pub(super) fn outdent_block(
        &mut self,
        _: &Outdent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.outdent(true, window, cx);
    }

    pub(super) fn indent(&mut self, block: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_multi_line() || !self.mode.is_indentable() {
            cx.propagate();
            return;
        };

        let tab_indent = self.mode.tab_size().to_string();
        let selected_range = self.selected_range;
        let mut added_len = 0;
        let is_selected = !self.selected_range.is_empty();

        if is_selected || block {
            let start_offset = self.start_of_line_of_selection(window, cx);
            let selected_text = self
                .text_for_range(
                    self.range_to_utf16(&(start_offset..selected_range.end)),
                    &mut None,
                    window,
                    cx,
                )
                .unwrap_or("".into());

            let mut replacement = String::with_capacity(selected_text.len() + tab_indent.len() * 4);
            for (ix, line) in selected_text.split('\n').enumerate() {
                if ix > 0 {
                    replacement.push('\n');
                }
                replacement.push_str(&tab_indent);
                replacement.push_str(line);
                added_len += tab_indent.len();
            }

            self.undo_manager.pending_intent = Some(EditIntent::Atomic);
            self.replace_text_in_range_silent(
                Some(self.range_to_utf16(&(start_offset..selected_range.end))),
                &replacement,
                window,
                cx,
            );

            if is_selected {
                self.selected_range = (start_offset..selected_range.end + added_len).into();
            } else {
                self.selected_range =
                    (selected_range.start + added_len..selected_range.end + added_len).into();
            }
        } else {
            // Selected none
            let offset = self.selected_range.start;
            self.replace_text_in_range_silent(
                Some(self.range_to_utf16(&(offset..offset))),
                &tab_indent,
                window,
                cx,
            );
            added_len = tab_indent.len();

            self.selected_range =
                (selected_range.start + added_len..selected_range.end + added_len).into();
        }
    }

    pub(super) fn outdent(&mut self, block: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_multi_line() || !self.mode.is_indentable() {
            cx.propagate();
            return;
        };

        let tab_indent = self.mode.tab_size().to_string();
        let selected_range = self.selected_range;
        let mut removed_len = 0;
        let is_selected = !self.selected_range.is_empty();

        if is_selected || block {
            let start_offset = self.start_of_line_of_selection(window, cx);
            let selected_text = self
                .text_for_range(
                    self.range_to_utf16(&(start_offset..selected_range.end)),
                    &mut None,
                    window,
                    cx,
                )
                .unwrap_or("".into());

            let mut replacement = String::with_capacity(selected_text.len());
            for (ix, line) in selected_text.split('\n').enumerate() {
                if ix > 0 {
                    replacement.push('\n');
                }
                if let Some(stripped) = line.strip_prefix(tab_indent.as_ref()) {
                    replacement.push_str(stripped);
                    removed_len += tab_indent.len();
                } else {
                    replacement.push_str(line);
                }
            }

            if removed_len > 0 {
                self.undo_manager.pending_intent = Some(EditIntent::Atomic);
                self.replace_text_in_range_silent(
                    Some(self.range_to_utf16(&(start_offset..selected_range.end))),
                    &replacement,
                    window,
                    cx,
                );
            }

            if is_selected {
                self.selected_range =
                    (start_offset..selected_range.end.saturating_sub(removed_len)).into();
            } else {
                self.selected_range = (selected_range.start.saturating_sub(removed_len)
                    ..selected_range.end.saturating_sub(removed_len))
                    .into();
            }
        } else {
            // Selected none
            let start_offset = self.selected_range.start;
            let offset = self.start_of_line_of_selection(window, cx);
            let offset = self.offset_from_utf16(self.offset_to_utf16(offset));

            if self
                .text
                .slice(offset..self.text.len())
                .chars()
                .take(tab_indent.chars().count())
                .eq(tab_indent.chars())
            {
                self.replace_text_in_range_silent(
                    Some(self.range_to_utf16(&(offset..offset + tab_indent.len()))),
                    "",
                    window,
                    cx,
                );
                removed_len = tab_indent.len();
                let new_offset = start_offset.saturating_sub(removed_len);
                self.selected_range = (new_offset..new_offset).into();
            }
        }
    }

    /// Toggles `// ` line comments across all lines touched by the selection (or the current
    /// line when no text is selected) in a single atomic undo transaction.
    pub(super) fn toggle_comment(
        &mut self,
        _: &ToggleComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_multi_line() || !self.code_editor || !self.is_editable() {
            cx.propagate();
            return;
        }

        let sel = self.selected_range;
        let start_row = self.text.offset_to_point(sel.start).row;
        let end_point = self.text.offset_to_point(sel.end);
        let end_row = if !sel.is_empty() && end_point.column == 0 && end_point.row > start_row {
            end_point.row - 1
        } else {
            end_point.row
        };

        let block_start = self.text.line_start_offset(start_row);
        let block_end = self.text.line_end_offset(end_row);
        let block_text = self.text.slice(block_start..block_end).to_string();
        let lines: Vec<&str> = block_text.split('\n').collect();

        let non_empty: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| !line.trim().is_empty())
            .collect();

        let all_commented = !non_empty.is_empty()
            && non_empty
                .iter()
                .all(|line| line.trim_start().starts_with("//"));

        let min_indent = non_empty
            .iter()
            .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
            .min()
            .unwrap_or(0);

        let mut replacement = String::with_capacity(block_text.len() + lines.len() * 3);
        let mut first_line_delta: isize = 0;
        let mut total_delta: isize = 0;

        for (ix, line) in lines.iter().enumerate() {
            if ix > 0 {
                replacement.push('\n');
            }
            if non_empty.is_empty() {
                // Single empty line: insert `// `.
                replacement.push_str("// ");
                if ix == 0 {
                    first_line_delta = 3;
                }
                total_delta += 3;
                continue;
            }
            if line.trim().is_empty() {
                replacement.push_str(line);
                continue;
            }
            if all_commented {
                let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
                let rest = &line[lead..];
                let removed = if let Some(after) = rest.strip_prefix("// ") {
                    replacement.push_str(&line[..lead]);
                    replacement.push_str(after);
                    3isize
                } else if let Some(after) = rest.strip_prefix("//") {
                    replacement.push_str(&line[..lead]);
                    replacement.push_str(after);
                    2isize
                } else {
                    replacement.push_str(line);
                    0isize
                };
                if ix == 0 {
                    first_line_delta = -removed;
                }
                total_delta -= removed;
            } else {
                let insert_at = min_indent.min(line.len());
                replacement.push_str(&line[..insert_at]);
                replacement.push_str("// ");
                replacement.push_str(&line[insert_at..]);
                if ix == 0 {
                    first_line_delta = 3;
                }
                total_delta += 3;
            }
        }

        self.undo_manager.pending_intent = Some(EditIntent::Atomic);
        self.replace_text_in_range_silent(
            Some(self.range_to_utf16(&(block_start..block_end))),
            &replacement,
            window,
            cx,
        );

        let adjust = |pos: usize, delta: isize, min_bound: usize| -> usize {
            if delta >= 0 {
                pos.saturating_add(delta as usize)
            } else {
                pos.saturating_sub(delta.unsigned_abs()).max(min_bound)
            }
            .min(self.text.len())
        };
        if sel.is_empty() {
            let next_pos = adjust(sel.start, first_line_delta, block_start);
            self.selected_range = (next_pos..next_pos).into();
        } else {
            let next_start = adjust(sel.start, first_line_delta, block_start);
            let next_end = adjust(sel.end, total_delta, next_start);
            self.selected_range = (next_start..next_end).into();
        }
        cx.notify();
    }
}

/// Tab size only means something where there is more than one line to indent.
impl<M: MultiLineMode> InputBaseState<M> {
    /// Set the tab size for the input.
    #[doc(hidden)]
    pub fn tab_size(mut self, tab: TabSize) -> Self {
        if let LayoutMode::PlainText { tab: t, .. } = &mut self.mode {
            *t = tab;
        }
        self
    }

    pub fn set_tab_size(&mut self, tab: TabSize, cx: &mut Context<Self>) {
        if let LayoutMode::PlainText { tab: value, .. } = &mut self.mode {
            *value = tab;
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use ropey::RopeSlice;

    use super::TabSize;

    #[test]
    fn test_tab_size() {
        let tab = TabSize {
            tab_size: 2,
            hard_tabs: false,
        };
        assert_eq!(tab.to_string(), "  ");
        let tab = TabSize {
            tab_size: 4,
            hard_tabs: false,
        };
        assert_eq!(tab.to_string(), "    ");

        let tab = TabSize {
            tab_size: 2,
            hard_tabs: true,
        };
        assert_eq!(tab.to_string(), "\t");
        let tab = TabSize {
            tab_size: 4,
            hard_tabs: true,
        };
        assert_eq!(tab.to_string(), "\t");
    }

    #[test]
    fn test_tab_size_indent_count() {
        let tab = TabSize {
            tab_size: 4,
            hard_tabs: false,
        };
        assert_eq!(tab.indent_count(&RopeSlice::from("abc")), 0);
        assert_eq!(tab.indent_count(&RopeSlice::from("  abc")), 2);
        assert_eq!(tab.indent_count(&RopeSlice::from("    abc")), 4);
        assert_eq!(tab.indent_count(&RopeSlice::from("\tabc")), 4);
        assert_eq!(tab.indent_count(&RopeSlice::from("  \tabc")), 6);
        assert_eq!(tab.indent_count(&RopeSlice::from(" \t abc  ")), 6);
        assert_eq!(tab.indent_count(&RopeSlice::from("abc")), 0);
    }
}
