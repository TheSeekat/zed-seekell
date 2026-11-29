# CLAUDE.md

This is a personal fork of the Zed editor (Rust). The goal of the fork is to add a new
editing mode called **seekell**: an Emacs-flavoured modal keymap, toggled by a setting the
same way vim mode and helix mode are. Everything else in Zed should stay as close to
upstream as possible.

## Project goal: seekell mode

Seekell is NOT vim or helix. There is no normal mode.

- **Edit mode is the base mode.** It behaves like a normal editor: typing inserts text,
  Ctrl chords do the commands. It is the mode you are in by default and the mode you
  return to.
- **Prefix keys enter sub-modes.** Pressing certain chords switches to a temporary
  sub-mode where further keys run commands. Planned sub-modes (keys are NOT final):
  - goto mode (planned key: `C-g`)
  - window / pane / buffer mode (planned key: `C-o`)
  - AI mode (planned key: `C-x`)
  - more may be added later
- **Sub-modes use a hollow block cursor** so the user can see at a glance they are not in
  plain edit mode. Edit mode uses a bar cursor.
- Escape (or finishing a command, where it makes sense) returns to edit mode.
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

## How seekell is wired in (verified 2026-11-29)

Current state: seekell is a renamed **copy of helix mode** that has not been trimmed yet.
It is not an independent crate: it is another flavour of the shared `Vim` state machine in
`crates/vim/`. Keep this section up to date as seekell changes. Use function and type names
to find code (`rg`), not line numbers.

### Runtime flow

1. Setting `"seekell_mode": true` → `SeekellModeSetting`
   (`crates/vim_mode_setting/src/vim_mode_setting.rs`). The vim, helix and seekell toggles
   switch each other off.
2. `load_default_keymap` in `crates/zed/src/zed.rs` loads **all** of
   `assets/keymaps/vim.json` when seekell is on.
3. `Vim::enabled()` is true for seekell, so every editor gets a `Vim` state object.
   `Vim::new` picks the starting mode (currently `Mode::SeekellNormal`).
4. `Vim::extend_key_context` turns the mode into keymap context: `vim_mode == seekell_normal`
   / `seekell_select`, a `seekell_mode` flag, `VimControl`, `vim_operator == seekell_*`.
5. Keys in `vim.json` dispatch `vim::Seekell*` actions, registered in `seekell::register`.
   Motions go through the shared `Vim::motion` (`motion.rs`), which sends seekell modes to
   `seekell_normal_motion` / `seekell_select_motion`.

### Mode plumbing (shared code: edit minimally)

- `crates/vim/src/state.rs`
  - `enum Mode` holds `SeekellNormal` and `SeekellSelect`. The `Display` impl gives the
    status-bar label.
  - `Mode::is_seekell()`: every new seekell mode must be added here.
  - `enum Operator` holds the pending-key states `SeekellMatch`, `SeekellNext`/`Previous`,
    `SeekellSurround*` and `SeekellJump`. Each variant also appears in `id()` (the
    `vim_operator` context name), `status()`, `is_waiting()` and `starts_dot_recording()`.
- `crates/vim/src/vim.rs`
  - `Vim::new`: the starting mode.
  - `switch_mode`: maps vim `Normal`/`Visual` onto seekell modes when seekell is enabled.
  - `cursor_shape`: the cursor per mode. Target: `CursorShape::Bar` for edit mode,
    `CursorShape::Hollow` for sub-modes.
  - `editor_input_enabled` / `expects_character_input`: whether typing inserts text.
    It is true only for `Insert`/`Replace` today.
  - `extend_key_context`: the context strings for the keymap.
  - The `SwitchToSeekellNormalMode`, `ToggleSeekellMode` and `PushSeekell*` actions and
    their handlers.
  - Jump-label UI: `handle_seekell_jump_input`, `apply_seekell_jump_ui`,
    `SEEKELL_JUMP_OVERLAY_KEY`.
- `crates/vim/src/insert.rs`: Escape out of `Insert` goes to `SeekellNormal`.
- `crates/vim/src/normal.rs`: `SeekellDelete`, `SeekellCollapseSelection`, and the dispatch
  of `SeekellMatch`/`Next`/`Previous` operators to the object selection.
- `crates/vim/src/mode_indicator.rs`: status-bar colours per mode (theme keys
  `vim.seekell_*` live in the `theme` / `settings_content` crates).
- Small `|| seekell` additions also exist in `motion.rs`, `indent.rs`, `object.rs`,
  `surrounds.rs`, `visual.rs` and `normal/{convert,paste,search}.rs`.
- Test helper: `VimTestContext::enable_seekell()` in `src/test/vim_test_context.rs`.

### Seekell's own code (free to change)

- `crates/vim/src/seekell.rs`: the `actions!` list (every `vim::Seekell*` name) and
  `register()`, followed by the helix-style motions, yank, insert, append, select lines,
  regex select, substitute and select next/previous. Jump-to-word labels (`gw`) are a large
  self-contained block (`seekell_jump_to_word` and helpers). The tests at the end are copied
  helix tests.
- `crates/vim/src/seekell/`: `object.rs`, `boundary.rs` and `select.rs` (text objects for
  `mi`/`ma`/`]`/`[`), `surround.rs` (`ms`/`mr`/`md`), `paste.rs`, and `duplicate.rs`
  (duplicate selection above/below).
- To remove a feature: delete the action in `actions!`, its line in `register()`, its
  function, any `Operator` variant, and its bindings in `vim.json`, all in the same change.

### Keymap

- Layer order (`load_default_keymap`): Zed default keymap → base keymap (none when "Zed" is
  selected) → `vim.json` → the user's `keymap.json`. The binding with the more specific
  context wins (Editor beats Pane beats Workspace). Between equally specific bindings, the
  one loaded later wins. `"key": null` hides a key from the same layer and earlier layers.
  Use "dev: open key context view" in the running editor to see which binding fires.
- `assets/keymaps/vim.json` has sections with contexts `vim_mode == seekell_normal`,
  `seekell_select`, `(seekell_normal || seekell_select) && !menu` (the main helix-style
  layout), and `vim_operator == seekell_*`. Seekell was also added to some shared contexts
  such as `(vim_mode == normal || vim_mode == helix_normal || vim_mode == seekell_normal)`.
  Remove seekell from those rather than editing the shared bindings.
- **Known clash:** seekell currently types text in the shared `Mode::Insert`, whose context
  is `vim_mode == insert` with no `seekell_mode` flag, so seekell's typing keys cannot be
  targeted separately and vim's insert section applies (`ctrl-x …` prefix, `ctrl-o`
  TemporaryNormal, `ctrl-w`, `ctrl-k`, …). The planned seekell edit mode needs its own mode
  and context (for example `vim_mode == seekell_edit`, without `VimControl`). Zed's default
  editor bindings then still apply underneath it.

### Settings and UI toggles (done, leave alone)

`crates/settings_content/src/settings_content.rs`, `assets/settings/default.json`,
`crates/zed/src/zed.rs`, `crates/zed/src/zed/quick_action_bar.rs`,
`crates/settings_ui/src/page_data.rs`, `crates/which_key/`.

### Plan for moving to the target design

1. Add a `Mode::SeekellEdit` base mode (bar cursor, `editor_input_enabled` true, its own
   key context) and start in it.
2. Add sub-modes (for example `SeekellGoto`) with a hollow cursor and their own contexts.
3. Trim the helix leftovers (`SeekellNormal`/`SeekellSelect` and the unwanted features)
   one at a time, running `cargo check -p vim` after each step.

Anything still named "helix" inside seekell code is a leftover that should be renamed or
removed.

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
