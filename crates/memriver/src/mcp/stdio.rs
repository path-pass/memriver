//! MCP over stdin and stdout: one message per line, of any length. It reads and
//! writes lines. Two things go beyond that, because they must happen before rmcp sees
//! the message: `arguments: null` counts as no arguments, and an unreadable line with
//! an `id` is answered with error -32600. Nothing else belongs here.
//!
//! It stands in for the transport of rmcp 3.17.1, which refuses `arguments: null`,
//! leaves some requests without an answer (a line over 16 MiB with its `id` last, a
//! last line without a line break, a number or a nesting serde_json does not read) and
//! reads on when nobody can read the answers any more. Once rmcp's own transport
//! passes the tests in `tests/mcp_stdio.rs`, this file can go: they drive the binary
//! over stdin and stdout and know nothing of what is in here.

use std::io::{Result, Write};

use rmcp::model::{CallToolRequest, ClientRequest, JsonRpcMessage, RequestId};
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use rmcp::{ErrorData, RoleServer};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader, Stdin};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub struct Stdio {
    input: BufReader<Stdin>,
    line: Vec<u8>,
    /// The answer to an unreadable line, until it is written.
    answer: Option<JoinHandle<Result<()>>>,
    lost: CancellationToken,
    running: TaskTracker,
}

impl Stdio {
    /// `lost` is set, for good, by the first write that fails. `running` counts every
    /// write from here on until it is done.
    pub fn new(lost: CancellationToken, running: TaskTracker) -> Stdio {
        Stdio {
            input: BufReader::new(tokio::io::stdin()),
            line: Vec::new(),
            answer: None,
            lost,
            running,
        }
    }

    /// Hands the message to a thread at once. It is written in one piece, and a failure
    /// is marked, also when nobody waits for it any more.
    fn write(&self, message: TxJsonRpcMessage<RoleServer>) -> JoinHandle<Result<()>> {
        let lost = self.lost.clone();
        self.running.spawn_blocking(move || {
            let mut frame = serde_json::to_vec(&message)?;
            frame.push(b'\n');
            let mut out = std::io::stdout().lock();
            let written = out.write_all(&frame).and_then(|()| out.flush());
            if written.is_err() {
                lost.cancel();
            }
            written
        })
    }
}

impl Transport<RoleServer> for Stdio {
    type Error = std::io::Error;

    fn send(
        &mut self,
        message: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = Result<()>> + Send + 'static {
        let written = self.write(message);
        async move { written.await? }
    }

    /// Dropped half-way, this loses nothing: `line` and `answer` stay.
    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleServer>> {
        loop {
            // No line is read before our own answer is out: a failure sets `lost`.
            if let Some(answer) = &mut self.answer {
                let _ = answer.await;
                self.answer = None;
            }
            let read = tokio::select! {
                biased;
                // Nobody reads the answers any more: take no further call.
                () = self.lost.cancelled() => return None,
                read = self.input.read_until(b'\n', &mut self.line) => read,
            };
            let line = std::mem::take(&mut self.line);
            if read.is_err() || line.is_empty() {
                return None;
            }
            match serde_json::from_slice(&line) {
                Ok(_) if self.lost.is_cancelled() => return None,
                Ok(message) => return Some(without_null_arguments(message)),
                Err(_) => {
                    if let Ok(Head { id: Some(id) }) = serde_json::from_slice(&line) {
                        let error = ErrorData::invalid_request("invalid request", None);
                        self.answer = Some(self.write(JsonRpcMessage::error(error, Some(id))));
                    }
                }
            }
        }
    }

    async fn close(&mut self) -> Result<()> {
        Ok(())
    }
}

/// What is read of a line that is no message: its other fields are only skipped, so
/// neither their depth nor the size of a number matters.
#[derive(serde::Deserialize)]
struct Head {
    id: Option<RequestId>,
}

/// A call with `arguments: null` is one without arguments. rmcp would refuse it.
fn without_null_arguments(
    mut message: RxJsonRpcMessage<RoleServer>,
) -> RxJsonRpcMessage<RoleServer> {
    if let JsonRpcMessage::Request(request) = &mut message
        && let ClientRequest::CustomRequest(custom) = &mut request.request
        && custom.method == "tools/call"
        && let Some(Value::Object(params)) = &mut custom.params
        && params.get("arguments") == Some(&Value::Null)
    {
        params.shift_remove("arguments");
        if let Ok(Some(params)) = custom.params_as() {
            let mut call = CallToolRequest::new(params);
            call.extensions = std::mem::take(&mut custom.extensions);
            request.request = ClientRequest::CallToolRequest(call);
        }
    }
    message
}
