---
title: Seekell Mode - Zed
description: Seekell, an Emacs-flavoured modal keymap for Zed. Edit mode is the home mode; META mode runs commands on plain keys.
---

# Seekell Mode

_Work in progress. Every binding below is provisional._

Seekell is an Emacs-flavoured modal keymap with two modes:

- **Edit mode** is the home mode. Typing inserts text and Ctrl chords run commands. It uses a bar cursor.
- **META mode** (`ctrl-r`) is for looking over the code and acting on larger parts of it. Plain keys run commands and nothing is typed. It uses a block cursor. You stay in META mode until a command starts typing, or you press `escape` or `i`.

Commands also switch modes on their own: commands that start typing go to edit mode, and jumps from the goto menu (buffer start / end, definition, references, type definition, implementation, diagnostics, git changes, matching bracket, back / forward) go to META mode. A jump to another file opens it in META mode too. Selecting never changes the mode: selections, multiple cursors and searches made in edit mode stay in edit mode (press `ctrl-r` to act on them in META mode).

Menus (goto, window, command, transform) open with a prefix key; their keys run commands. In both modes, `ctrl-g` / `ctrl-o` / `ctrl-x` / `ctrl-t` open a menu that stays open while you hold Ctrl: Ctrl chords run the menu's keys without Ctrl, so `ctrl-o ctrl-l ctrl-l` moves two panes right. Releasing Ctrl closes the menu and puts you in edit mode, unless a jump in it went to META mode. In META mode, plain `g` / `o` / `x` / `t` open the same menus for one command, and you stay in META mode. In a menu, a key it doesn't bind is ignored and closes the menu; `escape` goes to edit mode.

Enable it with `"seekell_mode": true`. Its bindings live in `assets/keymaps/seekell.json`, loaded on top of Zed's default keymap, so any key it doesn't bind keeps its usual Zed behaviour. A key it does bind belongs to seekell alone: Zed's default binding for that key never runs in seekell modes. Your own `keymap.json` still overrides it.

## Edit mode

These Ctrl chords also work in META mode, except that the ones that change text switch to edit mode there.

| Keys                                | Action                                                                 |
| ----------------------------------- | ---------------------------------------------------------------------- |
| `ctrl-h` `ctrl-j` `ctrl-k` `ctrl-l` | left / down / up / right (`ctrl-h` / `ctrl-l` extend a soft selection) |
| `ctrl-w` / `ctrl-b`                 | select to the next word end / previous word start                      |
| `ctrl-alt-w` / `ctrl-alt-b`         | same, for whitespace-separated WORDs                                   |
| `ctrl-e`                            | select to the line end; at a line end, on to the next line's end       |
| `ctrl-a`                            | select to the indentation, then column 0, then the previous line       |
| `ctrl-shift-h/j/k/l`                | extend a soft selection left / down / up / right                       |
| `alt-k` / `alt-j`                   | expand / shrink the selection to the syntax node                       |
| `ctrl-;` / `alt-;`                  | remove the selection / swap the selection's ends                       |
| `ctrl-%`                            | select all                                                             |
| `ctrl-y` / `ctrl-d`                 | copy / cut                                                             |
| `ctrl-alt-d`                        | delete the selection without copying it                                |
| `ctrl-p`                            | paste (previous entry when completions are showing)                    |
| `ctrl-u` / `alt-u`                  | undo / redo                                                            |
| `ctrl-backspace`                    | delete the next character                                              |
| `ctrl->` / `ctrl-<`                 | indent / outdent                                                       |
| `ctrl-/` / `ctrl-?`                 | open search; in the search bar, next / previous match                  |
| `ctrl-s`                            | select regex matches inside the selection (`enter` selects them)       |
| `ctrl-c` / `alt-c`                  | add a cursor (with its selection) below / above                        |
| `ctrl-,`                            | keep one cursor                                                        |
| `alt-n` / `alt-p` / `ctrl-alt-n`    | add the next / previous / every occurrence                             |
| `ctrl-n` / `ctrl-tab`               | open completions, or next / previous entry                             |
| `ctrl-r`                            | META mode                                                              |

Selections made with the select commands are _soft_: the next command removes them before it runs, so typing just deselects and inserts at the cursor. Left / right (`ctrl-h` / `ctrl-l` or the arrows) extend or shrink a soft selection instead, and copy, cut, delete, swap ends, add cursor, the line commands, the command palette and the menu commands keep it.

## META mode

| Keys                  | Action                                                        |
| --------------------- | ------------------------------------------------------------- |
| `h` `j` `k` `l`       | left / down / up / right                                      |
| `H` `J` `K` `L`       | extend the selection                                          |
| `w` / `b`             | select to the next word end / previous word start             |
| `e` / `a`             | select to the line end / line start                           |
| `+` / `-`             | expand / shrink to the enclosing syntax node                  |
| `]` / `[`             | next / previous sibling syntax node                           |
| `(` / `)`             | start / end of the enclosing syntax node                      |
| `alt-k` / `alt-j`     | move the lines up / down                                      |
| `d` / `D` / `m`       | duplicate / delete / join lines                               |
| `#` / `>` / `<` / `=` | toggle comments / indent / outdent / format                   |
| `y` / `p`             | copy / paste                                                  |
| `u` / `U`             | undo / redo                                                   |
| `/`                   | search                                                        |
| `@`                   | replay the keyboard macro                                     |
| `g` / `o` / `x` / `t` | the goto / window / command / transform menu, for one command |
| `escape` / `i`        | edit mode                                                     |

These switch to edit mode, because they start typing:

| Keys                                                     | Action                                                                                |
| -------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| `ctrl-h` / `ctrl-l`                                      | type before / after the block cursor (or the selection)                               |
| `ctrl-j` / `ctrl-k`                                      | move down / up, then type                                                             |
| `ctrl-e` / `ctrl-a`                                      | select to the line end / start, then type (with a selection: extend it, stay in META) |
| `A` / `I`                                                | type at the line end / indentation                                                    |
| `ctrl-d` `ctrl-alt-d` `ctrl-p` `ctrl-backspace` `ctrl-n` | as in edit mode, then type                                                            |

## Menus

With `"which_key": { "enabled": true }` in your settings, a popup lists the open menu's keys after `which_key.delay_ms` (1000 by default).

The keys below are the menu's own keys; with a Ctrl menu, press them with Ctrl held (`ctrl-g ctrl-s`).

| Prefix               | Keys                           | Action                                                     |
| -------------------- | ------------------------------ | ---------------------------------------------------------- |
| `ctrl-g` (META: `g`) | `s` / `e` / `g`                | buffer start / buffer end / go to line                     |
|                      | `w` / `v`                      | jump to a word: select it / select up to it                |
|                      | `d` / `r` / `t` / `i`          | definition / references / type definition / implementation |
|                      | `o` / `y`                      | outline / project symbols                                  |
|                      | `n` / `p`, `]` / `[`           | next / previous diagnostic, git change                     |
|                      | `m` / `b` / `f`                | matching bracket / back / forward                          |
| `ctrl-o` (META: `o`) | `w` / `q` / `o`                | next pane / close this pane / close the other panes        |
|                      | `v` / `s`                      | split right / split down                                   |
|                      | `h` `j` `k` `l`                | focus the pane left / down / up / right                    |
|                      | `b` / `[` / `]` / `c`          | tab switcher / previous tab / next tab / close tab         |
|                      | `z` / `e` / `t` / `a`          | zoom / left, bottom, right dock                            |
|                      | `>` `<` `+` `-`                | resize the pane                                            |
| `ctrl-x` (META: `x`) | `ctrl-s` / `ctrl-f` / `ctrl-c` | save / find file / quit                                    |
|                      | `r` / `a` / `h` / `=`          | rename / code actions / hover / format                     |
|                      | `i`                            | inline assist                                              |
|                      | `q` / `e`                      | start or stop recording the keyboard macro / replay it     |
| `ctrl-t` (META: `t`) | `u` `l` `t` `e` `~`            | upper / lower / title / sentence / opposite case           |
|                      | `s` `k` `c` `p`                | snake / kebab / camel / Pascal case                        |
|                      | `o` / `r` / `d` / `w`          | sort / reverse / deduplicate lines / rewrap                |

Terminals (including the agent panel's terminal threads) have no seekell modes, but the window menu works there too: `ctrl-o h`, `ctrl-o w`, `ctrl-o v` and so on. A lone `ctrl-o` still reaches the program in the terminal after Zed's chord timeout (about a second).
