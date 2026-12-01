# CLAUDE.md

This is a personal fork of the Zed editor (Rust). The goal of the fork is to add a new
editing mode called **seekell**: an Emacs-flavoured modal keymap, toggled by a setting the
same way vim mode and helix mode are. Everything else in Zed should stay as close to
upstream as possible.

## Project goal: seekell mode

Seekell is NOT vim or helix. There is no normal mode.

- **Edit mode is the home mode.** Every editor starts in it. It behaves like a normal
  editor: typing inserts text, Ctrl chords do the commands.
- **Review mode** (`C-r`) is for looking over the code and acting on larger parts of the
  file, not for normal editing. Nothing is typed. Plain `h/j/k/l` move, `H/J/K/L` extend
  a soft selection; plain keys run "big" commands (move / duplicate / delete lines,
  comment, indent, syntax nodes…); other Ctrl chords work as in edit mode. Commands that
  start typing switch to edit mode: `C-h` / `C-l` (type before / after the block cursor or
  the selection), `C-j` / `C-k` (move, then type), open line (`o`/`O`), append / insert
  (`A`/`I`), and the text-changing chords `C-d`, `C-M-d`, `C-p`, `C-backspace`, `C-n`.
  Block cursor. Escape (or `i`) goes to edit mode.
- **Prefix keys enter sub-modes.** Pressing certain chords switches to a temporary
  sub-mode where further keys run commands. Planned sub-modes (keys are NOT final):
  - goto mode (planned key: `C-g`)
  - window / pane / buffer mode (planned key: `C-o`)
  - command / AI mode (`C-x`), including keyboard macros
  - transform mode (`C-t`): case conversion, sorting / reversing / deduplicating lines
  - more may be added later
- **Sub-modes use a hollow block cursor** so the user can see at a glance they are not in
  plain edit mode. Edit mode uses a bar cursor.
- Finishing a sub-mode command returns to the base mode it was entered from (edit or
  review). Escape always returns to edit mode.
- **Sub-modes last while Ctrl is held**: the prefix chord opens the sub-mode, Ctrl chords
  run its keys without Ctrl (`ctrl-o ctrl-l ctrl-l`), and releasing Ctrl returns to the base
  mode, even if no command ran. A pending jump label survives the release. Only when a
  sub-mode is entered without Ctrl (command palette) is it one-shot on plain keys. Base
  modes (edit, review) are toggled instead.
- The keybinding layout is still being designed. Treat every binding as provisional, keep
  bindings in the keymap file rather than hardcoded in Rust, and do not invent bindings
  the user has not asked for.

### Reference design

The design originates from the user's Emacs implementation (`keybindings.org`, with states
edit / normal / visual / menu). Ideas worth porting, when asked:

- Movement on `C-h/j/k/l`, word selection on `C-w` / `C-b`, line selection, and
  line-start/line-end selection extension.
- "Soft selections": a selection made by a select command is removed by the next command
  (typing just deselects), unless the command is marked as keeping the selection
  (select commands, copy, cut). The selection is extended with C-h and C-l, but removed by all other things (except command palette).
- Multiple cursors via add-cursor-above/below. Zed has native multi-cursor, so reuse its
  actions instead of porting the Emacs logic.

Do not port anything from the Emacs design wholesale. Check what Zed already offers first.

## How seekell is wired in (verified 2026-11-30)

Seekell is not an independent crate: it is another flavour of the shared `Vim` state
machine in `crates/vim/`, with its own keymap file. The helix leftovers were removed;
only jump-to-word labels were kept. Keep this section up to date as seekell changes. Use
function and type names to find code (`rg`), not line numbers.

### Runtime flow

1. Setting `"seekell_mode": true` → `SeekellModeSetting`
   (`crates/vim_mode_setting/src/vim_mode_setting.rs`). The vim, helix and seekell toggles
   switch each other off.
2. `load_default_keymap` in `crates/zed/src/zed.rs` loads `assets/keymaps/seekell.json`
   with `vim::load_seekell_keymap` **instead of** `vim.json` when seekell is on. Seekell
   owns every key it binds: the loader puts a generated `null` binding (same keys, same
   context) before each seekell binding. Seekell's bindings outrank the `null`s, and the
   `null`s hide Zed's default and base-keymap bindings for those keys, so a key never falls
   through to a Zed default, even when an action propagates (`editor::MoveUp` on the first
   line). Keys seekell doesn't bind keep Zed's defaults. The user's `keymap.json` still
   wins. `test_seekell_keymap_loads` in `zed.rs` loads the file strictly, so a misspelled
   action fails that test (`cargo test -p zed --bin zed test_seekell_keymap_loads`).
3. `Vim::enabled()` is true for seekell, so every full-mode editor gets a `Vim` state
   object. `Vim::new` starts in `Mode::SeekellEdit`.
4. `Vim::extend_key_context` sets `vim_mode == seekell_edit` / `seekell_review` /
   `seekell_goto` / `seekell_window` / `seekell_command` / `seekell_transform` and the
   `seekell_mode` flag.
   Seekell modes do NOT add `VimControl`. While a jump label is pending,
   `vim_mode == waiting`.
5. Keys in `seekell.json` dispatch Zed's own `editor::` / `pane::` / `workspace::` actions
   where possible, and `vim::Seekell*` / `vim::SwitchToSeekell*Mode` actions otherwise.
6. Sub-modes: `seekell_enter_sub_mode` records the base mode in `Vim::seekell`
   (`SeekellState::base_mode`) and, when Ctrl is down, starts the hold (below). Without a
   hold, `Vim::observe_keystrokes` calls `seekell_observe_keystroke`, which returns to the
   base mode (`seekell_return_to_base_mode`) after any action except the ones listed in
   `keeps_sub_mode_open` (entering a sub-mode, starting a jump). Before dispatch, `seekell_before_keystroke` swallows any sub-mode key
   whose binding doesn't come from `seekell.json` or the user's keymap (checked with
   `is_seekell_binding` / `KeybindSource::from_meta`) and returns to the base mode, so Zed's
   default bindings (`ctrl-k`, `ctrl-h`…) can't run there.
   - Held Ctrl: a Ctrl chord with no sub-mode binding of its own runs the binding of the
     same key without Ctrl (`seekell_binding_without_ctrl`, dispatched with
     `window.dispatch_action` and recorded for macros with `VimGlobals::observe_action`).
     The hold (`seekell_hold_sub_mode`) starts when the sub-mode is entered with Ctrl down
     (or on any Ctrl chord in it): the `SeekellHeldSubMode` global records the mode and the
     holding `Vim`, and a task polls `window.modifiers()` every 25 ms (gpui only reports
     modifier changes to the focused element, and seekell has no element). On release,
     `release_held_sub_mode` returns the holder to its base mode, unless a jump label is
     pending. The hold follows focus:
     `Vim::focused` / `Vim::blurred` call `seekell_focused` (enter the held sub-mode if
     Ctrl is still down) and `seekell_blurred` (leave any sub-mode). Non-editor panes
     (terminal, project panel) end the chain.
7. Soft selections: the select commands store `SeekellState::soft_selection` (the
   selections plus where they collapse to), in both base modes. Zed's own selection actions
   listed in `creates_soft_selection` (syntax node expand / shrink / siblings,
   `SelectLeft/Right/Up/Down`) become soft through `seekell_observe_keystroke`, so no
   wrapper actions are needed. `keeps_soft_selection` treats an `action::Sequence` like its
   first action. `seekell::intercept_keystrokes` (registered in
   `Vim::new`) runs before every keystroke, resolves the binding with
   `Keymap::bindings_for_input`, and collapses the selection unless the action is in
   `keeps_soft_selection`. After a keeping action, `seekell_observe_keystroke` stores the
   new selections. If the editor's selections no longer match the stored ones (mouse,
   search…), the selection is no longer soft. Actions run without a keystroke (command
   palette, menus) never collapse it.
8. `ctrl-s` is `vim::SeekellSelectInSelection`: with a non-empty selection it dispatches
   the shared `vim::HelixSelectRegex` (search bar, regex, within the selection), otherwise
   it does nothing. Seekell binds `enter` in `BufferSearchBar && !in_replace` to
   `vim::SeekellSearchSubmit` (workspace action, `register_workspace_actions`, called from
   vim's workspace setup): after `HelixSelectRegex` (`vim.search.helix_select`) it runs
   vim's `search_submit`, which selects every match; otherwise it dispatches
   `search::SelectNextMatch`, Zed's normal `enter`. `buffer_search::Deploy` resets the flag.
9. Keyboard macros reuse vim's recorder (`VimGlobals::recording_register`, keystroke
   observers, `Vim::replay_register`), always in register `q`
   (`SeekellToggleMacroRecording`, `SeekellReplayMacro`). Replayed actions skip the
   keystroke hook, so `seekell_collapse_soft_selection` records an explicit
   `vim::SeekellCollapseSoftSelection` when it collapses during a recording. During a
   replay, entering a sub-mode and starting a jump are no-ops.
10. Which-key for sub-modes: `extend_key_context` adds the `seekell_sub_mode` flag in a
   sub-mode (not while a jump label is pending). The `which_key` crate checks the focused
   context after the frame that follows each keystroke (`update_seekell_sub_mode_popup`),
   opens `WhichKeyModal::new_for_seekell_sub_mode` after `which_key.delay_ms`, and closes it
   when the flag is gone. It lists only seekell (`KeybindSource::Vim`) and user bindings,
   the same rule the sub-mode uses to swallow keys. Needs `"which_key": { "enabled": true }`.

### Mode plumbing (shared code: edit minimally)

- `crates/vim/src/state.rs`
  - `enum Mode` holds `SeekellEdit`, `SeekellReview`, `SeekellGoto`, `SeekellWindow`,
    `SeekellCommand`, `SeekellTransform`. The `Display` impl gives the status-bar label.
  - `Mode::is_seekell()`, `Mode::is_seekell_base_mode()` and `Mode::is_seekell_sub_mode()`:
    every new seekell mode must be added there.
  - `enum Operator` holds only `SeekellJump` (pending jump label, with a
    `SeekellJumpKind`: select the word / select from the cursor), also listed in `id()`, `status()`,
    `is_waiting()` and `starts_dot_recording()`.
- `crates/vim/src/vim.rs`
  - `Vim::new`: the starting mode, and the soft-selection keystroke interceptor.
  - The `seekell: SeekellState` field on `Vim` (soft selection, base mode).
  - `focused` / `blurred`: call `seekell_focused` / `seekell_blurred`.
  - Workspace setup: calls `seekell::register_workspace_actions`.
  - `switch_mode`: when seekell is enabled, any non-seekell mode requested by shared vim
    code becomes `SeekellEdit`.
  - `cursor_shape`: `Bar` for edit mode, `Block` for review mode, `Hollow` for sub-modes.
  - `editor_input_enabled`: true in `SeekellEdit` (like `Insert`), false in review mode
    and sub-modes.
  - `extend_key_context`, `observe_keystrokes` (sub-mode hook and jump label input),
    `clear_operator` (clears jump labels), `transaction_undone`, `clip_at_line_ends`,
    `state_for_editor_settings` (edit predictions show in edit mode).
- Exhaustive `match self.mode` arms that ignore seekell: `motion.rs` (two),
  `object.rs`, `normal/convert.rs`, and more in `vim.rs`; `rg SeekellTransform` finds every
  place a new mode must be added.
- `crates/vim/src/mode_indicator.rs`: status-bar colours (review mode reuses the edit-mode
  colours). Theme keys
  `vim.seekell_edit.*`, `vim.seekell_sub_mode.*` and `vim.seekell_jump_label.foreground`
  live in `settings_content`, `theme` and `theme_settings`.
- Test helper: `VimTestContext::enable_seekell()` in `src/test/vim_test_context.rs`
  turns vim off, seekell on, and rebinds `default-macos.json` + `seekell.json` (loaded
  with `load_seekell_keymap_allow_partial_failure`, because actions from crates the vim
  tests don't link are missing there).

### Seekell's own code (free to change)

- `crates/vim/src/seekell.rs`: the `actions!` list (every `vim::Seekell*` and
  `vim::SwitchToSeekell*Mode` name), `register()`, the sub-mode hook, the selection
  commands (word / WORD / line / line-end / line-start / collapse / keep newest),
  edit before / after the cursor (`seekell_edit_beside_cursor`), select-in-selection, macros, `creates_soft_selection` / `keeps_soft_selection`,
  the held-Ctrl logic, the word jump labels (`seekell_start_jump`,
  `handle_seekell_jump_input`, `seekell_jump_to_target` and the label layout helpers), and
  the tests at the end.
- To remove a feature: delete the action in `actions!`, its line in `register()`, its
  function, any `Operator` variant, and its bindings in `seekell.json`, all in the same
  change.

### Keymap

- Layer order (`load_default_keymap`): Zed default keymap → base keymap (none when "Zed"
  is selected) → `seekell.json` → specific overrides → the user's `keymap.json`. The
  binding with the deeper context wins (Editor beats Pane beats Workspace). Between
  equally deep bindings, the one loaded later wins, so `seekell.json` overrides Zed's
  default `Editor` bindings for the same chords. Use "dev: open key context view" in the
  running editor to see which binding fires.
- `vim.json` contains no seekell bindings and must stay identical to upstream.
- Terminals have no `Vim` state, so no seekell modes. The window commands are `ctrl-o`
  chords in the `Terminal` context instead (`test_seekell_terminal_window_chords` in
  `zed.rs`). Keep them in sync with the window sub-mode keys.
- The edit-mode section's context is `Editor && (vim_mode == seekell_edit || vim_mode ==
  seekell_review)`, so its Ctrl chords also work in review mode. The review section comes
  after it and binds plain keys, overrides `C-h/j/k/l` and the text-changing chords so they
  switch to edit mode (`vim::SeekellEditBefore/After`, or `action::Sequence` with
  `vim::SwitchToSeekellEditMode`), plus `null` for keys that would edit text (`enter`,
  `backspace`…). In review mode `alt-j/k` move lines and `+`/`-` expand / shrink (in edit
  mode `alt-j/k` shrink / expand).
- Not ported yet: mouse selections becoming soft, visual mode (`C-v`, not wanted for
  now), cycle paste (`M-p`, Zed has no kill ring), AI commands in the `ctrl-x` sub-mode
  beyond inline assist (`i`).

### Settings and UI toggles (done, leave alone)

`crates/settings_content/src/settings_content.rs`, `assets/settings/default.json`,
`crates/zed/src/zed/quick_action_bar.rs`, `crates/settings_ui/src/page_data.rs`.

`crates/which_key/` has the seekell sub-mode popup (`seekell_sub_mode_label`,
`bindings_for_seekell_sub_mode`, `update_seekell_sub_mode_popup`, a configurable popup
header in `pending_bindings.rs`, and a test). Its pending-keystrokes indicator is upstream
again, so it also shows half-typed chords (`cmd-k …`) in seekell.

## Other fork additions (not seekell-specific)

- **Language-server ghost text**: `"edit_predictions": { "provider": "language_server" }`
  shows the first completions-menu entry as ghost text (`tab` accepts). Delegate in
  `crates/language_server_edit_prediction/`; the `EditPredictionProvider::LanguageServer`
  variant is wired into `edit_prediction_registry.rs` (zed), `edit_prediction_button.rs`,
  `language_settings.rs` (`debounce_for`), `edit_prediction.rs` and `agent_ui.rs`. Docs in
  `docs/src/ai/edit-prediction.md`.

## Rules for working in this repo

- **Keep seekell isolated.** Put new logic in seekell's own module and keymap section. Do
  not change vim or helix behaviour. If a change to shared vim code is unavoidable, keep it
  minimal and say so, because it makes merging upstream harder.
- **Reuse before writing.** Prefer calling existing vim/editor motions, selection helpers
  and actions over reimplementing them.
- **Name everything `seekell`.** Modules, actions, namespaces, `Mode` variants, setting
  keys and keymap contexts. Never leave a half-renamed identifier: it either fails to
  compile (duplicate registration) or silently binds to the old behaviour.
- **Keymap and Rust stay in sync.** When removing or renaming an action, update its
  keybindings in the same change. When adding an action, add (or ask about) its binding.
- **Small, compiling steps.** Make one change at a time and keep the tree building after
  each one so a break is easy to trace.
- **Upstream style.** Follow Zed's own conventions: if the repo has a `.rules` or
  `AGENTS.md`, read it and obey it. In general: no `unwrap()` / panicking indexing in
  non-test code, propagate errors with `?`, do not silently discard errors with `let _ =`,
  use full words for variable names, and do not add `mod.rs` files.
- **Do not touch** unrelated crates, the collaboration/telemetry code, or the upstream
  keymaps, except to register seekell.

## Testing seekell
- Where possible add tests next to existing vim/helix tests, using the same test
  harness, covering: mode switching, returning to edit mode, and each sub-mode's key.
- For things only visible in the UI (hollow cursor, keymap precedence), say clearly that
  they need a manual check in the running editor instead of claiming they work.

## Working style

- If a request is ambiguous about keybindings or mode behaviour, ask. The design is still
  evolving and guessing creates rework.
- Before large changes (new sub-mode, anything touching shared vim code), outline the plan
  and the files involved first.
- When finishing a task, list what was changed, what was verified (compiled, tested, run),
  and what still needs a manual check.
