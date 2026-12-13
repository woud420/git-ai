# Install layout

By default, `install.sh` installs `git-ai` to `~/.git-ai/bin` and links it from
`~/.local/bin`. It adds a PATH block to your shell rc files unless `git-ai` is
already on PATH, through either directory. On macOS and Linux, environment
variables change that layout:

| Variable | Effect |
| --- | --- |
| `GIT_AI_INSTALL_DIR=/absolute/dir` | Installs the binary there as a regular file, with no `~/.local/bin` link. `git-ai upgrade` reuses the directory recorded in the install manifest. |
| `GIT_AI_NO_MODIFY_PATH=1` | Leaves shell rc files alone. `git-ai upgrade` also leaves them alone if the last install did. |
| `GIT_AI_HOME=/absolute/dir` | Moves git-ai's config, data and install manifest out of `~/.git-ai`. It also changes the default install directory to `$GIT_AI_HOME/bin`. |

## GIT_AI_HOME

Set `GIT_AI_HOME` for every process that runs `git-ai`, including shells,
editors and agents. A process without it uses `~/.git-ai`. This includes the
background daemon, which installs automatic updates: started without
`GIT_AI_HOME`, it finds no install manifest there and reinstalls to the default
layout.

Use a directory that only git-ai uses. `git-ai uninstall` acts on the home that
the current process resolves. In a custom home it deletes git-ai's binary and
skills but no other files in `bin` and `skills`. `--purge` deletes the home only
if it holds nothing but git-ai's data. Otherwise it keeps the directory and
lists what to remove.

The daemon's lock and sockets stay in `~/.git-ai/internal/daemon` even when
`GIT_AI_HOME` is set. As a result, the `trace2.eventTarget` path never depends
on an environment variable, and a process started without `GIT_AI_HOME` still
reaches the daemon.

## Global Git config

`git-ai install-hooks`, which the installer and `git-ai upgrade` run, sets two
keys in your global Git config: `trace2.eventTarget` and `trace2.eventNesting`.

- It writes a key only when Git does not already read the daemon's value for it.
  It follows `[include]` files the way Git's trace2 setup does, and the last
  value wins. You can keep both keys in a machine-local include, and a correct
  include is never rewritten.
- When it replaces a value, it prints the old one. It leaves other `trace2.*`
  settings untouched.
- If an included file still overrides the new value, it prints a warning. Set
  the value in that file.
