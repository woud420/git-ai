# Vim and Neovim plugin

This plugin reports every file you save in Vim or Neovim to git-ai as a known-human edit.

Without it, git-ai cannot tell your typing from an AI agent's. The next checkpoint an agent takes can claim the lines you typed since its last one, so your lines are credited to AI.

## Requirements

- Vim 8.0 or newer, built with `+job` and `+timers`, or Neovim 0.10 or newer
- `git-ai` on your `PATH`, or installed at `~/.git-ai/bin/git-ai`

## Install

The plugin is the `agent-support/vim` folder of a checkout of this repository. Link it into your editor's package folder.

For Vim:

```sh
mkdir -p ~/.vim/pack/git-ai/start
ln -s /path/to/git-ai/agent-support/vim ~/.vim/pack/git-ai/start/git-ai
```

For Neovim:

```sh
mkdir -p ~/.local/share/nvim/site/pack/git-ai/start
ln -s /path/to/git-ai/agent-support/vim ~/.local/share/nvim/site/pack/git-ai/start/git-ai
```

With a plugin manager instead:

- vim-plug: `Plug 'woud420/git-ai', { 'rtp': 'agent-support/vim' }`
- lazy.nvim, from a checkout: `{ dir = '/path/to/git-ai/agent-support/vim' }`

There is nothing to call after installing. The plugin starts with the editor.

## Settings

| Variable | Default | Meaning |
| --- | --- | --- |
| `g:git_ai_enabled` | `1` | Set to `0` to stop reporting saves. It is checked at every save. |
| `g:git_ai_command` | `git-ai` on `PATH` | The `git-ai` program to run. |

## What it reports

After each write command, such as `:w`, `:wall` or `:wq`, the plugin runs `git-ai checkpoint known_human` once. The report lists the files written, with absolute paths, and names the editor and its version.

The report carries paths only. git-ai reads each saved file itself, a few milliseconds after the save.

The report starts as soon as the command ends. The editor does not wait for it, and quitting the editor does not cancel it.

These files are never reported:

- files inside a `.git` folder, such as the commit message Git asks you to edit
- files outside every Git repository

## Limits

- Only saves made in this editor are reported. Changes made with other tools, by you or by an agent, are not.
- git-ai credits to you every change in the saved file since its last checkpoint. That includes changes that another tool made and the editor reloaded, unless that tool reported them first.
- The plugin has not been tested on Windows.
