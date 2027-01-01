//! A tool's failure as the agent reads it. The same error reads differently on a read, a
//! write, an update and a delete, so every tool says what it was doing; the sentences
//! themselves are in `protocol_text`. An error's own text reaches the agent only where
//! memriver wrote it for that: never a path, an errno or a driver's message.

use memriver_core::models::context::ProjectContext;
use memriver_core::models::errors::{CoreError, WriteError};
use memriver_core::models::helpers::is_id;

use crate::cli::kind;
use crate::protocol_text::{
    COULD_NOT_CONFIRM, COULD_NOT_DELETE, COULD_NOT_READ, COULD_NOT_READ_STORE, COULD_NOT_REGISTER,
    COULD_NOT_UPDATE, COULD_NOT_WRITE, GLOBAL_READ_ONLY, NO_PROJECT_DEGRADED, NO_PROJECT_NONE,
    NO_PROJECT_REGISTERED, NO_PROJECT_UNAVAILABLE, NO_SUCH_ENTRY, SESSION_CANDIDATE_CHANGED,
    SESSION_CANDIDATE_MOVED, SESSION_NO_PROJECT_DEGRADED, SESSION_NO_PROJECT_NONE, SESSION_PENDING,
    SESSION_PENDING_NO_CANDIDATE, SESSION_UNIDENTIFIED, VERSION_CONFLICT_DELETE,
    VERSION_CONFLICT_UPDATE, unsupported_store, version_conflict,
};

/// What a tool was doing when it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Read,
    Write,
    Update,
    Delete,
    /// The index and both searches: none names a single entry.
    List,
    Confirm,
    Register,
}

/// The agent's sentence for `err`, and the kind for the one line on stderr when nobody
/// expects such a failure. `memory_id` is the caller's own text: it is repeated only when
/// it is an id. `context` is what a write ran under, when it got that far.
pub fn message(
    operation: Operation,
    err: &WriteError,
    memory_id: Option<&str>,
    context: Option<&ProjectContext>,
) -> (String, Option<&'static str>) {
    let id = memory_id.filter(|id| is_id(id));
    match err {
        // what the models refuse to store, in the words written for the agent
        WriteError::Value(value) if operation == Operation::Write => (value.to_string(), None),
        WriteError::Value(_) => (generic(operation, id), Some("value-error")),
        WriteError::Core(error) => {
            let expected = matches!(
                error,
                CoreError::ContentRejected { .. }
                    | CoreError::GlobalReadOnly
                    | CoreError::MemoryNotFound(_)
                    | CoreError::ProjectUnavailable { .. }
                    | CoreError::StoreNeedsUpgrade(_)
                    | CoreError::VersionConflict(_)
            );
            (
                sentence(operation, error, id, context),
                (!expected).then(|| kind(error)),
            )
        }
    }
}

/// The order of the arms is the order of the rules.
fn sentence(
    operation: Operation,
    error: &CoreError,
    id: Option<&str>,
    context: Option<&ProjectContext>,
) -> String {
    use Operation::{Confirm, Delete, List, Register, Update, Write};
    match (operation, error) {
        (_, CoreError::StoreNeedsUpgrade(version)) => unsupported_store(*version),
        (List, _) => generic(operation, id),
        (_, CoreError::GlobalReadOnly) => GLOBAL_READ_ONLY.to_string(),
        (_, CoreError::ProjectUnavailable { reason })
            if let Some(refusal) =
                session_refusal(reason).or_else(|| session_refusal(context?.state.as_str())) =>
        {
            refusal.to_string()
        }
        (Confirm | Register, _) => generic(operation, id),
        (Write, CoreError::ProjectUnavailable { .. }) => no_project(context).to_string(),
        (_, CoreError::ContentRejected { .. }) => error.to_string(),
        (Write, _) => generic(operation, id),
        (_, CoreError::MemoryNotFound(_)) => named(NO_SUCH_ENTRY, id),
        (Update, CoreError::VersionConflict(_)) => version_conflict(id, VERSION_CONFLICT_UPDATE),
        (Delete, CoreError::VersionConflict(_)) => version_conflict(id, VERSION_CONFLICT_DELETE),
        _ => generic(operation, id),
    }
}

/// What is said of any failure that has no sentence of its own.
fn generic(operation: Operation, id: Option<&str>) -> String {
    match operation {
        Operation::List => COULD_NOT_READ_STORE.to_string(),
        Operation::Confirm => COULD_NOT_CONFIRM.to_string(),
        Operation::Register => COULD_NOT_REGISTER.to_string(),
        Operation::Write => COULD_NOT_WRITE.to_string(),
        Operation::Read => named(COULD_NOT_READ, id),
        Operation::Update => named(COULD_NOT_UPDATE, id),
        Operation::Delete => named(COULD_NOT_DELETE, id),
    }
}

fn named(sentence: &str, id: Option<&str>) -> String {
    id.map_or(sentence.to_string(), |id| format!("{sentence}: {id}"))
}

/// Why a session may not use a project, by the error's reason or the context's state.
fn session_refusal(why: &str) -> Option<&'static str> {
    Some(match why {
        "pending" => SESSION_PENDING,
        "pending-no-candidate" => SESSION_PENDING_NO_CANDIDATE,
        "unidentified" => SESSION_UNIDENTIFIED,
        "candidate-changed" => SESSION_CANDIDATE_CHANGED,
        "candidate-moved" => SESSION_CANDIDATE_MOVED,
        _ => return None,
    })
}

/// Why a write found no project to write to.
fn no_project(context: Option<&ProjectContext>) -> &'static str {
    let of_session = context.is_some_and(|context| context.session_key.is_some());
    match (context.map(|context| context.state.as_str()), of_session) {
        (Some("degraded"), true) => SESSION_NO_PROJECT_DEGRADED,
        (Some("degraded"), false) => NO_PROJECT_DEGRADED,
        (Some("unavailable"), _) => NO_PROJECT_UNAVAILABLE,
        (Some("registered"), _) => NO_PROJECT_REGISTERED,
        (_, true) => SESSION_NO_PROJECT_NONE,
        (_, false) => NO_PROJECT_NONE,
    }
}

#[cfg(test)]
mod tests;
