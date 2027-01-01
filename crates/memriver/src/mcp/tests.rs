//! The end of the server, in one process: the real writes to stdout, held back before they
//! begin. Over the binary this cannot be forced, and `main` flushes stdout at its end,
//! which waits for a write that has the lock but not for one still on its way to it.

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use serde_json::json;
use tokio::time::timeout;

use super::*;
use crate::mcp::test_store::store;

/// Messages from a channel in place of stdin; what is sent goes the real way.
struct Fed {
    messages: UnboundedReceiver<RxJsonRpcMessage<RoleServer>>,
    stdio: Stdio,
    /// Waited for on the runtime's only thread for such things, right behind the first
    /// answer: every later write waits with it.
    held: Option<Receiver<()>>,
}

impl Transport<RoleServer> for Fed {
    type Error = std::io::Error;

    fn send(
        &mut self,
        message: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = std::io::Result<()>> + Send + 'static {
        let sent = self.stdio.send(message);
        if let Some(held) = self.held.take() {
            tokio::task::spawn_blocking(move || held.recv());
        }
        sent
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleServer>> {
        self.messages.next().await
    }

    async fn close(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Three lines of the protocol show up in the output of this test.
#[test]
fn answers_that_have_not_reached_stdout_when_the_sdk_gives_up_are_waited_for() {
    let store = store();
    let server = Server::new(store.state(None));
    let running = server.running.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let (say, messages) = unbounded();
        let say_line = |message| {
            let message = serde_json::from_value(message).unwrap();
            say.unbounded_send(message).unwrap();
        };
        say_line(
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "t", "version": "0"}}}),
        );
        say_line(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        say_line(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
        say_line(json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
        say.close_channel();
        let stdio = Stdio::new(server.lost.clone(), running.clone());
        let (open, held) = channel();
        let held = Some(held);
        let fed = Fed {
            messages,
            stdio,
            held,
        };
        let mut end = Box::pin(until_done(server, fed));
        // longer than the 5 s the SDK waits for answers
        let given_up = timeout(Duration::from_secs(7), &mut end).await;
        assert!(given_up.is_err(), "the server ended without its answers");
        assert_eq!(running.len(), 2);
        drop(open);
        let code = timeout(Duration::from_secs(20), end).await;
        assert_eq!((code, running.len()), (Ok(0), 0));
    });
}
