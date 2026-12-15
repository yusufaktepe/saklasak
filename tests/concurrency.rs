//! Concurrent CLI processes on one database, as happens when scripts run
//! while the daemon captures.

mod common;

use std::process::Stdio;

#[test]
fn concurrent_writers_on_a_fresh_database() {
    let env = common::Env::new();
    let children: Vec<_> = (0..8)
        .map(|p| {
            let script = format!(
                "for i in $(seq 1 15); do {bin} add \"p{p} i$i\" >/dev/null || exit 1; {bin} status >/dev/null || exit 1; done",
                bin = common::BIN
            );
            env.command("sh").args(["-c", &script]).stderr(Stdio::piped()).spawn().unwrap()
        })
        .collect();
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(env.ok(&["history-size"]), "120\n");
}
