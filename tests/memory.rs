//! Peak memory of commands over large entries. A file of its own: the peak
//! is read over every child process this test binary has run, so no other
//! test may run commands alongside.

mod common;

use common::Env;

/// The largest peak resident size of any child process run so far, in MiB.
fn children_peak_mib() -> i64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) },
        0
    );
    // Kibibytes on Linux.
    usage.ru_maxrss / 1024
}

#[test]
fn commands_over_large_entries_hold_one_at_a_time() {
    let env = Env::new();
    let mut text = "x".repeat(2 << 20);
    for i in 0..24 {
        text.truncate(2 << 20);
        text.push_str(&format!(" needle{i}"));
        env.ok_with(&["add"], text.as_bytes());
    }
    let before = children_peak_mib();
    for args in [&["search", "needle"][..], &["search", "-i", "NEEDLE"]] {
        assert_eq!(env.ok(args).lines().count(), 24);
    }
    // All the texts together are 48 MiB.
    let peak = children_peak_mib();
    assert!(peak < before.max(8) + 16, "search peaked at {peak} MiB");

    // compact rebuilds previews cut short at a NUL by earlier versions,
    // one text at a time too.
    let db = rusqlite::Connection::open(env.dir.path().join("data/saklasak.db")).unwrap();
    db.execute(
        "UPDATE entries SET text = 'a' || char(0) || text, preview = 'a'",
        [],
    )
    .unwrap();
    drop(db);
    let before = children_peak_mib();
    env.ok(&["compact"]);
    let peak = children_peak_mib();
    assert!(peak < before.max(8) + 16, "compact peaked at {peak} MiB");
    assert_eq!(env.ok(&["search", "needle7"]).lines().count(), 1);
    assert!(env.ok(&["history"]).contains("a xxx"));

    // A merge over max-entry-size is refused before loading the entries.
    env.ok(&["max-entry-size", "1M"]);
    let all: Vec<String> = (0..24).map(|i| format!("@{i}")).collect();
    let mut args = vec!["merge"];
    args.extend(all.iter().map(String::as_str));
    let before = children_peak_mib();
    assert!(env.fail(&args).contains("larger than max-entry-size"));
    let peak = children_peak_mib();
    assert!(peak < before.max(8) + 16, "merge peaked at {peak} MiB");
}
