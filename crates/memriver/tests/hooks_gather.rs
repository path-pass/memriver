//! A hook started where the process cannot be gathered -- an argument or a `MEMRIVER_`
//! variable that is not UTF-8, no working directory -- exits 0 and says
//! nothing: a harness may read exit code 2 as a blocking error. Other commands refuse
//! with one line and exit 2 (spec item 27), which `cli_version.rs` asserts.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Output};

use memriver_test_support::{Sandbox, isolated_command};

const PAYLOAD: &[u8] = br#"{"session_id": "s", "source": "startup", "stop_hook_active": false}"#;

fn binary() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_memriver"))
}

/// A child that exits before it reads closes the pipe, and the write then fails with
/// BrokenPipe: what it printed and its exit code are still the answer.
fn fed(mut command: Command, payload: &[u8]) -> Output {
    use std::io::{ErrorKind, Write};
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    match child.stdin.take().unwrap().write_all(payload) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => {}
        written => written.unwrap(),
    }
    child.wait_with_output().unwrap()
}

/// Silent, exit 0, and no store made.
fn assert_silent(output: &Output, sandbox: &Sandbox) {
    assert_eq!(
        (
            output.status.code(),
            output.stdout.as_slice(),
            output.stderr.as_slice()
        ),
        (Some(0), &b""[..], &b""[..]),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!sandbox.root.exists());
}

#[test]
fn a_child_that_exits_before_reading_its_input_is_no_failure() {
    // more than a pipe holds: the write cannot end before the child has closed its side
    let sandbox = Sandbox::new();
    let command = isolated_command(&sandbox, Path::new("/usr/bin/true"));
    let output = fed(command, &vec![b' '; 1 << 20]);
    assert_silent(&output, &sandbox);
}

#[test]
fn a_hook_with_an_argument_that_is_not_utf8_is_silent() {
    for event in ["session-start", "stop"] {
        let sandbox = Sandbox::new();
        let mut root = sandbox.root.clone().into_os_string();
        root.push(OsStr::from_bytes(b"\xff"));
        let mut command = isolated_command(&sandbox, binary());
        command
            .args(["hook", event, "--harness", "claude-code", "--root"])
            .arg(&root);
        assert_silent(&fed(command, PAYLOAD), &sandbox);
    }
}

#[test]
fn a_hook_with_a_memriver_variable_that_is_not_utf8_is_silent() {
    for event in ["session-start", "user-prompt-submit", "session-end"] {
        let sandbox = Sandbox::new();
        let mut command = isolated_command(&sandbox, binary());
        command
            .env("MEMRIVER_MAX_BODY_CHARS", OsStr::from_bytes(b"\xff"))
            .args(["hook", event, "--harness", "codex"]);
        assert_silent(&fed(command, PAYLOAD), &sandbox);
    }
}

// No home cannot be made here: `home_dir` falls back to the password database when the
// variable is unset or empty. `main.rs`'s unit test
// `a_hook_is_silent_and_exits_0_on_every_failure_of_gather` covers it.

#[test]
fn a_hook_without_a_working_directory_is_silent() {
    // the shell enters a directory, removes it, then becomes the hook
    let sandbox = Sandbox::new();
    let gone = sandbox.dir.path().join("gone");
    std::fs::create_dir(&gone).unwrap();
    let script = r#"cd "$1" && rmdir "$1" && exec "$2" hook "$3" --harness codex"#;
    for event in ["session-start", "stop"] {
        std::fs::create_dir_all(&gone).unwrap();
        let mut command = isolated_command(&sandbox, Path::new("/bin/sh"));
        command
            .args(["-c", script, "sh"])
            .arg(&gone)
            .arg(binary())
            .arg(event);
        assert_silent(&fed(command, PAYLOAD), &sandbox);
        assert!(!gone.exists());
    }
    let mut command = isolated_command(&sandbox, Path::new("/bin/sh"));
    std::fs::create_dir_all(&gone).unwrap();
    let refused = r#"cd "$1" && rmdir "$1" && exec "$2" list"#;
    let output = command
        .args(["-c", refused, "sh"])
        .arg(&gone)
        .arg(binary())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .starts_with("memriver: cannot determine the current directory: ")
    );
}

/// `memriver <args>` through the library entry, with a payload on stdin.
fn hook_line(args: &[&str]) -> (i32, String, String) {
    let sandbox = Sandbox::new();
    let argv = std::iter::once("memriver")
        .chain(args.iter().copied())
        .map(str::to_string)
        .collect();
    let (mut stdin, mut stdout, mut stderr) = (PAYLOAD, Vec::new(), Vec::new());
    let mut io = memriver::cli::Io {
        stdin: &mut stdin,
        stdin_is_tty: false,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let code = memriver::cli::run(
        argv,
        &sandbox.env(),
        &sandbox.home,
        sandbox.dir.path(),
        &mut io,
    );
    assert!(!sandbox.root.exists());
    (
        code,
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

#[test]
fn a_hook_command_line_that_does_not_parse_is_silent_and_exits_0() {
    // each kind of usage error: a harness may read exit code 2 as a blocking error
    for args in [
        &["hook", "stop"][..],                                // no --harness
        &["hook", "stop", "--harness", "codex", "--nothing"], // an unknown option
        &["hook", "stop", "--harness", "cursor"],             // an unknown harness
        &["hook", "begin", "--harness", "codex"],             // an unknown event
        &["hook", "--harness", "codex"],                      // no event
        &["hook"],                                            // nothing at all
        &["hook", "stop", "extra", "--harness", "codex"],     // one word too many
        &["hook", "stop", "--harness", "codex", "--root"],    // an option without its value
        &["hook", "stop", "--harness"],
    ] {
        assert_eq!(
            hook_line(args),
            (0, String::new(), String::new()),
            "{args:?}"
        );
    }
    // any other command keeps its usage error
    let (code, stdout, stderr) = hook_line(&["list", "--nothing"]);
    assert_eq!((code, stdout.as_str()), (2, ""));
    assert!(stderr.starts_with("error: "), "{stderr}");
    // the word in another place is no hook
    assert_eq!(hook_line(&["search", "hook", "--nothing"]).0, 2);
}

#[test]
fn a_hook_command_line_that_does_not_parse_is_silent_through_the_binary() {
    let sandbox = Sandbox::new();
    let mut command = isolated_command(&sandbox, binary());
    command.args(["hook", "user-prompt-submit", "--harness", "kiro"]);
    assert_silent(&fed(command, PAYLOAD), &sandbox);
}
