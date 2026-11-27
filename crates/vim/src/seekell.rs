mod boundary;
mod duplicate;
mod object;
mod paste;
mod select;
mod surround;

use editor::display_map::{DisplayRow, DisplaySnapshot, ToDisplayPoint};
use editor::{
    DisplayPoint, Editor, EditorSettings, MultiBufferOffset, NavigationOverlayLabel,
    NavigationTargetOverlay, SelectionEffects, ToOffset, ToPoint, movement,
};
use gpui::actions;
use gpui::{App, Context, Font, Hsla, Pixels, TaskExt, Window, WindowTextSystem};
use language::{CharClassifier, CharKind, Point, Selection};
use multi_buffer::MultiBufferSnapshot;
use search::{BufferSearchBar, SearchOptions};
use settings::Settings;
use text::{Bias, LineEnding, SelectionGoal};
use theme::ActiveTheme as _;
use ui::px;
use workspace::searchable::{self, Direction, FilteredSearchRange};

use crate::motion::{self, MotionKind};
use crate::state::{SeekellJumpBehaviour, SeekellJumpLabel, Mode, Operator, SearchState};
use crate::{
    SeekellAppendState, PushSeekellSurroundAdd, PushSeekellSurroundDelete, PushSeekellSurroundReplace, Vim,
    motion::{Motion, right},
};
use std::ops::Range;

actions!(
    vim,
    [
        /// Yanks the current selection or character if no selection.
        SeekellYank,
        /// Inserts at the beginning of the selection.
        SeekellInsert,
        /// Appends at the end of the selection.
        SeekellAppend,
        /// Inserts at the end of the current Seekell cursor line.
        SeekellInsertEndOfLine,
        /// Goes to the location of the last modification.
        SeekellGotoLastModification,
        /// Goes to the line specified by the count.
        SeekellGotoLine,
        /// Select entire line or multiple lines, extending downwards.
        SeekellSelectLine,
        /// Select all matches of a given pattern within the current selection.
        SeekellSelectRegex,
        /// Removes all but the one selection that was created last.
        /// `Newest` can eventually be `Primary`.
        SeekellKeepNewestSelection,
        /// Copies all selections below.
        SeekellDuplicateBelow,
        /// Copies all selections above.
        SeekellDuplicateAbove,
        /// Delete the selection and enter edit mode.
        SeekellSubstitute,
        /// Delete the selection and enter edit mode, without yanking the selection.
        SeekellSubstituteNoYank,
        /// Replace the selection with the contents of the default register (`R`).
        SeekellReplaceWithYanked,
        /// Activate Seekell-style word jump labels.
        SeekellJumpToWord,
        /// Select the next match for the current search query.
        SeekellSelectNext,
        /// Select the previous match for the current search query.
        SeekellSelectPrevious,
        /// Trim leading and trailing whitespace from each selection.
        /// Originally-empty selections (cursors) are dropped before trimming.
        SeekellTrimSelections,
    ]
);

pub fn register(editor: &mut Editor, cx: &mut Context<Vim>) {
    Vim::action(editor, cx, Vim::seekell_select_lines);
    Vim::action(editor, cx, Vim::seekell_insert);
    Vim::action(editor, cx, Vim::seekell_append);
    Vim::action(editor, cx, Vim::seekell_insert_end_of_line);
    Vim::action(editor, cx, Vim::seekell_yank);
    Vim::action(editor, cx, Vim::seekell_goto_last_modification);
    Vim::action(editor, cx, Vim::seekell_goto_line);
    Vim::action(editor, cx, Vim::seekell_paste);
    Vim::action(editor, cx, Vim::seekell_replace_with_yanked);
    Vim::action(editor, cx, Vim::seekell_select_regex);
    Vim::action(editor, cx, Vim::seekell_keep_newest_selection);
    Vim::action(editor, cx, |vim, _: &SeekellDuplicateBelow, window, cx| {
        let times = Vim::take_count(cx);
        vim.seekell_duplicate_selections_below(times, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellDuplicateAbove, window, cx| {
        let times = Vim::take_count(cx);
        vim.seekell_duplicate_selections_above(times, window, cx);
    });
    Vim::action(editor, cx, Vim::seekell_substitute);
    Vim::action(editor, cx, Vim::seekell_substitute_no_yank);
    Vim::action(editor, cx, Vim::seekell_jump_to_word);
    Vim::action(editor, cx, Vim::seekell_select_next);
    Vim::action(editor, cx, Vim::seekell_select_previous);
    Vim::action(editor, cx, Vim::seekell_trim_selections);
    Vim::action(editor, cx, |vim, _: &PushSeekellSurroundAdd, window, cx| {
        vim.clear_operator(window, cx);
        vim.push_operator(Operator::SeekellSurroundAdd, window, cx);
    });
    Vim::action(
        editor,
        cx,
        |vim, _: &PushSeekellSurroundReplace, window, cx| {
            vim.clear_operator(window, cx);
            vim.push_operator(
                Operator::SeekellSurroundReplace {
                    replaced_char: None,
                },
                window,
                cx,
            );
        },
    );
    Vim::action(
        editor,
        cx,
        |vim, _: &PushSeekellSurroundDelete, window, cx| {
            vim.clear_operator(window, cx);
            vim.push_operator(Operator::SeekellSurroundDelete, window, cx);
        },
    );
}

/// Returns column 0 of the document's first line, imitating `gg` in Seekell.
///
/// With a count, Seekell treats it as a (1-based) line number, so a count of `n`
/// targets buffer row `n - 1`, clamped to the last line.
fn start_of_document(map: &DisplaySnapshot, times: Option<usize>) -> DisplayPoint {
    let buffer_row = match times {
        None => 0,
        Some(times) => (times.saturating_sub(1) as u32).min(map.max_row().0),
    };
    map.point_to_display_point(Point::new(buffer_row, 0), Bias::Left)
}

/// Returns column 0 of the document's last line, imitating `ge` in Seekell.
///
/// Seekell ignores any count for `ge`, so it is not taken here.
fn end_of_document(map: &DisplaySnapshot) -> DisplayPoint {
    map.point_to_display_point(Point::new(map.max_row().0, 0), Bias::Left)
}

impl Vim {
    pub fn seekell_normal_motion(
        &mut self,
        motion: Motion,
        times: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.seekell_move_cursor(motion, times, window, cx);
    }

    pub fn seekell_select_motion(
        &mut self,
        motion: Motion,
        times: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            let text_layout_details = editor.text_layout_details(window, cx);
            editor.change_selections(Default::default(), window, cx, |s| {
                if let Motion::ZedSearchResult { new_selections, .. } = &motion {
                    s.select_anchor_ranges(new_selections.clone());
                    return;
                };

                s.move_with(&mut |map, selection| {
                    let was_reversed = selection.reversed;
                    let mut current_head = selection.head();

                    // our motions assume the current character is after the cursor,
                    // but in (forward) visual mode the current character is just
                    // before the end of the selection.
                    if !selection.reversed && !selection.is_empty() {
                        current_head = movement::left(map, selection.end)
                    }

                    let (new_head, goal) = match motion {
                        Motion::StartOfDocument => {
                            (start_of_document(map, times), SelectionGoal::None)
                        }
                        Motion::EndOfDocument => (end_of_document(map), SelectionGoal::None),
                        // EndOfLine positions after the last character, but in
                        // seekell visual mode we want the selection to end ON the
                        // last character. Adjust left here so the subsequent
                        // right-expansion (below) includes the last char without
                        // spilling into the newline.
                        Motion::EndOfLine { .. } => {
                            let (point, goal) = motion
                                .move_point(
                                    map,
                                    current_head,
                                    selection.goal,
                                    times,
                                    &text_layout_details,
                                )
                                .unwrap_or((current_head, selection.goal));
                            (movement::saturating_left(map, point), goal)
                        }
                        // Going to next word start is special cased
                        // since Vim differs from Seekell in that motion
                        // Vim: `w` goes to the first character of a word
                        // Seekell: `w` goes to the character before a word
                        Motion::NextWordStart { ignore_punctuation } => {
                            let mut head = movement::right(map, current_head);
                            let classifier =
                                map.buffer_snapshot().char_classifier_at(head.to_point(map));
                            for _ in 0..times.unwrap_or(1) {
                                let (_, new_head) =
                                    movement::find_boundary_trail(map, head, &mut |left, right| {
                                        Self::seekell_is_boundary_right(ignore_punctuation)(
                                            left,
                                            right,
                                            &classifier,
                                        )
                                    });
                                head = new_head;
                            }
                            head = movement::left(map, head);
                            (head, SelectionGoal::None)
                        }
                        _ => motion
                            .move_point(
                                map,
                                current_head,
                                selection.goal,
                                times,
                                &text_layout_details,
                            )
                            .unwrap_or((current_head, selection.goal)),
                    };

                    selection.set_head(new_head, goal);

                    // ensure the current character is included in the selection.
                    if !selection.reversed {
                        let next_point = movement::right(map, selection.end);

                        selection.end = next_point;
                    }

                    // vim always ensures the anchor character stays selected.
                    // if our selection has reversed, we need to move the opposite end
                    // to ensure the anchor is still selected.
                    if was_reversed && !selection.reversed {
                        selection.start = movement::left(map, selection.start);
                    } else if !was_reversed && selection.reversed {
                        selection.end = movement::right(map, selection.end);
                    }
                })
            });
        });
    }

    /// Updates all selections based on where the cursors are.
    fn seekell_new_selections(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: &mut dyn FnMut(
            // the start of the cursor
            DisplayPoint,
            &DisplaySnapshot,
        ) -> Option<(DisplayPoint, DisplayPoint)>,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let cursor_start = if selection.reversed || selection.is_empty() {
                        selection.head()
                    } else {
                        movement::left(map, selection.head())
                    };
                    let Some((head, tail)) = change(cursor_start, map) else {
                        return;
                    };

                    selection.set_head_tail(head, tail, SelectionGoal::None);
                });
            });
        });
    }

    fn seekell_find_range_forward(
        &mut self,
        times: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
        is_boundary: &mut dyn FnMut(char, char, &CharClassifier) -> bool,
    ) {
        let times = times.unwrap_or(1);
        self.seekell_new_selections(window, cx, &mut |cursor, map| {
            let mut head = movement::right(map, cursor);
            let mut tail = cursor;
            let classifier = map.buffer_snapshot().char_classifier_at(head.to_point(map));
            if head == map.max_point() {
                return None;
            }
            for _ in 0..times {
                let (maybe_next_tail, next_head) =
                    movement::find_boundary_trail(map, head, &mut |left, right| {
                        is_boundary(left, right, &classifier)
                    });

                if next_head == head && maybe_next_tail.unwrap_or(next_head) == tail {
                    break;
                }

                head = next_head;
                if let Some(next_tail) = maybe_next_tail {
                    tail = next_tail;
                }
            }
            Some((head, tail))
        });
    }

    fn seekell_find_range_backward(
        &mut self,
        times: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
        is_boundary: &mut dyn FnMut(char, char, &CharClassifier) -> bool,
    ) {
        let times = times.unwrap_or(1);
        self.seekell_new_selections(window, cx, &mut |cursor, map| {
            let mut head = cursor;
            // The original cursor was one character wide,
            // but the search starts from the left side of it,
            // so to include that space the selection must end one character to the right.
            let mut tail = movement::right(map, cursor);
            let classifier = map.buffer_snapshot().char_classifier_at(head.to_point(map));
            if head == DisplayPoint::zero() {
                return None;
            }
            for _ in 0..times {
                let (maybe_next_tail, next_head) =
                    movement::find_preceding_boundary_trail(map, head, &mut |left, right| {
                        is_boundary(left, right, &classifier)
                    });

                if next_head == head && maybe_next_tail.unwrap_or(next_head) == tail {
                    break;
                }

                head = next_head;
                if let Some(next_tail) = maybe_next_tail {
                    tail = next_tail;
                }
            }
            Some((head, tail))
        });
    }

    pub fn seekell_move_and_collapse(
        &mut self,
        motion: Motion,
        times: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            let text_layout_details = editor.text_layout_details(window, cx);
            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let goal = selection.goal;
                    let cursor = if selection.is_empty() || selection.reversed {
                        selection.head()
                    } else {
                        movement::left(map, selection.head())
                    };

                    let (point, goal) = motion
                        .move_point(map, cursor, selection.goal, times, &text_layout_details)
                        .unwrap_or((cursor, goal));

                    selection.collapse_to(point, goal)
                })
            });
        });
    }

    fn seekell_is_boundary_right(
        ignore_punctuation: bool,
    ) -> impl FnMut(char, char, &CharClassifier) -> bool {
        move |left, right, classifier| {
            let left_kind = classifier.kind_with(left, ignore_punctuation);
            let right_kind = classifier.kind_with(right, ignore_punctuation);
            let at_newline = (left == '\n') ^ (right == '\n');

            (left_kind != right_kind && right_kind != CharKind::Whitespace) || at_newline
        }
    }

    fn seekell_is_boundary_left(
        ignore_punctuation: bool,
    ) -> impl FnMut(char, char, &CharClassifier) -> bool {
        move |left, right, classifier| {
            let left_kind = classifier.kind_with(left, ignore_punctuation);
            let right_kind = classifier.kind_with(right, ignore_punctuation);
            let at_newline = (left == '\n') ^ (right == '\n');

            (left_kind != right_kind && left_kind != CharKind::Whitespace) || at_newline
        }
    }

    /// When `reversed` is true (used with `seekell_find_range_backward`), the
    /// `left` and `right` characters are yielded in reverse text order, so the
    /// camelCase transition check must be flipped accordingly.
    fn seekell_subword_boundary_start(
        ignore_punctuation: bool,
        reversed: bool,
    ) -> impl FnMut(char, char, &CharClassifier) -> bool {
        move |left, right, classifier| {
            let left_kind = classifier.kind_with(left, ignore_punctuation);
            let right_kind = classifier.kind_with(right, ignore_punctuation);
            let at_newline = (left == '\n') ^ (right == '\n');
            let is_separator = |c: char| "_$=".contains(c);

            let is_word = left_kind != right_kind && right_kind != CharKind::Whitespace;
            let is_subword = (is_separator(left) && !is_separator(right))
                || if reversed {
                    right.is_lowercase() && left.is_uppercase()
                } else {
                    left.is_lowercase() && right.is_uppercase()
                };

            is_word || (is_subword && !right.is_whitespace()) || at_newline
        }
    }

    /// When `reversed` is true (used with `seekell_find_range_backward`), the
    /// `left` and `right` characters are yielded in reverse text order, so the
    /// camelCase transition check must be flipped accordingly.
    fn seekell_subword_boundary_end(
        ignore_punctuation: bool,
        reversed: bool,
    ) -> impl FnMut(char, char, &CharClassifier) -> bool {
        move |left, right, classifier| {
            let left_kind = classifier.kind_with(left, ignore_punctuation);
            let right_kind = classifier.kind_with(right, ignore_punctuation);
            let at_newline = (left == '\n') ^ (right == '\n');
            let is_separator = |c: char| "_$=".contains(c);

            let is_word = left_kind != right_kind && left_kind != CharKind::Whitespace;
            let is_subword = (!is_separator(left) && is_separator(right))
                || if reversed {
                    right.is_lowercase() && left.is_uppercase()
                } else {
                    left.is_lowercase() && right.is_uppercase()
                };

            is_word || (is_subword && !left.is_whitespace()) || at_newline
        }
    }

    pub fn seekell_move_cursor(
        &mut self,
        motion: Motion,
        times: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match motion {
            Motion::NextWordStart { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_is_boundary_right(ignore_punctuation);
                self.seekell_find_range_forward(times, window, cx, &mut is_boundary)
            }
            Motion::NextWordEnd { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_is_boundary_left(ignore_punctuation);
                self.seekell_find_range_forward(times, window, cx, &mut is_boundary)
            }
            Motion::PreviousWordStart { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_is_boundary_left(ignore_punctuation);
                self.seekell_find_range_backward(times, window, cx, &mut is_boundary)
            }
            Motion::PreviousWordEnd { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_is_boundary_right(ignore_punctuation);
                self.seekell_find_range_backward(times, window, cx, &mut is_boundary)
            }
            // The subword motions implementation is based off of the same
            // commands present in Seekell itself, namely:
            //
            // * `move_next_sub_word_start`
            // * `move_next_sub_word_end`
            // * `move_prev_sub_word_start`
            // * `move_prev_sub_word_end`
            Motion::NextSubwordStart { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_subword_boundary_start(ignore_punctuation, false);
                self.seekell_find_range_forward(times, window, cx, &mut is_boundary)
            }
            Motion::NextSubwordEnd { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_subword_boundary_end(ignore_punctuation, false);
                self.seekell_find_range_forward(times, window, cx, &mut is_boundary)
            }
            Motion::PreviousSubwordStart { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_subword_boundary_end(ignore_punctuation, true);
                self.seekell_find_range_backward(times, window, cx, &mut is_boundary)
            }
            Motion::PreviousSubwordEnd { ignore_punctuation } => {
                let mut is_boundary = Self::seekell_subword_boundary_start(ignore_punctuation, true);
                self.seekell_find_range_backward(times, window, cx, &mut is_boundary)
            }
            Motion::StartOfDocument => {
                self.update_editor(cx, |_, editor, cx| {
                    editor.change_selections(Default::default(), window, cx, |s| {
                        s.move_with(&mut |map, selection| {
                            selection
                                .collapse_to(start_of_document(map, times), SelectionGoal::None)
                        })
                    });
                });
            }
            Motion::EndOfDocument => {
                self.update_editor(cx, |_, editor, cx| {
                    editor.change_selections(Default::default(), window, cx, |s| {
                        s.move_with(&mut |map, selection| {
                            selection.collapse_to(end_of_document(map), SelectionGoal::None)
                        })
                    });
                });
            }
            Motion::EndOfLine { .. } => {
                // In Seekell mode, EndOfLine should position cursor ON the last character,
                // not after it. We therefore need special handling for it.
                self.update_editor(cx, |_, editor, cx| {
                    let text_layout_details = editor.text_layout_details(window, cx);
                    editor.change_selections(Default::default(), window, cx, |s| {
                        s.move_with(&mut |map, selection| {
                            let goal = selection.goal;
                            let cursor = if selection.is_empty() || selection.reversed {
                                selection.head()
                            } else {
                                movement::left(map, selection.head())
                            };

                            let (point, _goal) = motion
                                .move_point(map, cursor, goal, times, &text_layout_details)
                                .unwrap_or((cursor, goal));

                            // Move left by one character to position on the last character
                            let adjusted_point = movement::saturating_left(map, point);
                            selection.collapse_to(adjusted_point, SelectionGoal::None)
                        })
                    });
                });
            }
            Motion::FindForward {
                before,
                char,
                mode,
                smartcase,
            } => {
                self.seekell_new_selections(window, cx, &mut |cursor, map| {
                    let start = cursor;
                    let mut last_boundary = start;
                    for _ in 0..times.unwrap_or(1) {
                        last_boundary = movement::find_boundary(
                            map,
                            movement::right(map, last_boundary),
                            mode,
                            &mut |left, right| {
                                let current_char = if before { right } else { left };
                                motion::is_character_match(char, current_char, smartcase)
                            },
                        );
                    }
                    Some((last_boundary, start))
                });
            }
            Motion::FindBackward {
                after,
                char,
                mode,
                smartcase,
            } => {
                self.seekell_new_selections(window, cx, &mut |cursor, map| {
                    let start = cursor;
                    let mut last_boundary = start;
                    for _ in 0..times.unwrap_or(1) {
                        last_boundary = movement::find_preceding_boundary_display_point(
                            map,
                            last_boundary,
                            mode,
                            &mut |left, right| {
                                let current_char = if after { left } else { right };
                                motion::is_character_match(char, current_char, smartcase)
                            },
                        );
                    }
                    // The original cursor was one character wide,
                    // but the search started from the left side of it,
                    // so to include that space the selection must end one character to the right.
                    Some((last_boundary, movement::right(map, start)))
                });
            }
            _ => self.seekell_move_and_collapse(motion, times, window, cx),
        }
    }

    pub fn seekell_yank(&mut self, _: &SeekellYank, window: &mut Window, cx: &mut Context<Self>) {
        self.update_editor(cx, |vim, editor, cx| {
            let has_selection = editor
                .selections
                .all_adjusted(&editor.display_snapshot(cx))
                .iter()
                .any(|selection| !selection.is_empty());

            if !has_selection {
                // If no selection, expand to current character (like 'v' does)
                editor.change_selections(Default::default(), window, cx, |s| {
                    s.move_with(&mut |map, selection| {
                        let head = selection.head();
                        let new_head = movement::saturating_right(map, head);
                        selection.set_tail(head, SelectionGoal::None);
                        selection.set_head(new_head, SelectionGoal::None);
                    });
                });
                vim.yank_selections_content(
                    editor,
                    crate::motion::MotionKind::Exclusive,
                    window,
                    cx,
                );
                editor.change_selections(Default::default(), window, cx, |s| {
                    s.move_with(&mut |_map, selection| {
                        selection.collapse_to(selection.start, SelectionGoal::None);
                    });
                });
            } else {
                // Yank the selection(s)
                vim.yank_selections_content(
                    editor,
                    crate::motion::MotionKind::Exclusive,
                    window,
                    cx,
                );
            }
        });

        // Drop back to normal mode after yanking
        self.switch_mode(Mode::SeekellNormal, true, window, cx);
    }

    fn seekell_insert(&mut self, _: &SeekellInsert, window: &mut Window, cx: &mut Context<Self>) {
        self.start_recording(cx);
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |_map, selection| {
                    // In seekell normal mode, move cursor to start of selection and collapse
                    if !selection.is_empty() {
                        selection.collapse_to(selection.start, SelectionGoal::None);
                    }
                });
            });
        });
        self.switch_mode(Mode::Insert, false, window, cx);
    }

    fn seekell_select_regex(
        &mut self,
        _: &SeekellSelectRegex,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Vim::take_forced_motion(cx);
        let Some(pane) = self.pane(window, cx) else {
            return;
        };
        let prior_selections = self.editor_selections(window, cx);
        pane.update(cx, |pane, cx| {
            if let Some(search_bar) = pane.toolbar().read(cx).item_of_type::<BufferSearchBar>() {
                search_bar.update(cx, |search_bar, cx| {
                    if !search_bar.show(window, cx) {
                        return;
                    }

                    search_bar.select_query(window, cx);
                    cx.focus_self(window);

                    search_bar.set_replacement(None, cx);
                    let mut options = SearchOptions::NONE;
                    options |= SearchOptions::REGEX;
                    if EditorSettings::get_global(cx).search.case_sensitive {
                        options |= SearchOptions::CASE_SENSITIVE;
                    }
                    search_bar.set_search_options(options, cx);
                    if let Some(search) = search_bar.set_search_within_selection(
                        Some(FilteredSearchRange::Selection),
                        window,
                        cx,
                    ) {
                        cx.spawn_in(window, async move |search_bar, cx| {
                            if search.await.is_ok() {
                                search_bar.update_in(cx, |search_bar, window, cx| {
                                    search_bar.activate_current_match(window, cx)
                                })
                            } else {
                                Ok(())
                            }
                        })
                        .detach_and_log_err(cx);
                    }
                    self.search = SearchState {
                        direction: searchable::Direction::Next,
                        count: 1,
                        cmd_f_search: false,
                        prior_selections,
                        prior_operator: self.operator_stack.last().cloned(),
                        prior_mode: self.mode,
                        helix_select: false,
                        seekell_select: true,
                        _dismiss_subscription: None,
                    }
                });
            }
        });
        self.start_recording(cx);
    }

    fn seekell_append(&mut self, _: &SeekellAppend, window: &mut Window, cx: &mut Context<Self>) {
        self.start_recording(cx);
        self.switch_mode(Mode::Insert, false, window, cx);
        self.update_editor(cx, |vim, editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let selections_before_append = editor
                .selections
                .all_anchors(&snapshot)
                .iter()
                .map(|selection| selection.tail()..selection.head())
                .collect();

            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let point = if selection.is_empty() {
                        right(map, selection.head(), 1)
                    } else {
                        selection.end
                    };
                    selection.collapse_to(point, SelectionGoal::None);
                });
            });

            let snapshot = editor.display_snapshot(cx);
            let cursors_after_append = editor
                .selections
                .all_anchors(&snapshot)
                .iter()
                .map(|selection| selection.range())
                .collect();
            vim.seekell_append_state = Some(SeekellAppendState {
                selections_before_append,
                cursors_after_append,
            });
        });
    }

    /// Seekell-specific implementation of `shift-a` that accounts for Seekell's
    /// selection model, where selecting a line with `x` creates a selection
    /// from column 0 of the current row to column 0 of the next row, so the
    /// default [`vim::normal::InsertEndOfLine`] would move the cursor to the
    /// end of the wrong line.
    fn seekell_insert_end_of_line(
        &mut self,
        _: &SeekellInsertEndOfLine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_recording(cx);
        self.switch_mode(Mode::Insert, false, window, cx);
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let cursor = if !selection.is_empty() && !selection.reversed {
                        movement::left(map, selection.head())
                    } else {
                        selection.head()
                    };
                    selection
                        .collapse_to(motion::next_line_end(map, cursor, 1), SelectionGoal::None);
                });
            });
        });
    }

    /// Replace each selection with the contents of the default
    /// register (or an explicitly selected register)
    pub fn seekell_replace_with_yanked(
        &mut self,
        _: &SeekellReplaceWithYanked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.record_current_action(cx);
        self.update_editor(cx, |vim, editor, cx| {
            if editor.read_only(cx) {
                return;
            }
            let selected_register = vim.selected_register.take();
            let Some(register) = Vim::update_globals(cx, |globals, cx| {
                globals.read_register(selected_register, Some(editor), cx)
            })
            .filter(|reg| !reg.text.is_empty()) else {
                return;
            };

            editor.transact(window, cx, |editor, window, cx| {
                editor.set_clip_at_line_ends(false, cx);
                let display_map = editor.display_snapshot(cx);
                let selections = editor.selections.all_adjusted(&display_map);
                let replacement_texts = paste::replacement_texts(register, selections.len());

                let snapshot = display_map.buffer_snapshot();
                let mut edits = Vec::with_capacity(selections.len());
                let mut new_anchors = Vec::with_capacity(selections.len());
                for (selection, mut text) in selections.iter().zip(replacement_texts) {
                    LineEnding::normalize(&mut text);
                    let mut range = selection.start..selection.end;
                    if range.is_empty() {
                        range.end = movement::saturating_right(
                            &display_map,
                            range.end.to_display_point(&display_map),
                        )
                        .to_point(&display_map);
                    }
                    new_anchors.push((snapshot.anchor_before(range.start), text.len()));
                    edits.push((range, text));
                }
                editor.edit(edits, cx);

                let snapshot = editor.buffer().read(cx).snapshot(cx);
                editor.change_selections(Default::default(), window, cx, |s| {
                    s.select_ranges(new_anchors.into_iter().map(|(anchor, length)| {
                        let start = anchor.to_offset(&snapshot);
                        start..start + length
                    }));
                });
            });
        });
        self.switch_mode(Mode::SeekellNormal, true, window, cx);
    }

    pub fn seekell_replace(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.update_editor(cx, |_, editor, cx| {
            editor.transact(window, cx, |editor, window, cx| {
                let display_map = editor.display_snapshot(cx);
                let selections = editor.selections.all_display(&display_map);

                let mut edits = Vec::new();
                let mut selection_info = Vec::new();
                for selection in &selections {
                    let mut range = selection.range();
                    let was_empty = range.is_empty();
                    let was_reversed = selection.reversed;

                    if was_empty {
                        range.end = movement::saturating_right(&display_map, range.start);
                    }

                    let byte_range = range.start.to_offset(&display_map, Bias::Left)
                        ..range.end.to_offset(&display_map, Bias::Left);

                    let snapshot = display_map.buffer_snapshot();
                    let grapheme_count = snapshot.grapheme_count_for_range(&byte_range);
                    let anchor = snapshot.anchor_before(byte_range.start);
                    let mut replacement_len = 0;

                    if !byte_range.is_empty() {
                        let mut replacement_text = text.repeat(grapheme_count);
                        LineEnding::normalize(&mut replacement_text);
                        replacement_len = replacement_text.len();
                        edits.push((byte_range, replacement_text));
                    }

                    selection_info.push((anchor, replacement_len, was_empty, was_reversed));
                }

                editor.edit(edits, cx);

                // Restore selections based on original info
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let ranges: Vec<_> = selection_info
                    .into_iter()
                    .map(|(start_anchor, replacement_len, was_empty, was_reversed)| {
                        let start_point = start_anchor.to_point(&snapshot);
                        if was_empty {
                            start_point..start_point
                        } else {
                            let end_offset = start_anchor.to_offset(&snapshot) + replacement_len;
                            let end_point = snapshot.offset_to_point(end_offset);
                            if was_reversed {
                                end_point..start_point
                            } else {
                                start_point..end_point
                            }
                        }
                    })
                    .collect();

                editor.change_selections(SelectionEffects::no_scroll(), window, cx, |s| {
                    s.select_ranges(ranges);
                });
            });
        });
        self.switch_mode(Mode::SeekellNormal, true, window, cx);
    }

    pub fn seekell_goto_last_modification(
        &mut self,
        _: &SeekellGotoLastModification,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump(".".into(), false, false, window, cx);
    }

    pub fn seekell_goto_line(
        &mut self,
        _: &SeekellGotoLine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(line_number) = Vim::take_count(cx) {
            self.seekell_move_cursor(Motion::StartOfDocument, Some(line_number), window, cx);
        }
    }

    pub fn seekell_select_lines(
        &mut self,
        _: &SeekellSelectLine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = Vim::take_count(cx).unwrap_or(1);
        self.update_editor(cx, |_, editor, cx| {
            let display_map = editor.display_map.update(cx, |map, cx| map.snapshot(cx));
            let mut selections = editor.selections.all::<Point>(&display_map);
            let max_point = display_map.buffer_snapshot().max_point();
            let buffer_snapshot = &display_map.buffer_snapshot();

            for selection in &mut selections {
                // Start always goes to column 0 of the first selected line
                let start_row = selection.start.row;
                let current_end_row = selection.end.row;

                // Check if cursor is on empty line by checking first character
                let line_start_offset = buffer_snapshot.point_to_offset(Point::new(start_row, 0));
                let first_char = buffer_snapshot.chars_at(line_start_offset).next();
                let extra_line = if first_char == Some('\n') && selection.is_empty() {
                    1
                } else {
                    0
                };

                let end_row = current_end_row + count as u32 + extra_line;

                selection.start = Point::new(start_row, 0);
                selection.end = if end_row > max_point.row {
                    max_point
                } else {
                    Point::new(end_row, 0)
                };
                selection.reversed = false;
            }

            editor.change_selections(Default::default(), window, cx, |s| {
                s.select(selections);
            });
        });
    }

    fn seekell_keep_newest_selection(
        &mut self,
        _: &SeekellKeepNewestSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            let newest = editor
                .selections
                .newest::<MultiBufferOffset>(&editor.display_snapshot(cx));
            editor.change_selections(Default::default(), window, cx, |s| s.select(vec![newest]));
        });
    }

    fn seekell_trim_selections(
        &mut self,
        _: &SeekellTrimSelections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Vim::take_count(cx);
        Vim::take_forced_motion(cx);
        self.update_editor(cx, |_, editor, cx| {
            let display_snapshot = editor.display_snapshot(cx);
            let buffer = display_snapshot.buffer_snapshot();
            let selections = editor
                .selections
                .all::<MultiBufferOffset>(&display_snapshot);
            let mut trimmed = Vec::new();

            for selection in &selections {
                if selection.is_empty() {
                    continue;
                }
                let all_whitespace = buffer
                    .text_for_range(selection.start..selection.end)
                    .flat_map(|chunk| chunk.chars())
                    .all(|ch| ch.is_whitespace());
                if all_whitespace {
                    continue;
                }

                let mut new_start = selection.start;
                for ch in buffer.chars_at(selection.start) {
                    if !ch.is_whitespace() {
                        break;
                    }
                    new_start += ch.len_utf8();
                }

                let mut new_end = selection.end;
                for ch in buffer.reversed_chars_at(selection.end) {
                    if !ch.is_whitespace() {
                        break;
                    }
                    new_end -= ch.len_utf8();
                }

                let mut new_selection = *selection;
                new_selection.start = new_start;
                new_selection.end = new_end;
                trimmed.push(new_selection);
            }

            if !trimmed.is_empty() {
                editor.change_selections(Default::default(), window, cx, |s| {
                    s.select(trimmed);
                });
                return;
            }

            // All selections were empty or entirely whitespace. Match Seekell's
            // fallback: `collapse_selection` followed by `keep_primary_selection`.
            // Take the newest selection and collapse it to a one-char cursor at
            // the head (head - 1 for a forward, non-empty selection; head as-is
            // otherwise).
            let newest = editor
                .selections
                .newest::<MultiBufferOffset>(&display_snapshot);
            let head = if newest.reversed {
                newest.start
            } else {
                newest.end
            };
            let cursor_offset = if !newest.reversed && !newest.is_empty() {
                let mut p = head;
                if let Some(ch) = buffer.reversed_chars_at(head).next() {
                    p -= ch.len_utf8();
                }
                p
            } else {
                head
            };
            let mut collapsed = newest;
            collapsed.start = cursor_offset;
            collapsed.end = cursor_offset;
            editor.change_selections(Default::default(), window, cx, |s| {
                s.select(vec![collapsed]);
            });
        });
    }

    fn do_seekell_substitute(&mut self, yank: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.update_editor(cx, |vim, editor, cx| {
            editor.set_clip_at_line_ends(false, cx);
            editor.transact(window, cx, |editor, window, cx| {
                editor.change_selections(SelectionEffects::no_scroll(), window, cx, |s| {
                    s.move_with(&mut |map, selection| {
                        if selection.start == selection.end {
                            selection.end = movement::right(map, selection.end);
                        }

                        // If the selection starts and ends on a newline, we exclude the last one.
                        if !selection.is_empty()
                            && selection.start.column() == 0
                            && selection.end.column() == 0
                        {
                            selection.end = movement::left(map, selection.end);
                        }
                    })
                });
                if yank {
                    vim.copy_selections_content(editor, MotionKind::Exclusive, window, cx);
                }
                let selections = editor
                    .selections
                    .all::<Point>(&editor.display_snapshot(cx))
                    .into_iter();
                let edits = selections.map(|selection| (selection.start..selection.end, ""));
                editor.edit(edits, cx);
            });
        });
        self.switch_mode(Mode::Insert, true, window, cx);
    }

    fn seekell_substitute(
        &mut self,
        _: &SeekellSubstitute,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.do_seekell_substitute(true, window, cx);
    }

    fn seekell_substitute_no_yank(
        &mut self,
        _: &SeekellSubstituteNoYank,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.do_seekell_substitute(false, window, cx);
    }

    fn seekell_select_next(
        &mut self,
        _: &SeekellSelectNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.do_seekell_select(Direction::Next, window, cx);
    }

    fn seekell_select_previous(
        &mut self,
        _: &SeekellSelectPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.do_seekell_select(Direction::Prev, window, cx);
    }

    fn do_seekell_select(
        &mut self,
        direction: searchable::Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.pane(window, cx) else {
            return;
        };
        let count = Vim::take_count(cx).unwrap_or(1);
        Vim::take_forced_motion(cx);
        let prior_selections = self.editor_selections(window, cx);

        let success = pane.update(cx, |pane, cx| {
            let Some(search_bar) = pane.toolbar().read(cx).item_of_type::<BufferSearchBar>() else {
                return false;
            };
            search_bar.update(cx, |search_bar, cx| {
                if !search_bar.has_active_match() || !search_bar.show(window, cx) {
                    return false;
                }
                search_bar.select_match(direction, count, window, cx);
                true
            })
        });

        if !success {
            return;
        }
        if self.mode == Mode::SeekellSelect {
            self.update_editor(cx, |_vim, editor, cx| {
                let snapshot = editor.snapshot(window, cx);
                editor.change_selections(SelectionEffects::default(), window, cx, |s| {
                    let buffer = snapshot.buffer_snapshot();

                    s.select_ranges(
                        prior_selections
                            .iter()
                            .cloned()
                            .chain(s.all_anchors(&snapshot).iter().map(|s| s.range()))
                            .map(|range| {
                                let start = range.start.to_offset(buffer);
                                let end = range.end.to_offset(buffer);
                                start..end
                            }),
                    );
                })
            });
        }
    }

    pub fn seekell_jump_to_word(
        &mut self,
        _: &SeekellJumpToWord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let behaviour = match self.mode {
            // Vim normal mode treats jump-to-word as a cursor motion, while Seekell
            // normal mode treats the cursor as a single-character selection.
            Mode::Normal => SeekellJumpBehaviour::MoveToWordStart,
            // Vim visual mode extends like a motion, so the cursor stops at the
            // same word boundary as normal mode instead of selecting the word.
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => {
                SeekellJumpBehaviour::ExtendToWordStart
            }
            Mode::SeekellSelect => SeekellJumpBehaviour::Extend,
            _ => SeekellJumpBehaviour::Move,
        };
        self.start_seekell_jump(behaviour, window, cx);
    }

    fn start_seekell_jump(
        &mut self,
        behaviour: SeekellJumpBehaviour,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let allow_targets_in_selection = self.mode.has_selection();
        let Some(data) = self.collect_seekell_jump_data(allow_targets_in_selection, window, cx)
        else {
            return;
        };

        if data.labels.is_empty() {
            self.clear_seekell_jump_ui(window, cx);
            return;
        }

        if !self.apply_seekell_jump_ui(data.overlays, window, cx) {
            return;
        }

        self.push_operator(
            Operator::SeekellJump {
                behaviour,
                first_char: None,
                labels: data.labels,
            },
            window,
            cx,
        );
    }

    fn collect_seekell_jump_data(
        &mut self,
        allow_targets_in_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SeekellJumpUiData> {
        self.update_editor(cx, |_, editor, cx| {
            let snapshot = editor.snapshot(window, cx);
            let display_snapshot = &snapshot.display_snapshot;
            let buffer_snapshot = display_snapshot.buffer_snapshot();
            let visible_range = Self::seekell_visible_jump_range(editor, &snapshot, display_snapshot, cx);
            let start_offset = buffer_snapshot.point_to_offset(visible_range.start);
            let end_offset = buffer_snapshot.point_to_offset(visible_range.end);

            let selections = editor.selections.all::<Point>(&display_snapshot);
            let skip_data = Self::seekell_selection_skip_offsets(
                buffer_snapshot,
                &selections,
                allow_targets_in_selection,
            );

            // Get the primary cursor position for alternating forward/backward labeling
            let cursor_offset = selections
                .first()
                .map(|s| buffer_snapshot.point_to_offset(s.head()))
                .unwrap_or(start_offset);

            let style = editor.style(cx);
            let font = style.text.font();
            let font_size = style.text.font_size.to_pixels(window.rem_size());
            let label_color = cx.theme().colors().vim_seekell_jump_label_foreground;

            Self::build_seekell_jump_ui_data(
                buffer_snapshot,
                start_offset,
                end_offset,
                cursor_offset,
                label_color,
                &skip_data,
                window.text_system(),
                font,
                font_size,
            )
        })
    }

    fn seekell_visible_jump_range(
        editor: &Editor,
        snapshot: &editor::EditorSnapshot,
        display_snapshot: &DisplaySnapshot,
        cx: &App,
    ) -> Range<Point> {
        let visible_range = editor.multi_buffer_visible_range(display_snapshot, cx);
        if editor.visible_line_count().is_some() || visible_range.start != visible_range.end {
            return visible_range;
        }

        let scroll_position = snapshot.scroll_position();
        let top_row = scroll_position.y.floor().max(0.0) as u32;
        let visible_rows = display_snapshot
            .max_point()
            .row()
            .0
            .saturating_sub(top_row)
            .saturating_add(1);
        let start_display_point = DisplayPoint::new(DisplayRow(top_row), 0);
        let end_display_point =
            DisplayPoint::new(DisplayRow(top_row.saturating_add(visible_rows)), 0);

        display_snapshot.display_point_to_point(start_display_point, Bias::Left)
            ..display_snapshot.display_point_to_point(end_display_point, Bias::Right)
    }

    fn build_seekell_jump_ui_data(
        buffer: &MultiBufferSnapshot,
        start_offset: MultiBufferOffset,
        end_offset: MultiBufferOffset,
        cursor_offset: MultiBufferOffset,
        label_color: Hsla,
        skip_data: &SeekellJumpSkipData,
        text_system: &WindowTextSystem,
        font: Font,
        font_size: Pixels,
    ) -> SeekellJumpUiData {
        if start_offset >= end_offset {
            return SeekellJumpUiData::default();
        }

        // First pass: collect all word candidates without assigning labels
        let candidates = Self::seekell_collect_jump_candidates(buffer, start_offset, end_offset, skip_data);

        if candidates.is_empty() {
            return SeekellJumpUiData::default();
        }

        let ordered_candidates = Self::seekell_order_jump_candidates(candidates, cursor_offset);

        // Now assign labels and build UI data
        let mut labels = Vec::with_capacity(ordered_candidates.len());
        let mut overlays = Vec::with_capacity(ordered_candidates.len());

        let width_of = |text: &str| -> Pixels {
            if text.is_empty() {
                return px(0.0);
            }

            let run = gpui::TextRun {
                len: text.len(),
                font: font.clone(),
                color: Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };

            text_system.layout_line(text, font_size, &[run], None).width
        };

        let is_monospace = Self::seekell_is_monospace_jump_font(text_system, &font, font_size);

        for (label_index, candidate) in ordered_candidates.into_iter().enumerate() {
            let start_anchor = buffer.anchor_after(candidate.word_start);
            let end_anchor = buffer.anchor_after(candidate.word_end);
            let label = Self::seekell_jump_label_for_index(label_index);
            let label_text = label.iter().collect::<String>();
            // Monospace fonts: the label always matches the width of the first two characters,
            // so no per-word measurement is needed.
            // Proportional fonts: a label like "mw" can be wider than a short word like "if",
            // so we hide enough of the word (and possibly trailing whitespace) to make room,
            // or shift the label left into preceding whitespace.
            let fit = if is_monospace {
                JumpLabelFit::monospace(candidate.first_two_end)
            } else {
                let label_width = width_of(&label_text);
                Self::seekell_fit_proportional_jump_label(
                    buffer,
                    &candidate,
                    end_offset,
                    label_width,
                    &width_of,
                )
            };

            let hide_end_anchor = buffer.anchor_after(fit.hide_end_offset);

            labels.push(SeekellJumpLabel {
                label,
                range: start_anchor..end_anchor,
            });

            overlays.push(NavigationTargetOverlay {
                target_range: start_anchor..end_anchor,
                label: NavigationOverlayLabel {
                    text: label_text.into(),
                    text_color: label_color,
                    x_offset: -fit.left_shift,
                    scale_factor: fit.scale_factor,
                },
                covered_text_range: Some(start_anchor..hide_end_anchor),
            });
        }

        SeekellJumpUiData { labels, overlays }
    }

    fn seekell_collect_jump_candidates(
        buffer: &MultiBufferSnapshot,
        start_offset: MultiBufferOffset,
        end_offset: MultiBufferOffset,
        skip_data: &SeekellJumpSkipData,
    ) -> Vec<JumpCandidate> {
        let mut candidates = Vec::new();

        let mut offset = start_offset;
        let mut in_word = false;
        let mut word_start = start_offset;
        let mut first_two_end = start_offset;
        let mut char_count = 0;

        for chunk in buffer.text_for_range(start_offset..end_offset) {
            for (idx, ch) in chunk.char_indices() {
                let absolute = offset + idx;
                let is_word = is_jump_word_char(ch);
                if is_word {
                    if !in_word {
                        in_word = true;
                        word_start = absolute;
                        char_count = 0;
                    }
                    if char_count == 1 {
                        first_two_end = absolute + ch.len_utf8();
                    }
                    char_count += 1;
                }

                if !is_word && in_word {
                    if char_count >= 2
                        && !Self::seekell_should_skip_jump_candidate(word_start, absolute, skip_data)
                    {
                        candidates.push(JumpCandidate {
                            word_start,
                            word_end: absolute,
                            first_two_end,
                        });
                    }
                    in_word = false;
                }
            }
            offset += chunk.len();
        }

        // Handle word at end of buffer
        if in_word
            && char_count >= 2
            && !Self::seekell_should_skip_jump_candidate(word_start, end_offset, skip_data)
        {
            candidates.push(JumpCandidate {
                word_start,
                word_end: end_offset,
                first_two_end,
            });
        }

        candidates
    }

    fn seekell_selection_skip_offsets(
        buffer: &MultiBufferSnapshot,
        selections: &[Selection<Point>],
        allow_targets_in_selection: bool,
    ) -> SeekellJumpSkipData {
        let mut skip_points = Vec::with_capacity(selections.len());
        let mut skip_ranges = Vec::new();

        for selection in selections {
            let head_offset = buffer.point_to_offset(selection.head());
            skip_points.push(head_offset);

            if !allow_targets_in_selection && selection.start != selection.end {
                let mut start = buffer.point_to_offset(selection.start);
                let mut end = buffer.point_to_offset(selection.end);
                if start > end {
                    std::mem::swap(&mut start, &mut end);
                }
                skip_ranges.push(start..end);
            }
        }

        skip_points.sort_unstable();

        skip_ranges.sort_unstable_by_key(|range| range.start);
        let mut merged_ranges: Vec<Range<MultiBufferOffset>> =
            Vec::with_capacity(skip_ranges.len());
        for range in skip_ranges {
            if let Some(previous_range) = merged_ranges.last_mut()
                && range.start <= previous_range.end
            {
                previous_range.end = previous_range.end.max(range.end);
            } else {
                merged_ranges.push(range);
            }
        }

        SeekellJumpSkipData {
            points: skip_points,
            ranges: merged_ranges,
        }
    }

    fn seekell_should_skip_jump_candidate(
        word_start: MultiBufferOffset,
        word_end: MultiBufferOffset,
        skip_data: &SeekellJumpSkipData,
    ) -> bool {
        // word_end is exclusive, so points at the following delimiter should not skip the word.
        let point_index = skip_data
            .points
            .partition_point(|offset| *offset < word_start);
        if skip_data
            .points
            .get(point_index)
            .is_some_and(|offset| *offset < word_end)
        {
            return true;
        }

        let range_index = skip_data
            .ranges
            .partition_point(|range| range.end <= word_start);
        skip_data
            .ranges
            .get(range_index)
            .is_some_and(|range| range.start < word_end)
    }

    /// Interleave candidates so forward targets get even label indices (aa, ac, ae...)
    /// and backward targets get odd indices (ab, ad, af...), matching Seekell's algorithm.
    /// This keeps the earliest label assignments close to the cursor in both directions.
    fn seekell_order_jump_candidates(
        candidates: Vec<JumpCandidate>,
        cursor_offset: MultiBufferOffset,
    ) -> Vec<JumpCandidate> {
        let mut forward = Vec::with_capacity(candidates.len());
        let mut backward = Vec::new();

        for candidate in candidates {
            if candidate.word_start < cursor_offset {
                backward.push(candidate);
            } else {
                forward.push(candidate);
            }
        }

        backward.reverse();

        let mut ordered_candidates =
            Vec::with_capacity((forward.len() + backward.len()).min(SEEKELL_JUMP_LABEL_LIMIT));
        let mut forward_candidates = forward.into_iter();
        let mut backward_candidates = backward.into_iter();

        loop {
            let mut pushed_candidate = false;

            if ordered_candidates.len() < SEEKELL_JUMP_LABEL_LIMIT
                && let Some(candidate) = forward_candidates.next()
            {
                ordered_candidates.push(candidate);
                pushed_candidate = true;
            }

            if ordered_candidates.len() < SEEKELL_JUMP_LABEL_LIMIT
                && let Some(candidate) = backward_candidates.next()
            {
                ordered_candidates.push(candidate);
                pushed_candidate = true;
            }

            if !pushed_candidate {
                break;
            }
        }

        ordered_candidates
    }

    fn seekell_jump_label_for_index(index: usize) -> [char; 2] {
        [
            SEEKELL_JUMP_ALPHABET[index / SEEKELL_JUMP_ALPHABET.len()],
            SEEKELL_JUMP_ALPHABET[index % SEEKELL_JUMP_ALPHABET.len()],
        ]
    }

    fn seekell_is_monospace_jump_font(
        text_system: &WindowTextSystem,
        font: &Font,
        font_size: Pixels,
    ) -> bool {
        let font_id = text_system.resolve_font(font);
        let width_of_char = |ch| {
            text_system
                .advance(font_id, font_size, ch)
                .map(|size| size.width)
                .unwrap_or_else(|_| text_system.layout_width(font_id, font_size, ch))
        };

        let a = width_of_char('i');
        let b = width_of_char('w');
        let c = width_of_char('0');
        let d = width_of_char('1');
        let diff_1 = if a > b { a - b } else { b - a };
        let diff_2 = if c > d { c - d } else { d - c };
        diff_1 <= SEEKELL_JUMP_MONOSPACE_TOLERANCE && diff_2 <= SEEKELL_JUMP_MONOSPACE_TOLERANCE
    }

    /// Fit a jump label over a word in a proportional font.
    ///
    /// Prefer fitting within the word itself, using available whitespace to the left
    /// before consuming trailing whitespace after the word. If the label still cannot
    /// fit cleanly, allow a small amount of scaling.
    fn seekell_fit_proportional_jump_label<F: Fn(&str) -> Pixels>(
        buffer: &MultiBufferSnapshot,
        candidate: &JumpCandidate,
        end_offset: MultiBufferOffset,
        label_width: Pixels,
        width_of: &F,
    ) -> JumpLabelFit {
        let fit_budget = Self::seekell_jump_label_fit_budget(buffer, candidate, end_offset, width_of);

        let mut hidden_prefix = HiddenPrefixFitState::new(candidate.first_two_end);
        let min_label_scale = if fit_budget.preserve_full_scale {
            1.0
        } else {
            SEEKELL_JUMP_MIN_LABEL_SCALE
        };

        hidden_prefix.extend_to_fit(
            buffer,
            candidate.word_start,
            candidate.word_end,
            candidate.word_end,
            label_width,
            fit_budget.max_left_shift,
            min_label_scale,
            width_of,
        );

        if label_width > px(0.0)
            && hidden_prefix.needs_more_width(label_width, fit_budget.max_left_shift)
            && fit_budget.allowed_trailing_hide_end > candidate.word_end
        {
            hidden_prefix.extend_to_fit(
                buffer,
                candidate.word_end,
                fit_budget.allowed_trailing_hide_end,
                candidate.word_end,
                label_width,
                fit_budget.max_left_shift,
                min_label_scale,
                width_of,
            );
        }

        // Jump candidates always contain at least two word characters, and the initial
        // scan above always measures through that second character before we read the width.
        let hidden_width = hidden_prefix.hidden_width;

        let left_shift = if label_width > hidden_width {
            (label_width - hidden_width).min(fit_budget.max_left_shift)
        } else {
            px(0.0)
        };

        let scale_factor = if label_width > px(0.0) {
            let scale = ((hidden_width + left_shift) / label_width).min(1.0);
            if scale < 1.0 { scale * 0.99 } else { 1.0 }
        } else {
            1.0
        };

        JumpLabelFit {
            hide_end_offset: hidden_prefix.hide_end_offset,
            left_shift,
            scale_factor: if fit_budget.preserve_full_scale {
                1.0
            } else {
                scale_factor
            },
        }
    }

    fn seekell_jump_label_fit_budget<F: Fn(&str) -> Pixels>(
        buffer: &MultiBufferSnapshot,
        candidate: &JumpCandidate,
        end_offset: MultiBufferOffset,
        width_of: &F,
    ) -> JumpLabelFitBudget {
        let mut left_ws_rev = String::new();
        let mut left_ws_count = 0usize;
        let mut left_stopped_at_line_break = false;
        let mut left_stopped_at_non_ws = false;
        let mut left_hit_limit = false;

        for ch in buffer.reversed_chars_at(candidate.word_start) {
            if ch == '\n' || ch == '\r' {
                left_stopped_at_line_break = true;
                break;
            }

            if !ch.is_whitespace() {
                left_stopped_at_non_ws = true;
                break;
            }

            left_ws_count += 1;
            if left_ws_count > SEEKELL_JUMP_MAX_LEFT_WS_CHARS {
                left_hit_limit = true;
                break;
            }

            left_ws_rev.push(ch);
        }

        let left_ws: String = left_ws_rev.chars().rev().collect();
        let left_ws_width = width_of(&left_ws);
        let left_is_indentation =
            left_stopped_at_line_break || (!left_stopped_at_non_ws && !left_hit_limit);
        // Between tokens leave a small gap so the label doesn't touch the previous word;
        // for line-leading indentation the full width is safe.
        let min_left_gap = if left_is_indentation {
            px(0.0)
        } else {
            px(2.0)
        };
        let max_left_shift = (left_ws_width - min_left_gap).max(px(0.0));

        let mut allowed_trailing_hide_end = candidate.word_end;
        let mut ws_count = 0usize;
        let mut last_ws_start = candidate.word_end;
        let mut ws_end_offset = candidate.word_end;
        let mut next_non_ws = None;
        let mut hit_line_break_after_word = false;

        let mut ws_scan_offset = candidate.word_end;
        'scan: for chunk in buffer.text_for_range(candidate.word_end..end_offset) {
            for (idx, ch) in chunk.char_indices() {
                let absolute = ws_scan_offset + idx;
                if ch == '\n' || ch == '\r' {
                    hit_line_break_after_word = true;
                    break 'scan;
                }
                if !ch.is_whitespace() {
                    next_non_ws = Some(ch);
                    break 'scan;
                }

                ws_count += 1;
                last_ws_start = absolute;
                ws_end_offset = absolute + ch.len_utf8();
            }
            ws_scan_offset += chunk.len();
        }

        let preserve_full_scale = hit_line_break_after_word && next_non_ws.is_none()
            || matches!(
                buffer.chars_at(candidate.word_end).next(),
                None | Some('\n') | Some('\r')
            );

        if ws_count > 0 {
            let next_is_word = match next_non_ws {
                Some(ch) => is_jump_word_char(ch),
                None => false,
            };

            if next_is_word {
                // Keep at least one whitespace character visible so adjacent labels
                // remain visually separated.
                if ws_count > 1 {
                    allowed_trailing_hide_end = last_ws_start;
                }
            } else {
                // Next token is punctuation or end-of-range — safe to hide all whitespace.
                allowed_trailing_hide_end = ws_end_offset;
            }
        }

        JumpLabelFitBudget {
            max_left_shift,
            allowed_trailing_hide_end,
            preserve_full_scale,
        }
    }
}

const SEEKELL_JUMP_ALPHABET: &[char; 26] = &[
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z',
];
const SEEKELL_JUMP_LABEL_LIMIT: usize = SEEKELL_JUMP_ALPHABET.len() * SEEKELL_JUMP_ALPHABET.len();
const SEEKELL_JUMP_MONOSPACE_TOLERANCE: Pixels = px(0.5);
const SEEKELL_JUMP_MIN_LABEL_SCALE: f32 = 1.0;
const SEEKELL_JUMP_MAX_HIDDEN_CHARS: usize = 16;
const SEEKELL_JUMP_MAX_LEFT_WS_CHARS: usize = 32;

fn is_jump_word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// A word candidate for jump labels, before label assignment.
#[derive(Clone)]
struct JumpCandidate {
    word_start: MultiBufferOffset,
    word_end: MultiBufferOffset,
    first_two_end: MultiBufferOffset,
}

struct SeekellJumpSkipData {
    points: Vec<MultiBufferOffset>,
    ranges: Vec<Range<MultiBufferOffset>>,
}

struct JumpLabelFit {
    hide_end_offset: MultiBufferOffset,
    left_shift: Pixels,
    scale_factor: f32,
}

struct JumpLabelFitBudget {
    max_left_shift: Pixels,
    allowed_trailing_hide_end: MultiBufferOffset,
    preserve_full_scale: bool,
}

struct HiddenPrefixFitState {
    text: String,
    hide_end_offset: MultiBufferOffset,
    hidden_width: Pixels,
    total_char_count: usize,
    word_char_count: usize,
}

impl JumpLabelFit {
    fn monospace(hide_end_offset: MultiBufferOffset) -> Self {
        Self {
            hide_end_offset,
            left_shift: px(0.0),
            scale_factor: 1.0,
        }
    }
}

impl HiddenPrefixFitState {
    fn new(hide_end_offset: MultiBufferOffset) -> Self {
        Self {
            text: String::new(),
            hide_end_offset,
            hidden_width: px(0.0),
            total_char_count: 0,
            word_char_count: 0,
        }
    }

    fn needs_more_width(&self, label_width: Pixels, max_left_shift: Pixels) -> bool {
        (self.hidden_width + max_left_shift) / label_width < SEEKELL_JUMP_MIN_LABEL_SCALE
    }

    fn extend_to_fit<F: Fn(&str) -> Pixels>(
        &mut self,
        buffer: &MultiBufferSnapshot,
        range_start: MultiBufferOffset,
        range_end: MultiBufferOffset,
        word_end: MultiBufferOffset,
        label_width: Pixels,
        max_left_shift: Pixels,
        min_label_scale: f32,
        width_of: &F,
    ) {
        let mut offset = range_start;
        for chunk in buffer.text_for_range(range_start..range_end) {
            for (idx, ch) in chunk.char_indices() {
                let absolute = offset + idx;

                self.total_char_count += 1;
                if self.total_char_count > SEEKELL_JUMP_MAX_HIDDEN_CHARS {
                    return;
                }

                self.text.push(ch);
                let end_offset = absolute + ch.len_utf8();

                if absolute < word_end && is_jump_word_char(ch) {
                    self.word_char_count += 1;
                }

                if self.word_char_count < 2 {
                    continue;
                }

                self.hide_end_offset = end_offset;
                self.hidden_width = width_of(self.text.as_str());

                let effective_width = self.hidden_width + max_left_shift;
                let scale_needed = if label_width > px(0.0) {
                    (effective_width / label_width).min(1.0)
                } else {
                    1.0
                };

                if scale_needed >= min_label_scale {
                    return;
                }
            }
            offset += chunk.len();
        }
    }
}

#[derive(Default)]
struct SeekellJumpUiData {
    labels: Vec<SeekellJumpLabel>,
    overlays: Vec<NavigationTargetOverlay>,
}

#[cfg(test)]
mod test {
    use futures::StreamExt;
    use std::{fmt::Write, time::Duration};

    use editor::{HighlightKey, MultiBufferOffset};
    use gpui::{
        Bounds, DispatchEventResult, ElementInputHandler, KeyBinding, KeyDownEvent, Keystroke,
        PlatformInput, PlatformInputHandler, UpdateGlobal, VisualTestContext,
    };
    use indoc::indoc;
    use language::{CursorShape, Point};
    use project::FakeFs;
    use search::{ProjectSearchView, project_search};
    use serde_json::json;
    use settings::{SettingsStore, ThemeColorsContent, ThemeStyleContent, UseSystemClipboard};
    use theme::ActiveTheme as _;
    use util::path;
    use workspace::{DeploySearch, MultiWorkspace};

    use super::{SEEKELL_JUMP_LABEL_LIMIT, SeekellJumpToWord};
    use crate::{
        SEEKELL_JUMP_OVERLAY_KEY, SwitchToSeekellNormalMode, Vim, VimAddon,
        state::{Mode, Operator},
        test::VimTestContext,
    };

    fn active_seekell_jump_labels(cx: &mut VimTestContext) -> Vec<(String, String)> {
        cx.update_editor(|editor, window, cx| {
            let labels = match editor
                .addon::<VimAddon>()
                .unwrap()
                .entity
                .read(cx)
                .operator_stack
                .last()
                .cloned()
            {
                Some(Operator::SeekellJump { labels, .. }) => labels,
                other => panic!("expected active SeekellJump operator, got {other:?}"),
            };

            let snapshot = editor.snapshot(window, cx);
            let buffer_snapshot = snapshot.display_snapshot.buffer_snapshot();

            labels
                .into_iter()
                .map(|label| {
                    let jump_label = label.label.iter().collect::<String>();
                    let word = buffer_snapshot
                        .text_for_range(label.range)
                        .collect::<String>();
                    (jump_label, word)
                })
                .collect()
        })
    }

    fn seekell_jump_label_for_word(cx: &mut VimTestContext, target_word: &str) -> String {
        active_seekell_jump_labels(cx)
            .into_iter()
            .find_map(|(label, word)| (word == target_word).then_some(label))
            .unwrap_or_else(|| {
                let mut message = String::new();
                let labels = active_seekell_jump_labels(cx);
                let _ = write!(
                    &mut message,
                    "expected jump label for word {target_word:?}, available labels: {labels:?}"
                );
                panic!("{message}");
            })
    }

    fn jump_to_word(cx: &mut VimTestContext, target_word: &str) {
        jump_to_word_with_keystrokes(cx, "g w", target_word);
    }

    fn jump_to_word_with_keystrokes(cx: &mut VimTestContext, keystrokes: &str, target_word: &str) {
        cx.simulate_keystrokes(keystrokes);

        let label = seekell_jump_label_for_word(cx, target_word);

        let mut chars = label.chars();
        let first = chars.next().expect("jump labels are two characters long");
        let second = chars.next().expect("jump labels are two characters long");
        cx.simulate_keystrokes(&format!("{first} {second}"));
    }

    fn bind_vim_jump_to_word(cx: &mut VimTestContext, keystrokes: &'static str) {
        cx.update(|_, cx| {
            cx.bind_keys([KeyBinding::new(
                keystrokes,
                SeekellJumpToWord,
                Some("vim_mode == normal || vim_mode == visual"),
            )])
        });
    }

    fn assert_seekell_jump_bypasses_text_input(cx: &mut VimTestContext) {
        let editor = cx.update_editor(|_, _, cx| cx.entity());
        let mut input_handler = cx.update(|window, cx| {
            PlatformInputHandler::new(
                window.to_async(cx),
                Box::new(ElementInputHandler::new(Bounds::default(), editor)),
            )
        });
        assert!(!input_handler.query_accepts_text_input());
        assert!(!input_handler.query_prefers_ime_for_printable_keys());
    }

    fn dispatch_native_printable_key(cx: &mut VimTestContext, key: char) -> DispatchEventResult {
        let os = cx.read(|cx| cx.platform_info().os);
        let keystroke = Keystroke::parse_with_os(&key.to_string(), os)
            .expect("seekell jump labels are valid keystrokes")
            .with_simulated_ime();
        let result = cx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            )
        });
        cx.run_until_parked();
        result
    }

    fn active_seekell_jump_overlay_counts(cx: &mut VimTestContext) -> (usize, usize) {
        let covered_text_range_count = cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            snapshot
                .text_highlight_ranges(HighlightKey::NavigationOverlay(SEEKELL_JUMP_OVERLAY_KEY))
                .map(|ranges| ranges.as_ref().clone().1.len())
                .unwrap_or_default()
        });
        let label_count = match cx.active_operator() {
            Some(Operator::SeekellJump { labels, .. }) => labels.len(),
            _ => 0,
        };

        (covered_text_range_count, label_count)
    }

    fn assert_seekell_jump_cleared(cx: &mut VimTestContext, expected_overlay_counts: (usize, usize)) {
        assert_eq!(cx.active_operator(), None);
        assert_eq!(
            active_seekell_jump_overlay_counts(cx),
            expected_overlay_counts,
            "expected Seekell jump UI to be fully cleared"
        );
    }

    fn seekell_jump_labels_for_full_buffer(cx: &mut VimTestContext) -> Vec<(String, String)> {
        cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let display_snapshot = &snapshot.display_snapshot;
            let buffer_snapshot = display_snapshot.buffer_snapshot();
            let selections = editor.selections.all::<Point>(display_snapshot);
            let skip_data = Vim::seekell_selection_skip_offsets(buffer_snapshot, &selections, false);
            let cursor_offset = selections
                .first()
                .map(|selection| buffer_snapshot.point_to_offset(selection.head()))
                .unwrap_or(MultiBufferOffset(0));
            let style = editor.style(cx);
            let font = style.text.font();
            let font_size = style.text.font_size.to_pixels(window.rem_size());
            let label_color = cx.theme().colors().vim_seekell_jump_label_foreground;
            let data = Vim::build_seekell_jump_ui_data(
                buffer_snapshot,
                MultiBufferOffset(0),
                buffer_snapshot.len(),
                cursor_offset,
                label_color,
                &skip_data,
                window.text_system(),
                font,
                font_size,
            );

            data.labels
                .into_iter()
                .map(|label| {
                    let jump_label = label.label.iter().collect::<String>();
                    let word = buffer_snapshot
                        .text_for_range(label.range)
                        .collect::<String>();
                    (jump_label, word)
                })
                .collect()
        })
    }

    #[gpui::test]
    async fn test_word_motions(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        // «
        // ˇ
        // »
        cx.set_state(
            indoc! {"
            Th«e quiˇ»ck brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("w");

        cx.assert_state(
            indoc! {"
            The qu«ick ˇ»brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("w");

        cx.assert_state(
            indoc! {"
            The quick «brownˇ»
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("2 b");

        cx.assert_state(
            indoc! {"
            The «ˇquick »brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("down e up");

        cx.assert_state(
            indoc! {"
            The quicˇk brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.set_state("aa\n  «ˇbb»", Mode::SeekellNormal);

        cx.simulate_keystroke("b");

        cx.assert_state("aa\n«ˇ  »bb", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_next_subword_start(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Setup custom keybindings for subword motions so we can use the bindings
        // in `simulate_keystroke`.
        cx.update(|_window, cx| {
            cx.bind_keys([KeyBinding::new(
                "w",
                crate::motion::NextSubwordStart {
                    ignore_punctuation: false,
                },
                None,
            )]);
        });

        cx.set_state("ˇfoo.bar", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("«fooˇ».bar", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo«.ˇ»bar", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo.«barˇ»", Mode::SeekellNormal);

        cx.set_state("ˇfoo(bar)", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("«fooˇ»(bar)", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo«(ˇ»bar)", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo(«barˇ»)", Mode::SeekellNormal);

        cx.set_state("ˇfoo_bar_baz", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("«foo_ˇ»bar_baz", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo_«bar_ˇ»baz", Mode::SeekellNormal);

        cx.set_state("ˇfooBarBaz", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("«fooˇ»BarBaz", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo«Barˇ»Baz", Mode::SeekellNormal);

        cx.set_state("ˇfoo;bar", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("«fooˇ»;bar", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo«;ˇ»bar", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("foo;«barˇ»", Mode::SeekellNormal);

        cx.set_state("ˇ<?php\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("«<?ˇ»php\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("<?«phpˇ»\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("<?php\n\n«$ˇ»someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("<?php\n\n$«someˇ»Variable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("<?php\n\n$some«Variable ˇ»= 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("<?php\n\n$someVariable «= ˇ»2;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("<?php\n\n$someVariable = «2ˇ»;", Mode::SeekellNormal);
        cx.simulate_keystroke("w");
        cx.assert_state("<?php\n\n$someVariable = 2«;ˇ»", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_next_subword_end(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Setup custom keybindings for subword motions so we can use the bindings
        // in `simulate_keystroke`.
        cx.update(|_window, cx| {
            cx.bind_keys([KeyBinding::new(
                "e",
                crate::motion::NextSubwordEnd {
                    ignore_punctuation: false,
                },
                None,
            )]);
        });

        cx.set_state("ˇfoo.bar", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("«fooˇ».bar", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo«.ˇ»bar", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo.«barˇ»", Mode::SeekellNormal);

        cx.set_state("ˇfoo(bar)", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("«fooˇ»(bar)", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo«(ˇ»bar)", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo(«barˇ»)", Mode::SeekellNormal);

        cx.set_state("ˇfoo_bar_baz", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("«fooˇ»_bar_baz", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo«_barˇ»_baz", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo_bar«_bazˇ»", Mode::SeekellNormal);

        cx.set_state("ˇfooBarBaz", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("«fooˇ»BarBaz", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo«Barˇ»Baz", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("fooBar«Bazˇ»", Mode::SeekellNormal);

        cx.set_state("ˇfoo;bar", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("«fooˇ»;bar", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo«;ˇ»bar", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("foo;«barˇ»", Mode::SeekellNormal);

        cx.set_state("ˇ<?php\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("«<?ˇ»php\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("<?«phpˇ»\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("<?php\n\n«$ˇ»someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("<?php\n\n$«someˇ»Variable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("<?php\n\n$some«Variableˇ» = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("<?php\n\n$someVariable« =ˇ» 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("<?php\n\n$someVariable =« 2ˇ»;", Mode::SeekellNormal);
        cx.simulate_keystroke("e");
        cx.assert_state("<?php\n\n$someVariable = 2«;ˇ»", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_previous_subword_start(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Setup custom keybindings for subword motions so we can use the bindings
        // in `simulate_keystroke`.
        cx.update(|_window, cx| {
            cx.bind_keys([KeyBinding::new(
                "b",
                crate::motion::PreviousSubwordStart {
                    ignore_punctuation: false,
                },
                None,
            )]);
        });

        cx.set_state("foo.barˇ", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo.«ˇbar»", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo«ˇ.»bar", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("«ˇfoo».bar", Mode::SeekellNormal);

        cx.set_state("foo(bar)ˇ", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo(bar«ˇ)»", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo(«ˇbar»)", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo«ˇ(»bar)", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("«ˇfoo»(bar)", Mode::SeekellNormal);

        cx.set_state("foo_bar_bazˇ", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo_bar_«ˇbaz»", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo_«ˇbar_»baz", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("«ˇfoo_»bar_baz", Mode::SeekellNormal);

        cx.set_state("foo;barˇ", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo;«ˇbar»", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo«ˇ;»bar", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("«ˇfoo»;bar", Mode::SeekellNormal);

        cx.set_state("<?php\n\n$someVariable = 2;ˇ", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("<?php\n\n$someVariable = 2«ˇ;»", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("<?php\n\n$someVariable = «ˇ2»;", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("<?php\n\n$someVariable «ˇ= »2;", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("<?php\n\n$some«ˇVariable »= 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("<?php\n\n$«ˇsome»Variable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("<?php\n\n«ˇ$»someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("<?«ˇphp»\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("«ˇ<?»php\n\n$someVariable = 2;", Mode::SeekellNormal);

        cx.set_state("fooBarBazˇ", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("fooBar«ˇBaz»", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("foo«ˇBar»Baz", Mode::SeekellNormal);
        cx.simulate_keystroke("b");
        cx.assert_state("«ˇfoo»BarBaz", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_previous_subword_end(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Setup custom keybindings for subword motions so we can use the bindings
        // in `simulate_keystrokes`.
        cx.update(|_window, cx| {
            cx.bind_keys([KeyBinding::new(
                "g e",
                crate::motion::PreviousSubwordEnd {
                    ignore_punctuation: false,
                },
                None,
            )]);
        });

        cx.set_state("foo.barˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo.«ˇbar»", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo«ˇ.»bar", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("«ˇfoo».bar", Mode::SeekellNormal);

        cx.set_state("foo(bar)ˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo(bar«ˇ)»", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo(«ˇbar»)", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo«ˇ(»bar)", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("«ˇfoo»(bar)", Mode::SeekellNormal);

        cx.set_state("foo_bar_bazˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo_bar«ˇ_baz»", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo«ˇ_bar»_baz", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("«ˇfoo»_bar_baz", Mode::SeekellNormal);

        cx.set_state("foo;barˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo;«ˇbar»", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo«ˇ;»bar", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("«ˇfoo»;bar", Mode::SeekellNormal);

        cx.set_state("<?php\n\n$someVariable = 2;ˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("<?php\n\n$someVariable = 2«ˇ;»", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("<?php\n\n$someVariable =«ˇ 2»;", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("<?php\n\n$someVariable«ˇ =» 2;", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("<?php\n\n$some«ˇVariable» = 2;", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("<?php\n\n$«ˇsome»Variable = 2;", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("<?php\n\n«ˇ$»someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("<?«ˇphp»\n\n$someVariable = 2;", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("«ˇ<?»php\n\n$someVariable = 2;", Mode::SeekellNormal);

        cx.set_state("fooBarBazˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("fooBar«ˇBaz»", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("foo«ˇBar»Baz", Mode::SeekellNormal);
        cx.simulate_keystrokes("g e");
        cx.assert_state("«ˇfoo»BarBaz", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_delete(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // test delete a selection
        cx.set_state(
            indoc! {"
            The qu«ick ˇ»brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("d");

        cx.assert_state(
            indoc! {"
            The quˇbrown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        // test deleting a single character
        cx.simulate_keystrokes("d");

        cx.assert_state(
            indoc! {"
            The quˇrown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );
    }

    #[gpui::test]
    async fn test_delete_character_end_of_line(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state(
            indoc! {"
            The quick brownˇ
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("d");

        cx.assert_state(
            indoc! {"
            The quick brownˇfox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );
    }

    // Deleting a selection that ends at the last non-newline character should
    // leave the cursor on the newline (matching Seekell), not clamp it onto the
    // character to the left of the selection.
    #[gpui::test]
    async fn test_delete_to_end_of_line_keeps_cursor_on_newline(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state(
            indoc! {"
            ab«cdefgˇ»
            hij"},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("d");

        cx.assert_state(
            indoc! {"
            abˇ
            hij"},
            Mode::SeekellNormal,
        );
    }

    // #[gpui::test]
    // async fn test_delete_character_end_of_buffer(cx: &mut gpui::TestAppContext) {
    //     let mut cx = VimTestContext::new(cx, true).await;

    //     cx.set_state(
    //         indoc! {"
    //         The quick brown
    //         fox jumps over
    //         the lazy dog.ˇ"},
    //         Mode::SeekellNormal,
    //     );

    //     cx.simulate_keystrokes("d");

    //     cx.assert_state(
    //         indoc! {"
    //         The quick brown
    //         fox jumps over
    //         the lazy dog.ˇ"},
    //         Mode::SeekellNormal,
    //     );
    // }

    #[gpui::test]
    async fn test_f_and_t(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state(
            indoc! {"
            The quˇick brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("f z");

        cx.assert_state(
            indoc! {"
                The qu«ick brown
                fox jumps over
                the lazˇ»y dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("F e F e");

        cx.assert_state(
            indoc! {"
                The quick brown
                fox jumps ov«ˇer
                the» lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("e 2 F e");

        cx.assert_state(
            indoc! {"
                Th«ˇe quick brown
                fox jumps over»
                the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("t r t r");

        cx.assert_state(
            indoc! {"
                The quick «brown
                fox jumps oveˇ»r
                the lazy dog."},
            Mode::SeekellNormal,
        );
    }

    #[gpui::test]
    async fn test_newline_char(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("aa«\nˇ»bb cc", Mode::SeekellNormal);

        cx.simulate_keystroke("w");

        cx.assert_state("aa\n«bb ˇ»cc", Mode::SeekellNormal);

        cx.set_state("aa«\nˇ»", Mode::SeekellNormal);

        cx.simulate_keystroke("b");

        cx.assert_state("«ˇaa»\n", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_insert_selected(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state(
            indoc! {"
            «The ˇ»quick brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("i");

        cx.assert_state(
            indoc! {"
            ˇThe quick brown
            fox jumps over
            the lazy dog."},
            Mode::Insert,
        );
    }

    #[gpui::test]
    async fn test_append(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("Thˇe quick brown", Mode::SeekellNormal);

        cx.simulate_keystrokes("a");

        cx.assert_state("Theˇ quick brown", Mode::Insert);

        cx.simulate_keystrokes("escape");

        cx.assert_state("Thˇe quick brown", Mode::SeekellNormal);

        cx.set_state("The quick brownˇ", Mode::SeekellNormal);

        cx.simulate_keystrokes("a escape");

        cx.assert_state("The quick brownˇ", Mode::SeekellNormal);

        // test from the end of the selection
        cx.set_state(
            indoc! {"
            «Theˇ» quick brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("a");

        cx.assert_state(
            indoc! {"
            Theˇ quick brown
            fox jumps over
            the lazy dog."},
            Mode::Insert,
        );

        cx.simulate_keystrokes("escape");

        cx.assert_state(
            indoc! {"
            «Theˇ» quick brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        // test from the beginning of the selection
        cx.set_state(
            indoc! {"
            «ˇThe» quick brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("a");

        cx.assert_state(
            indoc! {"
            Theˇ quick brown
            fox jumps over
            the lazy dog."},
            Mode::Insert,
        );

        cx.simulate_keystrokes("escape");

        cx.assert_state(
            indoc! {"
            «ˇThe» quick brown
            fox jumps over
            the lazy dog."},
            Mode::SeekellNormal,
        );

        // escape must not restore the selection once text was inserted
        cx.set_state("Thˇe quick brown", Mode::SeekellNormal);

        cx.simulate_keystrokes("a x escape");

        cx.assert_state("Thexˇ quick brown", Mode::SeekellNormal);

        // or when the cursor moved during insert mode
        cx.set_state("Thˇe quick brown", Mode::SeekellNormal);

        cx.simulate_keystrokes("a left left escape");

        cx.assert_state("Tˇhe quick brown", Mode::SeekellNormal);

        // all selections restore with multiple cursors
        cx.set_state("ˇaaa bbb\nˇccc ddd", Mode::SeekellNormal);

        cx.simulate_keystrokes("a escape");

        cx.assert_state("ˇaaa bbb\nˇccc ddd", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_replace(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // No selection (single character)
        cx.set_state("ˇaa", Mode::SeekellNormal);

        cx.simulate_keystrokes("r x");

        cx.assert_state("ˇxa", Mode::SeekellNormal);

        // Cursor at the beginning
        cx.set_state("«ˇaa»", Mode::SeekellNormal);

        cx.simulate_keystrokes("r x");

        cx.assert_state("«ˇxx»", Mode::SeekellNormal);

        // Cursor at the end
        cx.set_state("«aaˇ»", Mode::SeekellNormal);

        cx.simulate_keystrokes("r x");

        cx.assert_state("«xxˇ»", Mode::SeekellNormal);

        cx.set_state("«aaˇ»", Mode::SeekellSelect);

        cx.simulate_keystrokes("r x");

        cx.assert_state("«xxˇ»", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_replace_with_crlf(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("«xˇ»z", Mode::SeekellNormal);

        let vim =
            cx.update_editor(|editor, _window, _cx| editor.addon::<VimAddon>().cloned().unwrap());
        cx.update(|window, cx| {
            vim.entity.update(cx, |vim, cx| {
                vim.seekell_replace("a\r\nb", window, cx);
            });
        });

        cx.assert_state("«a\nbˇ»z", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_yank_default(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.write_to_clipboard(gpui::ClipboardItem::new_string("external".into()));

        // Test yanking a single character (no explicit selection) should use the system clipboard
        cx.set_state("hello ˇworld", Mode::SeekellNormal);
        cx.simulate_keystrokes("y");
        cx.assert_state("hello ˇworld", Mode::SeekellNormal);
        cx.shared_clipboard().assert_eq("w");
        cx.simulate_keystrokes("l p");
        cx.assert_state("hello wo«wˇ»rld", Mode::SeekellNormal);

        // Test yanking a multi-char selection
        cx.set_state("hello «worlˇ»d", Mode::SeekellNormal);
        cx.simulate_keystrokes("y");
        cx.shared_clipboard().assert_eq("worl");
        cx.assert_state("hello «worlˇ»d", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_yank_system_clipboard_never(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_use_system_clipboard(UseSystemClipboard::Never);

        cx.write_to_clipboard(gpui::ClipboardItem::new_string("external".into()));

        // Test yanking a single character (no explicit selection) should not use the system clipboard
        cx.set_state("hello ˇworld", Mode::SeekellNormal);
        cx.simulate_keystrokes("y");
        cx.assert_state("hello ˇworld", Mode::SeekellNormal);
        cx.shared_clipboard().assert_eq("external");
        cx.simulate_keystrokes("l p");
        cx.assert_state("hello wo«wˇ»rld", Mode::SeekellNormal);

        // Test yanking a multi-char selection
        cx.set_state("hello «worlˇ»d", Mode::SeekellNormal);
        cx.simulate_keystrokes("y");
        cx.shared_clipboard().assert_eq("external");
        cx.assert_state("hello «worlˇ»d", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_shift_r_replace_with_yanked(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // External clipboard content is irrelevant
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("external".into()));

        cx.set_state("«hello worldˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("y");

        // Test bare cursor
        cx.set_state("foo ˇbar", Mode::SeekellNormal);
        cx.simulate_keystrokes("shift-r");
        cx.assert_state("foo «hello worldˇ»ar", Mode::SeekellNormal);

        // Test paste with shift-r on selection from Seekell Normal Mode
        cx.set_state("foo «barˇ» baz", Mode::SeekellNormal);
        cx.simulate_keystrokes("shift-r");

        cx.assert_state("foo «hello worldˇ» baz", Mode::SeekellNormal);

        // Test shift-r paste on selection from Seekell Select Mode returns to Seekell Normal Mode
        cx.set_state("foo «barˇ» baz fizz", Mode::SeekellSelect);
        cx.simulate_keystrokes("e"); // if we're in Select Mode, the selection should be extended to include ` baz`
        cx.simulate_keystrokes("shift-r");

        cx.assert_state("foo «hello worldˇ» fizz", Mode::SeekellNormal);

        cx.set_state("«fooˇ» «barˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("y");
        for (before, after) in [
            ("«oneˇ» «twoˇ» «threeˇ»", "«fooˇ» «barˇ» «barˇ»"),
            ("«oneˇ»", "«fooˇ»"),
        ] {
            cx.set_state(before, Mode::SeekellNormal);
            cx.simulate_keystrokes("shift-r");
            cx.assert_state(after, Mode::SeekellNormal);
        }
    }

    #[gpui::test]
    async fn test_seekell_delete_registers(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("external".into()));

        cx.set_state("«yankedˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("y");
        for action in ["d", "c escape"] {
            cx.set_state("«deletedˇ»", Mode::SeekellNormal);
            cx.simulate_keystrokes(action);
            cx.shared_clipboard().assert_eq("deleted");

            cx.set_state("ˇ", Mode::SeekellNormal);
            cx.simulate_keystrokes("\" 0 p");
            cx.assert_state("«yankedˇ»", Mode::SeekellNormal);
            cx.set_state("ˇ", Mode::SeekellNormal);
            cx.simulate_keystrokes("\" - p");
            cx.assert_state("«deletedˇ»", Mode::SeekellNormal);
        }

        cx.set_state("«first\nˇ»second", Mode::SeekellNormal);
        cx.simulate_keystrokes("d");
        cx.set_state("«second\nˇ»third", Mode::SeekellNormal);
        cx.simulate_keystrokes("d");
        cx.set_state("ˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("\" 1 p");
        cx.assert_state("«second\nˇ»", Mode::SeekellNormal);
        cx.set_state("ˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("\" 2 p");
        cx.assert_state("«first\nˇ»", Mode::SeekellNormal);
        cx.shared_clipboard().assert_eq("second\n");

        cx.set_state("ˇ\nsecond line", Mode::SeekellNormal);
        cx.simulate_keystrokes("d");
        cx.shared_clipboard().assert_eq("\n");
    }

    #[gpui::test]
    async fn test_seekell_explicit_registers(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("external".into()));

        cx.set_state("«namedˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("\" a y");
        cx.set_state("ˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("\" a shift-r");
        cx.assert_state("«namedˇ»", Mode::SeekellNormal);
        cx.shared_clipboard().assert_eq("external");

        cx.set_state("«exportedˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("\" + y");
        cx.shared_clipboard().assert_eq("exported");

        cx.write_to_clipboard(gpui::ClipboardItem::new_string("a\r\nb".into()));
        for (before, action) in [("ˇz", "\" + shift-p"), ("«xˇ»z", "\" + shift-r")] {
            cx.set_state(before, Mode::SeekellNormal);
            cx.simulate_keystrokes(action);
            cx.assert_state("«a\nbˇ»z", Mode::SeekellNormal);
        }

        cx.set_state("«xˇ»z", Mode::SeekellNormal);
        cx.update_editor(|editor, _window, _cx| editor.set_read_only(true));
        cx.simulate_keystrokes("\" + shift-r");
        cx.assert_state("«xˇ»z", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_select_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        assert_eq!(cx.mode(), Mode::Normal);
        cx.enable_seekell();

        cx.simulate_keystrokes("v");
        assert_eq!(cx.mode(), Mode::SeekellSelect);
        cx.simulate_keystrokes("escape");
        assert_eq!(cx.mode(), Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_insert_mode_stickiness(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Make a modification at a specific location
        cx.set_state("ˇhello", Mode::SeekellNormal);
        assert_eq!(cx.mode(), Mode::SeekellNormal);
        cx.simulate_keystrokes("i");
        assert_eq!(cx.mode(), Mode::Insert);
        cx.simulate_keystrokes("escape");
        assert_eq!(cx.mode(), Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_select_append(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("aˇbcd", Mode::SeekellNormal);
        cx.simulate_keystrokes("v a");
        cx.assert_state("abˇcd", Mode::Insert);
    }

    #[gpui::test]
    async fn test_seekell_select_move_to_trailing_newline(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("line one\nline two\nline threˇe\n", Mode::SeekellNormal);
        cx.simulate_keystrokes("v");
        cx.assert_state("line one\nline two\nline thre«eˇ»\n", Mode::SeekellSelect);
        cx.simulate_keystrokes("l");
        cx.assert_state("line one\nline two\nline thre«e\nˇ»", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_seekell_select_trailing_newline(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("line one\nline two\nline threeˇ\n", Mode::SeekellNormal);
        cx.simulate_keystrokes("v");
        cx.assert_state("line one\nline two\nline three«\nˇ»", Mode::SeekellSelect);
        cx.simulate_keystrokes("g h");
        cx.assert_state("line one\nline two\n«ˇline three\n»", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_goto_last_modification(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Make a modification at a specific location
        cx.set_state("line one\nline ˇtwo\nline three", Mode::SeekellNormal);
        cx.assert_state("line one\nline ˇtwo\nline three", Mode::SeekellNormal);
        cx.simulate_keystrokes("i");
        cx.simulate_keystrokes("escape");
        cx.simulate_keystrokes("i");
        cx.simulate_keystrokes("m o d i f i e d space");
        cx.simulate_keystrokes("escape");

        // TODO: this fails, because state is no longer seekell
        cx.assert_state(
            "line one\nline modified ˇtwo\nline three",
            Mode::SeekellNormal,
        );

        // Move cursor away from the modification
        cx.simulate_keystrokes("up");

        // Use "g ." to go back to last modification
        cx.simulate_keystrokes("g .");

        // Verify we're back at the modification location and still in SeekellNormal mode
        cx.assert_state(
            "line one\nline modifiedˇ two\nline three",
            Mode::SeekellNormal,
        );
    }

    #[gpui::test]
    async fn test_seekell_select_lines(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.set_state(
            "line one\nline ˇtwo\nline three\nline four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("2 x");
        cx.assert_state(
            "line one\n«line two\nline three\nˇ»line four",
            Mode::SeekellNormal,
        );

        // Test extending existing line selection
        cx.set_state(
            indoc! {"
            li«ˇne one
            li»ne two
            line three
            line four"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            «line one
            line two
            ˇ»line three
            line four"},
            Mode::SeekellNormal,
        );

        // Pressing x in empty line, select next line (because seekell considers cursor a selection)
        cx.set_state(
            indoc! {"
            line one
            ˇ
            line three
            line four
            line five
            line six"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            line one
            «
            line three
            ˇ»line four
            line five
            line six"},
            Mode::SeekellNormal,
        );

        // Another x should only select the next line
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            line one
            «
            line three
            line four
            ˇ»line five
            line six"},
            Mode::SeekellNormal,
        );

        // Empty line with count selects extra + count lines
        cx.set_state(
            indoc! {"
            line one
            ˇ
            line three
            line four
            line five"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("2 x");
        cx.assert_state(
            indoc! {"
            line one
            «
            line three
            line four
            ˇ»line five"},
            Mode::SeekellNormal,
        );

        // Compare empty vs non-empty line behavior
        cx.set_state(
            indoc! {"
            ˇnon-empty line
            line two
            line three"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            «non-empty line
            ˇ»line two
            line three"},
            Mode::SeekellNormal,
        );

        // Same test but with empty line - should select one extra
        cx.set_state(
            indoc! {"
            ˇ
            line two
            line three"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            «
            line two
            ˇ»line three"},
            Mode::SeekellNormal,
        );

        // Test selecting multiple lines with count
        cx.set_state(
            indoc! {"
            ˇline one
            line two
            line threeˇ
            line four
            line five"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            «line one
            ˇ»line two
            «line three
            ˇ»line four
            line five"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        // Adjacent line selections stay separate (not merged)
        cx.assert_state(
            indoc! {"
            «line one
            line two
            ˇ»«line three
            line four
            ˇ»line five"},
            Mode::SeekellNormal,
        );

        // Test selecting with an empty line below the current line
        cx.set_state(
            indoc! {"
            line one
            line twoˇ

            line four
            line five"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            line one
            «line two
            ˇ»
            line four
            line five"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            line one
            «line two

            ˇ»line four
            line five"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            line one
            «line two

            line four
            ˇ»line five"},
            Mode::SeekellNormal,
        );

        cx.set_state("oneˇ\ntwo\nthree", Mode::SeekellNormal);
        cx.simulate_keystrokes("d u x");
        cx.assert_state("«one\nˇ»two\nthree", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_insert_before_after_select_lines(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state(
            "line one\nline ˇtwo\nline three\nline four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("2 x");
        cx.assert_state(
            "line one\n«line two\nline three\nˇ»line four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("o");
        cx.assert_state("line one\nline two\nline three\nˇ\nline four", Mode::Insert);

        cx.set_state(
            "line one\nline ˇtwo\nline three\nline four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("2 x");
        cx.assert_state(
            "line one\n«line two\nline three\nˇ»line four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("shift-o");
        cx.assert_state("line one\nˇ\nline two\nline three\nline four", Mode::Insert);
    }

    #[gpui::test]
    async fn test_seekell_insert_before_after_seekell_select(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Test new line in selection direction
        cx.set_state(
            "ˇline one\nline two\nline three\nline four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("v j j");
        cx.assert_state(
            "«line one\nline two\nlˇ»ine three\nline four",
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("o");
        cx.assert_state("line one\nline two\nline three\nˇ\nline four", Mode::Insert);

        cx.set_state(
            "line one\nline two\nˇline three\nline four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("v k k");
        cx.assert_state(
            "«ˇline one\nline two\nl»ine three\nline four",
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("shift-o");
        cx.assert_state("ˇ\nline one\nline two\nline three\nline four", Mode::Insert);

        // Test new line in opposite selection direction
        cx.set_state(
            "ˇline one\nline two\nline three\nline four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("v j j");
        cx.assert_state(
            "«line one\nline two\nlˇ»ine three\nline four",
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("shift-o");
        cx.assert_state("ˇ\nline one\nline two\nline three\nline four", Mode::Insert);

        cx.set_state(
            "line one\nline two\nˇline three\nline four",
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("v k k");
        cx.assert_state(
            "«ˇline one\nline two\nl»ine three\nline four",
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("o");
        cx.assert_state("line one\nline two\nline three\nˇ\nline four", Mode::Insert);
    }

    #[gpui::test]
    async fn test_seekell_select_mode_motion(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        assert_eq!(cx.mode(), Mode::Normal);
        cx.enable_seekell();

        cx.set_state("ˇhello", Mode::SeekellNormal);
        cx.simulate_keystrokes("l v l l");
        cx.assert_state("h«ellˇ»o", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_seekell_select_end_of_line(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // v g l d should delete to end of line without consuming the newline
        cx.set_state("ˇThe quick brown\nfox jumps over", Mode::SeekellNormal);
        cx.simulate_keystrokes("v g l d");
        cx.assert_state("ˇ\nfox jumps over", Mode::SeekellNormal);

        // same from the middle of a line — the cursor rests on the trailing
        // newline, matching Seekell and the whole-line case above.
        cx.set_state("The ˇquick brown\nfox jumps over", Mode::SeekellNormal);
        cx.simulate_keystrokes("v g l d");
        cx.assert_state("The ˇ\nfox jumps over", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_select_mode_motion_multiple_cursors(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        assert_eq!(cx.mode(), Mode::Normal);
        cx.enable_seekell();

        // Start with multiple cursors (no selections)
        cx.set_state("ˇhello\nˇworld", Mode::SeekellNormal);

        // Enter select mode and move right twice
        cx.simulate_keystrokes("v l l");

        // Each cursor should independently create and extend its own selection
        cx.assert_state("«helˇ»lo\n«worˇ»ld", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_seekell_select_word_motions(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state("ˇone two", Mode::Normal);
        cx.simulate_keystrokes("v w");
        cx.assert_state("«one tˇ»wo", Mode::Visual);

        // In Vim, this selects "t". In seekell selections stops just before "t"

        cx.enable_seekell();
        cx.set_state("ˇone two", Mode::SeekellNormal);
        cx.simulate_keystrokes("v w");
        cx.assert_state("«one ˇ»two", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_exit_visual_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state("ˇone two", Mode::Normal);
        cx.simulate_keystrokes("v w");
        cx.assert_state("«one tˇ»wo", Mode::Visual);
        cx.simulate_keystrokes("escape");
        cx.assert_state("one ˇtwo", Mode::Normal);

        cx.enable_seekell();
        cx.set_state("ˇone two", Mode::SeekellNormal);
        cx.simulate_keystrokes("v w");
        cx.assert_state("«one ˇ»two", Mode::SeekellSelect);
        cx.simulate_keystrokes("escape");
        cx.assert_state("«one ˇ»two", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_select_motion(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("«ˇ»one two three", Mode::SeekellSelect);
        cx.simulate_keystrokes("w");
        cx.assert_state("«one ˇ»two three", Mode::SeekellSelect);

        cx.set_state("«ˇ»one two three", Mode::SeekellSelect);
        cx.simulate_keystrokes("e");
        cx.assert_state("«oneˇ» two three", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_seekell_full_cursor_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("ˇone two three", Mode::SeekellNormal);
        cx.simulate_keystrokes("l l v h h h");
        cx.assert_state("«ˇone» two three", Mode::SeekellSelect);
    }

    // Regression test for ZED-758: seekell motions called
    // `Editor::text_layout_details` on an editor whose `style` had never
    // been set, panicking on `unwrap()`.
    #[gpui::test]
    async fn test_seekell_motion_on_unrendered_editor(cx: &mut gpui::TestAppContext) {
        use editor::{Editor, EditorMode, SelectionEffects};
        use multi_buffer::{MultiBuffer, MultiBufferOffset};

        VimTestContext::init(cx);
        cx.update(|cx| {
            VimTestContext::init_keybindings(true, cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |s| {
                    s.vim_mode = Some(true);
                    s.seekell_mode = Some(true);
                });
            });
        });

        let cx = cx.add_empty_window();

        let editor = cx.update(|window, cx| {
            use gpui::AppContext as _;
            let buffer = MultiBuffer::build_simple("one two three", cx);
            cx.new(|cx| {
                let mut editor = Editor::new(EditorMode::full(), buffer, None, window, cx);
                editor.change_selections(SelectionEffects::no_scroll(), window, cx, |s| {
                    s.select_ranges([MultiBufferOffset(4)..MultiBufferOffset(4)])
                });
                editor
            })
        });

        let vim = editor
            .read_with(cx, |editor, _| editor.addon::<VimAddon>().cloned())
            .expect("VimAddon should be auto-attached to new editors when vim mode is enabled");

        cx.update(|window, cx| {
            vim.entity.update(cx, |vim, cx| {
                vim.switch_mode(Mode::SeekellNormal, true, window, cx);
                vim.seekell_move_and_collapse(crate::motion::Motion::Left, None, window, cx);
            });
        });

        let cursor_offset = cx.update(|_, cx| {
            editor.update(cx, |editor, cx| {
                editor
                    .selections
                    .newest::<MultiBufferOffset>(&editor.display_snapshot(cx))
                    .head()
            })
        });
        assert_eq!(cursor_offset, MultiBufferOffset(3));
    }

    #[gpui::test]
    async fn test_seekell_select_regex(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("ˇone two one", Mode::SeekellNormal);
        cx.simulate_keystrokes("x");
        cx.assert_state("«one two oneˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("s o n e");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.assert_state("«oneˇ» two «oneˇ»", Mode::SeekellNormal);

        cx.simulate_keystrokes("x");
        cx.simulate_keystrokes("s");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.assert_state("«oneˇ» two «oneˇ»", Mode::SeekellNormal);

        // TODO: change "search_in_selection" to not perform any search when in seekell select mode with no selection
        // cx.set_state("ˇstuff one two one", Mode::SeekellNormal);
        // cx.simulate_keystrokes("s o n e enter");
        // cx.assert_state("ˇstuff one two one", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_select_next_match(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state("ˇhello two one two one two one", Mode::Visual);
        cx.simulate_keystrokes("/ o n e");
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("n n");
        cx.assert_state("«hello two one two one two oˇ»ne", Mode::Visual);

        cx.set_state("ˇhello two one two one two one", Mode::Normal);
        cx.simulate_keystrokes("/ o n e");
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("n n");
        cx.assert_state("hello two one two one two ˇone", Mode::Normal);

        cx.set_state("ˇhello two one two one two one", Mode::Normal);
        cx.simulate_keystrokes("/ o n e");
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("n g n g n");
        cx.assert_state("hello two one two «one two oneˇ»", Mode::Visual);

        cx.enable_seekell();

        cx.set_state("ˇhello two one two one two one", Mode::SeekellNormal);
        cx.simulate_keystrokes("/ o n e");
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("n n");
        cx.assert_state("hello two one two one two «oneˇ»", Mode::SeekellNormal);

        cx.set_state("ˇhello two one two one two one", Mode::SeekellSelect);
        cx.simulate_keystrokes("/ o n e");
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("n n");
        cx.assert_state("hello two «oneˇ» two «oneˇ» two «oneˇ»", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_seekell_select_next_match_wrapping(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Three occurrences of "one". After selecting all three with `n n`,
        // pressing `n` again wraps the search to the first occurrence.
        // The prior selections (at higher offsets) are chained before the
        // wrapped selection (at a lower offset), producing unsorted anchors
        // that cause `rope::Cursor::summary` to panic with
        // "cannot summarize backward".
        cx.set_state("ˇhello two one two one two one", Mode::SeekellSelect);
        cx.simulate_keystrokes("/ o n e");
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("n n n");
        // Should not panic; all three occurrences should remain selected.
        cx.assert_state("hello two «oneˇ» two «oneˇ» two «oneˇ»", Mode::SeekellSelect);
    }

    #[gpui::test]
    async fn test_seekell_select_next_match_wrapping_from_normal(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Exact repro for #51573: start in SeekellNormal, search, then `v` to
        // enter SeekellSelect, then `n` past last match.
        //
        // In SeekellNormal, search collapses the cursor to the match start.
        // Pressing `v` expands by only one character, creating a partial
        // selection that overlaps the full match range when the search wraps.
        // The overlapping ranges must be merged (not just deduped) to avoid
        // a backward-seeking rope cursor panic.
        cx.set_state(
            indoc! {"
                searˇch term
                stuff
                search term
                other stuff
            "},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("/ t e r m");
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("v");
        cx.simulate_keystrokes("n");
        cx.simulate_keystrokes("n");
        // Should not panic when wrapping past last match.
        cx.assert_state(
            indoc! {"
                search «termˇ»
                stuff
                search «termˇ»
                other stuff
            "},
            Mode::SeekellSelect,
        );
    }

    #[gpui::test]
    async fn test_seekell_select_star_then_match(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Repro attempts for #52852: `*` searches for word under cursor,
        // `v` enters select, `n` accumulates matches, `m` triggers match mode.
        // Try multiple cursor positions and match counts.

        // Cursor on first occurrence, 3 more occurrences to select through
        cx.set_state(
            indoc! {"
                ˇone two one three one four one
            "},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("*");
        cx.simulate_keystrokes("v");
        cx.simulate_keystrokes("n n n");
        // Should not panic on wrapping `n`.

        // Cursor in the middle of text before matches
        cx.set_state(
            indoc! {"
                heˇllo one two one three one
            "},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("*");
        cx.simulate_keystrokes("v");
        cx.simulate_keystrokes("n");
        // Should not panic.

        // The original #52852 sequence: * v n n n then m m
        cx.set_state(
            indoc! {"
                fn ˇfoo() { bar(foo()) }
                fn baz() { foo() }
            "},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("*");
        cx.simulate_keystrokes("v");
        cx.simulate_keystrokes("n n n");
        cx.simulate_keystrokes("m m");
        // Should not panic.
    }

    #[gpui::test]
    async fn test_seekell_substitute(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;

        cx.set_state("ˇone two", Mode::SeekellNormal);
        cx.simulate_keystrokes("c");
        cx.assert_state("ˇne two", Mode::Insert);

        cx.set_state("«oneˇ» two", Mode::SeekellNormal);
        cx.simulate_keystrokes("c");
        cx.assert_state("ˇ two", Mode::Insert);

        cx.set_state(
            indoc! {"
            oneˇ two
            three
            "},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("x c");
        cx.assert_state(
            indoc! {"
            ˇ
            three
            "},
            Mode::Insert,
        );

        cx.set_state(
            indoc! {"
            one twoˇ
            three
            "},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("c");
        cx.assert_state(
            indoc! {"
            one twoˇthree
            "},
            Mode::Insert,
        );

        // Seekell doesn't set the cursor to the first non-blank one when
        // replacing lines: it uses language-dependent indent queries instead.
        cx.set_state(
            indoc! {"
            one two
            «    indented
            three not indentedˇ»
            "},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("c");
        cx.set_state(
            indoc! {"
            one two
            ˇ
            "},
            Mode::Insert,
        );
    }

    #[gpui::test]
    async fn test_g_l_end_of_line(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Test g l moves to last character, not after it
        cx.set_state("hello ˇworld!", Mode::SeekellNormal);
        cx.simulate_keystrokes("g l");
        cx.assert_state("hello worldˇ!", Mode::SeekellNormal);

        // Test with Chinese characters, test if work with UTF-8?
        cx.set_state("ˇ你好世界", Mode::SeekellNormal);
        cx.simulate_keystrokes("g l");
        cx.assert_state("你好世ˇ界", Mode::SeekellNormal);

        // Test with end of line
        cx.set_state("endˇ", Mode::SeekellNormal);
        cx.simulate_keystrokes("g l");
        cx.assert_state("enˇd", Mode::SeekellNormal);

        // Test with empty line
        cx.set_state(
            indoc! {"
                hello
                ˇ
                world"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("g l");
        cx.assert_state(
            indoc! {"
                hello
                ˇ
                world"},
            Mode::SeekellNormal,
        );

        // Test with multiple lines
        cx.set_state(
            indoc! {"
                ˇfirst line
                second line
                third line"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("g l");
        cx.assert_state(
            indoc! {"
                first linˇe
                second line
                third line"},
            Mode::SeekellNormal,
        );
    }

    #[gpui::test]
    async fn test_seekell_jump_starts_operator(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇhello world\njump labels", Mode::SeekellNormal);

        cx.simulate_keystrokes("g w");

        assert!(
            matches!(cx.active_operator(), Some(Operator::SeekellJump { .. })),
            "expected SeekellJump operator to be active"
        )
    }

    #[gpui::test]
    async fn test_seekell_jump_cancels_on_escape(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇhello world\njump labels", Mode::SeekellNormal);
        let overlay_counts = active_seekell_jump_overlay_counts(&mut cx);

        cx.simulate_keystrokes("g w");
        cx.simulate_keystrokes("escape");

        cx.assert_state("ˇhello world\njump labels", Mode::SeekellNormal);
        assert_seekell_jump_cleared(&mut cx, overlay_counts);
    }

    #[gpui::test]
    async fn test_seekell_jump_cancels_on_invalid_first_char(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇalpha beta gamma", Mode::SeekellNormal);
        let overlay_counts = active_seekell_jump_overlay_counts(&mut cx);

        cx.simulate_keystrokes("g w");
        cx.simulate_keystrokes("z");

        cx.assert_state("ˇalpha beta gamma", Mode::SeekellNormal);
        assert_seekell_jump_cleared(&mut cx, overlay_counts);
    }

    #[gpui::test]
    async fn test_seekell_jump_cancels_on_invalid_second_char(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇalpha beta gamma", Mode::SeekellNormal);
        let overlay_counts = active_seekell_jump_overlay_counts(&mut cx);

        cx.simulate_keystrokes("g w");
        cx.simulate_keystrokes("a z");

        cx.assert_state("ˇalpha beta gamma", Mode::SeekellNormal);
        assert_seekell_jump_cleared(&mut cx, overlay_counts);
    }

    #[gpui::test]
    async fn test_seekell_jump_keeps_full_overlay_after_first_key(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        let text = format!(
            "ˇ{}",
            (0..28)
                .map(|index| format!("w{index:02}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        cx.set_state(&text, Mode::SeekellNormal);

        cx.simulate_keystrokes("g w");
        let labels = active_seekell_jump_labels(&mut cx);
        let initial_overlay_counts = active_seekell_jump_overlay_counts(&mut cx);
        let first_group = labels
            .first()
            .and_then(|(label, _)| label.chars().next())
            .expect("expected at least one seekell jump label");
        let next_group = labels
            .iter()
            .filter_map(|(label, _)| label.chars().next())
            .find(|ch| *ch != first_group)
            .expect("expected labels spanning more than one first-character group");

        cx.simulate_keystrokes(&next_group.to_string());

        assert_eq!(
            active_seekell_jump_overlay_counts(&mut cx),
            initial_overlay_counts
        );
        assert!(
            matches!(
                cx.active_operator(),
                Some(Operator::SeekellJump {
                    first_char: Some(ch),
                    ..
                }) if ch == next_group
            ),
            "expected SeekellJump operator to keep the first typed label character"
        );
    }

    #[gpui::test]
    async fn test_seekell_jump_includes_word_before_cursor_boundary(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("oneˇ two three", Mode::SeekellNormal);

        jump_to_word(&mut cx, "one");

        cx.assert_state("«oneˇ» two three", Mode::SeekellNormal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_skips_single_char_words(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇa bb c dd e", Mode::SeekellNormal);

        let words = seekell_jump_labels_for_full_buffer(&mut cx)
            .into_iter()
            .map(|(_, word)| word)
            .collect::<Vec<_>>();

        assert_eq!(words, vec!["bb".to_string(), "dd".to_string()]);
    }

    #[gpui::test]
    async fn test_seekell_jump_handles_underscored_words(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("baz quxˇ foo_bar _private", Mode::SeekellNormal);

        let words = seekell_jump_labels_for_full_buffer(&mut cx)
            .into_iter()
            .map(|(_, word)| word)
            .collect::<Vec<_>>();

        assert!(words.iter().any(|word| word == "foo_bar"));
        assert!(words.iter().any(|word| word == "_private"));
        assert!(!words.iter().any(|word| word == "foo"));
        assert!(!words.iter().any(|word| word == "bar"));
    }

    #[gpui::test]
    async fn test_seekell_jump_at_end_of_buffer(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("alpha beta gammaˇ", Mode::SeekellNormal);

        jump_to_word(&mut cx, "gamma");

        cx.assert_state("alpha beta «gammaˇ»", Mode::SeekellNormal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_moves_to_target_word(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇone two three", Mode::SeekellNormal);

        jump_to_word(&mut cx, "three");

        cx.assert_state("one two «threeˇ»", Mode::SeekellNormal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_includes_line_selection_targets(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("alpha beta\nˇfoo bar baz\nqux quux", Mode::SeekellNormal);

        cx.simulate_keystrokes("x");
        jump_to_word(&mut cx, "bar");

        cx.assert_state("alpha beta\nfoo «barˇ» baz\nqux quux", Mode::SeekellNormal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_vim_jump_moves_to_target_word_start(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        bind_vim_jump_to_word(&mut cx, "g z");
        cx.set_state("ˇone two three", Mode::Normal);

        jump_to_word_with_keystrokes(&mut cx, "g z", "two");

        cx.assert_state("one ˇtwo three", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_consumes_label_keystrokes_before_ime(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        bind_vim_jump_to_word(&mut cx, "s");
        cx.set_state("ˇone two three", Mode::Normal);

        cx.simulate_keystrokes("s");
        let label = seekell_jump_label_for_word(&mut cx, "two");
        let mut chars = label.chars();
        let first = chars.next().expect("jump labels are two characters long");
        let second = chars.next().expect("jump labels are two characters long");

        cx.update(|window, _| assert!(!window.has_pending_keystrokes()));
        assert_seekell_jump_bypasses_text_input(&mut cx);

        let result = dispatch_native_printable_key(&mut cx, first);
        assert!(!result.propagate, "jump label keystroke should be consumed");
        assert!(matches!(
            cx.active_operator(),
            Some(Operator::SeekellJump {
                first_char: Some(input),
                ..
            }) if input == first.to_ascii_lowercase()
        ));
        assert_seekell_jump_bypasses_text_input(&mut cx);

        let result = dispatch_native_printable_key(&mut cx, second);
        assert!(!result.propagate, "jump label keystroke should be consumed");

        cx.assert_state("one ˇtwo three", Mode::Normal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_vim_jump_keeps_normal_cursor_shape(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        bind_vim_jump_to_word(&mut cx, "g z");
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.vim.get_or_insert_default().cursor_shape =
                        Some(settings::CursorShapeSettings {
                            normal: Some(settings::CursorShape::Bar),
                            ..Default::default()
                        });
                });
            });
        });
        cx.set_state("ˇone two three", Mode::Normal);

        cx.simulate_keystrokes("g z");

        assert!(
            matches!(cx.active_operator(), Some(Operator::SeekellJump { .. })),
            "expected SeekellJump operator to be active"
        );
        cx.update_editor(|editor, _, _| {
            assert_eq!(editor.cursor_shape(), CursorShape::Bar);
        });
    }

    #[gpui::test]
    async fn test_vim_visual_jump_extends_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        bind_vim_jump_to_word(&mut cx, "g z");
        cx.set_state("one «twoˇ» three four", Mode::Visual);

        jump_to_word_with_keystrokes(&mut cx, "g z", "three");

        cx.assert_state("one «two tˇ»hree four", Mode::Visual);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_vim_visual_jump_extends_selection_backward(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        bind_vim_jump_to_word(&mut cx, "g z");
        cx.set_state("one two «threeˇ» four", Mode::Visual);

        jump_to_word_with_keystrokes(&mut cx, "g z", "one");

        cx.assert_state("«ˇone two three» four", Mode::Visual);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_extends_selection_forward(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("one «twoˇ» three four", Mode::SeekellSelect);

        jump_to_word(&mut cx, "four");

        cx.assert_state("one «two three fourˇ»", Mode::SeekellSelect);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_extends_selection_backward_from_forward_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("one «twoˇ» three four", Mode::SeekellSelect);

        jump_to_word(&mut cx, "one");

        cx.assert_state("«ˇone two» three four", Mode::SeekellSelect);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_extends_reversed_selection_backward(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("one two «ˇthree» four", Mode::SeekellSelect);

        jump_to_word(&mut cx, "one");

        cx.assert_state("«ˇone two three» four", Mode::SeekellSelect);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_prioritizes_nearby_targets_before_truncating(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        let cursor_index = 850usize;
        let target_word = format!("w{:03}", cursor_index + 1);
        let early_word = "w010".to_string();
        let text = (0..900usize)
            .map(|index| {
                let word = format!("w{index:03}");
                if index == cursor_index {
                    format!("ˇ{word}")
                } else {
                    word
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        cx.set_state(&text, Mode::SeekellNormal);

        let labels = seekell_jump_labels_for_full_buffer(&mut cx);

        assert_eq!(labels.len(), SEEKELL_JUMP_LABEL_LIMIT);
        assert!(
            labels.iter().any(|(_, word)| word == &target_word),
            "expected nearby target {target_word:?} to survive truncation"
        );
        assert!(
            !labels.iter().any(|(_, word)| word == &early_word),
            "expected distant early target {early_word:?} to be truncated first"
        );
    }

    #[gpui::test]
    async fn test_seekell_jump_label_ordering_alternates_directions(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("aaa bbb ccc ˇddd eee fff ggg", Mode::SeekellNormal);

        let first_labels = seekell_jump_labels_for_full_buffer(&mut cx)
            .into_iter()
            .take(6)
            .collect::<Vec<_>>();

        assert_eq!(
            first_labels,
            vec![
                ("aa".to_string(), "eee".to_string()),
                ("ab".to_string(), "ccc".to_string()),
                ("ac".to_string(), "fff".to_string()),
                ("ad".to_string(), "bbb".to_string()),
                ("ae".to_string(), "ggg".to_string()),
                ("af".to_string(), "aaa".to_string()),
            ]
        );
    }

    #[gpui::test]
    async fn test_seekell_jump_uses_theme_label_color(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.experimental_theme_overrides = Some(ThemeStyleContent {
                        colors: ThemeColorsContent {
                            vim_seekell_jump_label_foreground: Some("#00ff00".into()),
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                });
            });
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();

        let configured_label_color =
            cx.update(|_, cx| cx.theme().colors().vim_seekell_jump_label_foreground);
        assert_ne!(
            configured_label_color,
            cx.update(|_, cx| cx.theme().status().error)
        );
        cx.set_state("ˇalpha beta gamma", Mode::SeekellNormal);

        let label_colors = cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let display_snapshot = &snapshot.display_snapshot;
            let buffer_snapshot = display_snapshot.buffer_snapshot();
            let selections = editor.selections.all::<Point>(display_snapshot);
            let skip_data = Vim::seekell_selection_skip_offsets(buffer_snapshot, &selections, false);
            let cursor_offset = selections
                .first()
                .map(|selection| buffer_snapshot.point_to_offset(selection.head()))
                .unwrap_or(MultiBufferOffset(0));
            let style = editor.style(cx);
            let font = style.text.font();
            let font_size = style.text.font_size.to_pixels(window.rem_size());
            let data = Vim::build_seekell_jump_ui_data(
                buffer_snapshot,
                MultiBufferOffset(0),
                buffer_snapshot.len(),
                cursor_offset,
                configured_label_color,
                &skip_data,
                window.text_system(),
                font,
                font_size,
            );

            data.overlays
                .into_iter()
                .map(|overlay| overlay.label.text_color)
                .collect::<Vec<_>>()
        });

        assert!(!label_colors.is_empty());
        assert!(
            label_colors
                .into_iter()
                .all(|color| color == configured_label_color)
        );
    }

    #[gpui::test]
    async fn test_seekell_jump_input_is_case_insensitive(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇone two three", Mode::SeekellNormal);

        cx.simulate_keystrokes("g w");
        let label = seekell_jump_label_for_word(&mut cx, "three");
        let mut chars = label.chars();
        let first = chars
            .next()
            .expect("jump labels are two characters long")
            .to_ascii_uppercase();
        let second = chars
            .next()
            .expect("jump labels are two characters long")
            .to_ascii_uppercase();

        cx.simulate_keystrokes(&format!("{first} {second}"));

        cx.assert_state("one two «threeˇ»", Mode::SeekellNormal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_jump_with_unicode_words(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx.set_state("ˇcafé résumé naïve", Mode::SeekellNormal);

        jump_to_word(&mut cx, "naïve");

        cx.assert_state("café résumé «naïveˇ»", Mode::SeekellNormal);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_project_search_opens_in_normal_mode(cx: &mut gpui::TestAppContext) {
        VimTestContext::init(cx);

        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/dir"),
            json!({
                "file_a.rs": "// File A.",
                "file_b.rs": "// File B.",
            }),
        )
        .await;

        let project = project::Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
        let window_handle =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window_handle
            .read_with(cx, |mw, _| mw.workspace().clone())
            .unwrap();

        cx.update(|cx| {
            VimTestContext::init_keybindings(true, cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |store| store.seekell_mode = Some(true));
            })
        });

        let cx = &mut VisualTestContext::from_window(window_handle.into(), cx);

        workspace.update_in(cx, |workspace, window, cx| {
            ProjectSearchView::deploy_search(workspace, &DeploySearch::default(), window, cx)
        });

        let search_view = workspace.update_in(cx, |workspace, _, cx| {
            workspace
                .active_pane()
                .read(cx)
                .items()
                .find_map(|item| item.downcast::<ProjectSearchView>())
                .expect("Project search view should be active")
        });

        project_search::perform_project_search(&search_view, "File A", cx);

        search_view.update(cx, |search_view, cx| {
            let vim_mode = search_view
                .results_editor()
                .read(cx)
                .addon::<VimAddon>()
                .map(|addon| addon.entity.read(cx).mode);

            assert_eq!(vim_mode, Some(Mode::SeekellNormal));
        });
    }

    #[gpui::test]
    async fn test_scroll_with_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Start with a selection
        cx.set_state(
            indoc! {"
            «lineˇ» one
            line two
            line three
            line four
            line five"},
            Mode::SeekellNormal,
        );

        // Scroll down, selection should collapse
        cx.simulate_keystrokes("ctrl-d");
        cx.assert_state(
            indoc! {"
            line one
            line two
            line three
            line four
            line fiveˇ"},
            Mode::SeekellNormal,
        );

        // Make a new selection
        cx.simulate_keystroke("b");
        cx.assert_state(
            indoc! {"
            line one
            line two
            line three
            line four
            line «ˇfive»"},
            Mode::SeekellNormal,
        );

        // And scroll up, once again collapsing the selection.
        cx.simulate_keystroke("ctrl-u");
        cx.assert_state(
            indoc! {"
            line one
            line two
            line three
            line ˇfour
            line five"},
            Mode::SeekellNormal,
        );

        // Enter select mode
        cx.simulate_keystroke("v");
        cx.assert_state(
            indoc! {"
            line one
            line two
            line three
            line «fˇ»our
            line five"},
            Mode::SeekellSelect,
        );

        // And now the selection should be kept/expanded.
        cx.simulate_keystroke("ctrl-d");
        cx.assert_state(
            indoc! {"
            line one
            line two
            line three
            line «four
            line fiveˇ»"},
            Mode::SeekellSelect,
        );
    }

    #[gpui::test]
    async fn test_seekell_insert_end_of_line(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Ensure that, when lines are selected using `x`, pressing `shift-a`
        // actually puts the cursor at the end of the selected lines and not at
        // the end of the line below.
        cx.set_state(
            indoc! {"
            line oˇne
            line two"},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("x");
        cx.assert_state(
            indoc! {"
            «line one
            ˇ»line two"},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("shift-a");
        cx.assert_state(
            indoc! {"
            line oneˇ
            line two"},
            Mode::Insert,
        );

        cx.set_state(
            indoc! {"
            line «one
            lineˇ» two"},
            Mode::SeekellNormal,
        );

        cx.simulate_keystrokes("shift-a");
        cx.assert_state(
            indoc! {"
            line one
            line twoˇ"},
            Mode::Insert,
        );
    }

    #[gpui::test]
    async fn test_seekell_replace_uses_graphemes(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state("«Hällöˇ» Wörld", Mode::SeekellNormal);
        cx.simulate_keystrokes("r 1");
        cx.assert_state("«11111ˇ» Wörld", Mode::SeekellNormal);

        cx.set_state("«e\u{301}ˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("r 1");
        cx.assert_state("«1ˇ»", Mode::SeekellNormal);

        cx.set_state("«🙂ˇ»", Mode::SeekellNormal);
        cx.simulate_keystrokes("r 1");
        cx.assert_state("«1ˇ»", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_start_of_document(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // gg lands at column 0 of the first line, regardless of current column
        cx.set_state(
            indoc! {"
            foo
              barˇbaz"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("g g");
        cx.assert_state(
            indoc! {"
            ˇfoo
              barbaz"},
            Mode::SeekellNormal,
        );

        // gg with an active selection collapses to column 0 of the first line
        cx.set_state(
            indoc! {"
            foo
            «bar bazˇ»"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("g g");
        cx.assert_state(
            indoc! {"
            ˇfoo
            bar baz"},
            Mode::SeekellNormal,
        );

        // a count goes to that line number at column 0
        cx.set_state(
            indoc! {"
            line one
            line two
              line threeˇ"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("2 g g");
        cx.assert_state(
            indoc! {"
            line one
            ˇline two
              line three"},
            Mode::SeekellNormal,
        );

        // a count larger than the number of lines clips to the last line
        cx.set_state(
            indoc! {"
            line one
            line two
            ˇline three"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("9 9 9 g g");
        cx.assert_state(
            indoc! {"
            line one
            line two
            ˇline three"},
            Mode::SeekellNormal,
        );

        // v gg extends the selection backward to col 0 of the first line
        cx.set_state(
            indoc! {"
            line one
            ˇline two
            line three"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("v g g");
        cx.assert_state(
            indoc! {"
            «ˇline one
            l»ine two
            line three"},
            Mode::SeekellSelect,
        );

        // gg in select mode with a reversed selection extends further backward
        cx.set_state(
            indoc! {"
            line one
            line «ˇtwo»
            line three"},
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("g g");
        cx.assert_state(
            indoc! {"
            «ˇline one
            line two»
            line three"},
            Mode::SeekellSelect,
        );
    }

    #[gpui::test]
    async fn test_seekell_goto_line(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // <count G> lands at column 0 of the target line
        cx.set_state(
            indoc! {"
            line one
              line two
            line ˇthree"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("2 shift-g");
        cx.assert_state(
            indoc! {"
            line one
            ˇ  line two
            line three"},
            Mode::SeekellNormal,
        );

        // including when targeting the current line
        cx.set_state(
            indoc! {"
            line one
              line two
            line ˇthree"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("3 shift-g");
        cx.assert_state(
            indoc! {"
            line one
              line two
            ˇline three"},
            Mode::SeekellNormal,
        );

        // but not when count is missing entirely
        cx.set_state(
            indoc! {"
            line one
              line two
            line ˇthree"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("shift-g");
        cx.assert_state(
            indoc! {"
            line one
              line two
            line ˇthree"},
            Mode::SeekellNormal,
        );

        // bare shift-g does not exit select mode
        cx.set_state(
            indoc! {"
            line one
              line two
            line ˇthree"},
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("shift-g");
        cx.assert_state(
            indoc! {"
            line one
              line two
            line ˇthree"},
            Mode::SeekellSelect,
        );

        // shift-g with count jumps without extending the selection, unlike <count>gg
        cx.set_state(
            indoc! {"
            line one
              line two
            line «ˇthree»"},
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("1 shift-g");
        cx.assert_state(
            indoc! {"
            ˇline one
              line two
            line three"},
            Mode::SeekellSelect,
        );
    }

    #[gpui::test]
    async fn test_seekell_end_of_document(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // ge lands at column 0 of the last line, regardless of current column
        cx.set_state(
            indoc! {"
              fooˇbar
            baz"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("g e");
        cx.assert_state(
            indoc! {"
              foobar
            ˇbaz"},
            Mode::SeekellNormal,
        );

        // ge with an active selection collapses to column 0 of the last line
        cx.set_state(
            indoc! {"
            «foo barˇ»
            baz"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("g e");
        cx.assert_state(
            indoc! {"
            foo bar
            ˇbaz"},
            Mode::SeekellNormal,
        );

        // a count is ignored; ge always goes to the last line
        cx.set_state(
            indoc! {"
              line oneˇ
            line two
            line three"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("2 g e");
        cx.assert_state(
            indoc! {"
              line one
            line two
            ˇline three"},
            Mode::SeekellNormal,
        );

        // v ge extends the selection to col 0 of the last line
        cx.set_state(
            indoc! {"
            ˇline one
            line two
            line three"},
            Mode::SeekellNormal,
        );
        cx.simulate_keystrokes("v g e");
        cx.assert_state(
            indoc! {"
            «line one
            line two
            lˇ»ine three"},
            Mode::SeekellSelect,
        );

        // ge in select mode with a reversed selection extends forward to the last line
        cx.set_state(
            indoc! {"
            line one
            line «ˇtwo»
            line three"},
            Mode::SeekellSelect,
        );
        cx.simulate_keystrokes("g e");
        cx.assert_state(
            indoc! {"
            line one
            line tw«o
            lˇ»ine three"},
            Mode::SeekellSelect,
        );
    }

    #[gpui::test]
    async fn test_seekell_go_to_hunk(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.set_state(
            indoc! {"
            ˇone
            two
            three"},
            Mode::SeekellNormal,
        );
        cx.set_head_text(indoc! {"
            one
            CHANGED
            three"});
        cx.run_until_parked();

        cx.simulate_keystrokes("]");
        assert_eq!(
            cx.active_operator(),
            Some(Operator::SeekellNext { around: true })
        );

        cx.simulate_keystrokes("g");
        cx.assert_state(
            indoc! {"
            one
            ˇtwo
            three"},
            Mode::SeekellNormal,
        );
        assert_eq!(cx.active_operator(), None);

        cx.set_state(
            indoc! {"
            one
            two
            ˇthree"},
            Mode::SeekellNormal,
        );
        cx.set_head_text(indoc! {"
            one
            CHANGED
            three"});
        cx.run_until_parked();

        cx.simulate_keystrokes("[");
        assert_eq!(
            cx.active_operator(),
            Some(Operator::SeekellPrevious { around: true })
        );

        cx.simulate_keystrokes("g");
        cx.assert_state(
            indoc! {"
            one
            ˇtwo
            three"},
            Mode::SeekellNormal,
        );
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_seekell_rename_uses_visible_cursor_position(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new_typescript(cx).await;
        cx.enable_seekell();

        cx.set_state(
            "const before = 2; console.log(«beforeˇ»)",
            Mode::SeekellNormal,
        );

        let expected_position = cx.to_lsp(MultiBufferOffset(
            "const before = 2; console.log(befor".len(),
        ));
        let def_range = cx.lsp_range("const «beforeˇ» = 2; console.log(before)");
        let tgt_range = cx.lsp_range("const before = 2; console.log(«beforeˇ»)");
        let mut prepare_request = cx
            .set_request_handler::<lsp::request::PrepareRenameRequest, _, _>(
                move |_, params, _| async move {
                    assert_eq!(params.position, expected_position);
                    Ok(Some(lsp::PrepareRenameResponse::Range(tgt_range)))
                },
            );
        let mut rename_request = cx.set_request_handler::<lsp::request::Rename, _, _>(
            move |url, params, _| async move {
                Ok(Some(lsp::WorkspaceEdit {
                    changes: Some(
                        [(
                            url.clone(),
                            vec![
                                lsp::TextEdit::new(def_range, params.new_name.clone()),
                                lsp::TextEdit::new(tgt_range, params.new_name),
                            ],
                        )]
                        .into(),
                    ),
                    ..Default::default()
                }))
            },
        );

        cx.simulate_keystrokes("space r");
        prepare_request.next().await.unwrap();
        cx.simulate_input("after");
        cx.simulate_keystrokes("enter");
        rename_request.next().await.unwrap();

        cx.assert_state("const after = 2; console.log(afterˇ)", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_trim_selections(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // Canonical case: a line selection (as produced by `x`) including its
        // trailing newline. `_` strips the leading indent and trailing newline.
        cx.set_state("«    indented line\nˇ»next line\n", Mode::SeekellNormal);
        cx.simulate_keystrokes("_");
        cx.assert_state("    «indented lineˇ»\nnext line\n", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_trim_selections_all_whitespace(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // An entirely-whitespace selection is filtered out before trimming.
        // When every selection filters out, Seekell falls back to
        // `collapse_selection` + `keep_primary_selection`, which collapses the
        // primary selection to a one-char cursor at head - 1 (the last
        // whitespace char of the original selection).
        cx.set_state("aa«    ˇ»next\n", Mode::SeekellNormal);
        cx.simulate_keystrokes("_");
        cx.assert_state("aa   ˇ next\n", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_seekell_trim_selections_consumes_count(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        // A count is meaningless for `_`, but it must not leak into the next
        // command.
        cx.set_state("«  aa  ˇ»\nbbb\nccc\n", Mode::SeekellNormal);
        cx.simulate_keystrokes("2 _");
        cx.assert_state("  «aaˇ»  \nbbb\nccc\n", Mode::SeekellNormal);
        cx.simulate_keystrokes("x");
        cx.assert_state("«  aa  \nˇ»bbb\nccc\n", Mode::SeekellNormal);
    }

    #[gpui::test]
    async fn test_insert_line_with_multi_keybinding_to_seekell_normal(cx: &mut gpui::TestAppContext) {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();

        cx.update(|_, cx| {
            cx.bind_keys([KeyBinding::new(
                "j j",
                SwitchToSeekellNormalMode,
                Some("vim_mode == insert"),
            )]);
        });

        cx.set_state("hello worldˇ\n", Mode::Insert);
        cx.simulate_keystrokes("j j");
        cx.assert_state("hello worldˇ\n", Mode::SeekellNormal);
        cx.simulate_keystrokes("o");
        cx.assert_state("hello world\nˇ\n", Mode::Insert);
    }
}
