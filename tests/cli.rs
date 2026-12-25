//! Command-line tests: every command and option against a temporary data
//! directory, without a display or daemon.

mod common;

use common::{BIN, Env, png, write_file};

/// `history` output as lines.
fn rows(env: &Env, args: &[&str]) -> Vec<String> {
    let mut full = vec!["history"];
    full.extend_from_slice(args);
    env.ok(&full).lines().map(str::to_string).collect()
}

/// Commands that need no data directory work where none can be made, and
/// make none: a package build may generate completions without a home.
#[test]
fn help_and_completions_need_no_data_directory() {
    let env = Env::new();
    for args in [
        &["help"][..],
        &["--help"],
        &["--version"],
        &["completions", "zsh"],
        &["completions", "fish"],
    ] {
        let out = env
            .command(BIN)
            .args(args)
            .env("SAKLASAK_DATA_DIR", "/dev/null/saklasak")
            .output()
            .unwrap();
        assert!(
            out.status.success() && !out.stdout.is_empty(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // Elsewhere, nothing is created.
    for args in [&["help"][..], &["completions", "zsh"]] {
        env.ok(args);
    }
    assert!(
        !env.dir.path().join("data").exists(),
        "created the data directory"
    );
}

/// quit reaches the daemon however the data directory fares: storage
/// failing is when it may have to be stopped.
#[test]
fn quit_needs_no_data_directory() {
    use std::io::{BufRead, BufReader, Write};
    let env = Env::new();
    let quit = || {
        env.command(BIN)
            .arg("quit")
            .env("SAKLASAK_DATA_DIR", "/dev/null/saklasak")
            .output()
            .unwrap()
    };

    // A stand-in daemon that answers one request.
    let socket = env.dir.path().join("saklasak.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let daemon = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        writeln!(&stream, "ok").unwrap();
        request
    });
    let out = quit();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(daemon.join().unwrap().trim_end(), "quit");

    std::fs::remove_file(&socket).unwrap();
    let out = quit();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("the daemon is not running"), "{stderr}");
}

/// A daemon that goes away without answering, as one that crashes or exits
/// meanwhile, fails a command. Writing the request then may meet a broken
/// pipe, which is quiet only for closed output (`saklasak … | head`).
#[test]
fn a_daemon_closing_without_an_answer_fails_the_command() {
    let env = Env::new();
    let socket = env.dir.path().join("saklasak.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            drop(stream);
        }
    });
    // Whether the connection is closed before the request is written, the
    // case that broke the pipe, is down to timing: so many tries that each
    // case comes up.
    for _ in 0..20 {
        let out = env.run_with(&["quit"], b"");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "quit succeeded: {stderr}");
        assert!(stderr.contains("daemon"), "{stderr}");
    }
}

/// A clipboard refresh the daemon fails leaves the change made, says that
/// only the refresh failed, and still prints the entry's ID.
#[test]
fn a_failed_clipboard_refresh_still_reports_the_change() {
    use std::io::{BufRead, BufReader, Write};
    let env = Env::new();
    env.add("x");
    let socket = env.dir.path().join("saklasak.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            writeln!(&stream, "err cannot publish").unwrap();
        }
    });
    let refused = |args: &[&str]| {
        let out = env.run_with(args, b"");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "{args:?} succeeded");
        assert!(
            stderr.contains("the clipboard was not refreshed: daemon: cannot publish"),
            "{args:?}: {stderr}"
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let y = refused(&["add", "y"]);
    assert_eq!(rows(&env, &["--raw"]), ["y", "x"]);
    assert_eq!(y, "2\n");
    // Replaced with content held by another entry: merged into that one,
    // whose ID is printed.
    let x = refused(&["replace", "@0", "x"]);
    assert_eq!(rows(&env, &["--raw"]), ["x"]);
    assert_eq!(x, "1\n");
    refused(&["delete", "@0"]);
    assert_eq!(env.ok(&["history-size"]), "0\n");
}

/// A daemon that takes no connections, stopped or stuck, fails a command
/// within the reply timeout once its queue is full, rather than leaving it
/// waiting to connect.
#[test]
fn a_full_daemon_queue_fails_within_the_timeout() {
    use std::os::fd::AsRawFd;
    let env = Env::new();
    let socket = env.dir.path().join("saklasak.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    // Room for one connection waiting, taken at once.
    // SAFETY: listen on a listening socket only resets its queue's length.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let _waiting = std::os::unix::net::UnixStream::connect(&socket).unwrap();

    let mut status = env
        .command(BIN)
        .arg("status")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    let ended = loop {
        if let Some(code) = status.try_wait().unwrap() {
            break Some(code);
        }
        if start.elapsed() > std::time::Duration::from_secs(10) {
            status.kill().unwrap();
            status.wait().unwrap();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut status.stderr.take().unwrap(), &mut stderr).unwrap();
    assert!(
        ended.is_some_and(|c| !c.success()),
        "still waiting: {stderr}"
    );
    assert!(
        stderr.contains("did not answer within 5 seconds"),
        "{stderr}"
    );
    drop(listener);
}

#[test]
fn help_and_version() {
    let env = Env::new();
    let help = env.ok(&["--help"]);
    assert!(help.starts_with("saklasak — clipboard history manager"));
    assert_eq!(env.ok(&["-h"]), help);
    assert_eq!(env.ok(&["help"]), help);
    assert_eq!(
        env.ok(&["--version"]),
        format!("saklasak {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(env.fail(&["--bogus"]).contains("--bogus"));
    assert!(env.fail(&["bogus"]).contains("unknown command 'bogus'"));
}

#[test]
fn bare_command_stores_piped_text_and_images() {
    let env = Env::new();
    assert_eq!(env.ok_with(&[], b"piped text\n"), "1\n");
    let image = png(3, 2, 10);
    assert_eq!(env.ok_with(&[], &image), "2\n");
    assert_eq!(env.ok(&["get-type", "@0"]), "image/png\n");
    // Stored exactly as piped (ignore-trailing is off).
    assert_eq!(env.ok(&["get", "@1"]), "piped text\n");
    let out = env.run_with(&[], &[0xff, 0xfe, 0x00]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("neither UTF-8 text nor a supported image")
    );
}

#[test]
fn add_prints_ids_and_handles_duplicates() {
    let env = Env::new();
    assert_eq!(env.add("one"), "1");
    assert_eq!(env.add("two"), "2");
    // A duplicate keeps its ID and moves up.
    assert_eq!(env.ok_with(&["add"], b"one"), "1\n");
    assert_eq!(rows(&env, &[]), ["1: one", "2: two"]);
    // Text starting with '-' after `--`.
    assert_eq!(env.ok(&["add", "--", "-dash"]), "3\n");
    assert_eq!(env.ok(&["get", "3"]), "-dash");
}

#[test]
fn blank_and_invalid_input_is_rejected() {
    let env = Env::new();
    assert!(
        env.fail(&["add", " \n\t"])
            .contains("empty or whitespace only")
    );
    assert!(env.run_with(&["add"], b"").status.code() == Some(1));
    let out = env.run_with(&["add"], &[0xff, 0xfe]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("not valid UTF-8"));
    let dir = env.dir.path();
    let not_image = write_file(dir, "x.txt", b"hello");
    assert!(
        env.fail(&["add-image", not_image.to_str().unwrap()])
            .contains("not a supported image")
    );
    assert!(
        env.fail(&["add-image", "/nonexistent.png"])
            .contains("cannot read")
    );
    assert_eq!(env.ok(&["history-size"]), "0\n");
}

#[test]
fn history_aligns_previews() {
    let env = Env::new();
    for i in 1..=11 {
        env.add(&format!("item {i}"));
    }
    env.ok(&["fav", "2"]);
    env.ok(&["delete", "3", "4", "5", "6", "7", "8"]);

    // Padding follows the widest label in the listing, after the colon.
    assert_eq!(
        rows(&env, &[]),
        [
            "11: item 11",
            "10: item 10",
            "9:  item 9",
            "2:  ★ item 2",
            "1:  item 1"
        ]
    );
    assert_eq!(
        rows(&env, &["--use-index"]),
        [
            "#0: item 11",
            "#1: item 10",
            "#2: item 9",
            "#3: ★ item 2",
            "#4: item 1"
        ]
    );
    assert_eq!(rows(&env, &["--favourites"]), ["2: ★ item 2"]);
    assert_eq!(
        env.ok(&["search", "item 1"]),
        "11: item 11\n10: item 10\n1:  item 1\n"
    );
}

#[test]
fn history_flags() {
    let env = Env::new();
    env.add("alpha");
    env.add("beta\nsecond line");
    env.add("gamma");
    env.ok(&["fav", "1"]);

    assert_eq!(
        rows(&env, &[]),
        ["3: gamma", "2: beta↵second line", "1: ★ alpha"]
    );
    assert_eq!(
        rows(&env, &["--reverse"]),
        ["1: ★ alpha", "2: beta↵second line", "3: gamma"]
    );
    assert_eq!(
        rows(&env, &["--raw"]),
        ["gamma", "beta↵second line", "alpha"]
    );
    assert_eq!(
        rows(&env, &["--use-index"]),
        ["#0: gamma", "#1: beta↵second line", "#2: ★ alpha"]
    );
    assert_eq!(rows(&env, &["--favourites"]), ["1: ★ alpha"]);
    assert_eq!(
        rows(&env, &["--favourites", "--use-index"]),
        ["#2: ★ alpha"]
    );
    assert_eq!(
        rows(&env, &["--preview-length", "3"]),
        ["3: gam…", "2: bet…", "1: ★ alp…"]
    );
    assert_eq!(
        env.ok(&["history", "--zero", "--raw"]),
        "gamma\0beta↵second line\0alpha\0"
    );
    assert_eq!(
        env.ok(&["history", "--full", "--raw"]),
        "gamma\nbeta\nsecond line\nalpha\n"
    );
    assert!(
        env.fail(&["history", "--preview-length", "0"])
            .contains("1 to 1000000000, or off")
    );
    assert!(env.fail(&["history", "extra"]).contains("usage"));
}

#[test]
fn preview_length_setting_applies_to_listings() {
    let env = Env::new();
    env.add(&"x".repeat(300));
    assert_eq!(rows(&env, &["--raw"])[0].chars().count(), 161); // 160 + "…"
    env.ok(&["preview-length", "10"]);
    assert_eq!(rows(&env, &["--raw"])[0], format!("{}…", "x".repeat(10)));
    env.ok(&["preview-length", "off"]);
    assert_eq!(rows(&env, &["--raw"])[0], "x".repeat(300));
    assert_eq!(rows(&env, &["--raw", "--preview-length", "2"])[0], "xx…");
}

#[test]
fn search_is_case_sensitive_unless_asked() {
    let env = Env::new();
    env.add("Hello World");
    env.add("hello there");
    env.add("unrelated");
    assert_eq!(env.ok(&["search", "Hello"]), "1: Hello World\n");
    assert_eq!(
        env.ok(&["search", "-i", "HELLO"]),
        "2: hello there\n1: Hello World\n"
    );
    assert_eq!(
        env.ok(&["search", "-i", "--raw", "--reverse", "hello"]),
        "Hello World\nhello there\n"
    );
    assert_eq!(
        env.ok(&["search", "-i", "--use-index", "world"]),
        "#2: Hello World\n"
    );
    assert_eq!(env.ok(&["search", "nothing"]), "");
    assert!(env.fail(&["search"]).contains("usage"));
}

#[test]
fn get_and_get_type() {
    let env = Env::new();
    let image = png(64, 32, 100);
    let file = write_file(env.dir.path(), "a.png", &image);
    env.ok(&["add-image", file.to_str().unwrap()]);
    env.ok_with(&["add-image", "-"], &png(1, 1, 5));
    env.add("text");
    assert_eq!(env.ok(&["get-type", "@0"]), "text/plain\n");
    assert_eq!(env.ok(&["get-type", "#2"]), "image/png\n");
    assert_eq!(env.run_with(&["get", "1"], b"").stdout, image);
    let row = &rows(&env, &[])[2];
    assert!(row.starts_with("1: [[image/png; 133 B; 64 × 32 ("), "{row}");
    assert!(env.fail(&["get", "99"]).contains("no entry with ID 99"));
    assert!(env.fail(&["get", "@9"]).contains("no entry at position #9"));
    assert!(env.fail(&["get", "x"]).contains("invalid entry 'x'"));
}

#[test]
fn history_images_lists_only_images() {
    let env = Env::new();
    env.ok_with(&["add-image"], &png(1, 1, 1));
    env.add("text");
    env.ok_with(&["add-image"], &png(2, 2, 2));
    env.ok(&["fav", "1"]);
    let ids = |args: &[&str]| -> Vec<String> {
        rows(&env, args)
            .iter()
            .map(|r| r.split(':').next().unwrap().to_string())
            .collect()
    };
    assert_eq!(ids(&["--images"]), ["3", "1"]);
    // Positions still count every entry.
    assert_eq!(ids(&["--images", "--use-index"]), ["#0", "#2"]);
    assert_eq!(ids(&["--images", "--favourites"]), ["1"]);
    assert!(env.fail(&["search", "--images", "x"]).contains("--images"));
}

#[test]
fn get_path_prints_the_image_file() {
    let env = Env::new();
    let image = png(8, 8, 50);
    env.ok_with(&["add-image"], &image);
    env.add("text");
    let images = env.dir.path().join("data/images");

    // By ID and by position; the file holds the original bytes.
    let out = env.ok(&["get-path", "1"]);
    let path = std::path::Path::new(out.strip_suffix('\n').unwrap());
    assert!(path.is_absolute() && path.starts_with(&images), "{out}");
    assert!(path.extension().is_some_and(|e| e == "png"), "{out}");
    assert_eq!(std::fs::read(path).unwrap(), image);
    assert_eq!(env.ok(&["get-path", "@1"]), out);

    assert!(
        env.fail(&["get-path", "2"])
            .contains("entry 2 is text; only image entries have a file")
    );
    assert!(env.fail(&["get-path", "9"]).contains("no entry with ID 9"));
    assert!(
        env.fail(&["get-path"])
            .contains("usage: saklasak get-path ID")
    );
    std::fs::remove_file(path).unwrap();
    assert!(
        env.fail(&["get-path", "1"])
            .contains("image file of entry 1 is missing")
    );
}

/// A position names the entry it named when replace was run, not the one
/// an entry stored while the replacement was being read moved there.
#[test]
fn replace_resolves_the_position_before_reading_input() {
    use std::io::Write;
    let env = Env::new();
    env.add("meant");
    env.add("newer");
    let mut replace = env
        .command(BIN)
        .args(["replace", "@1"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Waiting for its input, as while the replacement is typed.
    std::thread::sleep(std::time::Duration::from_millis(300));
    env.add("copied meanwhile");
    let mut stdin = replace.stdin.take().unwrap();
    stdin.write_all(b"edited").unwrap();
    drop(stdin);
    assert!(replace.wait().unwrap().success());
    assert_eq!(
        rows(&env, &["--raw"]),
        ["copied meanwhile", "newer", "edited"]
    );
}

#[test]
fn replace_keeps_text_exactly_and_merges_duplicates() {
    let env = Env::new();
    env.add("a");
    env.add("b");
    env.ok(&["fav", "1"]);
    // Trailing whitespace survives replace even with ignore-trailing on.
    env.ok(&["ignore-trailing", "on"]);
    assert_eq!(env.ok(&["replace", "1", "A  \n"]), "1\n");
    assert_eq!(env.ok(&["get", "1"]), "A  \n");
    assert_eq!(rows(&env, &[]), ["2: b", "1: ★ A  ↵"]);
    // Replacing with another entry's content keeps that entry (with the mark).
    assert_eq!(env.ok_with(&["replace", "1"], b"b"), "2\n");
    assert_eq!(rows(&env, &[]), ["2: ★ b"]);
    assert!(
        env.fail(&["replace", "2", "  "])
            .contains("whitespace only")
    );

    let file = write_file(env.dir.path(), "r.png", &png(5, 5, 0));
    assert_eq!(
        env.ok(&["replace-image", "@0", file.to_str().unwrap()]),
        "2\n"
    );
    assert_eq!(env.ok(&["get-type", "2"]), "image/png\n");
}

#[test]
fn merge_joins_text_and_selects_it() {
    let env = Env::new();
    env.add("one");
    env.add("two");
    assert_eq!(env.ok(&["merge", "1", "2"]), "3\n");
    assert_eq!(env.ok(&["get", "@0"]), "one\ntwo");
    assert_eq!(env.ok(&["merge", "--sep", ", ", "@2", "@1"]), "4\n");
    assert_eq!(env.ok(&["get", "@0"]), "one, two");
    env.ok_with(&["add-image"], &png(1, 1, 0));
    assert!(
        env.fail(&["merge", "@0", "@1"])
            .contains("cannot merge image entry")
    );
    assert!(env.fail(&["merge", "1"]).contains("usage"));
}

#[test]
fn merge_counts_separators_toward_max_entry_size() {
    let env = Env::new();
    env.add("abcd");
    env.add("efgh");
    env.ok(&["max-entry-size", "10"]);
    env.ok(&["merge", "--sep", "--", "1", "2"]);
    assert_eq!(env.ok(&["get", "@0"]), "abcd--efgh");
    assert!(
        env.fail(&["merge", "--sep", "---", "1", "2"])
            .contains("larger than max-entry-size")
    );
    assert_eq!(env.ok(&["history-size"]), "3\n");
}

#[test]
fn favourites_and_delete() {
    let env = Env::new();
    for t in ["a", "b", "c", "d"] {
        env.add(t);
    }
    env.ok(&["fav", "1", "@0"]);
    assert_eq!(rows(&env, &["--favourites", "--raw"]), ["d", "a"]);
    env.ok(&["unfav", "4"]);
    assert_eq!(rows(&env, &["--favourites", "--raw"]), ["a"]);
    // One argument that does not resolve changes nothing, wherever it is.
    for args in [["fav", "2", "999"], ["fav", "999", "2"]] {
        assert!(env.fail(&args).contains("no entry with ID 999"));
        assert_eq!(rows(&env, &["--favourites", "--raw"]), ["a"]);
    }
    for args in [["unfav", "1", "@99"], ["unfav", "@99", "1"]] {
        assert!(env.fail(&args).contains("no entry at position"));
        assert_eq!(rows(&env, &["--favourites", "--raw"]), ["a"]);
    }
    // Positions are resolved before anything is deleted; favourites go too.
    env.ok(&["delete", "@0", "@1", "1"]);
    assert_eq!(rows(&env, &["--raw"]), ["b"]);
    assert!(env.fail(&["delete", "1"]).contains("no entry with ID 1"));
}

/// Counts come first, right-aligned, so that names of any length line up;
/// favourites count too. --raw stays names only.
#[test]
fn list_histories_shows_entry_counts() {
    let env = Env::new();
    for i in 0..10 {
        env.add(&format!("entry {i}"));
    }
    env.ok(&["fav", "@0"]);
    env.ok(&["switch-history", "two words"]);
    env.add("a");
    env.add("b");
    assert_eq!(
        env.ok(&["list-histories"]),
        "10  default\n 2  two words *\n"
    );
    assert_eq!(env.ok(&["list-histories", "--raw"]), "default\ntwo words\n");
    // For scripts: count, a tab, the exact name, with no padding or mark.
    // Names hold no control characters, so the tab always splits them.
    env.ok(&["switch-history", "ends *"]);
    assert_eq!(
        env.ok(&["list-histories", "--raw", "--counts"]),
        "10\tdefault\n0\tends *\n2\ttwo words\n"
    );
    assert!(
        env.fail(&["list-histories", "--counts"])
            .contains("usage: saklasak list-histories [--raw [--counts]]")
    );
}

#[test]
fn histories() {
    let env = Env::new();
    let first = env.add("default entry");
    assert_eq!(env.ok(&["get-history"]), "default\n");

    env.ok(&["switch-history", "work"]);
    assert_eq!(env.ok(&["get-history"]), "work\n");
    assert_eq!(env.ok(&["list-histories"]), "1  default\n0  work *\n");
    assert_eq!(env.ok(&["list-histories", "--raw"]), "default\nwork\n");
    let work = env.add("work entry");
    // IDs are shared by all histories and only resolve in the active one.
    assert_ne!(first, work);
    assert!(env.fail(&["get", &first]).contains("in history 'work'"));

    env.ok(&["rename-history", "job"]);
    env.ok(&["rename-history", "job", "work2"]);
    assert_eq!(env.ok(&["get-history"]), "work2\n");
    assert!(
        env.fail(&["rename-history", "default", "x"])
            .contains("cannot be renamed")
    );
    assert!(
        env.fail(&["rename-history", "default"])
            .contains("already exists")
    );
    assert!(
        env.fail(&["switch-history", "a/b"])
            .contains("invalid history name")
    );

    // backup-item prints the new ID, then the matching one.
    let copy = env.ok(&["backup-item", "@0", "archive"]);
    assert_eq!(env.ok(&["backup-item", "@0", "archive"]), copy);
    // Not into its own history, where it would only move to the top.
    assert!(
        env.fail(&["backup-item", "@0", "work2"])
            .contains("already in history 'work2'; select moves it")
    );
    env.ok(&["switch-history", "archive"]);
    assert_eq!(rows(&env, &[]), [format!("{}: work entry", copy.trim())]);
}

#[test]
fn backup_empty_and_delete_histories() {
    let env = Env::new();
    env.add("text");
    env.ok_with(&["add-image"], &png(2, 2, 0));
    env.ok(&["fav", "@1"]);

    env.ok(&["backup-history", "copy"]);
    env.ok(&["backup-history", "--skip-images", "default", "textonly"]);
    assert!(
        env.fail(&["backup-history", "copy"])
            .contains("already exists")
    );
    env.ok(&["switch-history", "textonly"]);
    assert_eq!(rows(&env, &["--raw"]), ["text"]);
    assert_eq!(rows(&env, &["--favourites"]).len(), 1, "the mark is copied");

    env.ok(&["switch-history", "copy"]);
    assert_eq!(env.ok(&["history-size"]), "2\n");
    env.ok(&["empty"]);
    assert_eq!(env.ok(&["history-size"]), "1\n", "favourite kept");
    assert!(env.fail(&["delete-history"]).contains("has favourites"));
    env.ok(&["empty", "--force"]);
    assert_eq!(env.ok(&["history-size"]), "0\n");

    // Deleting the active history falls back to the default one.
    env.ok(&["delete-history"]);
    assert_eq!(env.ok(&["get-history"]), "default\n");
    assert!(
        env.fail(&["delete-history", "textonly"])
            .contains("has favourites")
    );
    env.ok(&["delete-history", "--force", "textonly"]);
    assert!(
        env.fail(&["delete-history", "--force"])
            .contains("cannot be deleted")
    );
    assert!(
        env.fail(&["delete-history", "nope"])
            .contains("no history named 'nope'")
    );
    assert_eq!(env.ok(&["list-histories", "--raw"]), "default\n");
}

#[test]
fn image_files_are_shared_and_released() {
    let env = Env::new();
    let images = env.dir.path().join("data/images");
    let count = || std::fs::read_dir(&images).unwrap().count();
    env.ok_with(&["add-image"], &png(2, 2, 50));
    env.ok(&["backup-history", "copy"]);
    assert_eq!(count(), 1);
    env.ok(&["delete", "@0"]);
    assert_eq!(count(), 1, "still used by 'copy'");
    env.ok(&["delete-history", "copy"]);
    assert_eq!(count(), 0);
    std::fs::write(images.join("orphan.png"), b"x").unwrap();
    env.ok(&["compact"]);
    assert_eq!(count(), 0);
}

#[test]
fn an_image_file_that_cannot_be_removed_leaves_the_change_standing() {
    let env = Env::new();
    let images = env.dir.path().join("data/images");
    env.add("older");
    let id = env.ok_with(&["add-image"], &png(2, 2, 50));
    // A directory in place of the file: remove_file fails on it, even as
    // root, which a directory denying removal would not stop.
    let file = std::fs::read_dir(&images)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();

    let out = env.run_with(&["delete", id.trim()], b"");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "delete failed: {stderr}");
    assert!(stderr.contains("cannot remove image file"), "{stderr}");
    assert_eq!(rows(&env, &["--raw"]), ["older"]);
    assert!(file.is_dir(), "left for the next cleanup");
}

#[test]
fn files_that_cannot_be_removed_leave_the_others_removed() {
    let env = Env::new();
    let images = env.dir.path().join("data/images");
    for padding in 0..10 {
        env.ok_with(&["add-image"], &png(2, 2, padding));
    }
    // Two blocked, so that no order of removal can reach them only last.
    let blocked: Vec<_> = std::fs::read_dir(&images)
        .unwrap()
        .take(2)
        .map(|e| e.unwrap().path())
        .collect();
    for file in &blocked {
        std::fs::remove_file(file).unwrap();
        std::fs::create_dir(file).unwrap();
    }

    let out = env.run_with(&["empty"], b"");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "empty failed: {stderr}");
    assert_eq!(
        stderr.matches("cannot remove image file").count(),
        2,
        "{stderr}"
    );
    let mut left: Vec<_> = std::fs::read_dir(&images)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    left.sort();
    let mut blocked = blocked;
    blocked.sort();
    assert_eq!(left, blocked);
}

#[test]
fn compact_goes_on_past_a_file_it_cannot_remove() {
    let env = Env::new();
    let images = env.dir.path().join("data/images");
    env.add("text");
    env.ok_with(&["add-image"], &png(2, 2, 50));
    for entry in std::fs::read_dir(&images).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    // Unused, and directories, so they cannot be removed, even as root.
    let stray = images.join("stray.png");
    std::fs::create_dir(&stray).unwrap();
    std::fs::create_dir(images.join(".left.tmp")).unwrap();

    let out = env.run_with(&["compact"], b"");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "compact failed: {stderr}");
    assert!(
        stderr.contains("cannot remove image file stray.png"),
        "{stderr}"
    );
    assert!(
        stderr.contains("cannot remove temporary image file .left.tmp"),
        "{stderr}"
    );
    assert!(
        stderr.contains("removed 0 unused image file(s) and 1 broken entry(s)"),
        "{stderr}"
    );
    assert_eq!(rows(&env, &["--raw"]), ["text"]);
    assert!(stray.is_dir());
}

#[test]
fn adding_an_image_again_restores_its_missing_file() {
    let env = Env::new();
    let images = env.dir.path().join("data/images");
    let image = png(2, 2, 50);
    let id = env.ok_with(&["add-image"], &image);
    env.ok(&["fav", id.trim()]);
    env.add("newer");
    for entry in std::fs::read_dir(&images).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    assert!(env.fail(&["get", id.trim()]).contains("cannot read image"));

    assert_eq!(env.ok_with(&["add-image"], &image), id);
    assert_eq!(env.run_with(&["get", "@0"], b"").stdout, image);
    assert_eq!(rows(&env, &["--favourites", "--raw"]).len(), 1);
    assert_eq!(env.ok(&["history-size"]), "2\n");
}

#[test]
fn replacing_with_an_image_held_elsewhere_restores_its_missing_file() {
    let env = Env::new();
    let images = env.dir.path().join("data/images");
    let (a, b) = (png(2, 2, 10), png(3, 3, 20));
    let a_id = env.ok_with(&["add-image"], &a);
    env.ok_with(&["add-image"], &b);
    for entry in std::fs::read_dir(&images).unwrap() {
        let path = entry.unwrap().path();
        if std::fs::read(&path).unwrap() == b {
            std::fs::remove_file(path).unwrap();
        }
    }

    env.ok_with(&["replace-image", a_id.trim()], &b);
    assert_eq!(env.ok(&["history-size"]), "1\n");
    assert_eq!(env.run_with(&["get", "@0"], b"").stdout, b);
}

#[test]
fn settings() {
    let env = Env::new();
    assert_eq!(
        env.ok(&["settings"]),
        "history-limit    500\npreview-length   160\nimages-support   on\n\
         ignore-trailing  off\nmax-entry-size   64M\nset-primary      off\n"
    );
    env.ok(&["history-limit", "25"]);
    assert_eq!(env.ok(&["history-limit"]), "25\n");
    env.ok(&["max-entry-size", "2k"]);
    assert_eq!(env.ok(&["max-entry-size"]), "2K\n");
    // Shown exactly, so it can be set back unchanged.
    env.ok(&["max-entry-size", "1537"]);
    assert_eq!(env.ok(&["max-entry-size"]), "1537\n");
    for (name, bad) in [
        ("history-limit", "0"),
        ("history-limit", "off"),
        ("preview-length", "-1"),
        ("images-support", "yes"),
        ("ignore-trailing", "1"),
        ("max-entry-size", "big"),
    ] {
        env.fail(&[name, bad]);
    }
    assert!(env.fail(&["history-limit", "1", "2"]).contains("usage"));
}

#[test]
fn history_limit_prunes_but_spares_favourites() {
    let env = Env::new();
    for i in 0..6 {
        env.add(&format!("e{i}"));
    }
    env.ok(&["fav", "1"]);
    env.ok(&["history-limit", "3"]);
    assert_eq!(rows(&env, &["--raw"]), ["e5", "e4", "e3", "e0"]);
    env.add("e6");
    assert_eq!(rows(&env, &["--raw"]), ["e6", "e5", "e4", "e0"]);
}

#[test]
fn ignore_trailing_off_keeps_whitespace() {
    let env = Env::new();
    // Off by default.
    assert_eq!(env.ok(&["ignore-trailing"]), "off\n");
    env.ok_with(&["add"], b"line\n");
    env.add("line");
    assert_eq!(env.ok(&["history-size"]), "2\n");
    assert_eq!(env.ok(&["get", "1"]), "line\n");
    // Whitespace-only text is skipped regardless.
    env.fail(&["add", "\n\n"]);
    // Back on: existing entries are rehashed, so both now match "line ".
    env.ok(&["ignore-trailing", "on"]);
    assert_eq!(env.ok(&["add", "line "]), "2\n");
}

#[test]
fn images_support_and_max_entry_size() {
    let env = Env::new();
    env.ok(&["images-support", "off"]);
    let out = env.run_with(&["add-image"], &png(1, 1, 0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("image support is off"));
    env.ok(&["images-support", "on"]);
    env.ok(&["max-entry-size", "10"]);
    assert!(
        env.fail(&["add", "more than ten bytes"])
            .contains("larger than max-entry-size")
    );
    env.ok(&["add", "short"]);
    env.ok(&["max-entry-size", "off"]);
    env.ok(&["add", "more than ten bytes"]);
}

#[test]
fn capture_state_without_daemon() {
    let env = Env::new();
    assert_eq!(
        env.ok(&["status"]),
        "capture: enabled\ndaemon: not running\nhistory: default\n"
    );
    env.ok(&["pause"]);
    assert!(env.ok(&["status"]).starts_with("capture: paused"));
    env.ok(&["start"]);
    assert!(env.ok(&["status"]).starts_with("capture: enabled"));
    env.ok(&["stop"]);
    env.ok(&["resume"]);
    assert!(env.fail(&["quit"]).contains("not running"));
    // select works without a daemon but warns that the clipboard is unchanged.
    env.add("x");
    let out = env.run_with(&["select", "@0"], b"");
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("daemon is not running"));
}

#[test]
fn completions() {
    let env = Env::new();
    assert!(
        env.ok(&["completions", "zsh"])
            .starts_with("#compdef saklasak")
    );
    assert!(
        env.ok(&["completions", "fish"])
            .contains("complete -c saklasak")
    );
    assert!(env.fail(&["completions", "bash"]).contains("zsh|fish"));
}

#[test]
fn compact_reclaims_space() {
    let env = Env::new();
    for i in 0..200 {
        env.ok_with(&["add"], format!("{i}{}", "y".repeat(4000)).as_bytes());
    }
    env.ok(&["empty"]);
    let db = env.dir.path().join("data/saklasak.db");
    env.ok(&["compact"]);
    assert!(std::fs::metadata(db).unwrap().len() < 100 * 1024);
}

#[test]
fn numeric_settings_are_bounded() {
    let env = Env::new();
    env.add("kept");
    // u64::MAX once wrapped to -1 in SQL and wiped the history.
    assert!(
        env.fail(&["history-limit", "18446744073709551615"])
            .contains("1 to 1000000000")
    );
    assert!(
        env.fail(&["preview-length", "1000000001"])
            .contains("1 to 1000000000")
    );
    assert!(
        env.fail(&["history", "--preview-length", "18446744073709551615"])
            .contains("1 to")
    );
    env.ok(&["history-limit", "1000000000"]);
    assert_eq!(env.ok(&["history-size"]), "1\n");
}

#[test]
fn data_directory_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let env = Env::new();
    env.add("secret-ish");
    let data = env.dir.path().join("data");
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&data.join("images")), 0o700);

    // A directory left world-readable by an older version is tightened.
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.ok(&["history-size"]);
    assert_eq!(mode(&data), 0o700);
}

#[test]
fn a_file_given_as_data_directory_is_left_alone() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let file = env.dir.path().join("notes.txt");
    std::fs::write(&file, "keep me").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out = env
        .command(common::BIN)
        .args(["history-size"])
        .env("SAKLASAK_DATA_DIR", &file)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o644);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("is not a directory"), "{stderr}");
}

#[test]
fn daemon_refuses_a_socket_directory_others_can_write() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let shared = env.dir.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let out = env
        .command(common::BIN)
        .args(["daemon"])
        .env("SAKLASAK_SOCKET", shared.join("saklasak.sock"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("other users can write to it"));
}

#[test]
fn daemon_keeps_a_file_at_the_socket_path() {
    let env = Env::new();
    let file = env.dir.path().join("notes.txt");
    std::fs::write(&file, "keep me").unwrap();
    let out = env
        .command(common::BIN)
        .args(["daemon"])
        .env("SAKLASAK_SOCKET", &file)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("exists and is not a socket"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me");
}

#[test]
fn daemon_keeps_another_kind_of_socket_at_its_path() {
    let env = Env::new();
    let path = env.dir.path().join("datagram.sock");
    let _datagram = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
    let out = env
        .command(common::BIN)
        .args(["daemon"])
        .env("SAKLASAK_SOCKET", &path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot use"), "{stderr}");
    assert!(path.exists());
}

#[test]
fn a_second_daemon_is_refused_while_the_first_starts() {
    // An X server that accepts connections and never answers: the first
    // daemon waits there, before it has a socket.
    let (listener, display) = (6100..6400)
        .find_map(|port| {
            std::net::TcpListener::bind(("127.0.0.1", port))
                .ok()
                .map(|l| (l, format!("127.0.0.1:{}", port - 6000)))
        })
        .expect("a free port for the fake X server");
    let env = Env::with_vars(vec![("DISPLAY".into(), display)]);
    let daemon = || {
        env.command(BIN)
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut first = daemon();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut second = daemon();
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = second.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() > std::time::Duration::from_secs(3) {
            second.kill().unwrap();
            second.wait().unwrap();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    first.kill().unwrap();
    first.wait().unwrap();
    drop(listener);
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut second.stderr.take().unwrap(), &mut stderr).unwrap();
    assert!(
        status.is_some_and(|s| !s.success()),
        "still running: {stderr}"
    );
    assert!(stderr.contains("already running"), "{stderr}");
}

#[test]
fn previews_show_every_cut_and_nul() {
    let env = Env::new();
    let preview = |args: &[&str]| -> String {
        let out = env.ok(args);
        out.lines()
            .next()
            .unwrap()
            .split_once(": ")
            .unwrap()
            .1
            .to_string()
    };
    // A CRLF counts as one character, and the text still ends in "…"
    // when more follows.
    for (text, shown) in [
        ("a\r\nbc", "a↵b…"),
        ("a\r\nb", "a↵b"),
        ("\r\n\r\n\r\n\r\nx", "↵↵↵…"),
        ("x\r\n\r\n", "x↵↵"),
    ] {
        env.ok_with(&["add"], text.as_bytes());
        assert_eq!(
            preview(&["history", "--preview-length", "3"]),
            shown,
            "{text:?}"
        );
        let found = preview(&["search", "--preview-length", "3", text.trim_end()]);
        assert_eq!(found, shown, "search {text:?}");
    }
    let crlf = "\r\n".repeat(700) + "x";
    env.ok_with(&["add"], crlf.as_bytes());
    assert_eq!(
        preview(&["history", "--preview-length", "600"]),
        "↵".repeat(600) + "…"
    );

    // Text after a NUL character is shown too, NUL as a space.
    env.ok_with(&["add"], b"a\0bc");
    assert_eq!(preview(&["history"]), "a bc");
    assert_eq!(preview(&["history", "--preview-length", "2000"]), "a bc");
    assert_eq!(preview(&["search", "bc"]), "a bc");
}

/// Run saklasak with `args` on stdin that never ends; the error it exits with.
/// Fails if it keeps reading where it should have stopped.
fn fail_on_endless_stdin(env: &Env, args: &[&str]) -> String {
    use std::io::Write;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let mut child = env
        .command(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // Writing fails once saklasak stops reading and exits.
    std::thread::spawn(move || while stdin.write_all(&[b'x'; 1 << 16]).is_ok() {});
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("saklasak {args:?} kept reading its input");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    String::from_utf8(out.stderr).unwrap()
}

/// With images-support off, image input is refused before any is read: a
/// slow or endless source is not waited for, a file not loaded.
#[test]
fn image_input_is_not_read_while_images_are_off() {
    let env = Env::new();
    env.add("short");
    env.ok(&["images-support", "off"]);
    for args in [
        &["add-image"][..],
        &["add-image", "-"],
        &["replace-image", "@0"],
    ] {
        assert!(
            fail_on_endless_stdin(&env, args).contains("image support is off"),
            "{args:?}"
        );
    }
    assert!(
        env.fail(&["add-image", "/dev/zero"])
            .contains("image support is off")
    );
    assert_eq!(rows(&env, &["--raw"]), ["short"]);
}

#[test]
fn input_past_max_entry_size_is_not_read_on() {
    let env = Env::new();
    // For replace @0 to name, as it does before reading its input.
    env.add("short");
    env.ok(&["max-entry-size", "1k"]);
    for args in [
        &["add"][..],
        &[],
        &["add-image"],
        &["add-image", "-"],
        &["replace", "@0"],
    ] {
        assert!(
            fail_on_endless_stdin(&env, args).contains("larger than max-entry-size"),
            "{args:?}"
        );
    }
    env.ok(&["empty"]);
    // Files: one too large on disk, and one without end.
    let mut data = png(1, 1, 0);
    data.resize(2048, 0);
    let big = write_file(env.dir.path(), "big.png", &data);
    let big = big.to_str().unwrap();
    assert!(
        env.fail(&["add-image", big])
            .contains("larger than max-entry-size")
    );
    assert!(
        env.fail(&["add-image", "/dev/zero"])
            .contains("larger than max-entry-size")
    );
    // The limit counts trailing whitespace that ignore-trailing strips,
    // from stdin, as an argument and when the daemon captures.
    env.ok(&["ignore-trailing", "on"]);
    let padded = format!("text{}", "\n".repeat(1024));
    assert!(
        String::from_utf8_lossy(&env.run_with(&["add"], padded.as_bytes()).stderr)
            .contains("larger than max-entry-size")
    );
    assert!(
        env.fail(&["add", &padded])
            .contains("larger than max-entry-size")
    );
    assert_eq!(env.ok(&["history-size"]), "0\n");
    env.ok_with(&["add"], &padded.as_bytes()[..1024]);
    assert_eq!(env.ok(&["history-size"]), "1\n");
}

#[test]
fn entries_over_64_mib_are_skipped_by_default() {
    let env = Env::new();
    let big = vec![b'x'; (64 << 20) + 1];
    let out = env.run_with(&["add"], &big);
    assert!(String::from_utf8_lossy(&out.stderr).contains("larger than max-entry-size"));
    env.ok_with(&["add"], &big[..64 << 20]);
    assert_eq!(env.ok(&["history-size"]), "1\n");
    env.ok(&["max-entry-size", "off"]);
    assert_eq!(env.ok(&["max-entry-size"]), "off\n");
    env.ok_with(&["add"], &big);
}

#[test]
fn a_closed_output_pipe_ends_commands_quietly() {
    let env = Env::new();
    env.add("one");
    // Every command that prints, with its output going to a pipe whose
    // reader is already gone: each write fails with a broken pipe, which
    // `saklasak … | head -1` meets whenever head quits first.
    for args in [
        &["--help"][..],
        &["--version"],
        &["completions", "zsh"],
        &["history-size"],
        &["get-history"],
        &["get-type", "1"],
        &["status"],
        &["settings"],
        &["history-limit"],
        &["history"],
        &["get", "1"],
        &["add", "two"],
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = env
            .command(BIN)
            .args(args)
            .stdout(writer)
            .stderr(std::process::Stdio::piped())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {:?}: {stderr}", out.status);
        assert!(stderr.is_empty(), "{args:?}: {stderr}");
    }
}

#[test]
fn status_answers_at_once_while_the_daemon_starts() {
    // An X server that accepts connections and never answers: the daemon
    // waits there while connecting, as with a display server still starting.
    let (listener, display) = (6100..6400)
        .find_map(|port| {
            std::net::TcpListener::bind(("127.0.0.1", port))
                .ok()
                .map(|l| (l, format!("127.0.0.1:{}", port - 6000)))
        })
        .expect("a free port for the fake X server");
    let env = Env::with_vars(vec![("DISPLAY".into(), display)]);
    let mut daemon = env
        .command(BIN)
        .arg("daemon")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));

    // No socket until it is ready: told at once that no daemon runs, rather
    // than waiting for a reply until giving up.
    let start = std::time::Instant::now();
    let status = env.ok(&["status"]);
    let took = start.elapsed();
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    drop(listener);
    assert!(status.contains("daemon: not running"), "{status}");
    assert!(
        took < std::time::Duration::from_secs(2),
        "status took {took:?}"
    );
}
