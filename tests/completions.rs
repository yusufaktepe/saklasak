//! Shell completion tests: run the real zsh and fish completion systems
//! against a saklasak history and check which entries they offer.
//!
//! Skipped when zsh or fish is missing, unless SAKLASAK_REQUIRE_DISPLAY_TESTS
//! is set (as in CI).

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{BIN, Env, have_tools, png};

/// Drives an interactive zsh in a pseudo-terminal, types a command line and
/// presses Tab. A `compadd` wrapper appends every offered match to OUT.
/// Arguments: FPATH_DIR OUT READY "command line".
const ZSH_DRIVER: &str = r#"
zmodload zsh/zpty
zpty z "zsh -f -i"
zpty -w z "fpath=($1 \$fpath); autoload -Uz compinit; compinit -u -D"
zpty -w z "compadd() { local -a m; builtin compadd -O m \"\$@\"; (( \$#m )) && print -rl -- \$m >> $2; builtin compadd \"\$@\"; }"
zpty -w z 'bindkey "^I" complete-word; zstyle ":completion:*" list-prompt ""'
zpty -w z "print ready > $3"
for i in {1..100}; do [[ -e $3 ]] && break; sleep 0.05; done
zpty -n -w z "$4"$'\t'
for i in {1..100}; do [[ -s $2 ]] && break; sleep 0.05; done
sleep 0.3
zpty -d z
"#;

/// A history with an image (ID 1, a favourite) and a text entry (ID 2).
fn setup() -> Env {
    let env = Env::new();
    env.ok_with(&["add-image"], &png(2, 3, 0));
    env.add("text");
    env.ok(&["fav", "1"]);
    env
}

/// PATH with the saklasak under test first, as the completions run it.
fn path_with_bin() -> String {
    let bin_dir = Path::new(BIN).parent().unwrap();
    format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

/// Entry IDs zsh offers for `line` (which ends where Tab is pressed).
fn zsh_matches(env: &Env, line: &str) -> Vec<String> {
    let dir = env.dir.path();
    let fpath = dir.join("zfunc");
    std::fs::create_dir_all(&fpath).unwrap();
    std::fs::write(fpath.join("_saklasak"), env.ok(&["completions", "zsh"])).unwrap();
    let (out, ready) = (dir.join("zsh.out"), dir.join("zsh.ready"));
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(&ready);

    let started = Instant::now();
    let status = env
        .command("zsh")
        .env("PATH", path_with_bin())
        .args(["-f", "-c", ZSH_DRIVER, "zsh"])
        .args([&fpath, &out, &ready])
        .arg(line)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(started.elapsed() < Duration::from_secs(20));
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    let mut ids: Vec<String> = text.lines().map(str::to_string).collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Completions fish offers for `line`: `ID\tdescription` rows.
fn fish_completions(env: &Env, line: &str) -> Vec<String> {
    let script = env.dir.path().join("saklasak.fish");
    std::fs::write(&script, env.ok(&["completions", "fish"])).unwrap();
    let out = env
        .command("fish")
        .env("PATH", path_with_bin())
        .arg("--no-config")
        .arg("-c")
        .arg(format!(
            "source {}; complete -C {}",
            script.display(),
            shell_quote(line)
        ))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Entry IDs fish offers for `line`.
fn fish_matches(env: &Env, line: &str) -> Vec<String> {
    let mut ids: Vec<String> = fish_completions(env, line)
        .iter()
        .map(|l| l.split('\t').next().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Command lines and the entry IDs they should complete to.
const CASES: &[(&str, &[&str])] = &[
    ("saklasak get ", &["1", "2"]),
    ("saklasak select ", &["1", "2"]),
    ("saklasak delete ", &["1", "2"]),
    ("saklasak get-path ", &["1"]),
    ("saklasak unfav ", &["1"]),
];

#[test]
fn zsh_completes_entries() {
    if !have_tools(&["zsh"]) {
        return;
    }
    let env = setup();
    for (line, want) in CASES {
        assert_eq!(zsh_matches(&env, line), *want, "zsh: {line:?}");
    }
}

#[test]
fn fish_completes_entries() {
    if !have_tools(&["fish"]) {
        return;
    }
    let env = setup();
    for (line, want) in CASES {
        assert_eq!(fish_matches(&env, line), *want, "fish: {line:?}");
    }
}

/// History names complete whole, colons and spaces included: zsh's
/// `_describe` would take what follows a colon for a description.
#[test]
fn history_names_complete_whole() {
    let env = Env::new();
    for name in ["project", "project:2026", "two words"] {
        env.ok(&["switch-history", name]);
    }
    let all = ["default", "project", "project:2026", "two words"];
    if have_tools(&["zsh"]) {
        assert_eq!(zsh_matches(&env, "saklasak delete-history "), all);
        assert_eq!(
            zsh_matches(&env, "saklasak delete-history project:"),
            ["project:2026"]
        );
    }
    if have_tools(&["fish"]) {
        assert_eq!(fish_matches(&env, "saklasak delete-history "), all);
    }
}

/// backup-item's destination leaves out the active history, which it
/// refuses. Matched exactly: an active `a*` leaves `ab` offered.
#[test]
fn backup_item_offers_only_other_histories() {
    let env = Env::new();
    for name in ["ab", "a*"] {
        env.ok(&["switch-history", name]);
    }
    let others = ["ab", "default"];
    if have_tools(&["zsh"]) {
        assert_eq!(zsh_matches(&env, "saklasak backup-item 1 "), others);
    }
    if have_tools(&["fish"]) {
        assert_eq!(fish_matches(&env, "saklasak backup-item 1 "), others);
    }
}

/// The command is the first word only: a later argument that happens to
/// be a command name (a history called merge) does not count.
#[test]
fn fish_takes_only_the_first_word_for_the_command() {
    if !have_tools(&["fish"]) {
        return;
    }
    let env = setup();
    env.ok(&["switch-history", "merge"]);
    env.ok(&["switch-history", "default"]);
    let none: [&str; 0] = [];
    assert_eq!(fish_matches(&env, "saklasak rename-history merge "), none);
    assert_eq!(fish_matches(&env, "saklasak add delete "), none);
    assert_eq!(fish_matches(&env, "saklasak merge "), ["1", "2"]);
    assert_eq!(fish_matches(&env, "saklasak fav 1 "), ["1", "2"]);
    assert_eq!(
        fish_matches(&env, "saklasak switch-history "),
        ["default", "merge"]
    );
}

#[test]
fn fish_descriptions_leave_out_the_alignment() {
    if !have_tools(&["fish"]) {
        return;
    }
    // IDs 9 and 10 differ in width, so history pads row 9 after the colon.
    let env = Env::new();
    for i in 1..=10 {
        env.add(&format!("item {i}"));
    }
    let rows = fish_completions(&env, "saklasak get ");
    assert!(rows.contains(&"9\titem 9".to_string()), "{rows:?}");
    assert!(rows.contains(&"10\titem 10".to_string()), "{rows:?}");
}
