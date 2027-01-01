//! The nine tools: what a call may hold, which session it is, what it does and what it
//! answers. Nothing here knows the protocol's library: a call is a name and two maps, an
//! answer is a `ToolReply`.
//!
//! *Two modes.* A Claude Code or Codex registration answers each call for the session the
//! call itself names; nothing is cached between calls, so parallel ones never share a
//! "current session". Any other registration answers for one directory, resolved at the
//! start and kept: every tool then speaks of the same project for the server's life.
//!
//! *Nothing of an argument's text leaves but in the caller's own answer.* A failed check
//! names fields and types, never a value; what goes to stderr is a tool's name and the
//! kind of a failure.

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::LazyLock;

use memriver_core::Services;
use memriver_core::application::contexts::header_field;
use memriver_core::application::sessions::SessionService;
use memriver_core::models::context::{ProjectContext, ProjectContextState};
use memriver_core::models::errors::{CoreError, WriteError};
use memriver_core::models::helpers::{cut, py_repr};
use memriver_core::models::memory::Memory;
use memriver_core::models::session::{Harness, SessionKey};
use memriver_core::settings::{Env, HEADER_FIELD_CHARS, SEARCH_SNIPPET_CHARS};
use serde_json::{Map, Number, Value, json};

use super::error_map::{Operation, message};
use crate::cli::args::AnyHarness;
use crate::cli::views::session_item;
use crate::hooks::quietly;
use crate::protocol_text::{NOTHING_TO_REGISTER, SESSION_TOOLS_UNAVAILABLE};

/// What `tools/list` shows, in its order: names, descriptions and schemas are the Python
/// server's, the annotations this version's own.
pub const TOOLS_JSON: &str = include_str!("tools.json");

static TOOLS: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(TOOLS_JSON).expect("the embedded tools are JSON"));

/// What a tool answers.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolReply {
    Text(String),
    List(Vec<Value>),
    Object(Map<String, Value>),
    /// The tool failed; the sentence is for the agent.
    Error(String),
}

/// Whose calls the server answers.
enum Mode {
    /// Every call names its session.
    Session(Harness),
    /// The one context, or why there is none (a store of an older schema): every tool
    /// then refuses with that, for the server's life.
    Directory(Box<Result<ProjectContext, CoreError>>),
}

/// What every call needs. Shared by the calls that run at once: it is only read, and each
/// call opens its own connection to the store.
pub struct ServerState {
    services: Services,
    env: Env,
    mode: Mode,
    /// What a write records as the harness it came through.
    source: &'static str,
}

impl ServerState {
    pub fn new(
        services: Services,
        harness: Option<AnyHarness>,
        project_dir: &Path,
        env: &Env,
    ) -> ServerState {
        let (source, session) = match harness {
            Some(AnyHarness::ClaudeCode) => ("claude-code", Some(Harness::ClaudeCode)),
            Some(AnyHarness::Codex) => ("codex", Some(Harness::Codex)),
            Some(AnyHarness::Cursor) => ("cursor", None),
            Some(AnyHarness::Kiro) => ("kiro", None),
            None => ("unknown", None),
        };
        let mode = match session {
            Some(harness) => Mode::Session(harness),
            None => Mode::Directory(Box::new(services.project.open_project_context(project_dir))),
        };
        ServerState {
            services,
            env: env.clone(),
            mode,
            source,
        }
    }

    /// Whether the calls name their session: the agent is then told about the session tools.
    pub fn names_sessions(&self) -> bool {
        matches!(self.mode, Mode::Session(_))
    }

    /// The context this call answers for.
    fn context(&self, meta: &Map<String, Value>) -> Result<ProjectContext, CoreError> {
        let sessions = &self.services.session;
        match &self.mode {
            Mode::Session(harness) => {
                let (key, _) = session_key(*harness, meta, &self.env, sessions)?;
                sessions.session_context(key.as_ref())
            }
            Mode::Directory(context) => context.as_ref().clone(),
        }
    }
}

/// The calling session, read from this call alone, and, only when the call's record named
/// it, the directory the call came from. No session when the call names none validly.
pub fn session_key(
    harness: Harness,
    meta: &Map<String, Value>,
    env: &Env,
    sessions: &SessionService,
) -> Result<(Option<SessionKey>, Option<String>), CoreError> {
    let session_id = match harness {
        Harness::ClaudeCode => {
            // Claude Code keeps this server across /clear and an in-app /resume, so the
            // environment keeps naming the session it started with; the PreToolUse hook
            // recorded which session makes this call
            let call_id = meta.get("claudecode/toolUseId").and_then(Value::as_str);
            if let Some(call_id) = call_id
                && let Some(record) = sessions.call_record(harness.as_str(), call_id)?
            {
                return Ok((Some(record.key), record.cwd));
            }
            env.get("CLAUDE_CODE_SESSION_ID").map(String::as_str)
        }
        // an object: a text that holds one is not taken apart
        Harness::Codex => meta
            .get("x-codex-turn-metadata")
            .and_then(Value::as_object)
            .and_then(|turn| turn.get("session_id"))
            .and_then(Value::as_str),
    };
    Ok((
        session_id.and_then(|id| SessionKey::new(harness, id).ok()),
        None,
    ))
}

/// A whole number inside 64 bits, however it is written (`1.0`, `1e2`). None for any
/// other: nothing is rounded or moved into the range. The ends are exclusive because the
/// float nearest to the largest integer lies above it.
fn whole(number: &Number) -> Option<i64> {
    number.as_i64().or_else(|| {
        let float = number.as_f64()?;
        (float.fract() == 0.0 && float > i64::MIN as f64 && float < i64::MAX as f64)
            .then_some(float as i64)
    })
}

/// Whether `value` is what `property` of a schema asks for. Nothing is converted.
fn accepts(property: &Value, value: &Value) -> bool {
    if let Some(choices) = property["anyOf"].as_array() {
        return choices.iter().any(|choice| accepts(choice, value));
    }
    if let Some(words) = property["enum"].as_array() {
        return words.contains(value);
    }
    match (property["type"].as_str(), value) {
        (Some("integer"), Value::Number(number)) => whole(number).is_some(),
        (Some("string"), Value::String(_))
        | (Some("boolean"), Value::Bool(_))
        | (Some("null"), Value::Null) => true,
        _ => false,
    }
}

/// What `property` asks for, in words.
fn expected(property: &Value) -> String {
    let joined = |values: &[Value], word: &dyn Fn(&Value) -> String, between: &str| {
        values.iter().map(word).collect::<Vec<_>>().join(between)
    };
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    if let Some(choices) = property["anyOf"].as_array() {
        return joined(choices, &expected, " or ");
    }
    if let Some(words) = property["enum"].as_array() {
        return format!("one of {}", joined(words, &text, ", "));
    }
    text(&property["type"])
}

/// Checks a call against the tool's own schema: one line for each thing wrong, the
/// declared fields first. No value is repeated, and the name of a field the tool does not
/// have -- the caller's text too -- stands on one line, cut.
pub fn validate(name: &str, arguments: &Map<String, Value>) -> Result<(), String> {
    let Some(tool) = TOOLS.iter().find(|tool| tool["name"] == name) else {
        return Err(format!("Unknown tool: {}", py_repr(name)));
    };
    let schema = &tool["inputSchema"];
    let fields = schema["properties"]
        .as_object()
        .expect("a tool has properties");
    let required = schema["required"].as_array();
    let mut problems = Vec::new();
    for (field, property) in fields {
        match arguments.get(field) {
            Some(value) if accepts(property, value) => {}
            Some(_) => problems.push(format!("{field}: expected {}", expected(property))),
            None if required.is_some_and(|required| required.iter().any(|name| name == field)) => {
                problems.push(format!("{field}: missing"));
            }
            None => {}
        }
    }
    for field in arguments
        .keys()
        .filter(|field| !fields.contains_key(*field))
    {
        problems.push(format!(
            "{}: unexpected",
            header_field(field, HEADER_FIELD_CHARS)
        ));
    }
    if problems.is_empty() {
        return Ok(());
    }
    let lines: Vec<String> = problems
        .iter()
        .map(|problem| format!("invalid arguments for {name}: {problem}"))
        .collect();
    Err(lines.join("\n"))
}

/// What stopped a tool: the error, and for a write the context it ran under.
struct Failure {
    err: WriteError,
    context: Option<Box<ProjectContext>>,
}

impl<E: Into<WriteError>> From<E> for Failure {
    fn from(err: E) -> Failure {
        Failure {
            err: err.into(),
            context: None,
        }
    }
}

fn operation(tool: &str) -> Operation {
    match tool {
        "memory_read" => Operation::Read,
        "memory_write" => Operation::Write,
        "memory_update" => Operation::Update,
        "memory_delete" => Operation::Delete,
        "session_confirm" => Operation::Confirm,
        "session_register" => Operation::Register,
        _ => Operation::List,
    }
}

/// Carries out one call. Never panics and never fails: what goes wrong is an answer.
pub fn call(
    state: &ServerState,
    name: &str,
    arguments: &Map<String, Value>,
    meta: &Map<String, Value>,
) -> ToolReply {
    let memory_id = arguments.get("memory_id").and_then(Value::as_str);
    answered(name, memory_id, || {
        if let Err(problems) = validate(name, arguments) {
            return Ok(ToolReply::Error(problems));
        }
        run(state, name, arguments, meta)
    })
}

/// The answer of `body`, its failure in the agent's words. A failure nobody expects, a
/// panic among them, leaves one line on stderr: the tool and the kind, nothing else.
fn answered(
    tool: &str,
    memory_id: Option<&str>,
    body: impl FnOnce() -> Result<ToolReply, Failure>,
) -> ToolReply {
    let (err, context, panicked) = match quietly(|| catch_unwind(AssertUnwindSafe(body))) {
        Ok(Ok(reply)) => return reply,
        Ok(Err(failure)) => (failure.err, failure.context, false),
        // answered like any failure without a sentence of its own
        Err(_) => (CoreError::StorageFailure.into(), None, true),
    };
    let (sentence, kind) = message(operation(tool), &err, memory_id, context.as_deref());
    if let Some(kind) = if panicked { Some("panic") } else { kind } {
        // not `eprintln!`, which panics when nobody reads stderr any more
        let _ = writeln!(std::io::stderr(), "{tool} failed: {kind}");
    }
    ToolReply::Error(sentence)
}

/// Every field an agent may know: that an entry was deleted never leaves the core.
fn full(memory: &Memory) -> Value {
    json!({
        "id": memory.id,
        "project_id": memory.project_id,
        "type": memory.type_.as_str(),
        "source": {"harness": memory.source_harness, "method": memory.source_method},
        "trust": memory.trust.as_str(),
        "sync": memory.sync,
        "created": memory.created,
        "updated": memory.updated,
        "description": memory.description,
        "body": memory.body,
        "version": memory.version,
    })
}

fn hit(memory: &Memory, global_project_id: Option<&String>) -> Value {
    let snippet = cut(&memory.body, SEARCH_SNIPPET_CHARS);
    let more = if snippet.len() < memory.body.len() {
        "\u{2026}"
    } else {
        ""
    };
    let global = global_project_id == Some(&memory.project_id);
    json!({
        "id": memory.id,
        "collection": if global { "global" } else { "project" },
        "type": memory.type_.as_str(),
        "description": memory.description,
        "snippet": format!("{snippet}{more}"),
    })
}

fn object(value: Value) -> ToolReply {
    match value {
        Value::Object(members) => ToolReply::Object(members),
        _ => unreachable!("written as an object"),
    }
}

/// The tool `name` with arguments its schema allows.
fn run(
    state: &ServerState,
    name: &str,
    arguments: &Map<String, Value>,
    meta: &Map<String, Value>,
) -> Result<ToolReply, Failure> {
    let optional = |field: &str| arguments.get(field).and_then(Value::as_str);
    // a field that is left out has the schema's default, and that is always ""
    let text = |field: &str| optional(field).unwrap_or_default();
    let number = |field: &str| match arguments.get(field) {
        Some(Value::Number(number)) => whole(number),
        _ => None,
    };
    let version = || number("expected_version").expect("validated");
    let memory = &state.services.memory;
    let sessions = &state.services.session;
    Ok(match name {
        "memory_index" => {
            let context = state.context(meta)?;
            let index = memory.index(&context, optional("tag"))?;
            ToolReply::Text(format!("{}\n{index}", context.header))
        }
        "memory_read" => {
            let read = memory.read(text("memory_id"), &state.context(meta)?, state.source)?;
            object(full(&read))
        }
        "memory_search" => {
            let context = state.context(meta)?;
            let global = context.read_write_set.global_project_id.as_ref();
            let found = memory.search(text("query"), number("limit"), &context)?;
            ToolReply::List(found.iter().map(|memory| hit(memory, global)).collect())
        }
        "memory_write" => {
            let context = state.context(meta)?;
            let sync = arguments.get("sync") != Some(&Value::Bool(false));
            let written = memory.record(
                text("content"),
                text("type"),
                sync,
                state.source,
                text("description"),
                &context,
            );
            let written = written.map_err(|err| Failure {
                err,
                context: Some(Box::new(context)),
            })?;
            object(json!({"id": written.id, "project_id": written.project_id}))
        }
        "memory_update" => {
            let updated = memory.update(
                text("memory_id"),
                version(),
                text("content"),
                optional("description"),
                &state.context(meta)?,
                Some(state.source),
            )?;
            object(json!({
                "id": updated.id, "updated": updated.updated, "version": updated.version,
            }))
        }
        "memory_delete" => {
            let memory_id = text("memory_id");
            let context = state.context(meta)?;
            memory.delete(memory_id, version(), &context, "mcp", Some(state.source))?;
            object(json!({"deleted": memory_id}))
        }
        // the session tools: listed in every mode, usable where calls name their session
        _ => {
            let Mode::Session(harness) = &state.mode else {
                return Ok(ToolReply::Error(SESSION_TOOLS_UNAVAILABLE.to_string()));
            };
            if name == "session_search" {
                let context = state.context(meta)?;
                let found = sessions.search_sessions(text("query"), &context, number("limit"))?;
                let items = found.iter().map(|found| Value::Object(session_item(found)));
                return Ok(ToolReply::List(items.collect()));
            }
            let (key, current_dir) = session_key(*harness, meta, &state.env, sessions)?;
            let key = key.ok_or_else(|| CoreError::ProjectUnavailable {
                reason: "unidentified".to_string(),
            })?;
            if name == "session_confirm" {
                return Ok(object(
                    json!({"header": sessions.confirm_session(&key)?.header}),
                ));
            }
            let context = sessions.register_session(&key, current_dir.as_deref())?;
            let mut answer = Map::from_iter([("header".to_string(), json!(context.header))]);
            if let ProjectContextState::None | ProjectContextState::Pending = context.state {
                answer.insert("note".to_string(), json!(NOTHING_TO_REGISTER));
            }
            ToolReply::Object(answer)
        }
    })
}

#[cfg(test)]
mod tests;
