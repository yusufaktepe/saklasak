//! X11 integration tests on a private Xvfb server, driven with xclip.

mod common;

use common::display::Xvfb;

fn display() -> Option<Xvfb> {
    common::have_tools(&["Xvfb", "xclip"]).then(Xvfb::start)
}

scenario_tests!(display());

/// `STRING` is Latin-1 by the X11 conventions (ICCCM), unlike the UTF-8
/// targets; old programs that only speak `STRING` must not see mojibake.
#[test]
fn string_target_is_latin1() {
    use common::display::Display;
    let Some(x) = display() else { return };
    let env = common::Env::with_vars(x.vars());
    let _daemon = env.daemon();

    // Reading: a program that offers only STRING.
    let source = x.copy(&env, b"caf\xe9 cr\xe8me", "STRING");
    common::wait_until("the Latin-1 entry", || {
        env.ok(&["history", "--raw"]).lines().next() == Some("café crème")
    });
    drop(source);

    // Serving: STRING gets Latin-1 ('?' where it has no character), the
    // UTF-8 targets get UTF-8.
    env.add("naïve ✓");
    common::wait_until("the new entry on the clipboard", || {
        x.paste(&env, "UTF8_STRING").as_deref() == Some("naïve ✓".as_bytes())
    });
    assert_eq!(x.paste(&env, "STRING").as_deref(), Some(&b"na\xefve ?"[..]));
}

/// A second daemon is refused, and does not take the first one's socket
/// away when it gives up.
#[test]
fn a_second_daemon_is_refused() {
    use common::display::Display;
    let Some(x) = display() else { return };
    let env = common::Env::with_vars(x.vars());
    let _daemon = env.daemon();
    let second = env.run_with(&["daemon"], b"");
    assert!(!second.status.success());
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("already running"), "{stderr}");
    assert!(env.ok(&["status"]).contains("daemon: running (x11)"));
}

/// The daemon starts at once while another program holds the database,
/// leaving the cleanup it does at startup for the next time.
#[test]
fn the_daemon_starts_while_the_database_is_locked() {
    use common::display::Display;
    let Some(x) = display() else { return };
    let env = common::Env::with_vars(x.vars());
    env.add("first");
    let db = rusqlite::Connection::open(env.dir.path().join("data/saklasak.db")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = std::time::Instant::now();
    let daemon = env.daemon();
    let took = start.elapsed();
    assert!(
        took < std::time::Duration::from_secs(2),
        "started after {took:?}"
    );
    assert!(env.ok(&["status"]).contains("daemon: running (x11)"));
    assert!(daemon.log().contains("skipped cleaning up unused images"));
    db.execute_batch("COMMIT").unwrap();
}
