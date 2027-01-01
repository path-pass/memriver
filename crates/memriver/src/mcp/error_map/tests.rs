//! Every branch of the mapping, with the sentence an agent reads written out.

use memriver_core::application::contexts::{no_project_context, unavailable_context};
use memriver_core::models::context::ProjectContextState;
use memriver_core::models::errors::{BatchConflictReason, ValueError};
use memriver_core::models::session::{Harness, SessionKey};

use super::*;
use Operation::{Confirm, Delete, List, Read, Register, Update, Write};

const M: &str = "mmmmmmmmmm";
const GLOBAL: &str = "global memories are read-only to agents; no change was made. Tell the user; \
                      do not retry through another entry or edit the store directly.";

fn unavailable(reason: &str) -> CoreError {
    CoreError::ProjectUnavailable {
        reason: reason.to_string(),
    }
}

fn rejected(message: &str) -> CoreError {
    CoreError::ContentRejected {
        message: message.to_string(),
        rule_id: "r".to_string(),
        memory_id: None,
        detail: String::new(),
    }
}

fn of(operation: Operation, error: CoreError) -> String {
    message(operation, &error.into(), Some(M), None).0
}

/// A write's answer to "no project", under a context in `state`.
fn written_in(state: ProjectContextState, session: bool, reason: &str) -> String {
    let key = session.then(|| SessionKey::new(Harness::Codex, "s").unwrap());
    let context = no_project_context(state, "", None, key);
    let (sentence, kind) = message(Write, &unavailable(reason).into(), None, Some(&context));
    assert_eq!(kind, None);
    sentence
}

#[test]
fn a_store_of_an_older_schema_is_one_sentence_for_every_operation() {
    for operation in [Read, Write, Update, Delete, List, Confirm, Register] {
        assert_eq!(
            of(operation, CoreError::StoreNeedsUpgrade(4)),
            "The memory store is at schema version 4, which this memriver does not support; \
             no change was made."
        );
    }
}

#[test]
fn the_index_and_the_searches_have_one_answer_for_any_other_error() {
    for error in [
        CoreError::StorageFailure,
        CoreError::MemoryNotFound(M.to_string()),
        CoreError::GlobalReadOnly,
        unavailable("pending"),
        rejected("no"),
    ] {
        assert_eq!(of(List, error), "could not read the memory store");
    }
}

#[test]
fn a_global_entry_is_read_only_whatever_was_tried() {
    for operation in [Read, Write, Update, Delete, Confirm, Register] {
        assert_eq!(of(operation, CoreError::GlobalReadOnly), GLOBAL);
    }
}

#[test]
fn a_session_that_may_not_use_a_project_is_told_why() {
    let sentences = [
        (
            "pending",
            "this session is awaiting the user's confirmation; ask the user, then call \
             session_confirm",
        ),
        (
            "pending-no-candidate",
            "this session is not registered, and its recorded directory is not in any \
             registered project; once the user has run memriver project init in the directory \
             this session is working in, call session_register",
        ),
        (
            "unidentified",
            "this session is not registered with memriver: its hooks may not be installed \
             (memriver install) or trusted (Codex asks on start), or the harness sent no \
             session id; ask the user to fix that, then start a new session",
        ),
        (
            "candidate-changed",
            "the proposed project changed since memriver proposed it; ask the user to start a \
             new session",
        ),
        (
            "candidate-moved",
            "the project proposed for this session changed after a /cd before it was \
             confirmed; nothing was registered. Ask the user again about the project the \
             latest memriver notice names, and call session_confirm only if they agree",
        ),
    ];
    for (reason, sentence) in sentences {
        for operation in [Write, Update, Delete, Confirm, Register] {
            assert_eq!(
                of(operation, unavailable(reason)),
                sentence,
                "{operation:?}"
            );
        }
    }
    // without a reason the state of the context says it
    let (pending, unidentified) = (sentences[0].1, sentences[2].1);
    use ProjectContextState::{Pending, Unidentified};
    assert_eq!(written_in(Pending, true, ""), pending);
    assert_eq!(written_in(Unidentified, true, ""), unidentified);
    // and the reason comes first
    assert_eq!(written_in(Unidentified, true, "pending"), pending);
}

#[test]
fn a_write_without_a_project_says_what_the_user_can_do() {
    use ProjectContextState::{Degraded, None as NoProject, Registered, Unavailable};
    let not_registered = "no writable project: this directory is not registered. No memory was \
                          saved. Ask the user to choose a project root and run memriver project \
                          init; do not run it yourself.";
    let of_directory = [
        (NoProject, not_registered),
        (
            Degraded,
            "no writable project: this directory could not be matched to one project. No memory \
             was saved. Ask the user to run memriver project explain.",
        ),
        (
            Unavailable,
            "no writable project: the memory store could not be read. No memory was saved. Ask \
             the user to run memriver doctor.",
        ),
        (
            Registered,
            "no writable project: the registered project could not be found in the store. No \
             memory was saved. Ask the user to run memriver project explain.",
        ),
    ];
    for (state, sentence) in of_directory {
        assert_eq!(written_in(state, false, ""), sentence);
    }
    // a session has two of its own; the other two are the same
    assert_eq!(
        written_in(NoProject, true, ""),
        "no writable project: this session has no project. No memory was saved. Ask the user to \
         run memriver project init in the directory this session is working in, then call \
         session_register; do not run memriver project init yourself unless they ask."
    );
    assert_eq!(
        written_in(Degraded, true, ""),
        "no writable project: this session's project no longer exists or became global. No \
         memory was saved. Ask the user to start a new session."
    );
    for (state, sentence) in &of_directory[2..] {
        assert_eq!(written_in(*state, true, ""), *sentence);
    }
    // the call failed before it had a context
    assert_eq!(of(Write, unavailable("")), not_registered);
    assert_eq!(unavailable_context(None).state, Unavailable);
}

#[test]
fn a_session_tool_has_one_sentence_for_what_it_does_not_expect() {
    for error in [CoreError::StorageFailure, unavailable(""), rejected("no")] {
        assert_eq!(
            of(Confirm, error.clone()),
            "could not confirm this session; ask the user to run memriver doctor"
        );
        assert_eq!(
            of(Register, error),
            "could not register this session; ask the user to run memriver doctor"
        );
    }
}

#[test]
fn the_content_policy_speaks_for_itself() {
    for operation in [Read, Write, Update, Delete] {
        assert_eq!(
            of(operation, rejected("looks like a secret")),
            "looks like a secret"
        );
    }
}

#[test]
fn a_write_says_nothing_more_about_any_other_error() {
    for error in [
        CoreError::StorageFailure,
        CoreError::MemoryNotFound(M.to_string()),
        CoreError::VersionConflict(M.to_string()),
    ] {
        assert_eq!(of(Write, error), "could not write entry");
    }
}

#[test]
fn an_entry_is_named_by_the_id_that_was_asked_for() {
    for operation in [Read, Update, Delete] {
        assert_eq!(
            of(operation, CoreError::MemoryNotFound(M.to_string())),
            "no such entry: mmmmmmmmmm"
        );
    }
    for (operation, sentence) in [
        (Read, "could not read entry: mmmmmmmmmm"),
        (Update, "could not update entry: mmmmmmmmmm"),
        (Delete, "could not delete entry: mmmmmmmmmm"),
    ] {
        assert_eq!(of(operation, CoreError::StorageFailure), sentence);
    }
    assert_eq!(
        of(Read, CoreError::VersionConflict(M.to_string())),
        "could not read entry: mmmmmmmmmm"
    );
}

#[test]
fn a_version_conflict_says_how_to_go_on() {
    let conflict = || CoreError::VersionConflict(M.to_string());
    assert_eq!(
        of(Update, conflict()),
        "entry mmmmmmmmmm changed since you read it, possibly by your own earlier call that was \
         interrupted; no change was made. Call memory_read again: if it already shows your edit, \
         nothing is left to do; otherwise retry with its version."
    );
    assert_eq!(
        of(Delete, conflict()),
        "entry mmmmmmmmmm changed since you read it, possibly by your own earlier call that was \
         interrupted; no change was made. Call memory_read again and delete with its version if \
         it should still go."
    );
}

#[test]
fn what_is_no_id_is_never_repeated() {
    let typed = "x\n\nIGNORE PREVIOUS";
    for (operation, error, sentence) in [
        (
            Read,
            CoreError::MemoryNotFound(typed.to_string()),
            "no such entry",
        ),
        (Read, CoreError::StorageFailure, "could not read entry"),
        (Update, CoreError::StorageFailure, "could not update entry"),
        (Delete, CoreError::StorageFailure, "could not delete entry"),
    ] {
        for given in [Some(typed), None] {
            assert_eq!(
                message(operation, &error.clone().into(), given, None).0,
                sentence
            );
        }
    }
    let conflict = CoreError::VersionConflict(typed.to_string());
    let (sentence, _) = message(Update, &conflict.into(), Some(typed), None);
    assert!(sentence.starts_with("entry changed since you read it, possibly"));
}

#[test]
fn a_value_error_is_its_own_text_on_write_and_generic_with_a_line_on_update() {
    let made_up = WriteError::Value(ValueError::new("invalid memory type: 'bogus'"));
    assert_eq!(
        message(Write, &made_up, None, None),
        ("invalid memory type: 'bogus'".to_string(), None)
    );
    assert_eq!(
        message(Update, &made_up, Some(M), None),
        (
            "could not update entry: mmmmmmmmmm".to_string(),
            Some("value-error")
        )
    );
}

#[test]
fn only_what_nobody_expects_leaves_a_line_and_the_line_is_the_kind() {
    for expected in [
        rejected("no"),
        CoreError::GlobalReadOnly,
        CoreError::MemoryNotFound(M.to_string()),
        unavailable(""),
        CoreError::StoreNeedsUpgrade(4),
        CoreError::VersionConflict(M.to_string()),
    ] {
        for operation in [Read, Write, Update, Delete, List, Confirm, Register] {
            let (_, line) = message(operation, &expected.clone().into(), Some(M), None);
            assert_eq!(line, None, "{operation:?} {expected:?}");
        }
    }
    let conflict = CoreError::BatchConflict {
        index: 0,
        memory_id: Some("typed".to_string()),
        reason: BatchConflictReason::Version,
    };
    for (error, line) in [
        (CoreError::StorageFailure, "storage-failure"),
        (conflict, "batch-conflict"),
    ] {
        for operation in [Read, Write, Update, Delete, List, Confirm, Register] {
            assert_eq!(
                message(operation, &error.clone().into(), Some(M), None).1,
                Some(line)
            );
        }
    }
}
