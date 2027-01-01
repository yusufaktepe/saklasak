# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [v0.9.0] - 2027-01-02

### Added
- `rofi-saklasak`: `F1` shows or hides the keys of the menu's actions. Set
  `Show_Keys=1` to show them when the menu opens.

### Changed
- `rofi-saklasak`: the menu uses your theme's width instead of 60%.
- The daemon leaves formatted text with the app it was copied from, so it
  pastes with its formatting while that app is running. Before, only the
  plain text could be pasted.

## [v0.8.1] - 2026-12-31

### Added
- `saklasak --version` also shows the commit when built from a git checkout
  that is not the release, as `0.8.0 (v0.8.0-3-g1a2b3c4)`.

### Fixed
- `rofi-saklasak`: with rofi's negation turned off, typing `--force` in the
  histories menu and pressing `Alt+D` deleted the active history,
  favourites included, without asking. A typed name is no longer read as
  an option when deleting or renaming.
- `rofi-saklasak`: `Return` closed the menu without a word when it failed,
  as on an entry removed while the menu was open or on text larger than
  `max-entry-size`. So it did on picking an entry with the daemon stopped,
  which left the clipboard unchanged. The menu now reopens and says why.
- `rofi-saklasak`: in the histories menu, `Alt+E` on typed text matching no
  history asked for a new name, then failed. Renaming and deleting now do
  nothing unless a history is selected.
- `rofi-saklasak`: after deleting the last row, or unfavouriting it in the
  favourites view, the menu reopened on the first row, so pressing `Alt+D`
  again deleted the newest entry or the first history. It now stays on the
  last row.
- `rofi-saklasak`: when putting an entry on the clipboard failed after it had
  moved to the top, as with its image file missing, the cursor stayed on its
  old row, so that `Alt+D` deleted another entry. It now follows the entry.
- `fzf-saklasak` and `rofi-saklasak`: joining entries, or editing one into
  the text of another, moved rows under the cursor, so that the delete key
  deleted a different entry. The cursor now goes to the resulting entry.
- `fzf-saklasak` and `rofi-saklasak`: renaming a history could leave the
  cursor on another one, so that the delete key deleted it. The cursor now
  follows the renamed history. `fzf-saklasak` also clears the search, which
  no longer matched it, so that `Enter` created the old name again.
- `fzf-saklasak`: after deleting a history found by searching, `Enter`
  created an empty history named after the search. The search is now
  cleared when no other history matches it.
- `fzf-saklasak`: pressing `Enter` on an unchanged name when renaming a
  history removed the spaces at its start and end.
- Copying something while the daemon was still saving the previous copy could
  lose the new one: the daemon took the clipboard back with the older content,
  and the newer one never reached the history.
- Multiline text copied from GTK 3 applications on X11 was stored with CRLF
  line endings instead of the original ones, so the same text copied from
  another application became a second entry.
- Files copied or cut in a file manager could not be pasted while the daemon
  was running: it took over the clipboard, offering only their paths as text.
  The paths are still recorded, but the file manager now keeps the clipboard.

## [v0.8.0] - 2026-12-27

### Added
- `fzf-saklasak`: `Alt+B` backs up the history as `NAME_DATE`, as in
  `rofi-saklasak`.
- Both frontends give keys missing from a config their defaults, so a
  config that sets all of `Keys`, as `--print-config` prints it, gets the
  keys of actions added later, such as this one.
- `saklasak empty NAME` clears the history NAME whichever is active, as
  `delete-history NAME` does.

### Fixed
- `fzf-saklasak` and `rofi-saklasak` could clear the wrong history. If
  another history became active, from another menu or terminal, while
  `fzf-saklasak` waited for confirmation or `rofi-saklasak`'s menu was
  open, that history was cleared in place of the one shown. They now
  clear the history they showed.
- On X11, `select`, `add` and other commands that put content on the
  clipboard could succeed yet leave nothing to paste, when another app had
  taken the clipboard just before. The content is now served.
- `rofi-saklasak`: without rofi installed, it never opened a menu and
  kept running, retrying rofi many times a second until killed. It now
  exits with "rofi is not installed". A rofi ending with a status that is
  not one of the menu's keys, such as when killed, now closes the menu as
  Escape does instead of reopening it.
- `fzf-saklasak`: without fzf installed, it started the daemon and read
  the history before failing with "fzf: command not found". It now exits
  at once with "fzf is not installed".
- `rofi-saklasak` and `fzf-saklasak`: with saklasak not on `PATH`, as
  after `cargo install` when a key binding starts without
  `~/.cargo/bin`, they opened an empty menu. They now say "saklasak is
  not on PATH", `rofi-saklasak` in a rofi message box.
- `rofi-saklasak`: the primary selection line was cut after
  `Primary_Length` (90) bytes, not characters, often in the middle of a
  character such as `ü` or an emoji, so rofi showed a broken line or
  none. It is now cut after that many characters.
- `rofi-saklasak`: backing up a history such as `work_2026-01` named the
  backup `work_DATE`, dropping `_2026-01`, and backing up a backup of a
  name with an underscore, such as `team_notes_DATE`, added a second
  date. Only the date that backups add is now replaced.
- Shell completions no longer offer what the command refuses: image
  entries for `merge`, and the default history for `delete-history` and
  `rename-history`. In fish, `backup-item`, `replace-image` and
  `add-image -` no longer suggest more once their arguments are complete.
- The daemon crashed when it could not write a message to stderr, such as
  after the program reading `saklasak daemon -v 2>&1 | …` quit. Capture
  stopped, and the clipboard content it served was lost. It now drops the
  message and goes on.
- `rofi-saklasak`: with the daemon stopped while the menu was open,
  `Alt+Return` pasted what was on the clipboard before instead of the
  picked entry. It now pastes nothing and says why.
- With `preview-length off`, toggling a favourite in `fzf-saklasak` and
  `rofi-saklasak` paused while the full text of every favourite was
  read. It now takes the same time as with a short preview.
- On X11, a paste made just as the daemon took over the clipboard could
  hang until something else woke the daemon, and a copy made then could
  be captured late or lost. Both are now handled at once.

## [v0.7.1] - 2026-12-25

### Fixed
- With `images-support off`, `saklasak add-image` and `replace-image`
  read all their input before refusing it, waiting for a slow or endless
  source to finish. They now refuse at once.
- `rofi-saklasak`: making a QR code of an entry too long for one, about
  1.2 KB with the default settings, closed the menu and showed nothing.
  The menu now stays open with the encoder's error.
- Text copied from an app offering UTF-8 text only under another spelling
  of its type, such as `text/plain;charset=UTF-8`, was skipped, or stored
  as an image when the app offered one too. Type and charset names now
  match in any case, with spaces or quotes as MIME allows.
- `fzf-saklasak`: with `--print0` or `--read0` in `FZF_DEFAULT_OPTS`, the
  history picker created a history named after the typed text and the
  picked one run together (`arcarchive`), or switched to another history
  than the one picked. It now turns both off, as it does other options
  that would change how it works.
- The README gave SQLite 3.35 as the oldest system SQLite to link with
  `--no-default-features`, but the build needs 3.45.3, as rusqlite does:
  with an older one, it failed, or the binary would not start. The README
  now says 3.45.3. The default build, with SQLite compiled in, works
  whatever the system has.

## [v0.7.0] - 2026-12-24

### Added
- `saklasak list-histories` shows how many entries each history holds,
  favourites included, before its name. `--raw` still prints names only;
  `--raw --counts` prints each count, a tab and the name, for scripts.
- The history pickers of `fzf-saklasak` and `rofi-saklasak` show each
  history's entry count too. Typing still matches names only.

## [v0.6.0] - 2026-12-24

### Changed
- The minimum Rust version is now 1.89, which rusqlite 0.44 requires.
  Building with Rust 1.88, as advertised before, failed.
- `saklasak backup-item` refuses the active history as its destination.
  Copied into its own history, an entry only moved to the top, as
  `select` does, while another history was more likely meant.

### Fixed
- Automatic database maintenance could stall the daemon for up to 5
  seconds per copy, ignoring new copies and commands meanwhile. Once 256
  or more pages were free, each capture reclaimed only one of them and
  then waited for any other program reading or writing the database (a
  backup tool, a database browser, `saklasak compact`). Maintenance now
  never waits for another program: if the database is busy it is retried
  after the next copy. It reclaims up to 8 MiB per copy, so even a large
  cleanup never holds the daemon for long: the rest follows with the next
  copies, or at once with `saklasak compact`.
- The daemon's startup cleanup and `saklasak compact` deleted entries,
  favourites too, whose image file could not be checked for the moment,
  as with the images folder unreadable or the home directory not yet
  mounted, taking them for entries whose file was missing; the files
  themselves went at the next cleanup. Only entries whose file is known
  to be missing are deleted now. `saklasak get-path` likewise reports
  such a file as unreadable, with the reason, rather than as missing.
- `saklasak compact` said nothing when another program reading the
  database kept it from shrinking the files: it waited 5 seconds and
  exited as if done, the space still taken. It now says so, and to run
  it again once that program is done with the database.
- `saklasak daemon` could remove a file or socket that was not its own.
  On starting, it removed whatever was at its socket path when nothing
  answered there, taking it for a socket left by a daemon that had
  crashed: a file named by mistake in `SAKLASAK_SOCKET`, or another
  program's socket. It now refuses to start instead. On exiting, it
  removed whatever had taken its path since: after its socket was deleted
  and a second daemon started, the first one exiting left the second
  running with no way to reach or stop it.
- Two daemons started at once, with a socket left by a daemon that had
  crashed, could both run, capturing into the same history with one of
  them out of reach of every command: each took the old socket for its
  own to replace, the second removing the one the first had just made.
  The daemon now holds a lock while it runs, on `saklasak.sock.lock` next
  to its socket, and a second one refuses to start at once, where before
  it was refused only once ready to listen, after its startup cleanup.
- A command could wait without end for a daemon that had stopped taking
  connections, stopped or stuck, once enough commands were waiting for it:
  the 5-second limit on the daemon's answer began only once connected. It
  now covers connecting too, so `saklasak quit` or `status` reports that
  the daemon did not answer.
- Editing an entry in `rofi-saklasak` or `fzf-saklasak` no longer changes
  what was not edited: the entry lost its final newlines and any NUL
  characters, and an edit that only added or removed final newlines was
  ignored. The final newline an editor adds on saving is still dropped
  when the entry had none, so saving without a change changes nothing.
- The histories menus of `rofi-saklasak` and `fzf-saklasak` could act on
  the wrong history when a name ended in " *", the mark of the active
  history: with `work` and `work *`, deleting, renaming or switching to
  `work *` acted on `work` instead, and a new history typed as `new *`
  in `rofi-saklasak` was created as `new`. `fzf-saklasak` also deleted
  or renamed `work` when the history picked was `work` followed by
  spaces. The menus now act on exact names.
- Saving a text entry over an existing file from `rofi-saklasak` or
  `fzf-saklasak` emptied the file when the entry could not be read, such
  as one pruned from the history while the menu was open. The text is
  now read first, and the file written only once it was.
- `rofi-saklasak` could not back up a history named with more than 44
  characters: the date it adds made the backup's name longer than the
  64 characters saklasak allows. The name is now shortened to leave room.
- Opening an image entry from `rofi-saklasak` or `fzf-saklasak` started
  the image viewer with no file when the entry's image was missing or
  unreadable, and the reason was lost. The menu now shows it instead.
- `saklasak delete-history` without `--force` could delete a favourite:
  it checked for favourites before waiting for the database, so an entry
  marked as a favourite meanwhile was deleted with the history. The check
  now runs under the same lock as the deletion.
- The frontends no longer leave temporary files holding entry text in
  the runtime directory when they are ended meanwhile (logout, `kill`):
  `rofi-saklasak` during a diff, or an edit while capture was already
  paused, and `fzf-saklasak` on logout.
- Text previews no longer hide that text was cut. A preview with Windows
  line endings (CRLF) could end without "…" though more text followed,
  and text containing a NUL character was shown only up to it. Previews
  of entries stored with a NUL character before this release are
  repaired by `saklasak compact`.
- `saklasak search` held the full text of every entry in memory at once,
  matching or not, though it shows only previews: a search over a history
  with many large entries could use hundreds of megabytes. It now holds
  one at a time, and is faster.
- The daemon failed to start when another program held the database for
  more than 5 seconds, such as a long `saklasak compact`. It now starts
  at once, and leaves the cleanup of unused images it does at startup for
  the next time.
- Commands that read content (`add`, `add-image`, `replace`,
  `replace-image` and `saklasak < input`) read all of it before checking
  `max-entry-size`, so oversized input still cost its full size in time
  and memory, and endless input was never refused. They now stop reading
  as soon as the input passes the limit. The limit now counts trailing
  whitespace that `ignore-trailing` removes, for text from stdin and as an
  argument alike, as the daemon already did.
- `saklasak merge` loaded and joined every entry before checking
  `max-entry-size`, so a merge it then refused could use twice the
  entries' total size in memory. It now checks the merged size, and
  refuses image entries, before loading any content, and builds the
  result one entry at a time.
- `saklasak merge` stored its result in whichever history was active
  when it finished: with a `switch-history` made while it ran, the
  entries came from one history and the merge went into another, and the
  clipboard was refreshed from the history then active, replacing a copy
  made while capture was paused. It now goes into the history the
  entries were found in, and leaves the clipboard alone if another
  history has become active.
- `saklasak select`, `replace` and `backup-item` (within the active
  history) refreshed the clipboard from whichever history was active when
  they finished: after a `switch-history` made while they waited for the
  database, a copy made meanwhile with capture paused was replaced by the
  other history's newest entry. Like every command that changes a
  history, they now refresh the clipboard only while it is still active.
- `saklasak fav` and `unfav` with an ID or position that does not
  resolve no longer change the entries named before it: like `delete`,
  they now change nothing unless every argument resolves.
- Changing `ignore-trailing` while a copy was being stored could leave
  that entry, or the copies around the change, with duplicate checks for
  the old value, so later copies of the same text were stored again.
  The setting and the recomputed checks now change together, and each
  copy reads the setting as it is stored.
- Setting `ignore-trailing` to the value it already had recomputed every
  entry's duplicate check, holding up the daemon's storing of copies for
  a while in a large history. It now leaves them as they are.
- `saklasak history-limit` stored the new limit, then read it again and
  pruned each history in steps of their own: with another limit change
  and new entries in between, it could prune with a limit already
  replaced and delete entries the limit in place would keep. Storing the
  limit and pruning now happen together.
- `saklasak select` while a copy was being stored could give the selected
  entry and the new copy the same position, so either could end up on
  top and in the clipboard. Moving an entry up now waits for the copy.
- `saklasak backup-item` could store a duplicate when `ignore-trailing`
  changed meanwhile, and an entry deleted meanwhile was reported as
  copied, with the ID 0. It now reads the entry under the lock it copies
  it with.
- `saklasak rename-history` racing another command reported SQLite's
  "UNIQUE constraint failed" when the name was taken meanwhile, and
  success when the history had been deleted. Both now fail with the
  usual messages.
- `saklasak delete-history` could undo a `switch-history` made while it
  waited for the database, making the default history active instead.
  When a switch went to the history being deleted, the clipboard kept
  that history's entry. It now decides what becomes active under the
  lock it deletes with.
- `saklasak replace` could leave the clipboard with an entry's old
  content: when a `select` of the same entry came while it waited for the
  database, the entry was replaced as the newest, yet the clipboard was
  not refreshed. It now decides whether to refresh under the lock it
  replaces with.
- `saklasak replace` and `replace-image` with a position (`@1`) worked
  out the entry only once they had read the replacement: with a copy
  stored while it was being typed or piped in, they overwrote the entry
  that had moved into that position. The position is now worked out
  first.
- Removing an image entry whose file could not be deleted, its directory
  read-only for example, removed the entry yet reported failure, and left
  the clipboard holding it. This held for `delete`, `replace`, `empty`,
  `delete-history`, `history-limit` and copies pruning old entries. The
  change now stands, with a warning naming each such file. The other
  files are still removed, and those left behind are removed when the
  daemon next starts or by `saklasak compact`.
- `saklasak compact`, and the daemon's cleanup when it starts, gave up at
  the first unused image file they could not remove: the other files and
  entries whose image file was missing were left, and `compact` did not
  go on to shrink the database. Such a file is now reported and skipped.
- A command whose request the daemon closed the connection on unread, as
  a daemon crashing or exiting meanwhile does, could exit successfully
  without a word: `saklasak quit`, or a change whose clipboard refresh was
  then lost. Only output closed early (`saklasak history | head`) now ends
  a command quietly; this fails with "cannot talk to the daemon".
- When the daemon failed to refresh the clipboard, or did not answer,
  `saklasak add`, `replace`, `merge`, `add-image` and piped input stored
  the entry yet printed no ID, and every command that refreshes the
  clipboard reported only the daemon's error, as if nothing had changed.
  The ID is now printed and the error begins "the clipboard was not
  refreshed"; the command still fails.
- While capture was paused, a `delete` or `empty` that left the history
  empty could clear the clipboard of an entry added just after it: its
  request to clear, decided before the add, reached the daemon after the
  add was published. The daemon now clears only while the active history
  is still empty.
- `saklasak backup-history` of a history deleted while it waited for the
  database created an empty backup and reported success. It now fails
  with "no history named".
- Adding an image again, by copying it or with `saklasak add-image`,
  left its entry unreadable when the image file had gone missing, deleted
  by hand for example: it reported success, but `get` and `select` failed
  until the daemon's next start removed the entry, favourite or not.
  `saklasak replace-image` with such an image also deleted the entry it
  replaced, leaving only the unreadable one. The file is now written
  again, the entry keeping its ID and favourite mark.
- X11: `saklasak empty`, or deleting the last entry, right after another
  app copied could clear that app's new clipboard content, when the
  daemon had yet to learn it no longer owned the clipboard. It now gives
  up only a selection still its own.
- Wayland: the daemon kept the content it had published in memory after
  another app took the clipboard, until it published something else.
  With capture paused, or the new copy skipped, a large entry stayed
  held. It is now released as soon as the clipboard is taken.
- X11: a large paste whose receiving app closed midway, or right after
  asking, kept a copy of the entry in the daemon's memory until another
  large paste came along, if ever. The transfer now ends when the app's
  window goes away.
- X11: an app sending a copy slowly, a piece every few seconds, kept the
  daemon from answering commands (`saklasak status` timed out) for as long
  as it went on: each piece had 3 seconds again. A capture now has 3
  seconds in all; a copy that takes longer is skipped.
- X11: an app answering a capture that had already given up could have
  its late answer taken for the next copy's: that copy was then missing
  from the history, or replaced by wrong content, also on the clipboard.
  Each capture now gets its own window for answers, gone once it ends.
- zsh completion offered a history name with a colon cut at it: for
  `project:2026` it offered `project`, so with Tab, `delete-history` could
  name another history. Names now complete whole.
- fish completion took any word on the line for the command: after
  `saklasak rename-history merge` it offered entries, as for `merge`. It
  now looks only at the first word, as zsh completion does.
- `saklasak help`, `completions` and `quit` created the data directory,
  and failed where it could not be made: a package build generating
  completion files, or storage failing while the daemon had to be
  stopped. They no longer touch it.
- A file named by mistake as the data directory (`SAKLASAK_DATA_DIR`)
  lost group and other access before the command failed. It is now left
  alone, with an error that the path is not a directory.
- `saklasak max-entry-size` and `settings` showed the size rounded and in
  a form the setting does not take: the default as `64.0 MiB`, refused
  when given back, and 1537 bytes as `2 KiB`, which set back silently
  became 2048. Sizes are now shown exactly as they are set, such as `64M`,
  `2K` or `1537`, so a script can save and restore them.
- Wayland: a copy offering a password manager's hint gave the daemon 3
  seconds to read the hint and 3 more for the content, so a slow app
  could keep it from answering commands for 6 seconds. A capture now has
  3 seconds in all, as on X11.
- `saklasak search -i` missed matches between letters whose lowercase
  forms differ: Greek final ς and σ (`ΛΟΓΟΣ` in `ΛΟΓΟΣΤΗΣ`), ß and "ss"
  (`STRASSE` in `Straße`), Turkish dotted and dotless i (`ışık` in
  `IŞIK`, `istanbul` in `İSTANBUL`), ligatures such as ﬁ, common in text
  copied from PDFs, and the letters they join (`office` in `oﬃce`), the
  micro sign and μ (`µm` and `μm`), and the like. These now match each
  other: every letter Unicode case folding turns into another single
  letter does (Cherokee aside), and so do ß and the Latin ligatures.

## [v0.5.2] - 2026-12-20

### Fixed
- Commands run while the daemon is still starting (`saklasak status`
  right after `saklasak daemon`, or at login while the display server
  starts) no longer wait 5 seconds and fail with "Resource temporarily
  unavailable": the daemon opens its socket only once it can answer, so
  they report at once that no daemon runs. A daemon that does not answer
  in time is now reported as such.

## [v0.5.1] - 2026-12-20

### Fixed
- A position of 2^63 or more (`@9223372036854775808`) named the newest
  entry instead of none, so `delete` with it removed that entry; it now
  fails with "no entry at position".
- `rofi-saklasak` pastes reliably on Wayland. With wtype (sway, Hyprland,
  niri...) the paste keys were often lost: they could arrive before the
  window had taken wtype's keymap, and wtype now waits for it. With
  ydotool (KDE, GNOME) they could arrive before the window had the focus
  back; ydotool now waits a moment first (`Paste_Delay`, 0.2 seconds).

## [v0.5.0] - 2026-12-20

### Added
- `contrib/fzf-saklasak`, an fzf frontend: fuzzy or full-text search, a
  preview with images, keys to edit, mark entries to delete, join or diff,
  favourites, QR codes and saving, and a picker to switch, create, rename
  or delete histories.
- `contrib/rofi-saklasak`, a rofi frontend: select, paste, edit, mark
  entries to delete, join or diff, favourites, QR codes, saving to a file
  and a histories menu.

### Fixed
- Previews show every kind of line break as `↵` (or as a line break with
  `--full`): a lone carriage return no longer joins its lines, and the
  Unicode next-line, line and paragraph separators (U+0085, U+2028,
  U+2029) are no longer passed through; rofi cut a preview short at a
  paragraph separator.
- Commands that print with nothing left to read their output (`saklasak
  completions zsh | head -1`) end quietly instead of crashing with "failed
  printing to stdout: Broken pipe", an error exit and a core dump.

## [v0.4.0] - 2026-12-18

### Changed
- `history` and `search` pad rows after the colon so previews line up when
  IDs differ in length (`9:  item`). Rows still start with `ID: `; scripts
  that take the text after `: ` should trim the leading spaces, or use
  `--raw` for previews alone.

## [v0.3.2] - 2026-12-18

### Fixed
- The daemon gives the memory used to capture a large image back to the
  system afterwards; with glibc it used to keep a few times the image's
  size until it exited.

## [v0.3.1] - 2026-12-17

### Added
- Published on crates.io: `cargo install --locked saklasak`. Releases are
  published there automatically.

### Changed
- SQLite is compiled in by default (the `bundled-sqlite` feature is now on),
  so building needs no SQLite headers; `--no-default-features` links the
  system SQLite as before.

## [v0.3.0] - 2026-12-17

### Added
- `get-path ID` prints the absolute path of an image entry's file, for
  viewers and scripts that want a file instead of `get`'s bytes.
- `history --images` lists only image entries; shell completion for
  `get-path` offers only those.
- Tests that run the real zsh and fish completion systems.
- `set-primary on` makes commands that change the clipboard (`select`,
  `add`, piped input, `merge`, `switch-history`, …) also set the primary
  selection, pasted with the middle mouse button, on X11 and Wayland. Off
  by default. Only text is set there: images, and copies made in other
  apps, never touch it.

### Fixed
- `switch-history` to the history already active republished its newest
  entry, replacing whatever the clipboard held (and, with `set-primary` on,
  the primary selection). It now changes nothing.
- zsh completion offered no entries at all for `get`, `select`, `delete`,
  `unfav` and the other commands taking an entry: `_arguments` passes
  options such as `-J group` to the entry helper, which handed them on to
  `saklasak history`, and history rejected them.

### Changed
- The README installs from source with `cargo install --locked --path .`,
  into cargo's `bin` directory (honouring `CARGO_HOME`), and its systemd
  step sets the unit's `ExecStart` to wherever `saklasak` is found on
  `PATH`. The unit's default is now `~/.local/bin/saklasak` instead of
  `/usr/bin/saklasak`.

## [v0.2.1] - 2026-12-16

### Changed
- `ignore-trailing` defaults to off. The daemon republishes what it stores,
  so stripping trailing whitespace also changed the live clipboard: a copied
  patch lost its final newline. Text is now kept exactly as copied;
  `saklasak ignore-trailing on` restores the old behaviour. Duplicate-check
  hashes are recomputed once on upgrade (schema v3).

## [v0.2.0] - 2026-12-16

### Added
- README: installing the pre-built static binaries from GitHub releases.

### Fixed
- A huge `history-limit` (e.g. 18446744073709551615) wrapped around in SQL
  and deleted the whole history; a huge `preview-length` broke listings.
  Numeric settings now accept 1 to 1000000000.
- The data directory was created world-readable. It is now private (0700),
  and an existing directory is tightened on the next run.
- The daemon refuses a socket directory other users can write to, such as a
  pre-created `/tmp/saklasak-UID` when `XDG_RUNTIME_DIR` is unset.
- Wayland: a paste target that never reads no longer keeps a writer thread
  and its copy of the content alive forever; writes give up after 10 s.
- X11: finishing one large transfer no longer stalls another running to the
  same window.
- X11 `STRING` text is read and served as Latin-1, as the X11 conventions
  require, instead of as UTF-8; non-ASCII text from or to programs that only
  speak `STRING` is no longer garbled. Characters outside Latin-1 are sent
  as `?`.
- A database written by a newer saklasak is refused instead of silently
  used; the version check only ran while migrating.
- An image being added could be deleted, leaving a broken entry, if
  `compact` ran or the daemon started at the same moment. Image cleanup now
  holds the database write lock. Leftover temporary image files from a
  crashed write are removed as well.

### Changed
- Settings and the pause flag are read in one query; the daemon issues far
  fewer queries per capture.
- `max-entry-size` defaults to 64M instead of off, so an accidental huge
  copy no longer fills the daemon's memory and the database. Larger copies
  stay pasteable from their application. `max-entry-size off` restores the
  old behaviour.
- Listings no longer read whole texts: the first 1024 characters of each
  text are stored as a preview, and the entries table keeps the full text in
  its last column. Listing a history holding a few multi-megabyte texts went
  from about 115 ms to 4 ms. The database is upgraded on first use (schema
  v2); restart the daemon after upgrading so new entries get previews.

## [v0.1.0] - 2026-12-15

### Added
- Project scaffold: Cargo manifest, MIT license, README, changelog.
- SQLite storage with versioned migrations, WAL mode and incremental
  auto-vacuum; entry IDs from one never-reused counter shared by all histories.
- Settings stored in the database: `history-limit`, `preview-length`,
  `images-support`, `ignore-trailing`, `max-entry-size`.
- Formatting helpers for sizes, local timestamps and previews.
- History store: add with duplicate detection (matching entries move to the
  top and keep their ID), history-limit pruning that spares favourites,
  positions (`#0`/`@0`), replace, copy between histories, search.
- Text normalization: blank text is always skipped; with `ignore-trailing`
  trailing whitespace is stripped and ignored in duplicate checks.
- Images stored as content-addressed files shared between entries, with
  dimensions read from the header only.
- Command line: browse (`history`, `search`, `get`, `get-type`, `select`,
  `history-size`), edit (`add`, `add-image`, `replace`, `replace-image`,
  `merge`, `fav`, `unfav`, `delete`), histories (`list-histories`,
  `switch-history`, `rename-history`, `backup-item`, `backup-history`,
  `empty`, `delete-history`), capture state (`pause`, `resume`, `status`),
  settings and `compact`. Bare `saklasak` lists or stores piped input.
- Daemon (`saklasak daemon [-v]`): a single-threaded poll loop that captures
  clipboard changes, takes ownership of every captured entry so content
  survives the source application, publishes the newest entry at startup
  when the clipboard is empty and after the source of the clipboard exits,
  and answers CLI requests. Single instance; exits cleanly on SIGINT/SIGTERM.
- X11 backend: XFixes owner notifications, INCR transfers in both
  directions, TARGETS/TIMESTAMP support.
- Wayland backend: ext-data-control-v1, falling back to
  wlr-data-control-unstable-v1; X11 is used when neither is available.
- Sensitive content marked with `x-kde-passwordManagerHint: secret` or
  `application/x-nspasteboard-concealed-type` is neither stored nor owned.
- zsh and fish completions for commands, flags, entry IDs (with previews),
  history names and setting values; `saklasak completions zsh|fish` prints
  them.
- systemd user unit in `contrib/` and a README covering installation,
  usage, settings and design.
- `SAKLASAK_WAYLAND_PROTOCOL=ext|wlr` chooses the Wayland data-control
  protocol.
- Integration tests: every CLI command and option, concurrent writers, and
  clipboard scenarios on a private Xvfb server and a headless sway (both
  data-control protocols), including password-manager hints.
- GitHub Actions: formatting, clippy and the full test suite on every push;
  static musl builds for x86_64 and aarch64; tagged releases with checksums.
- Socket protocol through which the CLI asks the daemon to update the
  clipboard.

### Fixed
- "database is locked" errors when the CLI and the daemon accessed the
  database at the same moment: the journal mode is now switched only on a
  new database, opening retries while another process holds the lock, and
  write transactions start with `BEGIN IMMEDIATE`.

[Unreleased]: https://github.com/yusufaktepe/saklasak/compare/v0.9.0...HEAD
[v0.9.0]: https://github.com/yusufaktepe/saklasak/compare/v0.8.1...v0.9.0
[v0.8.1]: https://github.com/yusufaktepe/saklasak/compare/v0.8.0...v0.8.1
[v0.8.0]: https://github.com/yusufaktepe/saklasak/compare/v0.7.1...v0.8.0
[v0.7.1]: https://github.com/yusufaktepe/saklasak/compare/v0.7.0...v0.7.1
[v0.7.0]: https://github.com/yusufaktepe/saklasak/compare/v0.6.0...v0.7.0
[v0.6.0]: https://github.com/yusufaktepe/saklasak/compare/v0.5.2...v0.6.0
[v0.5.2]: https://github.com/yusufaktepe/saklasak/compare/v0.5.1...v0.5.2
[v0.5.1]: https://github.com/yusufaktepe/saklasak/compare/v0.5.0...v0.5.1
[v0.5.0]: https://github.com/yusufaktepe/saklasak/compare/v0.4.0...v0.5.0
[v0.4.0]: https://github.com/yusufaktepe/saklasak/compare/v0.3.2...v0.4.0
[v0.3.2]: https://github.com/yusufaktepe/saklasak/compare/v0.3.1...v0.3.2
[v0.3.1]: https://github.com/yusufaktepe/saklasak/compare/v0.3.0...v0.3.1
[v0.3.0]: https://github.com/yusufaktepe/saklasak/compare/v0.2.1...v0.3.0
[v0.2.1]: https://github.com/yusufaktepe/saklasak/compare/v0.2.0...v0.2.1
[v0.2.0]: https://github.com/yusufaktepe/saklasak/compare/v0.1.0...v0.2.0
[v0.1.0]: https://github.com/yusufaktepe/saklasak/releases/tag/v0.1.0
