//! Clipboard behaviour checks shared by the X11 and Wayland tests.
//!
//! Each scenario starts from an empty data directory on a fresh display.
//! Instantiate them with [`scenario_tests!`].

use super::display::Display;
use super::{Env, png, wait_until};

const TEXT: &str = "text/plain;charset=utf-8";

/// Generate one `#[test]` per scenario. `$setup` yields `Option<display>`;
/// `None` skips the test.
#[macro_export]
macro_rules! scenario_tests {
    ($setup:expr) => {
        $crate::scenario_tests!($setup;
            startup_publishes_newest_entry,
            startup_captures_existing_content,
            a_copy_during_a_save_is_kept,
            copied_files_stay_with_their_owner,
            rich_text_stays_with_its_owner,
            capture_survives_source_exit,
            duplicate_moves_to_top_and_keeps_id,
            large_text_round_trip,
            image_round_trip,
            images_support_off_skips_images,
            max_entry_size_skips_large_content,
            cli_changes_publish,
            a_late_clear_spares_newer_content,
            pause_skips_capture,
            sensitive_content_is_skipped,
            non_secret_hint_is_captured,
            primary_selection_follows_commands
        );
    };
    ($setup:expr; $($name:ident),+) => {
        $(
            #[test]
            fn $name() {
                if let Some(display) = $setup {
                    $crate::common::scenarios::$name(&display);
                }
            }
        )+
    };
}

fn env(d: &dyn Display) -> Env {
    Env::with_vars(d.vars())
}

/// Wait until the clipboard holds `text`.
fn wait_clipboard(d: &dyn Display, env: &Env, text: &str) {
    wait_until(&format!("the clipboard to hold {text:?}"), || {
        d.paste_text(env).as_deref() == Some(text)
    });
}

/// Wait until the newest entry's preview is `preview`.
fn wait_newest(env: &Env, preview: &str) {
    wait_until(&format!("{preview:?} to be the newest entry"), || {
        env.previews().first().map(String::as_str) == Some(preview)
    });
}

/// Give the daemon time to (not) react; used before asserting that
/// something did not happen.
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(400));
}

/// A copy made while the one before it is still being saved is not replaced
/// by that one.
pub fn a_copy_during_a_save_is_kept(d: &dyn Display) {
    let env = env(d);
    env.add("seed");
    let _daemon = env.daemon();
    wait_clipboard(d, &env, "seed");
    // Holding the write lock keeps the daemon saving.
    let db = rusqlite::Connection::open(env.dir.path().join("data/saklasak.db")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let _first = d.copy(&env, b"first", TEXT);
    settle();
    let _second = d.copy(&env, b"second", TEXT);
    settle();
    db.execute_batch("COMMIT").unwrap();

    wait_newest(&env, "second");
    assert_eq!(env.previews(), ["second", "first", "seed"]);
    wait_clipboard(d, &env, "second");
}

pub fn startup_publishes_newest_entry(d: &dyn Display) {
    let env = env(d);
    env.add("older");
    env.add("newest");
    let _daemon = env.daemon();
    wait_clipboard(d, &env, "newest");
}

pub fn startup_captures_existing_content(d: &dyn Display) {
    let env = env(d);
    env.add("stored");
    let _source = d.copy(&env, b"already copied", TEXT);
    wait_clipboard(d, &env, "already copied");
    let _daemon = env.daemon();
    wait_newest(&env, "already copied");
    assert_eq!(env.previews(), ["already copied", "stored"]);
}

pub fn capture_survives_source_exit(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    let mut source = d.copy(&env, b"hello world \n\n", TEXT);
    // Kept exactly, trailing whitespace included (ignore-trailing is off).
    wait_until("the entry", || env.ok(&["history-size"]).trim() == "1");
    assert_eq!(env.ok(&["get", "@0"]), "hello world \n\n");
    // The daemon took ownership, so the source lost it and exited.
    wait_until("the source to exit", || source.exited());
    drop(source);
    wait_clipboard(d, &env, "hello world \n\n");
    assert!(d.types(&env).iter().any(|t| t == "UTF8_STRING"));
}

pub fn duplicate_moves_to_top_and_keeps_id(d: &dyn Display) {
    let env = env(d);
    // With ignore-trailing on, a copy differing only in trailing whitespace
    // is a duplicate, and the trimmed text is what the daemon publishes.
    env.ok(&["ignore-trailing", "on"]);
    let first = env.add("first");
    env.add("second");
    let _daemon = env.daemon();
    wait_clipboard(d, &env, "second");
    let _source = d.copy(&env, b"first  ", TEXT);
    wait_newest(&env, "first");
    assert_eq!(env.ok(&["history"]), format!("{first}: first\n2: second\n"));
    wait_clipboard(d, &env, "first");
}

pub fn large_text_round_trip(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    // Well above one X11 request, so INCR is used in both directions.
    let text: String = (0..30_000)
        .map(|i| format!("line {i:05} of a large clipboard\n"))
        .collect();
    let text = text.as_str();
    let source = d.copy(&env, text.as_bytes(), TEXT);
    wait_until("the large entry", || {
        env.ok(&["history-size"]).trim() == "1"
    });
    drop(source);
    assert_eq!(env.ok(&["get", "@0"]), text);
    wait_until("the large paste", || {
        d.paste_text(&env).as_deref() == Some(text)
    });
}

pub fn image_round_trip(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    let image = png(400, 300, 600_000);
    let source = d.copy(&env, &image, "image/png");
    wait_until("the image entry", || {
        env.ok(&["history"])
            .contains("[[image/png; 586 KiB; 400 × 300 (")
    });
    drop(source);
    assert_eq!(env.run_with(&["get", "@0"], b"").stdout, image);
    assert_eq!(env.ok(&["get-type", "@0"]), "image/png\n");
    wait_until("the image paste", || {
        d.paste(&env, "image/png").as_deref() == Some(&image[..])
    });
}

pub fn images_support_off_skips_images(d: &dyn Display) {
    let env = env(d);
    env.ok(&["images-support", "off"]);
    let _daemon = env.daemon();
    let image_source = d.copy(&env, &png(10, 10, 100), "image/png");
    settle();
    drop(image_source);
    let _source = d.copy(&env, b"after", TEXT);
    wait_newest(&env, "after");
    assert_eq!(env.previews(), ["after"]);
}

pub fn max_entry_size_skips_large_content(d: &dyn Display) {
    let env = env(d);
    env.ok(&["max-entry-size", "1K"]);
    let _daemon = env.daemon();
    let big = d.copy(&env, "x".repeat(4096).as_bytes(), TEXT);
    settle();
    drop(big);
    let _source = d.copy(&env, b"small", TEXT);
    wait_newest(&env, "small");
    assert_eq!(env.previews(), ["small"]);
}

pub fn cli_changes_publish(d: &dyn Display) {
    let env = env(d);
    env.add("a");
    env.add("b");
    let _daemon = env.daemon();
    wait_clipboard(d, &env, "b");

    env.ok(&["select", "@1"]);
    wait_clipboard(d, &env, "a");

    // An empty history leaves the clipboard alone; the first add publishes.
    env.ok(&["switch-history", "work"]);
    settle();
    assert_eq!(d.paste_text(&env).as_deref(), Some("a"));
    env.add("w");
    wait_clipboard(d, &env, "w");

    env.ok(&["switch-history", "default"]);
    wait_clipboard(d, &env, "a");

    env.ok(&["replace", "@0", "a2"]);
    wait_clipboard(d, &env, "a2");

    env.ok(&["delete", "@0"]);
    wait_clipboard(d, &env, "b");

    env.ok(&["empty"]);
    wait_until("the clipboard to be cleared", || {
        d.paste_text(&env).is_none()
    });
}

/// A clear sent for a history that was empty, arriving after content was
/// stored and published, leaves that content on the clipboard. Paused, as
/// otherwise the daemon puts back the newest entry once the clipboard is
/// emptied, hiding the clear.
pub fn a_late_clear_spares_newer_content(d: &dyn Display) {
    use std::io::{Read, Write};
    let env = env(d);
    let _daemon = env.daemon();
    env.ok(&["pause"]);
    env.add("kept");
    wait_clipboard(d, &env, "kept");

    // As sent by a delete that found the history empty just before the add.
    let mut stream =
        std::os::unix::net::UnixStream::connect(env.dir.path().join("saklasak.sock")).unwrap();
    writeln!(stream, "clear").unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert_eq!(reply.trim_end(), "ok");
    settle();
    assert_eq!(d.paste_text(&env).as_deref(), Some("kept"));
}

pub fn pause_skips_capture(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    env.ok(&["pause"]);
    assert!(env.ok(&["status"]).contains("capture: paused"));
    let source = d.copy(&env, b"while paused", TEXT);
    wait_clipboard(d, &env, "while paused");
    settle();
    assert_eq!(env.ok(&["history-size"]), "0\n");
    drop(source);

    env.ok(&["resume"]);
    let _source = d.copy(&env, b"resumed", TEXT);
    wait_newest(&env, "resumed");
    assert_eq!(env.previews(), ["resumed"]);
}

pub fn sensitive_content_is_skipped(d: &dyn Display) {
    let env = env(d);
    env.add("before");
    let daemon = env.daemon();
    wait_clipboard(d, &env, "before");

    let secret = d.offer_secret("hunter2", "secret");
    // The password manager keeps the clipboard; nothing is stored.
    wait_clipboard(d, &env, "hunter2");
    wait_until("the daemon to log the skip", || {
        daemon.log().contains("sensitive content")
    });
    assert_eq!(env.previews(), ["before"]);

    // When the password manager clears it, the newest entry comes back.
    drop(secret);
    wait_clipboard(d, &env, "before");
    assert_eq!(env.previews(), ["before"]);
}

/// Copied files are recorded by their path, but the file manager keeps the
/// clipboard: only it can offer the files.
pub fn copied_files_stay_with_their_owner(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    let list = "x-special/gnome-copied-files";
    let manager = d.offer_with("/tmp/a.txt", list, "copy\nfile:///tmp/a.txt");
    wait_newest(&env, "/tmp/a.txt");
    settle();
    assert!(d.types(&env).iter().any(|t| t == list));

    // Once it is gone, the path is restored as text.
    drop(manager);
    wait_clipboard(d, &env, "/tmp/a.txt");
}

/// Text copied with formatting is left with its app, which can still paste it
/// formatted; the plain text takes over once the app is gone.
pub fn rich_text_stays_with_its_owner(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    let app = d.offer_with("bold", "text/html", "<b>bold</b>");
    wait_newest(&env, "bold");
    settle();
    assert!(d.types(&env).iter().any(|t| t == "text/html"));

    drop(app);
    wait_clipboard(d, &env, "bold");
}

pub fn non_secret_hint_is_captured(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    let _source = d.offer_secret("visible", "public");
    wait_newest(&env, "visible");
}

/// Wait until the primary selection holds `text` (`None`: nobody owns it).
fn wait_primary(d: &dyn Display, env: &Env, text: Option<&str>) {
    wait_until(&format!("the primary selection to hold {text:?}"), || {
        d.paste_primary(env).as_deref() == text
    });
}

pub fn primary_selection_follows_commands(d: &dyn Display) {
    let env = env(d);
    let _daemon = env.daemon();
    // Off by default: commands change only the clipboard.
    env.add("first");
    wait_clipboard(d, &env, "first");
    settle();
    assert_eq!(d.paste_primary(&env), None);

    env.ok(&["set-primary", "on"]);
    env.add("second");
    wait_clipboard(d, &env, "second");
    wait_primary(d, &env, Some("second"));

    // A copy made in another app changes the clipboard only.
    let source = d.copy(&env, b"copied", TEXT);
    wait_newest(&env, "copied");
    drop(source);
    wait_clipboard(d, &env, "copied");
    assert_eq!(d.paste_primary(&env).as_deref(), Some("second"));

    // Selecting an older entry sets both.
    env.ok(&["select", "1"]);
    wait_clipboard(d, &env, "first");
    wait_primary(d, &env, Some("first"));

    // Switching to the history already active changes nothing, even when
    // the newest entry differs from the primary selection.
    let source = d.copy(&env, b"other", TEXT);
    wait_newest(&env, "other");
    drop(source);
    wait_clipboard(d, &env, "other");
    env.ok(&["switch-history", "default"]);
    settle();
    assert_eq!(d.paste_primary(&env).as_deref(), Some("first"));

    // An image goes to the clipboard only; middle-click pastes text.
    env.ok_with(&["add-image"], &png(4, 4, 0));
    wait_until("the image on the clipboard", || {
        d.types(&env).iter().any(|t| t == "image/png")
    });
    settle();
    assert_eq!(d.paste_primary(&env).as_deref(), Some("first"));

    // Emptying the history releases both.
    env.ok(&["empty"]);
    wait_primary(d, &env, None);
    wait_until("the clipboard to be empty", || d.paste_text(&env).is_none());
}
