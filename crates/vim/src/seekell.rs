//! Seekell: an Emacs-flavoured modal keymap.
//!
//! There are two modes. Edit mode, where every editor starts, types text and runs commands
//! on Ctrl chords. META mode is for working on larger parts of a file: plain keys run
//! commands and nothing is typed; commands that start typing switch back to edit mode.
//! Escape always returns to edit mode.
//!
//! Menus (goto, window, command, transform) are opened by a prefix key; their keys run
//! commands. A menu opened with a Ctrl chord stays open while Ctrl is held (Ctrl chords run
//! the menu's keys without Ctrl, so `ctrl-o ctrl-l ctrl-l` works), and releasing Ctrl closes
//! it and goes to edit mode. A menu opened with a plain key (META mode) runs one command
//! and leaves you in the mode you were in.
//! All bindings live in `assets/keymaps/seekell.json`.
//!
//! Selections made by the select commands are "soft": the next command removes them
//! before it runs (so typing just deselects), unless that command keeps the selection
//! (see `keeps_soft_selection`).

use editor::actions::{
    AddSelectionAbove, AddSelectionBelow, Copy, Cut, DeleteLine, DuplicateLineDown,
    DuplicateLineUp, Indent, JoinLines, MoveLeft, MoveLineDown, MoveLineUp, MoveRight, Outdent,
    SelectAllMatches, SelectDown, SelectLargerSyntaxNode, SelectLeft, SelectNext,
    SelectNextSyntaxNode, SelectPrevious, SelectPreviousSyntaxNode, SelectRight,
    SelectSmallerSyntaxNode, SelectUp, SwapSelectionEnds, ToggleComments,
};
use editor::display_map::{DisplayPoint, DisplayRow, DisplaySnapshot, ToDisplayPoint};
use editor::movement::{self, FindRange};
use editor::{
    Anchor, Editor, MultiBufferOffset, NavigationOverlayKey, NavigationOverlayLabel,
    NavigationTargetOverlay, SelectionEffects,
};
use gpui::{
    Action, App, Context, Focusable as _, Font, Global, Hsla, KeyBinding, Keystroke,
    KeystrokeEvent, Modifiers, Pixels, Subscription, WeakEntity, Window, WindowTextSystem, actions,
};
use language::{CharKind, Point, Selection};
use multi_buffer::{MultiBufferRow, MultiBufferSnapshot, ToOffset as _};
use settings::{ActionSequence, KeybindSource, KeymapFile, KeymapFileLoadResult};
use std::time::Duration;
use text::{Bias, SelectionGoal};
use theme::ActiveTheme as _;
use ui::px;
use util::ResultExt as _;
use workspace::Workspace;

use crate::helix::HelixSelectRegex;
use crate::state::{Mode, Operator, ReplayableAction, SeekellJumpKind, SeekellJumpLabel};
use crate::{Vim, VimAddon};
use std::ops::Range;

enum SeekellJumpNavigationOverlay {}

pub(crate) const SEEKELL_JUMP_OVERLAY_KEY: NavigationOverlayKey =
    NavigationOverlayKey::unique::<SeekellJumpNavigationOverlay>();

actions!(
    vim,
    [
        /// Returns to Seekell edit mode, where typing inserts text.
        SwitchToSeekellEditMode,
        /// Enters Seekell META mode, where plain keys run commands and nothing is typed.
        SwitchToSeekellMetaMode,
        /// Enters Seekell edit mode, but only when no selection is made; with a selection,
        /// stays in the current mode.
        SwitchToSeekellEditModeIfNoSelection,
        /// Enters Seekell META mode after a jump. When the jump opens another editor
        /// (another file, the references list), that editor starts in META mode too.
        SwitchToSeekellMetaModeAfterJump,
        /// Opens the Seekell goto menu.
        SeekellGotoMenu,
        /// Opens the Seekell window / pane / buffer menu.
        SeekellWindowMenu,
        /// Opens the Seekell command menu (files, language server, AI, macros).
        SeekellCommandMenu,
        /// Opens the Seekell transform menu (case conversion, sorting lines…).
        SeekellTransformMenu,
        /// Selects from the cursor to the end of the next word.
        SeekellSelectNextWord,
        /// Selects from the cursor to the start of the previous word.
        SeekellSelectPreviousWord,
        /// Selects from the cursor to the end of the next whitespace-separated WORD.
        SeekellSelectNextBigWord,
        /// Selects from the cursor to the start of the previous whitespace-separated WORD.
        SeekellSelectPreviousBigWord,
        /// Extends the selection's end to the end of the line, then line by line downwards.
        SeekellSelectToLineEnd,
        /// Extends the selection's start to the indentation, then column 0, then line by line upwards.
        SeekellSelectToLineStart,
        /// Removes the selection, leaving the cursor where it was.
        SeekellCollapseSelection,
        /// Moves left, or shrinks / extends a soft selection by one character.
        SeekellLeft,
        /// Moves right, or extends / shrinks a soft selection by one character.
        SeekellRight,
        /// Deletes the selection without copying it to the clipboard.
        SeekellDelete,
        /// Shows two-letter labels on visible words; typing a label selects that word.
        SeekellJumpToWord,
        /// Shows labels on visible words; typing a label selects from the cursor to that word.
        SeekellJumpSelect,
        /// Keeps only the newest selection, removing the other cursors.
        SeekellKeepNewestSelection,
        /// Selects regex matches inside the selection. Does nothing without a selection.
        SeekellSelectInSelection,
        /// Enters edit mode before the block cursor (or at the start of the selection).
        SeekellEditBefore,
        /// Enters edit mode after the block cursor (or at the end of the selection).
        SeekellEditAfter,
        /// Starts recording a keyboard macro, or stops the recording.
        SeekellToggleMacroRecording,
        /// Replays the last recorded keyboard macro.
        SeekellReplayMacro,
        /// Search bar `enter`: after `vim::HelixSelectRegex` (select inside the selection),
        /// selects every match; otherwise goes to the next match.
        SeekellSearchSubmit,
        /// Collapses every selection to its cursor, the way a soft selection collapses
        /// before a command. Macros record it, because replayed commands don't go through
        /// the keystroke hook that collapses soft selections.
        SeekellCollapseSoftSelection,
    ]
);

/// The register seekell records keyboard macros into.
const SEEKELL_MACRO_REGISTER: char = 'q';

pub fn register(editor: &mut Editor, cx: &mut Context<Vim>) {
    Vim::action(
        editor,
        cx,
        |vim, _: &SwitchToSeekellEditMode, window, cx| {
            vim.seekell_return_to_edit_mode(window, cx);
        },
    );
    Vim::action(
        editor,
        cx,
        |vim, _: &SwitchToSeekellMetaMode, window, cx| {
            vim.seekell_enter_meta_mode(window, cx);
        },
    );
    Vim::action(
        editor,
        cx,
        |vim, _: &SwitchToSeekellMetaModeAfterJump, window, cx| {
            // A jump to another editor focuses it later (the language server answers
            // first), so that editor picks up the request when it gets focus.
            cx.set_global(SeekellPendingMetaLanding(true));
            vim.seekell_enter_meta_mode(window, cx);
        },
    );
    Vim::action(editor, cx, |vim, _: &SeekellGotoMenu, window, cx| {
        vim.seekell_open_menu(SeekellMenu::Goto, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellWindowMenu, window, cx| {
        vim.seekell_open_menu(SeekellMenu::Window, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellCommandMenu, window, cx| {
        vim.seekell_open_menu(SeekellMenu::Command, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellTransformMenu, window, cx| {
        vim.seekell_open_menu(SeekellMenu::Transform, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellSelectNextWord, window, cx| {
        vim.seekell_select_from_head(window, cx, next_word_end);
    });
    Vim::action(
        editor,
        cx,
        |vim, _: &SeekellSelectPreviousWord, window, cx| {
            vim.seekell_select_from_head(window, cx, previous_word_start);
        },
    );
    Vim::action(
        editor,
        cx,
        |vim, _: &SeekellSelectNextBigWord, window, cx| {
            vim.seekell_select_from_head(window, cx, next_big_word_end);
        },
    );
    Vim::action(
        editor,
        cx,
        |vim, _: &SeekellSelectPreviousBigWord, window, cx| {
            vim.seekell_select_from_head(window, cx, previous_big_word_start);
        },
    );
    Vim::action(
        editor,
        cx,
        |vim, _: &SwitchToSeekellEditModeIfNoSelection, window, cx| {
            let has_selection = vim
                .update_editor(cx, |_, editor, cx| {
                    editor
                        .selections
                        .all::<Point>(&editor.display_snapshot(cx))
                        .iter()
                        .any(|selection| !selection.is_empty())
                })
                .unwrap_or(false);
            if !has_selection {
                vim.seekell_return_to_edit_mode(window, cx);
            }
        },
    );
    Vim::action(editor, cx, Vim::seekell_select_to_line_end);
    Vim::action(editor, cx, Vim::seekell_select_to_line_start);
    Vim::action(editor, cx, Vim::seekell_collapse_selection);
    Vim::action(editor, cx, |vim, _: &SeekellLeft, window, cx| {
        vim.seekell_move_or_extend(false, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellRight, window, cx| {
        vim.seekell_move_or_extend(true, window, cx);
    });
    Vim::action(editor, cx, Vim::seekell_delete);
    Vim::action(editor, cx, |vim, _: &SeekellJumpToWord, window, cx| {
        vim.seekell_start_jump(SeekellJumpKind::SelectWord, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellJumpSelect, window, cx| {
        vim.seekell_start_jump(SeekellJumpKind::SelectFromCursor, window, cx);
    });
    Vim::action(editor, cx, Vim::seekell_keep_newest_selection);
    Vim::action(editor, cx, Vim::seekell_select_in_selection);
    Vim::action(editor, cx, |vim, _: &SeekellEditBefore, window, cx| {
        vim.seekell_edit_beside_cursor(false, window, cx);
    });
    Vim::action(editor, cx, |vim, _: &SeekellEditAfter, window, cx| {
        vim.seekell_edit_beside_cursor(true, window, cx);
    });
    Vim::action(editor, cx, Vim::seekell_toggle_macro_recording);
    Vim::action(editor, cx, Vim::seekell_replay_macro);
    Vim::action(
        editor,
        cx,
        |vim, _: &SeekellCollapseSoftSelection, window, cx| {
            vim.seekell.soft_selection = None;
            vim.seekell_collapse_selections(window, cx);
        },
    );
}

/// Registers seekell's workspace-level actions (they run outside the editor, for example
/// in the search bar).
pub(crate) fn register_workspace_actions(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &SeekellSearchSubmit, window, cx| {
        let vim = Vim::pane_with_focus(workspace, window, cx)
            .and_then(|pane| pane.read(cx).active_item())
            .and_then(|item| item.act_as::<Editor>(cx))
            .and_then(|editor| editor.read(cx).addon::<VimAddon>().cloned());
        let selects_all_matches = vim
            .as_ref()
            .is_some_and(|vim| vim.entity.read(cx).search.helix_select);
        match vim.as_ref() {
            Some(vim) if selects_all_matches => vim.entity.update(cx, |_, cx| {
                cx.defer_in(window, |vim, window, cx| vim.search_submit(window, cx))
            }),
            _ => window.dispatch_action(search::SelectNextMatch.boxed_clone(), cx),
        }
    });
}

/// Seekell's per-editor state.
#[derive(Default)]
pub(crate) struct SeekellState {
    soft_selection: Option<SeekellSoftSelection>,
    /// The open menu, if any.
    menu: Option<SeekellOpenMenu>,
}

/// A seekell menu. Its keys are bound in `seekell.json` under `seekell_menu == <name>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeekellMenu {
    Goto,
    Window,
    Command,
    Transform,
}

impl SeekellMenu {
    /// The value of the `seekell_menu` key context entry while the menu is open.
    pub(crate) fn name(self) -> &'static str {
        match self {
            SeekellMenu::Goto => "goto",
            SeekellMenu::Window => "window",
            SeekellMenu::Command => "command",
            SeekellMenu::Transform => "transform",
        }
    }
}

#[derive(Clone, Copy)]
struct SeekellOpenMenu {
    menu: SeekellMenu,
    /// Opened with a Ctrl chord: the menu stays open while Ctrl is held, and closing it
    /// goes to edit mode. Otherwise it runs one command and leaves the mode alone.
    held: bool,
    /// A command in this held menu switched to META mode (a jump): closing the menu stays
    /// in META mode instead of going to edit mode.
    lands_in_meta: bool,
}

/// How often a held menu checks whether Ctrl was released. gpui only reports modifier
/// changes to the focused element, which seekell has no hook into.
const HOLD_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// A menu kept open by holding Ctrl. It follows focus: when a command moves focus to
/// another editor while Ctrl is held, that editor opens the same menu.
#[derive(Default)]
struct SeekellHeldMenu(Option<HeldMenu>);

impl Global for SeekellHeldMenu {}

struct HeldMenu {
    menu: SeekellMenu,
    holder: WeakEntity<Vim>,
    /// Tells a polling task whether the hold it watches is still the current one.
    generation: usize,
    /// See `SeekellOpenMenu::lands_in_meta`; carried along when the hold follows focus.
    lands_in_meta: bool,
}

/// Set by `SwitchToSeekellMetaModeAfterJump`: the next seekell editor to get focus starts
/// in META mode. Cleared by the next keystroke in a seekell editor, so it only reaches an
/// editor that the jump itself focused (or one focused with the mouse before any key).
#[derive(Default)]
struct SeekellPendingMetaLanding(bool);

impl Global for SeekellPendingMetaLanding {}

/// A selection made by a seekell select command, removed by the next command. It
/// collapses to its cursor (the selection head), so typing continues where the cursor is.
pub(crate) struct SeekellSoftSelection {
    /// The selections as they were left by the last command that kept them. If the
    /// editor's selections no longer match (a mouse click, a search…), the selection is
    /// no longer soft.
    selections: Vec<Range<Anchor>>,
}

/// Loads `seekell.json`, failing if any binding doesn't load.
///
/// Seekell owns every key it binds: each binding is preceded by a `null` binding for the
/// same keys and context. Seekell's own bindings outrank those, and the `null`s hide every
/// weaker binding (Zed's default and base keymaps) for that key, so a key never falls
/// through to a Zed default, not even when a seekell action propagates it (for example
/// `editor::MoveUp` on the first line). The user's keymap still overrides seekell.
pub fn load_seekell_keymap(cx: &App) -> anyhow::Result<Vec<KeyBinding>> {
    load_seekell_keymap_internal(false, cx)
}

/// Like [`load_seekell_keymap`], but skips bindings whose actions aren't registered.
pub fn load_seekell_keymap_allow_partial_failure(cx: &App) -> anyhow::Result<Vec<KeyBinding>> {
    load_seekell_keymap_internal(true, cx)
}

fn load_seekell_keymap_internal(
    allow_partial_failure: bool,
    cx: &App,
) -> anyhow::Result<Vec<KeyBinding>> {
    let content = settings::seekell_keymap();
    let keymap = KeymapFile::parse(&content)?;
    let null_sections = keymap
        .sections()
        .map(|section| {
            let null_bindings = section
                .bindings()
                .map(|(keystrokes, _)| (keystrokes.clone(), serde_json::Value::Null))
                .collect::<serde_json::Map<_, _>>();
            serde_json::json!({ "context": section.context, "bindings": null_bindings })
        })
        .collect::<Vec<_>>();
    let null_content = serde_json::to_string(&null_sections)?;

    let mut key_bindings = Vec::new();
    for content in [null_content.as_str(), content.as_ref()] {
        match KeymapFile::load(content, cx) {
            KeymapFileLoadResult::Success {
                key_bindings: loaded,
            } => key_bindings.extend(loaded),
            KeymapFileLoadResult::SomeFailedToLoad {
                key_bindings: loaded,
                error_message,
            } => {
                if !allow_partial_failure {
                    anyhow::bail!("Error loading the seekell keymap: {error_message}");
                }
                key_bindings.extend(loaded);
            }
            KeymapFileLoadResult::JsonParseFailure { error } => {
                anyhow::bail!("JSON parse error in the seekell keymap: {error}");
            }
        }
    }
    for key_binding in &mut key_bindings {
        key_binding.set_meta(KeybindSource::Vim.meta());
    }
    Ok(key_bindings)
}

/// Registers the hook that removes a soft selection before the next command runs.
pub(crate) fn intercept_keystrokes(cx: &mut Context<Vim>) -> Subscription {
    let vim = cx.weak_entity();
    cx.intercept_keystrokes(move |keystroke_event, window, cx| {
        vim.update(cx, |vim, cx| {
            vim.seekell_before_keystroke(keystroke_event, window, cx)
        })
        .ok();
    })
}

/// Whether an action makes a soft selection when there is none yet.
/// An action sequence makes one when its first action does.
fn creates_soft_selection(action: &dyn gpui::Action) -> bool {
    if let Some(sequence) = action.as_any().downcast_ref::<ActionSequence>() {
        return sequence
            .0
            .first()
            .is_some_and(|action| creates_soft_selection(action.as_ref()));
    }
    let action = action.as_any();
    action.is::<SelectLargerSyntaxNode>()
        || action.is::<SelectSmallerSyntaxNode>()
        || action.is::<SelectNextSyntaxNode>()
        || action.is::<SelectPreviousSyntaxNode>()
        || action.is::<SelectLeft>()
        || action.is::<SelectRight>()
        || action.is::<SelectUp>()
        || action.is::<SelectDown>()
}

/// Whether an action keeps a soft selection instead of removing it first. An action
/// sequence keeps it when its first action does.
fn keeps_soft_selection(action: &dyn gpui::Action) -> bool {
    if let Some(sequence) = action.as_any().downcast_ref::<ActionSequence>() {
        return sequence
            .0
            .first()
            .is_some_and(|action| keeps_soft_selection(action.as_ref()));
    }
    if creates_soft_selection(action) {
        return true;
    }
    let action = action.as_any();
    action.is::<SeekellSelectNextWord>()
        || action.is::<SeekellSelectPreviousWord>()
        || action.is::<SeekellSelectNextBigWord>()
        || action.is::<SeekellSelectPreviousBigWord>()
        || action.is::<SeekellSelectToLineEnd>()
        || action.is::<SeekellSelectToLineStart>()
        || action.is::<SeekellLeft>()
        || action.is::<SeekellRight>()
        || action.is::<SeekellDelete>()
        || action.is::<SeekellEditBefore>()
        || action.is::<SeekellEditAfter>()
        || action.is::<SeekellKeepNewestSelection>()
        || action.is::<Copy>()
        || action.is::<Cut>()
        || action.is::<SwapSelectionEnds>()
        || action.is::<AddSelectionBelow>()
        || action.is::<AddSelectionAbove>()
        || action.is::<zed_actions::command_palette::Toggle>()
        || action.is::<SelectNext>()
        || action.is::<SelectPrevious>()
        || action.is::<SelectAllMatches>()
        // Selects inside the selection.
        || action.is::<SeekellSelectInSelection>()
        || action.is::<HelixSelectRegex>()
        // Line commands act on the selected lines.
        || action.is::<MoveLineUp>()
        || action.is::<MoveLineDown>()
        || action.is::<DuplicateLineUp>()
        || action.is::<DuplicateLineDown>()
        || action.is::<DeleteLine>()
        || action.is::<JoinLines>()
        || action.is::<Indent>()
        || action.is::<Outdent>()
        || action.is::<ToggleComments>()
        || action.is::<SwitchToSeekellEditMode>()
        || action.is::<SwitchToSeekellEditModeIfNoSelection>()
        || action.is::<SwitchToSeekellMetaMode>()
        || action.is::<SwitchToSeekellMetaModeAfterJump>()
        // Menu commands act on the selection.
        || action.is::<SeekellGotoMenu>()
        || action.is::<SeekellWindowMenu>()
        || action.is::<SeekellCommandMenu>()
        || action.is::<SeekellTransformMenu>()
        || action.is::<SeekellToggleMacroRecording>()
}

/// Whether an action keeps a menu open instead of finishing it.
fn keeps_menu_open(action: &dyn gpui::Action) -> bool {
    let action = action.as_any();
    action.is::<SeekellGotoMenu>()
        || action.is::<SeekellWindowMenu>()
        || action.is::<SeekellCommandMenu>()
        || action.is::<SeekellTransformMenu>()
        || action.is::<SeekellJumpToWord>()
        || action.is::<SeekellJumpSelect>()
}

/// Whether a binding comes from `seekell.json` or the user's keymap (not a Zed default).
fn is_seekell_binding(binding: &KeyBinding) -> bool {
    binding.meta().is_some_and(|meta| {
        matches!(
            KeybindSource::from_meta(meta),
            KeybindSource::Vim | KeybindSource::User
        )
    })
}

/// A plain Ctrl chord (no other modifiers except Shift), as typed while Ctrl is held.
fn is_ctrl_chord(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function
}

/// Ends the held menu, if any: its holder closes it (and goes to edit mode).
fn release_held_menu(window: &mut Window, cx: &mut App) {
    if !cx.has_global::<SeekellHeldMenu>() {
        return;
    }
    let Some(held) = cx.global_mut::<SeekellHeldMenu>().0.take() else {
        return;
    };
    if let Some(holder) = held.holder.upgrade() {
        holder.update(cx, |vim, cx| {
            // A pending jump waits for its label, typed after Ctrl is released.
            if vim.seekell.menu.is_some() && vim.active_operator().is_none() {
                vim.seekell_close_menu(window, cx);
            }
        });
    }
}

/// End of the next word, skipping any punctuation and whitespace before it (Emacs
/// `forward-word`).
fn next_word_end(map: &DisplaySnapshot, point: DisplayPoint) -> DisplayPoint {
    let classifier = map
        .buffer_snapshot()
        .char_classifier_at(point.to_point(map));
    let is_word = |character| classifier.kind(character) == CharKind::Word;
    movement::find_boundary(map, point, FindRange::MultiLine, &mut |left, right| {
        is_word(left) && !is_word(right)
    })
}

/// Start of the previous word, skipping any punctuation and whitespace after it (Emacs
/// `backward-word`).
fn previous_word_start(map: &DisplaySnapshot, point: DisplayPoint) -> DisplayPoint {
    let classifier = map
        .buffer_snapshot()
        .char_classifier_at(point.to_point(map));
    let is_word = |character| classifier.kind(character) == CharKind::Word;
    movement::find_preceding_boundary_display_point(
        map,
        point,
        FindRange::MultiLine,
        &mut |left, right| !is_word(left) && is_word(right),
    )
}

/// End of the next run of non-whitespace characters (an Emacs-style WORD).
fn next_big_word_end(map: &DisplaySnapshot, point: DisplayPoint) -> DisplayPoint {
    movement::find_boundary(map, point, FindRange::MultiLine, &mut |left, right| {
        !left.is_whitespace() && right.is_whitespace()
    })
}

/// Start of the previous run of non-whitespace characters (an Emacs-style WORD).
fn previous_big_word_start(map: &DisplaySnapshot, point: DisplayPoint) -> DisplayPoint {
    movement::find_preceding_boundary_display_point(
        map,
        point,
        FindRange::MultiLine,
        &mut |left, right| left.is_whitespace() && !right.is_whitespace(),
    )
}

fn buffer_line_len(map: &DisplaySnapshot, row: u32) -> u32 {
    map.buffer_snapshot().line_len(MultiBufferRow(row))
}

fn buffer_indent_len(map: &DisplaySnapshot, row: u32) -> u32 {
    map.buffer_snapshot()
        .indent_size_for_line(MultiBufferRow(row))
        .len
}

impl Vim {
    /// Called after every keystroke in a seekell mode, once its action has run.
    pub(crate) fn seekell_observe_keystroke(
        &mut self,
        keystroke_event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(action) = keystroke_event.action.as_ref() else {
            return;
        };
        if let Some(open_menu) = self.seekell.menu {
            if keeps_menu_open(action.as_ref()) {
                return;
            }
            if open_menu.held && is_ctrl_chord(&keystroke_event.keystroke) {
                // Ctrl is still held: stay in the menu until it is released.
                self.seekell_hold_menu(window, cx);
            } else {
                self.seekell_close_menu(window, cx);
            }
        } else if keeps_soft_selection(action.as_ref()) {
            // The command kept (or made) a soft selection: remember what it left behind.
            if self.seekell.soft_selection.take().is_some()
                || creates_soft_selection(action.as_ref())
            {
                self.seekell_make_soft(cx);
            }
        }
    }

    /// Called before every keystroke is dispatched, with the binding it resolves to.
    ///
    /// - Outside a menu, removes the soft selection unless that command keeps it.
    /// - In a menu, a Ctrl chord that the menu doesn't bind runs the same key without Ctrl,
    ///   so the menu's keys work while Ctrl is held.
    /// - In a menu, any other key that seekell (or the user) doesn't bind there is
    ///   swallowed and closes the menu, like an undefined key after an Emacs prefix.
    ///   Without this, Zed's default bindings (`ctrl-k` cuts to the line end…) would run.
    fn seekell_before_keystroke(
        &mut self,
        keystroke_event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.mode.is_seekell() {
            return;
        }
        let Some(editor) = self.editor() else {
            return;
        };
        if !editor.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        // A jump that wanted to land in META mode is over once another key is typed.
        if cx
            .try_global::<SeekellPendingMetaLanding>()
            .is_some_and(|pending| pending.0)
        {
            cx.set_global(SeekellPendingMetaLanding(false));
        }
        let in_menu = self.seekell.menu.is_some();
        if !in_menu && self.seekell.soft_selection.is_none() {
            return;
        }

        let pending_keystrokes = window
            .pending_input_keystrokes()
            .map(|keystrokes| keystrokes.to_vec())
            .unwrap_or_default();
        let mut input = pending_keystrokes.clone();
        input.push(keystroke_event.keystroke.clone());
        let (bindings, pending) = cx
            .key_bindings()
            .borrow()
            .bindings_for_input(&input, &keystroke_event.context_stack);
        if pending {
            // Part of a longer binding: decide once it is complete.
            return;
        }
        let binding = bindings.first();

        if in_menu {
            if binding.is_some_and(is_seekell_binding) {
                return;
            }
            // An unbound key while a jump is pending is a label character.
            if binding.is_none() && self.active_operator().is_some() {
                return;
            }
            cx.stop_propagation();
            if pending_keystrokes.is_empty()
                && self.active_operator().is_none()
                && let Some(action) = self.seekell_binding_without_ctrl(keystroke_event, cx)
            {
                let stays_open = keeps_menu_open(action.as_ref());
                // Keystroke observers don't see this action, so record it for macros here.
                Vim::globals(cx).observe_action(action.boxed_clone());
                window.dispatch_action(action, cx);
                if !stays_open {
                    if self.seekell.menu.is_some_and(|open_menu| open_menu.held) {
                        self.seekell_hold_menu(window, cx);
                    } else {
                        self.seekell_close_menu(window, cx);
                    }
                }
                return;
            }
            self.seekell_close_menu(window, cx);
            return;
        }

        if !pending_keystrokes.is_empty() {
            // The end of a multi-key binding (`cmd-k …`): it acts on the selection.
            return;
        }
        let keeps = binding.is_some_and(|binding| keeps_soft_selection(binding.action()));
        if !keeps {
            self.seekell_collapse_soft_selection(window, cx);
        }
    }

    /// The menu's action for a Ctrl chord's key without Ctrl (`ctrl-l` runs `l`).
    fn seekell_binding_without_ctrl(
        &self,
        keystroke_event: &KeystrokeEvent,
        cx: &App,
    ) -> Option<Box<dyn gpui::Action>> {
        if !is_ctrl_chord(&keystroke_event.keystroke) {
            return None;
        }
        let keystroke = Keystroke {
            modifiers: Modifiers {
                control: false,
                ..keystroke_event.keystroke.modifiers
            },
            key: keystroke_event.keystroke.key.clone(),
            key_char: None,
        };
        let (bindings, _) = cx
            .key_bindings()
            .borrow()
            .bindings_for_input(&[keystroke], &keystroke_event.context_stack);
        let binding = bindings
            .first()
            .filter(|binding| is_seekell_binding(binding))?;
        Some(binding.action().boxed_clone())
    }

    /// The open menu's key context name, if a menu is open.
    pub(crate) fn seekell_menu_name(&self) -> Option<&'static str> {
        self.seekell.menu.map(|open_menu| open_menu.menu.name())
    }

    /// Opens a menu. Opened with Ctrl down (a prefix chord), it stays open while Ctrl is
    /// held; opened otherwise (a plain key in META mode, the command palette), it runs one
    /// command.
    fn seekell_open_menu(
        &mut self,
        menu: SeekellMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A replayed macro runs the recorded menu commands directly.
        if Vim::globals(cx).replayer.is_some() {
            return;
        }
        let held = window.modifiers().control;
        self.seekell.menu = Some(SeekellOpenMenu {
            menu,
            held,
            lands_in_meta: false,
        });
        if held {
            self.seekell_hold_menu(window, cx);
        }
        self.sync_vim_settings(window, cx);
    }

    /// Closes the open menu. A held (Ctrl) menu goes to edit mode; a one-shot menu leaves
    /// the mode alone.
    pub(crate) fn seekell_close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open_menu) = self.seekell.menu.take() else {
            return;
        };
        self.seekell_release_hold(cx);
        if open_menu.held && !open_menu.lands_in_meta {
            if self.mode != Mode::SeekellEdit {
                // Replayed macros don't go through the menu, so record the mode change.
                let globals = Vim::globals(cx);
                if globals.replayer.is_none()
                    && let Some(register) = globals.recording_register
                {
                    globals
                        .recordings
                        .entry(register)
                        .or_default()
                        .push(ReplayableAction::Action(
                            SwitchToSeekellEditMode.boxed_clone(),
                        ));
                }
            }
            self.seekell_return_to_edit_mode(window, cx);
        } else {
            self.sync_vim_settings(window, cx);
        }
    }

    /// Keeps the open menu open until Ctrl is released.
    fn seekell_hold_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open_menu) = self.seekell.menu else {
            return;
        };
        let holder = cx.entity().downgrade();
        let held = cx.default_global::<SeekellHeldMenu>();
        if let Some(current) = held.0.as_mut()
            && current.holder == holder
        {
            current.menu = open_menu.menu;
            current.lands_in_meta = open_menu.lands_in_meta;
            return;
        }
        let generation = held.0.as_ref().map_or(0, |current| current.generation + 1);
        held.0 = Some(HeldMenu {
            menu: open_menu.menu,
            holder,
            generation,
            lands_in_meta: open_menu.lands_in_meta,
        });
        window
            .spawn(cx, async move |cx| {
                loop {
                    cx.background_executor().timer(HOLD_POLL_INTERVAL).await;
                    let still_held = cx.update(|window, cx| {
                        let is_current = cx
                            .try_global::<SeekellHeldMenu>()
                            .and_then(|held| held.0.as_ref())
                            .is_some_and(|held| held.generation == generation);
                        if !is_current {
                            return false;
                        }
                        if window.modifiers().control {
                            return true;
                        }
                        release_held_menu(window, cx);
                        false
                    });
                    if !still_held.log_err().unwrap_or(false) {
                        break;
                    }
                }
            })
            .detach();
    }

    /// Stops holding this editor's menu open.
    fn seekell_release_hold(&mut self, cx: &mut Context<Self>) {
        let holder = cx.entity().downgrade();
        if let Some(held) = cx.try_global::<SeekellHeldMenu>()
            && held.0.as_ref().is_some_and(|held| held.holder == holder)
        {
            cx.global_mut::<SeekellHeldMenu>().0 = None;
        }
    }

    /// Focus moved here. If a menu is held, continue it in this editor.
    /// If a jump asked to land in META mode, this is the editor it focused.
    pub(crate) fn seekell_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if cx
            .try_global::<SeekellPendingMetaLanding>()
            .is_some_and(|pending| pending.0)
        {
            cx.set_global(SeekellPendingMetaLanding(false));
            self.clear_operator(window, cx);
            self.switch_mode(Mode::SeekellMeta, true, window, cx);
        }
        if self.seekell.menu.is_some() || !window.modifiers().control {
            return;
        }
        let Some((menu, lands_in_meta)) = cx
            .try_global::<SeekellHeldMenu>()
            .and_then(|held| held.0.as_ref())
            .map(|held| (held.menu, held.lands_in_meta))
        else {
            return;
        };
        self.seekell_open_menu(menu, window, cx);
        if let Some(open_menu) = self.seekell.menu.as_mut() {
            open_menu.lands_in_meta = lands_in_meta;
        }
        self.seekell_hold_menu(window, cx);
    }

    /// Focus left this editor: a menu only makes sense in the focused editor.
    pub(crate) fn seekell_blurred(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open_menu) = self.seekell.menu.take() else {
            return;
        };
        // The hold moves on with focus; this editor just leaves the menu.
        if open_menu.held && !open_menu.lands_in_meta {
            self.seekell_return_to_edit_mode(window, cx);
        } else {
            self.sync_vim_settings(window, cx);
        }
    }

    fn seekell_current_selections(&mut self, cx: &mut Context<Self>) -> Vec<Range<Anchor>> {
        self.update_editor(cx, |_, editor, _| {
            editor.selections.disjoint_anchor_ranges().collect()
        })
        .unwrap_or_default()
    }

    /// Marks the selections the current command just made as soft.
    fn seekell_make_soft(&mut self, cx: &mut Context<Self>) {
        self.seekell.soft_selection = Some(SeekellSoftSelection {
            selections: self.seekell_current_selections(cx),
        });
    }

    /// Takes the soft selection, if the editor still shows it.
    fn seekell_take_soft_selection(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<SeekellSoftSelection> {
        let soft_selection = self.seekell.soft_selection.take()?;
        (soft_selection.selections == self.seekell_current_selections(cx)).then_some(soft_selection)
    }

    fn seekell_collapse_soft_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.seekell_take_soft_selection(cx).is_none() {
            return;
        }
        self.seekell_collapse_selections(window, cx);
        let globals = Vim::globals(cx);
        if globals.replayer.is_none()
            && let Some(register) = globals.recording_register
        {
            globals
                .recordings
                .entry(register)
                .or_default()
                .push(ReplayableAction::Action(
                    SeekellCollapseSoftSelection.boxed_clone(),
                ));
        }
    }

    fn seekell_collapse_selections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(SelectionEffects::no_scroll(), window, cx, |s| {
                s.move_with(&mut |_, selection| {
                    selection.collapse_to(selection.head(), SelectionGoal::None);
                });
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
            let newest = *editor.selections.newest_anchor();
            editor.change_selections(SelectionEffects::default(), window, cx, |s| {
                s.select_anchors(vec![newest])
            });
        });
    }

    fn seekell_has_selection(&mut self, cx: &mut Context<Self>) -> bool {
        self.update_editor(cx, |_, editor, cx| {
            editor
                .selections
                .all::<MultiBufferOffset>(&editor.display_snapshot(cx))
                .iter()
                .any(|selection| !selection.is_empty())
        })
        .unwrap_or(false)
    }

    fn seekell_select_in_selection(
        &mut self,
        _: &SeekellSelectInSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.seekell_has_selection(cx) {
            window.dispatch_action(HelixSelectRegex.boxed_clone(), cx);
        }
    }

    /// META mode's block cursor covers the character after the cursor position: "before"
    /// keeps the position, "after" moves past that character (but not past the line end).
    /// A selection collapses to its start or end instead.
    fn seekell_edit_beside_cursor(
        &mut self,
        after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.seekell.soft_selection = None;
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let head = selection.head();
                    let point = if !selection.is_empty() {
                        if after {
                            selection.end
                        } else {
                            selection.start
                        }
                    } else if after && head.column() < map.line_len(head.row()) {
                        movement::right(map, head)
                    } else {
                        head
                    };
                    selection.collapse_to(point, SelectionGoal::None);
                });
            });
        });
        self.seekell_return_to_edit_mode(window, cx);
    }

    fn seekell_toggle_macro_recording(
        &mut self,
        _: &SeekellToggleMacroRecording,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let globals = Vim::globals(cx);
        if globals.replayer.is_some() {
            return;
        }
        if let Some(register) = globals.recording_register.take() {
            globals.last_recorded_register = Some(register);
            return;
        }
        // Start after this keystroke's observers ran, so the toggle itself isn't recorded.
        cx.defer(|cx| {
            let globals = Vim::globals(cx);
            globals.recordings.remove(&SEEKELL_MACRO_REGISTER);
            globals.recording_register = Some(SEEKELL_MACRO_REGISTER);
        });
    }

    fn seekell_replay_macro(
        &mut self,
        _: &SeekellReplayMacro,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let globals = Vim::globals(cx);
        if globals.replayer.is_some() {
            return;
        }
        if let Some(register) = globals.recording_register.take() {
            globals.last_recorded_register = Some(register);
        }
        let Some(register) = globals.last_recorded_register else {
            return;
        };
        self.replay_register(register, window, cx);
    }

    /// `SeekellLeft` / `SeekellRight`: extend a soft selection by a character, or move.
    fn seekell_move_or_extend(&mut self, right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(soft_selection) = self.seekell_take_soft_selection(cx) else {
            self.update_editor(cx, |_, editor, cx| {
                if right {
                    editor.move_right(&MoveRight, window, cx);
                } else {
                    editor.move_left(&MoveLeft, window, cx);
                }
            });
            return;
        };
        self.seekell.soft_selection = Some(soft_selection);
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let head = if right {
                        movement::right(map, selection.head())
                    } else {
                        movement::left(map, selection.head())
                    };
                    selection.set_head(head, SelectionGoal::None);
                });
            });
        });
    }

    fn seekell_delete(&mut self, _: &SeekellDelete, window: &mut Window, cx: &mut Context<Self>) {
        self.seekell.soft_selection = None;
        self.update_editor(cx, |_, editor, cx| {
            // Replaces every selection with nothing; empty selections are left alone.
            editor.insert("", window, cx);
        });
    }

    /// Switches to META mode. In a held menu, releasing Ctrl then stays in META mode.
    fn seekell_enter_meta_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open_menu) = self.seekell.menu.as_mut()
            && open_menu.held
        {
            open_menu.lands_in_meta = true;
            self.seekell_hold_menu(window, cx);
        }
        // Clears a pending jump, including its labels.
        self.clear_operator(window, cx);
        self.switch_mode(Mode::SeekellMeta, true, window, cx);
    }

    fn seekell_return_to_edit_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.seekell.menu.take().is_some() {
            self.seekell_release_hold(cx);
        }
        // Clears a pending jump, including its labels.
        self.clear_operator(window, cx);
        self.switch_mode(Mode::SeekellEdit, true, window, cx);
    }

    /// Replaces every selection with a fresh one from its head to `target(head)`.
    fn seekell_select_from_head(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        mut target: impl FnMut(&DisplaySnapshot, DisplayPoint) -> DisplayPoint,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let head = selection.head();
                    selection.set_head_tail(target(map, head), head, SelectionGoal::None);
                });
            });
        });
        self.seekell_make_soft(cx);
    }

    fn seekell_select_to_line_end(
        &mut self,
        _: &SeekellSelectToLineEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let (tail, end) = if selection.is_empty() {
                        (selection.head(), selection.head())
                    } else {
                        (selection.start, selection.end)
                    };
                    let end = end.to_point(map);
                    let max_row = map.buffer_snapshot().max_point().row;
                    // Already at the end of a line: continue to the end of the next one.
                    let at_line_end = end.column == buffer_line_len(map, end.row);
                    let row = if at_line_end && end.row < max_row {
                        end.row + 1
                    } else {
                        end.row
                    };
                    let new_end = Point::new(row, buffer_line_len(map, row)).to_display_point(map);
                    selection.set_head_tail(new_end, tail, SelectionGoal::None);
                });
            });
        });
        self.seekell_make_soft(cx);
    }

    fn seekell_select_to_line_start(
        &mut self,
        _: &SeekellSelectToLineStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let (tail, start) = if selection.is_empty() {
                        (selection.head(), selection.head())
                    } else {
                        (selection.end, selection.start)
                    };
                    let start = start.to_point(map);
                    let indent = buffer_indent_len(map, start.row);
                    // Indentation, then column 0, then the start of the previous line.
                    let new_start = if start.column == 0 {
                        Point::new(start.row.saturating_sub(1), 0)
                    } else if start.column == indent {
                        Point::new(start.row, 0)
                    } else {
                        Point::new(start.row, indent)
                    };
                    selection.set_head_tail(
                        new_start.to_display_point(map),
                        tail,
                        SelectionGoal::None,
                    );
                });
            });
        });
        self.seekell_make_soft(cx);
    }

    fn seekell_collapse_selection(
        &mut self,
        _: &SeekellCollapseSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.seekell.soft_selection = None;
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(SelectionEffects::no_scroll(), window, cx, |s| {
                s.move_with(&mut |_, selection| {
                    selection.collapse_to(selection.head(), selection.goal);
                });
            });
        });
    }

    fn seekell_start_jump(
        &mut self,
        kind: SeekellJumpKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Replayed macros can't type the labels, which depend on what is visible anyway.
        if Vim::globals(cx).replayer.is_some() {
            return;
        }
        let Some(data) = self.collect_seekell_jump_data(window, cx) else {
            return;
        };

        if data.labels.is_empty() {
            self.seekell_close_menu(window, cx);
            return;
        }

        if !self.apply_seekell_jump_ui(data.overlays, window, cx) {
            return;
        }

        self.push_operator(
            Operator::SeekellJump {
                first_char: None,
                labels: data.labels,
                kind,
            },
            window,
            cx,
        );
    }

    pub(crate) fn clear_seekell_jump_ui(&mut self, cx: &mut Context<Self>) {
        self.update_editor(cx, move |_, editor, cx| {
            editor.clear_navigation_overlays(SEEKELL_JUMP_OVERLAY_KEY, cx);
        });
    }

    fn apply_seekell_jump_ui(
        &mut self,
        overlays: Vec<NavigationTargetOverlay>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.clear_seekell_jump_ui(cx);
        self.update_editor(cx, |_, editor, cx| {
            editor.set_navigation_overlays(SEEKELL_JUMP_OVERLAY_KEY, overlays, cx);
        })
        .is_some()
    }

    /// Handles one typed label character. A wrong character cancels the jump. Either way,
    /// a finished jump closes the menu it was started from.
    pub(crate) fn handle_seekell_jump_input(
        &mut self,
        operator: Operator,
        input_char: char,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Operator::SeekellJump {
            first_char,
            labels,
            kind,
        } = operator
        else {
            return;
        };

        let input = input_char.to_ascii_lowercase();
        self.pop_operator(window, cx);

        let Some(first) = first_char else {
            if labels
                .iter()
                .any(|label| label.label[0].eq_ignore_ascii_case(&input))
            {
                self.push_operator(
                    Operator::SeekellJump {
                        first_char: Some(input),
                        labels,
                        kind,
                    },
                    window,
                    cx,
                );
            } else {
                self.clear_seekell_jump_ui(cx);
                self.seekell_close_menu(window, cx);
            }
            return;
        };

        let target = labels.into_iter().find(|label| {
            label.label[0].eq_ignore_ascii_case(&first)
                && label.label[1].eq_ignore_ascii_case(&input)
        });
        self.clear_seekell_jump_ui(cx);
        self.seekell_close_menu(window, cx);
        if let Some(target) = target {
            self.seekell_jump_to_target(target.range, kind, window, cx);
        }
    }

    fn seekell_jump_to_target(
        &mut self,
        target: Range<Anchor>,
        kind: SeekellJumpKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let jumped = self.update_editor(cx, |_, editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let buffer = snapshot.buffer_snapshot();
            let target_start = target.start.to_offset(buffer);
            let target_end = target.end.to_offset(buffer);
            let range = match kind {
                SeekellJumpKind::SelectWord => target_start..target_end,
                SeekellJumpKind::SelectFromCursor => {
                    let head = editor
                        .selections
                        .newest::<MultiBufferOffset>(&snapshot)
                        .head();
                    // Forward jumps include the target word, backward jumps start at it.
                    if target_start >= head {
                        head..target_end
                    } else {
                        head..target_start
                    }
                }
            };
            editor.change_selections(Default::default(), window, cx, |s| s.select_ranges([range]));
        });
        if jumped.is_some() {
            self.seekell_make_soft(cx);
        }
    }

    fn collect_seekell_jump_data(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SeekellJumpUiData> {
        self.update_editor(cx, |_, editor, cx| {
            let snapshot = editor.snapshot(window, cx);
            let display_snapshot = &snapshot.display_snapshot;
            let buffer_snapshot = display_snapshot.buffer_snapshot();
            let visible_range =
                Self::seekell_visible_jump_range(editor, &snapshot, display_snapshot, cx);
            let start_offset = buffer_snapshot.point_to_offset(visible_range.start);
            let end_offset = buffer_snapshot.point_to_offset(visible_range.end);

            let selections = editor.selections.all::<Point>(&display_snapshot);
            let skip_data = Self::seekell_selection_skip_offsets(buffer_snapshot, &selections);

            // Get the primary cursor position for alternating forward/backward labeling
            let cursor_offset = selections
                .first()
                .map(|s| buffer_snapshot.point_to_offset(s.head()))
                .unwrap_or(start_offset);

            let style = editor.style(cx);
            let font = style.text.font();
            let font_size = style.text.font_size.to_pixels(window.rem_size());
            let label_color = cx.theme().colors().vim_seekell_jump_label_foreground;

            let candidates = Self::seekell_collect_jump_candidates(
                buffer_snapshot,
                start_offset,
                end_offset,
                &skip_data,
            );

            Self::build_seekell_jump_ui_data(
                buffer_snapshot,
                candidates,
                end_offset,
                cursor_offset,
                label_color,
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
        candidates: Vec<JumpCandidate>,
        end_offset: MultiBufferOffset,
        cursor_offset: MultiBufferOffset,
        label_color: Hsla,
        text_system: &WindowTextSystem,
        font: Font,
        font_size: Pixels,
    ) -> SeekellJumpUiData {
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
        if start_offset >= end_offset {
            return candidates;
        }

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
                        && !Self::seekell_should_skip_jump_candidate(
                            word_start, absolute, skip_data,
                        )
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
    ) -> SeekellJumpSkipData {
        let mut skip_points = selections
            .iter()
            .map(|selection| buffer.point_to_offset(selection.head()))
            .collect::<Vec<_>>();
        skip_points.sort_unstable();

        // Seekell allows jump targets inside the selection, so no ranges are skipped.
        SeekellJumpSkipData {
            points: skip_points,
            ranges: Vec::new(),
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
        let fit_budget =
            Self::seekell_jump_label_fit_budget(buffer, candidate, end_offset, width_of);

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
    use std::time::Duration;

    use gpui::Modifiers;
    use indoc::indoc;
    use language::CursorShape;

    use crate::{
        state::{Mode, Operator},
        test::VimTestContext,
    };

    async fn seekell_context(cx: &mut gpui::TestAppContext) -> VimTestContext {
        let mut cx = VimTestContext::new(cx, true).await;
        cx.enable_seekell();
        cx
    }

    fn assert_cursor_shape(cx: &mut VimTestContext, shape: CursorShape) {
        cx.update_editor(|editor, _, _| assert_eq!(editor.cursor_shape(), shape));
    }

    /// Returns the label that the active jump assigned to `target_word`.
    fn jump_label_for_word(cx: &mut VimTestContext, target_word: &str) -> String {
        let Some(Operator::SeekellJump { labels, .. }) = cx.active_operator() else {
            panic!("expected an active SeekellJump operator");
        };
        cx.update_editor(|editor, window, cx| {
            let snapshot = editor.snapshot(window, cx);
            let buffer = snapshot.display_snapshot.buffer_snapshot();
            labels
                .into_iter()
                .find(|label| {
                    buffer
                        .text_for_range(label.range.clone())
                        .collect::<String>()
                        == target_word
                })
                .map(|label| label.label.iter().collect::<String>())
                .expect("target word should have a jump label")
        })
    }

    /// Types the two characters of the jump label for `target_word`.
    fn type_jump_label(cx: &mut VimTestContext, target_word: &str) {
        let label = jump_label_for_word(cx, target_word);
        let keys = label
            .chars()
            .map(|character| character.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        cx.simulate_keystrokes(&keys);
    }

    fn release_ctrl(cx: &mut VimTestContext) {
        cx.simulate_modifiers_change(Modifiers::none());
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_starts_in_edit_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        assert_eq!(cx.mode(), Mode::SeekellEdit);
        assert_cursor_shape(&mut cx, CursorShape::Bar);
    }

    #[gpui::test]
    async fn test_edit_mode_types(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇ", Mode::SeekellEdit);
        assert_cursor_shape(&mut cx, CursorShape::Bar);
        cx.simulate_keystrokes("h i space j");
        cx.assert_state("hi jˇ", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_vim_modes_map_to_edit_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇabc", Mode::Normal);
        assert_eq!(cx.mode(), Mode::SeekellEdit);
        cx.set_state("ˇabc", Mode::Insert);
        assert_eq!(cx.mode(), Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_menu_swallows_unbound_keys(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        // Keys that no menu binds, with or without Ctrl. Zed's default `ctrl-k` (cut to
        // line end) and `ctrl-h` (backspace) must not run, and `u` is not typed.
        for (prefix, keys) in [
            ("ctrl-g", ["u", "ctrl-k", "ctrl-h"]),
            ("ctrl-o", ["u", "ctrl-u", "ctrl-u"]),
            ("ctrl-x", ["u", "ctrl-k", "ctrl-u"]),
            ("ctrl-t", ["j", "ctrl-k", "ctrl-h"]),
        ] {
            for key in keys {
                cx.set_state("abˇc def", Mode::SeekellEdit);
                cx.simulate_keystrokes(&format!("{prefix} {key}"));
                cx.assert_state("abˇc def", Mode::SeekellEdit);
            }

            // The menu is closed: keys type again.
            cx.simulate_keystrokes("x");
            cx.assert_state("abxˇc def", Mode::SeekellEdit);
        }
    }

    #[gpui::test]
    async fn test_holding_ctrl_keeps_menu_open(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("one\ntwˇo\nthree", Mode::SeekellMeta);
        cx.simulate_modifiers_change(Modifiers::control());
        // ctrl-e and ctrl-s run the goto menu's `e` and `s`, and the menu stays open.
        cx.simulate_keystrokes("ctrl-g ctrl-e");
        cx.assert_state("one\ntwo\nthreeˇ", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-s");
        cx.assert_state("ˇone\ntwo\nthree", Mode::SeekellMeta);
        // A Ctrl chord the menu binds itself (toggle comments) also keeps it open.
        cx.simulate_keystrokes("ctrl-c ctrl-e");
        cx.assert_state("// one\ntwo\nthreeˇ", Mode::SeekellMeta);

        // Releasing Ctrl closes the menu. A jump ran in it, so it stays in META mode.
        release_ctrl(&mut cx);
        assert_eq!(cx.mode(), Mode::SeekellMeta);
        assert_cursor_shape(&mut cx, CursorShape::Block);
        cx.simulate_keystrokes("ctrl-l x");
        cx.assert_state("// one\ntwo\nthreexˇ", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_releasing_ctrl_after_a_command_goes_to_edit_mode(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut cx = seekell_context(cx).await;
        // A command that isn't a jump: releasing Ctrl goes to edit mode, even from META.
        cx.set_state("ˇone two", Mode::SeekellMeta);
        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_keystrokes("ctrl-t ctrl-u");
        release_ctrl(&mut cx);
        cx.assert_state("«ONEˇ» two", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_releasing_ctrl_without_a_command(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        for mode in [Mode::SeekellEdit, Mode::SeekellMeta] {
            cx.set_state("one\ntwˇo", mode);
            cx.simulate_modifiers_change(Modifiers::control());
            cx.simulate_keystrokes("ctrl-o");
            release_ctrl(&mut cx);
            cx.assert_state("one\ntwˇo", Mode::SeekellEdit);
            // Plain keys type again: the menu is closed.
            cx.simulate_keystrokes("l");
            cx.assert_state("one\ntwlˇo", Mode::SeekellEdit);
        }
    }

    #[gpui::test]
    async fn test_jump_label_typed_after_releasing_ctrl(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇone two three", Mode::SeekellMeta);
        cx.simulate_modifiers_change(Modifiers::control());
        cx.simulate_keystrokes("ctrl-g ctrl-w");
        release_ctrl(&mut cx);
        // The jump still waits for its label, then the Ctrl menu ends in edit mode.
        type_jump_label(&mut cx, "two");
        cx.assert_state("one «twoˇ» three", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_meta_mode_runs_commands_without_typing(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("one\ntwˇo\nthree", Mode::SeekellMeta);
        // Unbound plain keys and editing keys are not typed.
        cx.simulate_keystrokes("z space enter backspace");
        cx.assert_state("one\ntwˇo\nthree", Mode::SeekellMeta);

        cx.simulate_keystrokes("alt-k");
        cx.assert_state("twˇo\none\nthree", Mode::SeekellMeta);
        cx.simulate_keystrokes("alt-j l");
        cx.assert_state("one\ntwoˇ\nthree", Mode::SeekellMeta);

        // Ctrl chords that don't start typing work as in edit mode.
        cx.simulate_keystrokes("ctrl-w");
        cx.assert_state("one\ntwo«\nthreeˇ»", Mode::SeekellMeta);

        // `i` and escape go to edit mode, ctrl-r comes back.
        cx.simulate_keystrokes("i");
        assert_eq!(cx.mode(), Mode::SeekellEdit);
        assert_cursor_shape(&mut cx, CursorShape::Bar);
        cx.simulate_keystrokes("ctrl-r");
        assert_eq!(cx.mode(), Mode::SeekellMeta);
        assert_cursor_shape(&mut cx, CursorShape::Block);
        cx.simulate_keystrokes("escape");
        assert_eq!(cx.mode(), Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_meta_mode_line_commands_keep_soft_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("one\ntwo\nthrˇee", Mode::SeekellMeta);
        // Select two lines, then move both up.
        cx.simulate_keystrokes("a a");
        cx.assert_state("one\n«ˇtwo\nthr»ee", Mode::SeekellMeta);
        cx.simulate_keystrokes("alt-k");
        cx.assert_state("«ˇtwo\nthr»ee\none", Mode::SeekellMeta);
        // Still soft: the next other command removes it (leaving the cursor at its head).
        cx.simulate_keystrokes("j");
        cx.assert_state("two\nˇthree\none", Mode::SeekellMeta);
    }

    #[gpui::test]
    async fn test_plain_menus_stay_in_meta_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("one\ntwˇo", Mode::SeekellMeta);
        cx.simulate_keystrokes("g s");
        cx.assert_state("ˇone\ntwo", Mode::SeekellMeta);
        cx.simulate_keystrokes("g e");
        cx.assert_state("one\ntwoˇ", Mode::SeekellMeta);
        // `a` selects to the line start (soft), the transform menu acts on it.
        cx.simulate_keystrokes("a a t u");
        cx.assert_state("«ˇONE\nTWO»", Mode::SeekellMeta);
        assert_cursor_shape(&mut cx, CursorShape::Block);
        // A plain menu runs one command: `j` moves again.
        cx.simulate_keystrokes("g s j");
        cx.assert_state("ONE\nˇTWO", Mode::SeekellMeta);
        // A key the menu doesn't bind closes it, staying in META mode.
        cx.simulate_keystrokes("o u");
        cx.assert_state("ONE\nˇTWO", Mode::SeekellMeta);
        // Escape always goes to edit mode.
        cx.simulate_keystrokes("x escape");
        assert_eq!(cx.mode(), Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_meta_mode_ctrl_line_selection_starts_typing(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo bar", Mode::SeekellMeta);
        cx.simulate_keystrokes("e");
        cx.assert_state("«foo barˇ»", Mode::SeekellMeta);
        cx.set_state("ˇfoo bar", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-e");
        cx.assert_state("«foo barˇ»", Mode::SeekellEdit);
        // The selection is soft: typing deselects.
        cx.simulate_keystrokes("x");
        cx.assert_state("foo barxˇ", Mode::SeekellEdit);

        // With a selection, ctrl-e / ctrl-a extend it and stay in META mode.
        cx.set_state("o«neˇ»\ntwo\nthree", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-e");
        cx.assert_state("o«ne\ntwoˇ»\nthree", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-a");
        cx.assert_state("«ˇone\ntwo»\nthree", Mode::SeekellMeta);
    }

    #[gpui::test]
    async fn test_jump_in_meta_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇone two three", Mode::SeekellMeta);
        cx.simulate_keystrokes("g w");
        type_jump_label(&mut cx, "two");
        cx.assert_state("one «twoˇ» three", Mode::SeekellMeta);
    }

    #[gpui::test]
    async fn test_keep_newest_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo\nbar\nbaz", Mode::SeekellEdit);
        // Adding cursors stays in edit mode.
        cx.simulate_keystrokes("ctrl-c ctrl-c");
        cx.assert_state("ˇfoo\nˇbar\nˇbaz", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-,");
        cx.assert_state("foo\nbar\nˇbaz", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_meta_mode_shift_movement_extends_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("aˇbc\ndef", Mode::SeekellMeta);
        cx.simulate_keystrokes("shift-l shift-l");
        cx.assert_state("a«bcˇ»\ndef", Mode::SeekellMeta);
        cx.simulate_keystrokes("shift-j");
        cx.assert_state("a«bc\ndefˇ»", Mode::SeekellMeta);
        // Soft: plain movement removes it first, leaving the cursor at its head.
        cx.simulate_keystrokes("h");
        cx.assert_state("abc\ndeˇf", Mode::SeekellMeta);
    }

    #[gpui::test]
    async fn test_meta_mode_ctrl_movement_starts_typing(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        // ctrl-h types before the block cursor, ctrl-l after it.
        cx.set_state("aˇbc", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-h");
        cx.assert_state("aˇbc", Mode::SeekellEdit);
        cx.set_state("aˇbc", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-l");
        cx.assert_state("abˇc", Mode::SeekellEdit);
        // Not past the end of the line.
        cx.set_state("abcˇ\ndef", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-l");
        cx.assert_state("abcˇ\ndef", Mode::SeekellEdit);
        // With a selection: its start or its end.
        cx.set_state("ˇfoo bar", Mode::SeekellMeta);
        cx.simulate_keystrokes("w ctrl-h");
        cx.assert_state("ˇfoo bar", Mode::SeekellEdit);
        cx.set_state("ˇfoo bar", Mode::SeekellMeta);
        cx.simulate_keystrokes("w ctrl-l");
        cx.assert_state("fooˇ bar", Mode::SeekellEdit);
        // ctrl-j / ctrl-k move first.
        cx.set_state("aˇbc\ndef", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-j");
        cx.assert_state("abc\ndˇef", Mode::SeekellEdit);
        cx.set_state("abc\ndˇef", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-k");
        cx.assert_state("aˇbc\ndef", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_meta_mode_commands_that_start_typing(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("  foˇo", Mode::SeekellMeta);
        cx.simulate_keystrokes("shift-a");
        cx.assert_state("  fooˇ", Mode::SeekellEdit);
        cx.set_state("  foˇo", Mode::SeekellMeta);
        cx.simulate_keystrokes("shift-i");
        cx.assert_state("  ˇfoo", Mode::SeekellEdit);

        // ctrl-d cuts the soft selection and starts typing.
        cx.set_state("ˇfoo bar", Mode::SeekellMeta);
        cx.simulate_keystrokes("w ctrl-d");
        cx.assert_state("ˇ bar", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_meta_mode_syntax_siblings(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("fn f() { foo(bˇar, baz) }", Mode::SeekellMeta);
        // The comma is a sibling too.
        cx.simulate_keystrokes("+ ] ]");
        cx.assert_state("fn f() { foo(bar, «ˇbaz») }", Mode::SeekellMeta);
        cx.simulate_keystrokes("[ [");
        cx.assert_state("fn f() { foo(«ˇbar», baz) }", Mode::SeekellMeta);
        // Soft: the next command removes it (collapsing to the cursor) before moving.
        cx.simulate_keystrokes("l");
        cx.assert_state("fn f() { foo(bˇar, baz) }", Mode::SeekellMeta);
    }

    #[gpui::test]
    async fn test_transform_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("«foo_barˇ» x", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-t u");
        cx.assert_state("«FOO_BARˇ» x", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-t c");
        cx.assert_state("«fooBarˇ» x", Mode::SeekellEdit);

        // A menu command acts on a soft selection.
        cx.set_state("ˇfoo bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w ctrl-t u");
        cx.assert_state("«FOOˇ» bar", Mode::SeekellEdit);

        cx.set_state("«c\nb\naˇ»", Mode::SeekellMeta);
        cx.simulate_keystrokes("ctrl-t o");
        cx.assert_state("«a\nb\ncˇ»", Mode::SeekellMeta);
        cx.simulate_keystrokes("t r");
        cx.assert_state("«c\nb\naˇ»", Mode::SeekellMeta);
    }

    #[gpui::test]
    async fn test_keyboard_macro(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo\nbar\nbaz", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-x q");
        cx.run_until_parked();
        // Select a word (soft), type after it, go to the start of the next line.
        cx.simulate_keystrokes("ctrl-w ! ctrl-j home");
        cx.simulate_keystrokes("ctrl-x q");
        cx.assert_state("foo!\nˇbar\nbaz", Mode::SeekellEdit);

        cx.simulate_keystrokes("ctrl-x e");
        cx.run_until_parked();
        // The soft selection collapsed before `!` was typed, as when recording.
        cx.assert_state("foo!\nbar!\nˇbaz", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_expand_and_shrink_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("fn f() { foo(bˇar, baz) }", Mode::SeekellEdit);
        // Expanding stays in edit mode; in META mode, + and - continue.
        cx.simulate_keystrokes("alt-k");
        cx.assert_state("fn f() { foo(«ˇbar», baz) }", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-r +");
        cx.assert_state("fn f() { foo«ˇ(bar, baz)» }", Mode::SeekellMeta);
        cx.simulate_keystrokes("-");
        cx.assert_state("fn f() { foo(«ˇbar», baz) }", Mode::SeekellMeta);
        // The selection is soft: other commands remove it, at the cursor.
        cx.simulate_keystrokes("l");
        cx.assert_state("fn f() { foo(bˇar, baz) }", Mode::SeekellMeta);

        // Shrinking stays in edit mode.
        cx.set_state("fn f() { foo«ˇ(bar, baz)» }", Mode::SeekellEdit);
        cx.simulate_keystrokes("alt-j");
        assert_eq!(cx.mode(), Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_select_next_occurrence_keeps_soft_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo bar foo", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w alt-n");
        cx.assert_state("«fooˇ» bar «fooˇ»", Mode::SeekellEdit);
        // Typing deselects and types at every cursor.
        cx.simulate_keystrokes("x");
        cx.assert_state("fooxˇ bar fooxˇ", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_select_inside_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇone two one\none", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-e");
        cx.assert_state("«one two oneˇ»\none", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-s o n e");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.assert_state("«oneˇ» two «oneˇ»\none", Mode::SeekellEdit);

        // Without a selection, ctrl-s does nothing (typing goes to the buffer).
        cx.set_state("ˇone", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-s x");
        cx.run_until_parked();
        cx.assert_state("xˇone", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_search_enter_goes_to_next_match(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇone two one two", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-/ t w o");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.assert_state("one two one «twoˇ»", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_jump_select(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        // Forward: up to the end of the target word.
        cx.set_state("ˇone two three", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-g v");
        type_jump_label(&mut cx, "two");
        // Stays in edit mode.
        cx.assert_state("«one twoˇ» three", Mode::SeekellEdit);
        // Soft: typing deselects, leaving the cursor at the target.
        cx.simulate_keystrokes("x");
        cx.assert_state("one twoxˇ three", Mode::SeekellEdit);

        // Backward: to the start of the target word.
        cx.set_state("one two threeˇ", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-g v");
        type_jump_label(&mut cx, "two");
        cx.assert_state("one «ˇtwo three»", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_goto_jumps_land_in_meta_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("one\ntwˇo\nthree", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-g s");
        cx.assert_state("ˇone\ntwo\nthree", Mode::SeekellMeta);
        assert_cursor_shape(&mut cx, CursorShape::Block);

        cx.simulate_keystrokes("g e");
        cx.assert_state("one\ntwo\nthreeˇ", Mode::SeekellMeta);

        // Matching bracket.
        cx.set_state("fn f() ˇ{ x }", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-g m");
        cx.assert_state("fn f() { x }ˇ", Mode::SeekellMeta);

        // Escape in the menu still goes to edit mode.
        cx.simulate_keystrokes("g escape x");
        cx.assert_state("fn f() { x }xˇ", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_movement_keys(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("abc\ndˇef", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-k");
        cx.assert_state("aˇbc\ndef", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-l");
        cx.assert_state("abˇc\ndef", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-j");
        cx.assert_state("abc\ndeˇf", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-h");
        cx.assert_state("abc\ndˇef", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_select_words(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo.bar baz", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w");
        cx.assert_state("«fooˇ».bar baz", Mode::SeekellEdit);
        // Every press makes a fresh selection starting at the cursor.
        cx.simulate_keystrokes("ctrl-w");
        cx.assert_state("foo«.barˇ» baz", Mode::SeekellEdit);

        cx.set_state("foo.bar bazˇ", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-b");
        cx.assert_state("foo.bar «ˇbaz»", Mode::SeekellEdit);

        cx.set_state("ˇfoo.bar baz", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-alt-w");
        cx.assert_state("«foo.barˇ» baz", Mode::SeekellEdit);

        cx.set_state("foo baz.quxˇ", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-alt-b");
        cx.assert_state("foo «ˇbaz.qux»", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_select_to_line_end(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("oˇne\ntwo\nthree", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-e");
        cx.assert_state("o«neˇ»\ntwo\nthree", Mode::SeekellEdit);
        // Repeating it extends the selection, still in edit mode.
        cx.simulate_keystrokes("ctrl-e");
        cx.assert_state("o«ne\ntwoˇ»\nthree", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_line_start_then_end_stays_in_edit_mode(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("  foo bˇar\nbaz", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-a");
        cx.assert_state("  «ˇfoo b»ar\nbaz", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-e");
        cx.assert_state("  «foo barˇ»\nbaz", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_ctrl_shift_movement_extends_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("aˇbc\ndef", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-shift-l");
        cx.assert_state("a«bˇ»c\ndef", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-shift-l ctrl-shift-j");
        cx.assert_state("a«bc\ndefˇ»", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-shift-h ctrl-shift-k");
        cx.assert_state("a«bˇ»c\ndef", Mode::SeekellEdit);
        // Soft, like shift-h/j/k/l: typing deselects first.
        cx.simulate_keystrokes("x");
        cx.assert_state("abxˇc\ndef", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_select_to_line_start(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state(
            indoc! {"
                x
                    foo bˇar"},
            Mode::SeekellEdit,
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.assert_state(
            indoc! {"
                x
                    «ˇfoo b»ar"},
            Mode::SeekellEdit,
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.assert_state(
            indoc! {"
                x
                «ˇ    foo b»ar"},
            Mode::SeekellEdit,
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.assert_state(
            indoc! {"
                «ˇx
                    foo b»ar"},
            Mode::SeekellEdit,
        );
    }

    #[gpui::test]
    async fn test_collapse_selection(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("«fooˇ» bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-;");
        cx.assert_state("fooˇ bar", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_jump_to_word(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇone two three", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-g w");
        assert!(matches!(
            cx.active_operator(),
            Some(Operator::SeekellJump { .. })
        ));

        let label = jump_label_for_word(&mut cx, "three");
        let mut chars = label.chars();
        let (Some(first), Some(second)) = (chars.next(), chars.next()) else {
            panic!("jump labels are two characters long");
        };
        cx.simulate_keystrokes(&format!("{first} {second}"));
        cx.assert_state("one two «threeˇ»", Mode::SeekellEdit);
        assert_eq!(cx.active_operator(), None);

        // The label keys were not typed, and the selection is soft: typing deselects.
        cx.simulate_keystrokes("x");
        cx.assert_state("one two threexˇ", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_jump_to_word_cancels(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇalpha beta gamma", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-g w escape");
        cx.assert_state("ˇalpha beta gamma", Mode::SeekellEdit);
        assert_eq!(cx.active_operator(), None);

        // `z` is not the first letter of any label here.
        cx.simulate_keystrokes("ctrl-g w z");
        cx.assert_state("ˇalpha beta gamma", Mode::SeekellEdit);
        assert_eq!(cx.active_operator(), None);
    }

    #[gpui::test]
    async fn test_soft_selection_typing_deselects(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        // Selections collapse to the cursor: typing goes where the cursor is.
        cx.set_state("ˇfoo bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w x");
        cx.assert_state("fooxˇ bar", Mode::SeekellEdit);

        cx.set_state("foo barˇ", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-b");
        cx.assert_state("foo «ˇbar»", Mode::SeekellEdit);
        cx.simulate_keystrokes("x");
        cx.assert_state("foo xˇbar", Mode::SeekellEdit);

        cx.set_state("foo bˇar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-a x");
        cx.assert_state("xˇfoo bar", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_soft_selection_removed_by_other_commands(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w backspace");
        cx.assert_state("foˇ bar", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_plain_selection_is_not_soft(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("«fooˇ» bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("x");
        cx.assert_state("xˇ bar", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_soft_selection_extends_with_left_and_right(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w ctrl-l");
        cx.assert_state("«foo ˇ»bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-h ctrl-h");
        cx.assert_state("«foˇ»o bar", Mode::SeekellEdit);
        // Still soft after extending.
        cx.simulate_keystrokes("x");
        cx.assert_state("foxˇo bar", Mode::SeekellEdit);

        // Without a soft selection they just move.
        cx.simulate_keystrokes("ctrl-l");
        cx.assert_state("foxoˇ bar", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_soft_selection_copy_cut_delete(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        // Copy keeps the selection.
        cx.set_state("ˇfoo bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w ctrl-y");
        cx.assert_state("«fooˇ» bar", Mode::SeekellEdit);
        cx.simulate_keystrokes("x ctrl-p");
        cx.assert_state("fooxfooˇ bar", Mode::SeekellEdit);

        // Cut puts the text on the clipboard.
        cx.set_state("ˇone two", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w ctrl-d");
        cx.assert_state("ˇ two", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-p");
        cx.assert_state("oneˇ two", Mode::SeekellEdit);

        // Delete leaves the clipboard alone.
        cx.simulate_keystrokes("ctrl-b ctrl-alt-d");
        cx.assert_state("ˇ two", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-p");
        cx.assert_state("oneˇ two", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_soft_selection_with_multiple_cursors(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        cx.set_state("ˇfoo\nbar", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-w ctrl-c");
        cx.assert_state("«fooˇ»\n«barˇ»", Mode::SeekellEdit);
        // META mode acts on every selection; ctrl-l types after each of them.
        cx.simulate_keystrokes("ctrl-r t u ctrl-l x");
        cx.assert_state("FOOxˇ\nBARxˇ", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_up_down_do_not_fall_through_at_buffer_edges(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        // Zed's default ctrl-k (cut to line end) must not run on the first line.
        cx.set_state("ˇabc\ndef", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-k");
        cx.assert_state("ˇabc\ndef", Mode::SeekellEdit);

        // Zed's default ctrl-j (join lines) must not run on the last line.
        cx.set_state("abc\ndefˇ", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-j");
        cx.assert_state("abc\ndefˇ", Mode::SeekellEdit);
    }

    #[gpui::test]
    async fn test_line_edge_selection_continues_across_lines(cx: &mut gpui::TestAppContext) {
        let mut cx = seekell_context(cx).await;
        // C-e at the end of a line goes on to the end of the next line.
        cx.set_state("oneˇ\ntwo", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-e");
        cx.assert_state("one«\ntwoˇ»", Mode::SeekellEdit);

        // C-a at the start of a line goes on to the start of the previous line.
        cx.set_state("one\nˇtwo", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-a");
        cx.assert_state("«ˇone\n»two", Mode::SeekellEdit);

        // Also at column 0 of an indented line, instead of going to the indentation.
        cx.set_state("one\nˇ    two", Mode::SeekellEdit);
        cx.simulate_keystrokes("ctrl-a");
        cx.assert_state("«ˇone\n»    two", Mode::SeekellEdit);
    }
}
