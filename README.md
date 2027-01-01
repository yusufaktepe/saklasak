# saklasak

A lightweight clipboard history manager for X11 and Wayland, inspired by
`gpaste-client`. A small daemon watches the clipboard and stores text and
images in SQLite; the `saklasak` command browses, searches and edits the
history from the terminal or from scripts.

- **Keeps the clipboard alive.** After a copy the daemon takes ownership
  of the content, so it can still be pasted after the source app exits.
  Copied files and formatted text are the exception: they are left with the
  source app, and can be pasted as files or with formatting only while it is
  running.
- **No duplicates.** Copying something already in the history moves that
  entry to the top (its ID stays the same).
- **Text and images.** Images are stored as files; the database holds only
  their metadata.
- **Respects password managers.** Content marked with
  `x-kde-passwordManagerHint: secret` (KeePassXC and others) is neither
  stored nor kept on the clipboard.
- **Named histories**, favourites exempt from the size limit, shell
  completions for zsh and fish.
- **Light.** One thread that sleeps in `poll()`; there is no timer and no
  async runtime.

## Install

### Pre-built binary

Download the archive for your architecture (x86_64 or aarch64) from the
[Releases](https://github.com/yusufaktepe/saklasak/releases) page, extract
it, and put `saklasak` somewhere on your `PATH`, such as `~/.local/bin`.
The binaries are static, with SQLite built in, so they run on any Linux
distribution. Each archive also holds the frontends, shell completions and
systemd unit.

### Arch Linux

From the AUR: [`saklasak`](https://aur.archlinux.org/packages/saklasak) (built from source) or [`saklasak-bin`](https://aur.archlinux.org/packages/saklasak-bin) (pre-built).

Both include the frontends, completions and systemd unit.

### From crates.io

```sh
cargo install --locked saklasak
```

This builds a release binary and installs it in cargo's `bin` directory
(`~/.cargo/bin`, or `$CARGO_HOME/bin` when `CARGO_HOME` is set); run it
again to update, and `cargo uninstall saklasak` removes it. It needs Rust
1.89 or newer and a C compiler. The systemd unit and the
[frontends](#frontends) are not installed this way; take them from a release
archive or the source tree.

### From source

```sh
cargo install --locked --path .
```

This works the same way, building from a checkout; run it again after
updating the source.

SQLite is compiled into the binary by default. To link the system SQLite
(3.45.3 or newer, with its development headers) instead, for a smaller binary
that picks up the distribution's SQLite updates, add `--no-default-features`
to either command.

### Run the daemon

Start the daemon with your session, using the systemd user unit. The AUR
packages install the unit already: skip the copy and run only the last line.

```sh
# Run from the extracted archive or the source tree. The unit's ExecStart
# is set to wherever saklasak is installed, as found on your PATH.
bin=$(command -v saklasak) &&
  sed "s|^ExecStart=.*|ExecStart=$bin daemon|" contrib/saklasak.service |
  install -Dm644 /dev/stdin ~/.config/systemd/user/saklasak.service
systemctl --user enable --now saklasak.service
```

Or put `saklasak daemon &` in your compositor or window manager autostart.

### Shell completions

```sh
saklasak completions zsh  > ~/.local/share/zsh/site-functions/_saklasak  # any dir on $fpath
saklasak completions fish > ~/.config/fish/completions/saklasak.fish
```

## Usage

```console
$ saklasak                      # list the history (newest first)
3: [[image/png; 271 KiB; 400 × 400 (2026-12-09 03:08:16)]]
2: ★ ssh deploy@example.org
1: Hello world
$ saklasak select @1            # put the second-newest entry on the clipboard
$ echo hi | saklasak            # store piped input
$ saklasak get 3 > shot.png     # original bytes
$ saklasak search -i hello
$ saklasak switch-history work  # separate history; created on first use
```

Entries are referred to by ID (`3`) or by position: `@0` or `'#0'` is the
newest entry in the active history. IDs never change and are never reused;
positions shift as you copy.

With fzf:

```sh
saklasak history --zero | fzf --read0 | cut -d: -f1 | xargs -r saklasak select
```

Run `saklasak --help` for every command, flag and setting.

## Frontends

Two scripts in `contrib/` put a menu on top of saklasak. Copy one to a
directory on your `PATH` (the AUR packages install both): `--help` lists its
keys, and `--print-config` prints its settings, to save as
`~/.config/saklasak/fzf.conf` or `~/.config/saklasak/rofi.conf` and edit.
Both edit entries in `$EDITOR` (default `nvim`), mark several to delete,
favourite, join or diff, show QR codes, save to a file, and switch and back
up histories.

- [`fzf-saklasak`](contrib/fzf-saklasak) runs in a terminal (fzf 0.45 or
  newer). Fuzzy search, or `Ctrl+S` for the full text, with the entry in
  full beside the list. Images are drawn in kitty and Ghostty (with
  kitten) and in sixel terminals such as foot, WezTerm and Konsole (with
  chafa).
- [`rofi-saklasak`](contrib/rofi-saklasak) is for binding to a key. It
  also pastes into the focused window, shows the primary selection, and
  has a menu to manage histories. Editing opens `$TERMINAL`, or else the
  terminal `xdg-terminal-exec` picks; set `Terminal` to choose another.

Optional tools: qrencode for QR codes and xdg-utils to open images; for
rofi-saklasak, xdotool (X11), wtype or ydotool (Wayland; ydotool for KDE) to
paste, and xclip or wl-clipboard to show the primary selection.

## Settings

Settings are stored in the database. Run a setting's name without a value
to print it, or `saklasak settings` to list them all.

| Setting           | Default | Meaning |
|-------------------|---------|---------|
| `history-limit`   | 500     | Ordinary entries kept per history, applied when one is added or the limit changes; favourites are exempt |
| `preview-length`  | 160     | Characters of text shown in listings, or `off` |
| `images-support`  | on      | Capture and accept images |
| `ignore-trailing` | off     | Strip trailing whitespace from new text and ignore it when checking for duplicates. `replace` keeps text exactly as given |
| `max-entry-size`  | 64M     | Skip entries larger than this size, e.g. `10M`, or `off`. Larger copies stay pasteable from their app but are not stored |
| `set-primary`     | off     | Commands that change the clipboard (`select`, `add`, piped input, …) also set the primary selection, pasted with the middle mouse button. Images and copies made in other apps leave it alone |

Whitespace-only text is never stored.

## Compositor support

| Environment | Backend |
|---|---|
| X11 | XFixes selection events |
| KDE Plasma, Sway, Hyprland, niri, COSMIC, other wlroots-based compositors | `ext-data-control-v1`, or `wlr-data-control-unstable-v1` as a fallback |
| Compositors without data control (historically GNOME) | Falls back to X11 through XWayland when `DISPLAY` is set; only what XWayland sees is captured |

Set `SAKLASAK_BACKEND=x11` or `wayland` to choose the backend yourself, and
`SAKLASAK_WAYLAND_PROTOCOL=ext` or `wlr` to choose the data-control protocol.

## How it works

- **Daemon and CLI.** The CLI reads and writes the database directly, so it
  works without the daemon. When the newest entry changes, the CLI asks the
  daemon over a Unix socket (`$XDG_RUNTIME_DIR/saklasak.sock`) to publish it.
- **Storage.** `$XDG_DATA_HOME/saklasak/saklasak.db` (SQLite, WAL mode) and
  `images/`. Image files are named by content hash and shared by entries
  that hold the same image, for example after `backup-history`. Nothing is
  encrypted.
- **IDs.** One increasing integer counter is shared by all histories. IDs
  are short enough to type and are never reused, so a stale ID can never
  point at a different entry. Order comes from a separate sequence column;
  moving an entry to the top does not change its ID.
- **Compaction.** The database uses incremental auto-vacuum: once enough
  free pages accumulate, the daemon returns them after a copy, up to 8 MiB
  at a time, without rewriting the database. It never waits for another
  program using the database; it tries again after the next copy instead.
  `saklasak compact` runs a full `VACUUM`, removes image files that no
  entry references and rebuilds text previews that earlier versions
  stored incomplete.
- **Rich formats.** saklasak stores the text or the image only. Formatting
  such as `text/html` from a browser is not kept, and copied files are
  recorded as text: after the source app exits, or when you pick the entry
  from history, pasting gives the plain text.

`SAKLASAK_DATA_DIR` and `SAKLASAK_SOCKET` override the default locations.

## Development

```sh
cargo test
```

The CLI tests need nothing else. The X11 and Wayland tests start a private
Xvfb or a headless sway for each test and drive the clipboard with `xclip` or
`wl-clipboard`; install `xorg-server-xvfb xclip sway wl-clipboard` (Arch) or
`xvfb xclip sway wl-clipboard` (Debian/Ubuntu) to run them. The completion
tests run the real zsh and fish completion systems and need `zsh` and `fish`.
Tests whose tools are missing are skipped, unless
`SAKLASAK_REQUIRE_DISPLAY_TESTS=1` is set, as it is in CI.

GitHub Actions checks formatting and clippy, runs every test, and builds
static musl binaries for x86_64 and aarch64 on each push.

## How it was made

saklasak was built with AI assistance. It has automated tests, but bug
reports are very welcome, especially from setups other than mine.

## License

MIT, see [LICENSE](LICENSE).
