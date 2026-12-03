# CLAUDE.md

This is a personal fork of the Zed editor (Rust). The goal of the fork is to add a new
editing mode called **seekell**: an Emacs-flavoured modal keymap, toggled by a setting the
same way vim mode and helix mode are. Everything else in Zed should stay as close to
upstream as possible.

## Project goal: seekell mode

Seekell is NOT vim or helix. It has exactly two modes, and edit mode is home.

- **Edit mode is the home mode.** Every editor starts in it. It behaves like a normal
  editor: typing inserts text, Ctrl chords do the commands. Bar cursor.
- **META mode** (`C-r`) is for looking over the code and acting on larger parts of the
  file, not for normal editing. Nothing is typed. Plain `h/j/k/l` move, `H/J/K/L` extend
  a soft selection; plain keys run "big" commands (move / duplicate / delete lines,
  comment, indent, syntax nodes…); other Ctrl chords work as in edit mode. You stay in
  META mode after a command, unless it starts typing; those switch to edit mode: `C-h` /
  `C-l` (type before / after the block cursor or the selection), `C-j` / `C-k` (move, then
  type), `C-e` / `C-a` (select to line end / start like `e` / `a`, then type; with a selection
  already made they extend it and stay in META, `vim::SwitchToSeekellEditModeIfNoSelection`), append /
  insert (`A`/`I`), and the text-changing chords `C-d`, `C-M-d`, `C-p`, `C-backspace`,
  `C-n`. Block cursor. Escape (or `i`) goes to edit
  mode.
- **Commands change modes too** (2026-12-02, user's request): typing commands go to edit
  mode, and goto-menu jumps go to META mode (also into a file the jump opens, and after
  releasing Ctrl). **Selections never change the mode** (2026-12-03, user's request): an
  earlier version sent jump-label select, `alt-k`, adding cursors / occurrences, search
  `enter`, `C-S-h/j/k/l` and repeated `C-e` / `C-a` to META; don't add that back. The user
  also rejected: save → META, repeated movement → META, edits that return to META when
  done, editors opening in META mode. The go-to-line / outline / symbol pickers don't
  switch yet.
- **Menus**: goto (`C-g`), window / pane / buffer (`C-o`), command / AI (`C-x`, including
  keyboard macros), transform (`C-t`: case, sorting / reversing / deduplicating lines).
  A menu is a flag on top of the current mode (key context `seekell_menu == goto`…), not
  a `Mode` of its own.
  - **Ctrl menus last while Ctrl is held**, in both modes: Ctrl chords run the menu's
    keys without Ctrl (`ctrl-o ctrl-l ctrl-l`). Releasing Ctrl closes the menu and goes to
    edit mode (also from META mode, also when no command ran), unless a command in it
    switched to META mode (the goto jumps). A pending jump label survives the release.
  - **In META mode, plain `g` / `o` / `x` / `t`** open the same menus for one command, and
    you stay in META mode.
  - In a menu, keys it doesn't bind are swallowed and close it. Escape goes to edit mode.
  - (2026-12-01: an intermediate design made menus plain one-shot key sequences; the user
    wanted held Ctrl back. There used to be Mode variants per sub-mode and a hollow cursor;
    keep menus as a flag and don't add those back without asking.)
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

## How seekell is wired in (verified 2026-12-01)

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
4. `Vim::extend_key_context` sets `vim_mode == seekell_edit` / `seekell_meta` and the
   `seekell_mode` flag.
   Seekell modes do NOT add `VimControl`. While a jump label is pending,
   `vim_mode == waiting`.
5. Keys in `seekell.json` dispatch Zed's own `editor::` / `pane::` / `workspace::` actions
   where possible, and `vim::Seekell*` / `vim::SwitchToSeekell*Mode` actions otherwise.
6. Menus: `vim::Seekell{Goto,Window,Command,Transform}Menu` call `seekell_open_menu`,
   which stores `SeekellState::menu` (`SeekellOpenMenu`: which menu, `held` = opened
   with Ctrl down, `lands_in_meta` = a command in the held menu switched to META, so
   closing it stays there) and starts the hold if `held`. `extend_key_context` then sets
   `seekell_menu == <name>` (not while a jump label is pending); the edit and META sections
   are `&& !seekell_menu`, so only the menu's section matches. `editor_input_enabled` is
   false while a menu is open. After each action, `seekell_observe_keystroke` keeps a held
   menu open on a Ctrl chord and otherwise closes it (`seekell_close_menu`: a held menu
   goes to edit mode unless `lands_in_meta`, a one-shot menu leaves the mode alone), except for the actions in
   `keeps_menu_open` (opening a menu, starting a jump). Before dispatch,
   `seekell_before_keystroke` swallows any menu key whose binding doesn't come from
   `seekell.json` or the user's keymap (`is_seekell_binding` / `KeybindSource::from_meta`)
   and closes the menu, so Zed's defaults (`ctrl-k`, `ctrl-h`…) can't run there.
   - Held Ctrl: a Ctrl chord with no menu binding of its own runs the binding of the same
     key without Ctrl (`seekell_binding_without_ctrl`, dispatched with
     `window.dispatch_action` and recorded for macros with `VimGlobals::observe_action`).
     The `SeekellHeldMenu` global records the menu and the holding `Vim`, and a task polls
     `window.modifiers()` every 25 ms (gpui only reports modifier changes to the focused
     element, and seekell has no element). On release, `release_held_menu` closes the
     holder's menu, unless a jump label is pending (`handle_seekell_jump_input` closes it
     when the jump ends). The hold follows focus: `Vim::focused` / `Vim::blurred` call
     `seekell_focused` (open the held menu if Ctrl is still down) and `seekell_blurred`
     (leave the menu). Non-editor panes (terminal, project panel) end the chain.
   - When a held menu closes to edit mode during a macro recording, it records
     `vim::SwitchToSeekellEditMode`, because replayed macros skip the menus.
7. Soft selections: the select commands store `SeekellState::soft_selection` (the
   selections; they always collapse to the cursor, i.e. the selection head), in both
   modes. Zed's own selection actions
   listed in `creates_soft_selection` (syntax node expand / shrink / siblings,
   `SelectLeft/Right/Up/Down`) become soft through `seekell_observe_keystroke`, so no
   wrapper actions are needed. `keeps_soft_selection` treats an `action::Sequence` like its
   first action. `seekell::intercept_keystrokes` (registered in
   `Vim::new`) runs before every keystroke, resolves the binding with
   `Keymap::bindings_for_input`, and collapses the selection unless the action is in
   `keeps_soft_selection` (which lists the menu openers) or the keystroke completes a
   multi-key binding (`cmd-k …`). Inside a menu nothing collapses it, so menu commands act
   on the selection. After a keeping action, `seekell_observe_keystroke` stores the
   new selections. If the editor's selections no longer match the stored ones (mouse,
   search…), the selection is no longer soft. Actions run without a keystroke (command
   palette, menus) never collapse it.
8. Landing in META mode: keymap bindings are `action::Sequence`s ending in
   `vim::SwitchToSeekellMetaMode` (`seekell_enter_meta_mode`, which also sets the held
   menu's `lands_in_meta`). Goto jumps use `vim::SwitchToSeekellMetaModeAfterJump`
   instead, which also sets the `SeekellPendingMetaLanding` global: the next seekell editor
   that gets focus (`seekell_focused`) switches to META, because a jump to another file
   focuses its editor later. The next keystroke in a focused seekell editor clears it
   (`seekell_before_keystroke`). `creates_soft_selection` treats a sequence like its first
   action. Selection commands never switch modes.
9. `ctrl-s` is `vim::SeekellSelectInSelection`: with a non-empty selection it dispatches
   the shared `vim::HelixSelectRegex` (search bar, regex, within the selection), otherwise
   it does nothing. Seekell binds `enter` in `BufferSearchBar && !in_replace` to
   `vim::SeekellSearchSubmit` (workspace action, `register_workspace_actions`, called from
   vim's workspace setup): after `HelixSelectRegex` (`vim.search.helix_select`) it runs
   vim's `search_submit`, which selects every match; otherwise it dispatches
   `search::SelectNextMatch`, Zed's normal `enter`. `buffer_search::Deploy` resets the flag.
10. Keyboard macros reuse vim's recorder (`VimGlobals::recording_register`, keystroke
   observers, `Vim::replay_register`), always in register `q`
   (`SeekellToggleMacroRecording`, `SeekellReplayMacro`). Replayed actions skip the
   keystroke hook, so `seekell_collapse_soft_selection` records an explicit
   `vim::SeekellCollapseSoftSelection` when it collapses during a recording. During a
   replay, opening a menu and starting a jump are no-ops.

### Mode plumbing (shared code: edit minimally)

- `crates/vim/src/state.rs`
  - `enum Mode` holds `SeekellEdit` and `SeekellMeta`. The `Display` impl gives the
    status-bar label (`EDIT` / `META`).
  - `Mode::is_seekell()`: a new seekell mode must be added there.
  - `enum Operator` holds only `SeekellJump` (pending jump label, with a
    `SeekellJumpKind`: select the word / select from the cursor), also listed in `id()`, `status()`,
    `is_waiting()` and `starts_dot_recording()`.
- `crates/vim/src/vim.rs`
  - `Vim::new`: the starting mode, and the soft-selection keystroke interceptor.
  - The `seekell: SeekellState` field on `Vim` (the soft selection, the open menu).
  - `focused` / `blurred`: call `seekell_focused` / `seekell_blurred`.
  - Workspace setup: calls `seekell::register_workspace_actions`.
  - `switch_mode`: when seekell is enabled, any non-seekell mode requested by shared vim
    code becomes `SeekellEdit`.
  - `cursor_shape`: `Bar` for edit mode, `Block` for META mode.
  - `editor_input_enabled`: true in `SeekellEdit` (like `Insert`), false in META mode and
    while a menu is open.
  - `extend_key_context` (`seekell_menu`), `observe_keystrokes` (menu / soft-selection
    hook and jump label input),
    `clear_operator` (clears jump labels), `transaction_undone`, `clip_at_line_ends`,
    `state_for_editor_settings` (edit predictions show in edit mode).
- Exhaustive `match self.mode` arms that ignore seekell: `motion.rs` (two),
  `object.rs`, `normal/convert.rs`, and more in `vim.rs`; `rg SeekellMeta` finds every
  place a new mode must be added.
- `crates/vim/src/mode_indicator.rs`: status-bar colours (META mode reuses the edit-mode
  colours). Theme keys
  `vim.seekell_edit.*` and `vim.seekell_jump_label.foreground`
  live in `settings_content`, `theme` and `theme_settings`.
- Test helper: `VimTestContext::enable_seekell()` in `src/test/vim_test_context.rs`
  turns vim off, seekell on, and rebinds `default-macos.json` + `seekell.json` (loaded
  with `load_seekell_keymap_allow_partial_failure`, because actions from crates the vim
  tests don't link are missing there).

### Seekell's own code (free to change)

- `crates/vim/src/seekell.rs`: the `actions!` list (every `vim::Seekell*` and
  `vim::SwitchToSeekell*Mode` / `vim::Seekell*Menu` name), `register()`, the menu and
  soft-selection hooks, the held-Ctrl logic, the selection
  commands (word / WORD / line-end / line-start / collapse / keep newest),
  edit before / after the cursor (`seekell_edit_beside_cursor`), select-in-selection, macros, `creates_soft_selection` / `keeps_soft_selection`,
  the word jump labels (`seekell_start_jump`,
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
  `zed.rs`). Keep them in sync with the window menu keys.
- The edit-mode section's context is `Editor && (vim_mode == seekell_edit || vim_mode ==
  seekell_meta)`, so its Ctrl chords also work in META mode. The META section comes
  after it and binds plain keys, overrides `C-h/j/k/l` and the text-changing chords so they
  switch to edit mode (`vim::SeekellEditBefore/After`, or `action::Sequence` with
  `vim::SwitchToSeekellEditMode`), plus `null` for keys that would edit text (`enter`,
  `backspace`…). In META mode `alt-j/k` move lines and `+`/`-` expand / shrink (in edit
  mode `alt-j/k` shrink / expand).
- The edit section binds the Ctrl menu openers (`ctrl-g`…), the META section the plain
  ones (`g`, `o`, `x`, `t`); both open the same menu. The menu sections come after that,
  one per menu, with context `Editor && seekell_menu == <name>`, binding plain keys (held
  Ctrl reaches them through `seekell_binding_without_ctrl`) plus the few explicit Ctrl
  chords (`ctrl-x ctrl-s`…) and `escape`.
- Not ported yet: mouse selections becoming soft, visual mode (`C-v`, not wanted for
  now), cycle paste (`M-p`, Zed has no kill ring), AI commands in the `ctrl-x` menu
  beyond inline assist (`i`).

### Settings and UI toggles (done, leave alone)

`crates/settings_content/src/settings_content.rs`, `assets/settings/default.json`,
`crates/zed/src/zed/quick_action_bar.rs`, `crates/settings_ui/src/page_data.rs`.

`crates/which_key/` has the seekell menu popup (`seekell_menu_label`,
`bindings_for_seekell_menu`, `update_seekell_menu_popup`, `WhichKeyModal::new_for_seekell_menu`,
a configurable popup header in `pending_bindings.rs`, and a test): it shows after
`which_key.delay_ms` while the focused context has `seekell_menu`, listing only seekell
(`KeybindSource::Vim`) and user bindings, the same rule the menu uses to swallow keys. Needs
`"which_key": { "enabled": true }`. Its pending-keystrokes indicator is upstream, so it also
shows half-typed chords (`cmd-k …`).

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
  harness, covering: mode switching, returning to edit mode, and the menu keys.
- For things only visible in the UI (cursor shape, which-key popup, real Ctrl release
  timing, keymap precedence), say clearly that
  they need a manual check in the running editor instead of claiming they work.

## Working style

- If a request is ambiguous about keybindings or mode behaviour, ask. The design is still
  evolving and guessing creates rework.
- Before large changes (a new mode, anything touching shared vim code), outline the plan
  and the files involved first.
- When finishing a task, list what was changed, what was verified (compiled, tested, run),
  and what still needs a manual check.
