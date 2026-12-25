//! The `saklasak` command line.
//!
//! Commands read and write the database directly and ask the daemon (over
//! the socket, see [`crate::ipc`]) to update the clipboard when the newest
//! entry of the active history changes.

mod args;
mod output;

use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, Write};

use anyhow::{Context, Result, anyhow, bail};

use crate::ipc::{self, Request};
use crate::model::{Clip, Kind};
use crate::paths::Paths;
use crate::settings;
use crate::store::{self, EntryRef, History, ListQuery, Rejected, Store, Stored};
use args::Args;
use output::Style;

const HELP: &str = include_str!("help.txt");

/// `print!` that returns a write error instead of panicking on it, so a
/// reader that closes the pipe early (`saklasak completions zsh | head -1`)
/// ends the command quietly: `main` treats a broken pipe as success.
macro_rules! out {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        write!(std::io::stdout(), $($arg)*)
    }};
}

/// `println!` that returns a write error; see [`out!`].
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stdout(), $($arg)*)
    }};
}

/// Context for a clipboard refresh that failed after the change was made.
const NOT_REFRESHED: &str = "the clipboard was not refreshed";

/// Run the command line; returns the process exit code.
pub fn run() -> Result<std::process::ExitCode> {
    let mut parser = lexopt::Parser::from_env();
    let command = match parser.next()? {
        None => None,
        Some(lexopt::Arg::Value(v)) => Some(
            v.into_string()
                .map_err(|_| anyhow!("command is not valid UTF-8"))?,
        ),
        Some(lexopt::Arg::Short('h') | lexopt::Arg::Long("help")) => {
            out!("{HELP}")?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        Some(lexopt::Arg::Long("version")) => {
            outln!("saklasak {}", env!("CARGO_PKG_VERSION"))?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        Some(other) => return Err(other.unexpected().into()),
    };

    // Commands that need no data directory: they must work where none can
    // be made, such as a package build generating completions, or storage
    // failing while the daemon still has to be stopped.
    match command.as_deref() {
        Some("help") => {
            out!("{HELP}")?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        Some("completions") => {
            let args = Args::parse(&mut parser, &[], &[])?;
            args.expect(1, 1, "completions zsh|fish")?;
            let script = match args.text(0)?.as_deref() {
                Some("zsh") => include_str!("../../completions/_saklasak"),
                Some("fish") => include_str!("../../completions/saklasak.fish"),
                _ => bail!("usage: saklasak completions zsh|fish"),
            };
            out!("{script}")?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        Some("quit") => {
            Args::parse(&mut parser, &[], &[])?.expect(0, 0, "quit")?;
            if ipc::send(&Paths::socket_from_env(), Request::Quit)?.is_none() {
                bail!("the daemon is not running");
            }
            return Ok(std::process::ExitCode::SUCCESS);
        }
        _ => {}
    }
    let paths = Paths::from_env()?;

    // The daemon needs the data directory, but not the database open here.
    if command.as_deref() == Some("daemon") {
        let args = Args::parse(&mut parser, &["-v", "--verbose"], &[])?;
        args.expect(0, 0, "daemon [-v]")?;
        crate::daemon::run(&paths, args.has("-v") || args.has("--verbose"))?;
        return Ok(std::process::ExitCode::SUCCESS);
    }

    let ctx = Ctx {
        store: Store::open(&paths)?,
        paths,
    };
    match command {
        // Bare `saklasak`: list in a terminal, otherwise store piped input.
        None if io::stdin().is_terminal() => ctx.history(&mut parser)?,
        None => ctx.add_piped()?,
        Some(cmd) => ctx.dispatch(&cmd, &mut parser)?,
    }
    Ok(std::process::ExitCode::SUCCESS)
}

/// State shared by command handlers.
struct Ctx {
    paths: Paths,
    store: Store,
}

impl Ctx {
    fn dispatch(&self, cmd: &str, p: &mut lexopt::Parser) -> Result<()> {
        if let Some(def) = settings::def(cmd) {
            return self.setting(def, p);
        }
        match cmd {
            // Browse and paste.
            "history" => self.history(p),
            "search" => self.search(p),
            "select" => self.select(p),
            "get" => self.get(p),
            "get-type" => self.get_type(p),
            "get-path" => self.get_path(p),
            "history-size" => {
                Args::parse(p, &[], &[])?.expect(0, 0, "history-size")?;
                outln!("{}", self.store.count(&self.active()?)?)?;
                Ok(())
            }
            // Add and edit.
            "add" => self.add(p),
            "add-image" => self.add_image(p),
            "replace" => self.replace(p, Kind::Text),
            "replace-image" => self.replace(p, Kind::Image),
            "merge" => self.merge(p),
            "fav" => self.favourite(p, true),
            "unfav" => self.favourite(p, false),
            "delete" => self.delete(p),
            // Histories.
            "list-histories" => self.list_histories(p),
            "get-history" => {
                Args::parse(p, &[], &[])?.expect(0, 0, "get-history")?;
                outln!("{}", self.active()?.name)?;
                Ok(())
            }
            "switch-history" => self.switch_history(p),
            "rename-history" => self.rename_history(p),
            "backup-item" => self.backup_item(p),
            "backup-history" => self.backup_history(p),
            "empty" => self.empty(p),
            "delete-history" => self.delete_history(p),
            // Capture.
            "pause" | "stop" => self.set_paused(p, true),
            "resume" | "start" => self.set_paused(p, false),
            "status" => self.status(p),
            // Settings and maintenance.
            "settings" => self.list_settings(p),
            "compact" => self.compact(p),
            other => bail!("unknown command '{other}'; see saklasak --help"),
        }
    }

    // ----- Helpers -----

    fn active(&self) -> Result<History> {
        self.store.active_history()
    }

    /// Resolve an ID or position argument in the active history.
    fn resolve(&self, h: &History, arg: &OsString) -> Result<i64> {
        let text = arg
            .to_str()
            .ok_or_else(|| anyhow!("invalid entry argument"))?;
        self.store.resolve(h, text.parse::<EntryRef>()?)
    }

    /// Ask the daemon to publish the newest entry. With `warn`, say so when
    /// no daemon is running.
    ///
    /// Commands ask only once their change is made, so a failure says that
    /// only the clipboard is behind, as does [`Ctx::clear`].
    fn sync(&self, warn: bool) -> Result<()> {
        let sent = ipc::send(&self.paths.socket, Request::Sync).context(NOT_REFRESHED)?;
        if sent.is_none() && warn {
            eprintln!("saklasak: the daemon is not running; the clipboard is unchanged");
        }
        Ok(())
    }

    /// Ask the daemon to clear the clipboard, once the active history is
    /// empty; see [`Ctx::sync`].
    fn clear(&self) -> Result<()> {
        ipc::send(&self.paths.socket, Request::Clear).context(NOT_REFRESHED)?;
        Ok(())
    }

    /// Whether `h` is still the active history. A command that changed `h`
    /// refreshes the clipboard only then: with another history made active
    /// meanwhile, publishing that one's newest entry could replace a copy
    /// capture did not record, while paused.
    fn is_active(&self, h: &History) -> Result<bool> {
        Ok(h.id == self.active()?.id)
    }

    /// Publish the newest entry after a change to `h`, if `h` is still the
    /// active history (see [`Ctx::is_active`]).
    fn sync_for(&self, h: &History, warn: bool) -> Result<()> {
        if self.is_active(h)? {
            self.sync(warn)?;
        }
        Ok(())
    }

    /// Bring the clipboard in line after entries were removed from `h`:
    /// publish the new newest entry, or clear the clipboard if none is left.
    fn after_removal(&self, h: &History, top_before: Option<i64>) -> Result<()> {
        if !self.is_active(h)? {
            return Ok(());
        }
        match self.store.top(h)? {
            None => self.clear()?,
            Some(top) if Some(top) != top_before => self.sync(false)?,
            Some(_) => {}
        }
        Ok(())
    }

    /// Image input from the file or stdin named by argument `i`. Refused
    /// before any is read while images are off: the input could only be
    /// refused once read, after waiting for a slow or endless source.
    fn image_input(&self, args: &Args, i: usize) -> Result<Clip> {
        let s = self.store.settings()?;
        if !s.images {
            return Err(Rejected::ImagesDisabled.into());
        }
        store::image_clip(file_input(args, i, s.max_entry_size)?)
    }

    /// The `max-entry-size` limit, applied while input is read.
    fn max_size(&self) -> Result<Option<u64>> {
        Ok(self.store.settings()?.max_entry_size)
    }

    /// Validate and store new content at the top of history `h`, publish it
    /// and print its ID. `h` comes from the caller, which may have used it
    /// already, as merge does to find its entries: read again here, the
    /// active history could be another one by now.
    fn store_new(&self, h: &History, clip: Clip) -> Result<()> {
        let clip = store::prepare(clip, &self.store.settings()?, false)?;
        let Stored { id, .. } = self.store.add(h, &clip)?;
        // The ID is printed even if the refresh fails: the entry is stored.
        // Not before asking, though: output closed early would end the
        // command before the clipboard is refreshed.
        let refreshed = self.sync_for(h, false);
        outln!("{id}")?;
        refreshed
    }

    // ----- Browse and paste -----

    fn list_style(&self, args: &Args) -> Result<Style> {
        let preview = match args.option("--preview-length") {
            Some(v) => {
                let def = settings::def("preview-length").unwrap();
                settings::normalize(def, v)?.parse().ok()
            }
            None => self.store.settings()?.preview_length,
        };
        Ok(Style {
            use_index: args.has("--use-index"),
            reverse: args.has("--reverse"),
            raw: args.has("--raw"),
            zero: args.has("--zero"),
            full: args.has("--full"),
            preview,
        })
    }

    const LIST_SWITCHES: [&'static str; 6] = [
        "--favourites",
        "--use-index",
        "--reverse",
        "--raw",
        "--zero",
        "--full",
    ];

    fn history(&self, p: &mut lexopt::Parser) -> Result<()> {
        // --images is not shared with search, which only matches text.
        let mut switches = Self::LIST_SWITCHES.to_vec();
        switches.push("--images");
        let args = Args::parse(p, &switches, &["--preview-length"])?;
        args.expect(0, 0, "history [FLAGS]")?;
        let style = self.list_style(&args)?;
        let q = ListQuery {
            favourites: args.has("--favourites"),
            images: args.has("--images"),
            preview_chars: style.preview,
            ..Default::default()
        };
        output::print(self.store.list(&self.active()?, &q)?, &style)?;
        Ok(())
    }

    fn search(&self, p: &mut lexopt::Parser) -> Result<()> {
        let mut switches = Self::LIST_SWITCHES.to_vec();
        switches.push("-i");
        let args = Args::parse(p, &switches, &["--preview-length"])?;
        args.expect(1, 1, "search [-i] [FLAGS] TEXT")?;
        let style = self.list_style(&args)?;
        let q = ListQuery {
            favourites: args.has("--favourites"),
            preview_chars: style.preview,
            contains: args.text(0)?,
            ignore_case: args.has("-i"),
            ..Default::default()
        };
        output::print(self.store.list(&self.active()?, &q)?, &style)?;
        Ok(())
    }

    fn select(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, 1, "select ID")?;
        let h = self.active()?;
        let id = self.resolve(&h, &args.positional[0])?;
        self.store.touch(id)?;
        self.sync_for(&h, true)
    }

    fn get(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, 1, "get ID")?;
        let id = self.resolve(&self.active()?, &args.positional[0])?;
        let mut out = io::stdout().lock();
        match self.store.content(id)? {
            Clip::Text(t) => out.write_all(t.as_bytes())?,
            Clip::Image { data, .. } => out.write_all(&data)?,
        }
        out.flush()?;
        Ok(())
    }

    fn get_type(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, 1, "get-type ID")?;
        let id = self.resolve(&self.active()?, &args.positional[0])?;
        outln!("{}", store::entry_mime(&self.store.entry(id)?))?;
        Ok(())
    }

    fn get_path(&self, p: &mut lexopt::Parser) -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, 1, "get-path ID")?;
        let id = self.resolve(&self.active()?, &args.positional[0])?;
        let path = self.store.image_file(id)?;
        // Raw bytes: a path need not be valid UTF-8.
        let mut out = io::stdout().lock();
        out.write_all(path.as_os_str().as_bytes())?;
        out.write_all(b"\n")?;
        Ok(())
    }

    // ----- Add and edit -----

    fn add(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(0, 1, "add [TEXT]")?;
        let clip = Clip::Text(text_input(&args, 0, self.max_size()?)?);
        self.store_new(&self.active()?, clip)
    }

    /// `saklasak < input`: store text, or an image if the input is one.
    fn add_piped(&self) -> Result<()> {
        let data = read_stdin(self.max_size()?)?;
        let clip = match String::from_utf8(data) {
            Ok(text) => Clip::Text(text),
            Err(e) => store::image_clip(e.into_bytes())
                .context("input is neither UTF-8 text nor a supported image")?,
        };
        self.store_new(&self.active()?, clip)
    }

    fn add_image(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(0, 1, "add-image [FILE|-]")?;
        let clip = self.image_input(&args, 0)?;
        self.store_new(&self.active()?, clip)
    }

    fn replace(&self, p: &mut lexopt::Parser, kind: Kind) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(
            1,
            2,
            match kind {
                Kind::Text => "replace ID [TEXT]",
                Kind::Image => "replace-image ID [FILE|-]",
            },
        )?;
        let h = self.active()?;
        // Resolved before the input is read, which may take a while: a
        // position names the entry it named when the command was run, not
        // whichever entry copies stored meanwhile have moved there.
        let id = self.resolve(&h, &args.positional[0])?;
        let clip = match kind {
            Kind::Text => Clip::Text(text_input(&args, 1, self.max_size()?)?),
            Kind::Image => self.image_input(&args, 1)?,
        };
        // Replacements keep trailing whitespace exactly as given.
        let clip = store::prepare(clip, &self.store.settings()?, true)?;
        let (stored, newest_changed) = self.store.replace(&h, id, &clip)?;
        // Printed whether the refresh works or not, as in store_new.
        let refreshed = if newest_changed {
            self.sync_for(&h, false)
        } else {
            Ok(())
        };
        outln!("{}", stored.id)?;
        refreshed
    }

    fn merge(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &["--sep"])?;
        args.expect(2, usize::MAX, "merge [--sep STR] ID ID...")?;
        let h = self.active()?;
        let sep = args.option("--sep").unwrap_or("\n");
        let image = |arg: &OsString| anyhow!("cannot merge image entry {}", arg.to_string_lossy());
        // Check the kinds and the merged size before loading any content, so
        // a merge that is refused never loads it all.
        let mut ids = Vec::new();
        let mut size = (sep.len() * (args.positional.len() - 1)) as u64;
        for arg in &args.positional {
            let e = self.store.entry(self.resolve(&h, arg)?)?;
            if e.kind == Kind::Image {
                return Err(image(arg));
            }
            size = size.saturating_add(e.size);
            ids.push(e.id);
        }
        if self.max_size()?.is_some_and(|max| size > max) {
            return Err(Rejected::TooLarge.into());
        }
        // Build the result one entry at a time. store_new checks it again,
        // in case an entry changed meanwhile, and stores it where the
        // entries were found, even if another history became active.
        let mut text = String::new();
        let _ = text.try_reserve(usize::try_from(size).unwrap_or(usize::MAX));
        for (i, (id, arg)) in ids.iter().zip(&args.positional).enumerate() {
            if i > 0 {
                text.push_str(sep);
            }
            match self.store.content(*id)? {
                Clip::Text(t) => text.push_str(&t),
                Clip::Image { .. } => return Err(image(arg)),
            }
        }
        self.store_new(&h, Clip::Text(text))
    }

    fn favourite(&self, p: &mut lexopt::Parser, on: bool) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, usize::MAX, if on { "fav ID..." } else { "unfav ID..." })?;
        let h = self.active()?;
        // Resolve every argument first, so one that does not resolve
        // changes nothing, as with delete.
        let ids = args
            .positional
            .iter()
            .map(|a| self.resolve(&h, a))
            .collect::<Result<Vec<_>>>()?;
        self.store.set_favourites(&ids, on)
    }

    fn delete(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, usize::MAX, "delete ID...")?;
        let h = self.active()?;
        // Resolve every argument first, so one that does not resolve
        // deletes nothing.
        let ids = args
            .positional
            .iter()
            .map(|a| self.resolve(&h, a))
            .collect::<Result<Vec<_>>>()?;
        let top_before = self.store.top(&h)?;
        self.store.delete(&ids)?;
        self.after_removal(&h, top_before)
    }

    // ----- Histories -----

    fn list_histories(&self, p: &mut lexopt::Parser) -> Result<()> {
        let usage = "list-histories [--raw [--counts]]";
        let args = Args::parse(p, &["--raw", "--counts"], &[])?;
        args.expect(0, 0, usage)?;
        let mut out = io::BufWriter::new(io::stdout().lock());
        if args.has("--counts") {
            // The plain listing shows counts already; this is the form for
            // scripts. Names hold no control characters, so the tab splits
            // each line unambiguously.
            if !args.has("--raw") {
                bail!("usage: saklasak {usage}");
            }
            for (h, n) in self.store.list_histories_counted()? {
                writeln!(out, "{n}\t{}", h.name)?;
            }
        } else if args.has("--raw") {
            for h in self.store.list_histories()? {
                writeln!(out, "{}", h.name)?;
            }
        } else {
            let active = self.active()?;
            let histories = self.store.list_histories_counted()?;
            // Counts first, right-aligned: names of any length line up.
            let width = histories
                .iter()
                .map(|(_, n)| n.to_string().len())
                .max()
                .unwrap_or(1);
            for (h, n) in histories {
                let mark = if h.id == active.id { " *" } else { "" };
                writeln!(out, "{n:>width$}  {}{mark}", h.name)?;
            }
        }
        out.flush()?;
        Ok(())
    }

    fn switch_history(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, 1, "switch-history NAME")?;
        let active = self.active()?;
        let h = self.store.ensure_history(&args.text(0)?.unwrap())?;
        // Already active: nothing changes, so the clipboard and primary
        // selection keep what they hold.
        if h.id == active.id {
            return Ok(());
        }
        self.store.set_active_history(&h)?;
        if self.store.top(&h)?.is_some() {
            self.sync(false)?;
        }
        Ok(())
    }

    fn rename_history(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(1, 2, "rename-history [SRC] DEST")?;
        let (src, dest) = match args.positional.len() {
            1 => (self.active()?, args.text(0)?.unwrap()),
            _ => (
                self.store.history(&args.text(0)?.unwrap())?,
                args.text(1)?.unwrap(),
            ),
        };
        self.store.rename_history(&src, &dest)
    }

    fn backup_item(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(2, 2, "backup-item ID DEST")?;
        let h = self.active()?;
        let id = self.resolve(&h, &args.positional[0])?;
        let name = args.text(1)?.unwrap();
        // Copied into its own history, the entry would only move to the
        // top, as select does: more likely another history was meant.
        if name == h.name {
            bail!("the entry is already in history '{name}'; select moves it to the top");
        }
        let dest = self.store.ensure_history(&name)?;
        let stored = self.store.copy_entry(id, &dest)?;
        outln!("{}", stored.id)?;
        Ok(())
    }

    fn backup_history(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &["--skip-images"], &[])?;
        args.expect(1, 2, "backup-history [--skip-images] [SRC] DEST")?;
        let (src, dest) = match args.positional.len() {
            1 => (self.active()?, args.text(0)?.unwrap()),
            _ => (
                self.store.history(&args.text(0)?.unwrap())?,
                args.text(1)?.unwrap(),
            ),
        };
        self.store
            .copy_history(&src, &dest, args.has("--skip-images"))?;
        Ok(())
    }

    fn empty(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &["--force"], &[])?;
        args.expect(0, 0, "empty [--force]")?;
        let h = self.active()?;
        let top_before = self.store.top(&h)?;
        self.store.empty_history(&h, args.has("--force"))?;
        self.after_removal(&h, top_before)
    }

    fn delete_history(&self, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &["--force"], &[])?;
        args.expect(0, 1, "delete-history [--force] [NAME]")?;
        let h = match args.text(0)? {
            Some(name) => self.store.history(&name)?,
            None => self.active()?,
        };
        if self.store.delete_history(&h, args.has("--force"))? {
            // The default history became active: publish its newest entry.
            let default = self.store.history(store::DEFAULT_HISTORY)?;
            match self.store.top(&default)? {
                Some(_) => self.sync(false)?,
                None => self.clear()?,
            }
        }
        Ok(())
    }

    // ----- Capture -----

    fn set_paused(&self, p: &mut lexopt::Parser, paused: bool) -> Result<()> {
        Args::parse(p, &[], &[])?.expect(0, 0, if paused { "pause" } else { "resume" })?;
        settings::set_paused(&self.store.conn, paused)
    }

    fn status(&self, p: &mut lexopt::Parser) -> Result<()> {
        Args::parse(p, &[], &[])?.expect(0, 0, "status")?;
        let capture = if settings::is_paused(&self.store.conn)? {
            "paused"
        } else {
            "enabled"
        };
        let daemon = match ipc::send(&self.paths.socket, Request::Ping)? {
            Some(backend) => format!("running ({backend})"),
            None => "not running".to_string(),
        };
        outln!(
            "capture: {capture}\ndaemon: {daemon}\nhistory: {}",
            self.active()?.name
        )?;
        Ok(())
    }

    // ----- Settings and maintenance -----

    /// `NAME [VALUE]`: print or change one setting.
    fn setting(&self, def: &settings::Def, p: &mut lexopt::Parser) -> Result<()> {
        let args = Args::parse(p, &[], &[])?;
        args.expect(0, 1, &format!("{} [VALUE]", def.name))?;
        match args.text(0)? {
            None => outln!("{}", settings::display(&self.store.conn, def)?)?,
            // Hashes follow ignore-trailing: both change together.
            Some(value) if def.name == "ignore-trailing" => {
                self.store.set_ignore_trailing(&value)?
            }
            Some(value) if def.name == "history-limit" => self.store.set_history_limit(&value)?,
            Some(value) => settings::set(&self.store.conn, def, &value)?,
        }
        Ok(())
    }

    fn list_settings(&self, p: &mut lexopt::Parser) -> Result<()> {
        Args::parse(p, &[], &[])?.expect(0, 0, "settings")?;
        for def in settings::DEFS {
            outln!(
                "{:<16} {}",
                def.name,
                settings::display(&self.store.conn, def)?
            )?;
        }
        Ok(())
    }

    fn compact(&self, p: &mut lexopt::Parser) -> Result<()> {
        Args::parse(p, &[], &[])?.expect(0, 0, "compact")?;
        let (files, rows) = self.store.cleanup_orphans()?;
        self.store.rebuild_previews()?;
        let shrunk = crate::db::vacuum(&self.store.conn)?;
        if files + rows > 0 {
            eprintln!("removed {files} unused image file(s) and {rows} broken entry(s)");
        }
        if !shrunk {
            eprintln!(
                "saklasak: the database is in use by another program, so its files \
                 did not shrink; run saklasak compact again once that program is done"
            );
        }
        Ok(())
    }
}

/// All of `r`, failing as soon as it passes `max` bytes instead of reading
/// on: the daemon stops reading the clipboard the same way.
fn read_limited(mut r: impl Read, max: Option<u64>) -> io::Result<Result<Vec<u8>, Rejected>> {
    let mut data = Vec::new();
    match max {
        None => {
            r.read_to_end(&mut data)?;
        }
        Some(max) => {
            r.take(max.saturating_add(1)).read_to_end(&mut data)?;
            if data.len() as u64 > max {
                return Ok(Err(Rejected::TooLarge));
            }
        }
    }
    Ok(Ok(data))
}

fn read_stdin(max: Option<u64>) -> Result<Vec<u8>> {
    Ok(read_limited(io::stdin().lock(), max).context("cannot read stdin")??)
}

/// Text from positional argument `i`, or stdin when it is absent.
fn text_input(args: &Args, i: usize, max: Option<u64>) -> Result<String> {
    match args.text(i)? {
        Some(t) => Ok(t),
        None => String::from_utf8(read_stdin(max)?)
            .map_err(|_| anyhow!("input is not valid UTF-8 text; use add-image for images")),
    }
}

/// Bytes of the file named by positional argument `i`; stdin when it is
/// absent or `-`.
fn file_input(args: &Args, i: usize, max: Option<u64>) -> Result<Vec<u8>> {
    match args.positional.get(i) {
        Some(path) if path != "-" => {
            let read = || -> io::Result<Result<Vec<u8>, Rejected>> {
                let file = std::fs::File::open(path)?;
                // A regular file too large is refused without reading it.
                let meta = file.metadata()?;
                if meta.is_file() && max.is_some_and(|max| meta.len() > max) {
                    return Ok(Err(Rejected::TooLarge));
                }
                read_limited(file, max)
            };
            Ok(read().with_context(|| format!("cannot read {}", path.to_string_lossy()))??)
        }
        _ => read_stdin(max),
    }
}
