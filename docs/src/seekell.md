---
title: Seekell Mode - Zed
description: Seekell-style keybindings and modal editing in Zed. Selection-first editing built on top of Vim mode.
---

# Seekell Mode

_Work in progress. Not all Seekell keybindings are implemented yet._

Zed's Seekell mode is a separate implementation of selection-first, Helix-style modal editing. It currently starts as a copy of Zed's Helix mode, with its own mode state, actions, and keybindings, while continuing to use shared lower-level [Vim infrastructure](./vim.md). Enabling `seekell_mode` activates the modal editing infrastructure required by Seekell.

For a guide on Vim-related features that are also available in Seekell mode, please refer to our [Vim mode documentation](./vim.md).

Seekell currently starts from the same keybinding model as upstream Helix. For a detailed list of those inherited defaults, see the [official Helix keymap documentation](https://docs.helix-editor.com/keymap.html).

## Core differences

By default, Zed's Seekell mode uses the system clipboard for yanking, deleting, and pasting. To match upstream Helix's behavior and use internal registers instead, set `vim.use_system_clipboard` to `"never"`. You can always access the system clipboard by explicitly using `+` as the register.

```json [settings]
{
  "vim": {
    "use_system_clipboard": "never"
  }
}
```

Any text object that works with `m i` or `m a` also works with `]` and `[`, so for example `] (` selects the next pair of parentheses after the cursor.

In Seekell mode, some text object keys follow the inherited Helix meanings instead of Vim's: `m i m` and `m a m` select the closest surrounding pair of any kind (brackets, quotes, backticks, or vertical bars), `t` is the type/class text object, `c` is the comment text object, and `x` is the (X)HTML element text object.

Like Helix, the closest surrounding pair (`m i m`, `m a m`, `m d m`, `m r m`) is matched using the language's syntax tree, so delimiters inside string literals or comments don't count as pairs. In buffers without a language, no pair is matched.
