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

## How the code is organized (verify before relying on this)

- `crates/vim/` holds vim mode and also helix mode. Look at `src/vim.rs`, `src/state.rs`
  (the `Mode` enum and cursor shape per mode), `src/helix.rs`, `src/normal.rs`.
- `crates/vim_mode_setting/` holds the settings that toggle vim / helix mode. Seekell's
  toggle follows the same pattern.
- `assets/keymaps/vim.json` is the keymap that vim and helix modes match on via key
  contexts (for example `vim_mode == normal`). Seekell gets its own section, and a new
  context identifier such as `seekell_mode == goto`.
- Default settings live under `assets/settings/`. Add the seekell setting there too.

Seekell was started by copying helix mode and stripping it down. Anything still named
"helix" inside seekell code is a leftover that should be renamed or removed.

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
