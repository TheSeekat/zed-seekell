---
title: Seekell Mode - Zed
description: Seekell, an Emacs-flavoured modal keymap for Zed. Edit mode is the base mode; prefix keys enter one-shot sub-modes.
---

# Seekell Mode

_Work in progress. Every binding below is provisional._

Seekell is an Emacs-flavoured modal keymap. Unlike Vim or Helix there is no normal mode:

- **Edit mode** is the base mode. Typing inserts text and Ctrl chords run commands. It uses a bar cursor.
- **Prefix keys** enter a sub-mode with a hollow cursor. The next command runs, and you are back in edit mode. Escape, or any key the sub-mode doesn't bind, cancels.

Enable it with `"seekell_mode": true`. Its bindings live in `assets/keymaps/seekell.json`, loaded on top of Zed's default keymap, so any key it doesn't bind keeps its usual Zed behaviour. A key it does bind belongs to seekell alone: Zed's default binding for that key never runs in seekell modes. Your own `keymap.json` still overrides it.

## Edit mode

| Keys                              | Action                                                             |
| --------------------------------- | ------------------------------------------------------------------ |
| `ctrl-h` `ctrl-j` `ctrl-k` `ctrl-l` | left / down / up / right (`ctrl-h` / `ctrl-l` extend a soft selection) |
| `ctrl-w` / `ctrl-b`               | select to the next word end / previous word start                  |
| `ctrl-alt-w` / `ctrl-alt-b`       | same, for whitespace-separated WORDs                               |
| `alt-l`                           | select the line                                                    |
| `ctrl-e`                          | select to the line end; at a line end, on to the next line's end   |
| `ctrl-a`                          | select to the indentation, then column 0, then the previous line   |
| `ctrl-;` / `alt-;`                | remove the selection / swap the selection's ends                   |
| `ctrl-%`                          | select all                                                         |
| `ctrl-y` / `ctrl-d`               | copy / cut                                                         |
| `ctrl-alt-d`                      | delete the selection without copying it                            |
| `ctrl-p`                          | paste (previous entry when completions are showing)                |
| `ctrl-u` / `alt-u`                | undo / redo                                                        |
| `ctrl-backspace`                  | delete the next character                                          |
| `ctrl->` / `ctrl-<`               | indent / outdent                                                   |
| `ctrl-/` / `ctrl-?`               | open search; in the search bar, next / previous match              |
| `ctrl-c` / `alt-c`                | add a cursor (with its selection) below / above                    |
| `ctrl-,`                          | keep one cursor                                                    |
| `ctrl-n` / `ctrl-tab`             | open completions, or next / previous entry                         |

Selections made with `ctrl-w`, `ctrl-b`, `ctrl-alt-w`, `ctrl-alt-b`, `alt-l`, `ctrl-e` and `ctrl-a` are _soft_: the next command removes them before it runs, so typing just deselects and inserts after the selection. Left / right (`ctrl-h` / `ctrl-l` or the arrows) extend or shrink a soft selection instead, and copy, cut, delete, swap ends, add cursor, the command palette and the sub-mode prefixes keep it.

## Sub-modes

With `"which_key": { "enabled": true }` in your settings, a popup lists the keys of the sub-mode you're in after `which_key.delay_ms` (1000 by default). It shows seekell's bindings and your own.

| Prefix   | Keys                                    | Action                                                       |
| -------- | --------------------------------------- | ------------------------------------------------------------ |
| `ctrl-g` | `s` / `e` / `g`                         | buffer start / buffer end / go to line                       |
| `ctrl-g` | `w`                                     | jump to a word: type its two-letter label                    |
| `ctrl-g` | `ctrl-c`                                | toggle comments                                              |
| `ctrl-o` | `w` / `q` / `o`                         | next pane / close this pane / close the other panes          |
| `ctrl-o` | `v` / `s`                               | split right / split down                                     |
| `ctrl-o` | `h` `j` `k` `l`                         | focus the pane left / down / up / right                      |
| `ctrl-o` | `b` / `[` / `]`                         | tab switcher / previous tab / next tab                       |

Terminals (including the agent panel's terminal threads) have no seekell modes, so the window keys work there as chords: `ctrl-o h`, `ctrl-o w`, `ctrl-o v` and so on. A lone `ctrl-o` still reaches the program in the terminal after Zed's chord timeout (about a second).
| `ctrl-x` | `ctrl-s` / `ctrl-f` / `ctrl-c`          | save / find file / quit                                      |
