//! The `memriver` binary as an MCP client meets it: a process, its stdin and its stdout.
//! Every process has a deadline, after which it is killed and its test fails.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use memriver_core::models::session::{Harness, SessionKey};
use memriver_core::repository::directories::DATABASE_FILENAME;
use memriver_core::settings::Settings;
use memriver_core::{Services, build_services};
use memriver_test_support::{Sandbox, isolated_command};
use rusqlite::Connection;
use serde_json::{Value, json};

/// How long one process may live.
const DEADLINE: Duration = Duration::from_secs(90);

/// While a process is being started it holds the pipes of its siblings for a moment, and a
/// write to a stdout whose reader has just gone then succeeds. So every start of a
/// process, and every closing of a reader, takes this lock.
static STARTS: Mutex<()> = Mutex::new(());

pub fn no_process_is_starting() -> MutexGuard<'static, ()> {
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A store with global and the project `demo`, bound at `work`.
pub struct World {
    pub sandbox: Sandbox,
    pub tmp: PathBuf,
    pub home: PathBuf,
    pub root: PathBuf,
    pub work: PathBuf,
    pub project_id: String,
    started: AtomicU32,
}

pub fn world() -> World {
    let _alone = no_process_is_starting(); // git may run
    let sandbox = Sandbox::new();
    let tmp = fs::canonicalize(sandbox.dir.path()).unwrap();
    let mut world = World {
        home: sandbox.home.clone(),
        root: sandbox.root.clone(),
        work: tmp.join("work"),
        tmp,
        sandbox,
        project_id: String::new(),
        started: AtomicU32::new(0),
    };
    fs::create_dir(&world.work).unwrap();
    let services = world.services();
    services.project.ensure_global().unwrap();
    let plan = services.project.plan_root(&world.work, None).unwrap();
    world.project_id = services.project.init_project("demo", &plan).unwrap().id;
    world
}

impl World {
    pub fn services(&self) -> Services {
        let settings = Settings::light(self.root.clone());
        build_services(&settings, &self.home, &self.sandbox.env(), None)
    }

    pub fn sql(&self) -> Connection {
        Connection::open(self.root.join(DATABASE_FILENAME)).unwrap()
    }

    /// The bodies of the project's memories, sorted; deleted ones too.
    pub fn bodies(&self) -> Vec<String> {
        let sql = self.sql();
        sql.busy_timeout(Duration::from_secs(5)).unwrap();
        let mut rows = sql
            .prepare("SELECT body FROM memories ORDER BY body")
            .unwrap();
        let bodies = rows.query_map([], |row| row.get(0)).unwrap();
        bodies.map(Result::unwrap).collect()
    }

    /// The store's write lock, held until the connection rolls back or is dropped. What
    /// waits for it gives up after 5 s.
    pub fn held(&self) -> Connection {
        let sql = self.sql();
        sql.execute_batch("BEGIN IMMEDIATE").unwrap();
        sql
    }

    /// A session of `harness`, registered in `work`.
    pub fn session(&self, harness: Harness, id: &str) -> SessionKey {
        let _alone = no_process_is_starting();
        let key = SessionKey::new(harness, id).unwrap();
        let sessions = self.services().session;
        sessions
            .start_session(&key, "startup", &self.work, None, None)
            .unwrap();
        key
    }

    /// The process, with nothing said to it yet.
    pub fn spawn(&self, args: &[&str], env: &[(&str, &str)], cwd: &Path) -> Server {
        self.started(args, env, cwd, None)
    }

    fn started(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        cwd: &Path,
        other_stderr: Option<Stdio>,
    ) -> Server {
        let n = self.started.fetch_add(1, Ordering::Relaxed);
        let stderr = self.tmp.join(format!("stderr-{n}"));
        let file = fs::File::create(&stderr).unwrap();
        let mut command =
            isolated_command(&self.sandbox, Path::new(env!("CARGO_BIN_EXE_memriver")));
        command
            .args(args)
            .envs(env.iter().copied())
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(other_stderr.unwrap_or(file.into()));
        let mut child = {
            let _alone = no_process_is_starting();
            command.spawn().unwrap()
        };
        let (ended, watched) = channel::<()>();
        let pid = child.id() as libc::pid_t;
        thread::spawn(move || {
            if watched.recv_timeout(DEADLINE) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                // the child is not waited for before `ended` goes, so the id is still its own
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        });
        Server {
            input: child.stdin.take(),
            output: child.stdout.take().map(BufReader::new),
            child,
            stderr,
            ended: Some(ended),
        }
    }

    /// `memriver serve <args>` in `work`, with a session set up.
    pub fn serve_with(&self, args: &[&str], env: &[(&str, &str)]) -> Server {
        let args = [&["serve"], args].concat();
        let mut server = self.spawn(&args, env, &self.work);
        server.initialize();
        server
    }

    pub fn serve(&self) -> Server {
        self.serve_with(&[], &[])
    }

    /// The same with a stderr nobody reads: a line written there fails.
    pub fn serve_without_stderr(&self) -> Server {
        let (reader, writer) = std::io::pipe().unwrap();
        let mut server = self.started(&["serve"], &[], &self.work, Some(writer.into()));
        {
            let _alone = no_process_is_starting();
            drop(reader);
        }
        server.initialize();
        server
    }
}

pub struct Server {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<BufReader<ChildStdout>>,
    stderr: PathBuf,
    /// Dropped before the child is waited for.
    ended: Option<Sender<()>>,
}

impl Server {
    /// The result of `initialize`, after the handshake.
    pub fn initialize(&mut self) -> Value {
        self.say(initialize("2025-11-25"));
        let answer = self.hear();
        assert_eq!(answer["id"], "initialize", "{answer}");
        self.say(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n");
        answer["result"].clone()
    }

    /// One write. Up to 512 bytes arrive in one piece. A server that has gone hears nothing.
    pub fn say(&mut self, bytes: impl AsRef<[u8]>) {
        let input = self.input.as_mut().expect("the input is open");
        match input.write_all(bytes.as_ref()) {
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
            written => written.unwrap(),
        }
    }

    /// The next line, waited for; None at the end of the output.
    pub fn line(&mut self) -> Option<Vec<u8>> {
        let mut line = Vec::new();
        let output = self.output.as_mut().expect("the output is open");
        output.read_until(b'\n', &mut line).unwrap();
        (!line.is_empty()).then_some(line)
    }

    /// The next message.
    pub fn hear(&mut self) -> Value {
        let line = self.line().unwrap_or_else(|| {
            panic!(
                "the server has gone; stderr: {}",
                fs::read_to_string(&self.stderr).unwrap()
            )
        });
        serde_json::from_slice(&line).unwrap()
    }

    pub fn ask(&mut self, line: impl AsRef<[u8]>) -> Value {
        self.say(line);
        self.hear()
    }

    /// The answer to `ping`. What was said before has then reached its handler.
    pub fn ping(&mut self, id: &str) {
        let answer = self.ask(ping(&json!(id)));
        assert_eq!(answer, json!({"jsonrpc": "2.0", "id": id, "result": {}}));
    }

    /// What a tool answers, as the protocol carries it.
    pub fn result(&mut self, name: &str, arguments: Value) -> Value {
        let answer = self.ask(call(&json!("call"), name, &arguments.to_string()));
        assert_eq!(answer["id"], "call", "{answer}");
        answer["result"].clone()
    }

    /// The text of a tool's failure.
    pub fn refused(&mut self, name: &str, arguments: Value) -> String {
        let result = self.result(name, arguments);
        assert_eq!(result["isError"], true, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    /// What a tool answers, as a value.
    pub fn answer(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.result(name, arguments);
        assert_eq!(result["isError"], false, "{result}");
        result["structuredContent"].clone()
    }

    pub fn close_input(&mut self) {
        self.input = None;
    }

    /// Nobody reads the answers from here on.
    pub fn lose_stdout(&mut self) {
        let _alone = no_process_is_starting();
        self.output = None;
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// The exit code, waited for; the input stays as it is.
    pub fn code(&mut self) -> i32 {
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            thread::sleep(Duration::from_millis(5));
        };
        self.ended = None;
        status.code().unwrap_or_else(|| {
            panic!("killed by signal {:?}: too late", status.signal());
        })
    }

    /// Ends the input and reads the rest: the lines still heard, the exit code, stderr.
    pub fn finish(mut self) -> (Vec<Value>, i32, String) {
        self.close_input();
        let mut rest = Vec::new();
        if let Some(output) = &mut self.output {
            output.read_to_end(&mut rest).unwrap();
        }
        let lines = rest.split_inclusive(|byte| *byte == b'\n');
        let lines = lines.map(|line| serde_json::from_slice(line).unwrap());
        let lines = lines.collect();
        let code = self.code();
        (lines, code, self.stderr())
    }

    pub fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr).unwrap()
    }

    /// Ends the input; nothing is left to say, on neither stream, and the exit code is 0.
    pub fn finish_quietly(self) {
        assert_eq!(self.finish(), (Vec::new(), 0, String::new()));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.ended.take().is_some() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub fn initialize(revision: &str) -> String {
    let message = json!({
        "jsonrpc": "2.0", "id": "initialize", "method": "initialize",
        "params": {
            "protocolVersion": revision, "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"},
        },
    });
    format!("{message}\n")
}

pub fn ping(id: &Value) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n")
}

/// `arguments` as it stands on the line.
pub fn call(id: &Value, name: &str, arguments: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\
         \"params\":{{\"name\":\"{name}\",\"arguments\":{arguments}}}}}\n"
    )
}

/// A `memory_write` of `content` in the project.
pub fn write(id: i64, content: &str) -> String {
    let arguments = json!({"content": content, "type": "project"});
    call(&json!(id), "memory_write", &arguments.to_string())
}

pub fn cancel(id: i64) -> String {
    let message = json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id},
    });
    format!("{message}\n")
}

/// Waits until `seconds` after `start`.
pub fn at(start: Instant, seconds: f64) {
    thread::sleep(Duration::from_secs_f64(seconds).saturating_sub(start.elapsed()));
}
