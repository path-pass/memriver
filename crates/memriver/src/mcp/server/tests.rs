//! How calls are let in, in one process: over a pair of channels, which rmcp takes as a
//! transport, with the real tools over a real store.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, Weak};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use memriver_core::content_policy::{ContentClassifier, Verdict};
use rmcp::ServiceExt;
use rmcp::model::{GetExtensions, JsonRpcMessage};
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use tokio::time::timeout;

use super::*;
use crate::mcp::test_store::{Store, store};

const DEADLINE: Duration = Duration::from_secs(20);

/// Every write asks it before its transaction: it notes the text and waits while the test
/// keeps it shut. (A lock on the store would do the same for 5 s only; then the writes
/// fail.) After the deadline it opens by itself: then the test fails and does not hang.
#[derive(Clone, Default)]
struct Gate {
    began: Arc<Mutex<Vec<String>>>,
    shut: Arc<AtomicBool>,
}

impl ContentClassifier for Gate {
    fn classify(&self, text: &str, _changed_by: &str) -> Verdict {
        self.began.lock().unwrap().push(text.trim().to_string());
        let end = Instant::now() + DEADLINE;
        while self.shut.load(Relaxed) {
            if Instant::now() > end {
                self.shut.store(false, Relaxed);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Verdict::Allowed
    }
}

impl Gate {
    fn began(&self) -> Vec<String> {
        self.began.lock().unwrap().clone()
    }
}

fn server(store: &Store, gate: &Gate) -> Server {
    let services = store.services(Some(Box::new(gate.clone())));
    Server::new(ServerState::new(services, None, &store.work, &store.env))
}

fn bodies_stored(store: &Store) -> Vec<String> {
    let sql = store.sql();
    let mut stored = sql
        .prepare("SELECT body FROM memories WHERE type = 'project' ORDER BY body")
        .unwrap();
    let rows = stored.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

struct Client {
    say: UnboundedSender<RxJsonRpcMessage<RoleServer>>,
    hear: UnboundedReceiver<TxJsonRpcMessage<RoleServer>>,
    last_read: Weak<Value>,
}

impl Client {
    async fn start(server: Server) -> Client {
        let ((say, heard), (answer, hear)) = (unbounded(), unbounded());
        tokio::spawn(async move {
            let service = server.serve((answer, heard)).await.unwrap();
            service.waiting().await.unwrap()
        });
        let last_read = Weak::new();
        let mut client = Client {
            say,
            hear,
            last_read,
        };
        client.say(
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "t", "version": "0"}}}),
        );
        client.hear().await;
        client.say(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        client
    }

    /// Only puts the message into the channel, with what was read, as the transport does:
    /// the server runs at the next await.
    fn say(&mut self, message: Value) {
        let read = Arc::new(message.clone());
        self.last_read = Arc::downgrade(&read);
        let mut message: RxJsonRpcMessage<RoleServer> = serde_json::from_value(message).unwrap();
        if let JsonRpcMessage::Request(request) = &mut message {
            request.request.extensions_mut().insert(AsRead(read));
        }
        self.say.unbounded_send(message).unwrap();
    }

    fn write(&mut self, id: i64, content: &str) {
        self.say(
            json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "memory_write", "arguments": {"content": content, "type": "project"}}}),
        );
    }

    async fn hear(&mut self) -> Value {
        let heard = timeout(DEADLINE, self.hear.next()).await;
        serde_json::to_value(heard.expect("an answer in time").unwrap()).unwrap()
    }

    /// Afterwards all that was said before has reached its handler, and each has run up to
    /// its first wait.
    async fn ping(&mut self) {
        self.say(json!({"jsonrpc": "2.0", "id": 0, "method": "ping"}));
        assert_eq!(self.hear().await["id"], 0);
    }
}

#[tokio::test]
async fn forty_bodies_at_once_and_a_ping_is_answered_meanwhile() {
    let (store, gate) = (store(), Gate::default());
    let server = server(&store, &gate);
    let (bodies, running) = (server.bodies.clone(), server.running.clone());
    assert_eq!(bodies.available_permits(), 40);
    let mut client = Client::start(server).await;
    gate.shut.store(true, Relaxed);
    for n in 1..=41 {
        client.write(n, &format!("{n:02}"));
    }
    client.ping().await;
    // nothing but tools is counted here: 40 are handed over, the 41st is not
    assert_eq!((running.len(), bodies.available_permits()), (40, 0));
    let all_began = async {
        while gate.began().len() < 40 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(DEADLINE, all_began).await.expect("40 bodies run");
    client.ping().await;
    assert_eq!((running.len(), gate.began().len()), (40, 40));
    assert_eq!(bodies_stored(&store), [""; 0]);
    gate.shut.store(false, Relaxed);
    let mut answered = Vec::new();
    for _ in 0..41 {
        let answer = client.hear().await;
        assert_eq!(answer["result"]["isError"], false, "{answer}");
        answered.push(answer["id"].as_i64().unwrap());
    }
    answered.sort();
    assert_eq!(answered, (1..=41).collect::<Vec<_>>());
    let every: Vec<String> = (1..=41).map(|n| format!("{n:02}")).collect();
    assert_eq!(bodies_stored(&store), every);
}

/// The places become free only after the cancellations were said, and no handler runs in
/// between: each waiting call finds both at once.
#[tokio::test]
async fn a_queued_call_cancelled_before_a_permit_is_free_never_runs() {
    let (store, gate) = (store(), Gate::default());
    let server = server(&store, &gate);
    let (bodies, running) = (server.bodies.clone(), server.running.clone());
    let mut client = Client::start(server).await;
    let held = bodies.acquire_many_owned(40).await.unwrap();
    for n in 1..=20 {
        client.write(n, "cancelled");
    }
    client.ping().await;
    for n in 1..=20 {
        client.say(
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": n}}),
        );
    }
    drop(held);
    client.write(21, "live");
    assert_eq!(client.hear().await["id"], 21);
    running.close();
    timeout(DEADLINE, running.wait()).await.unwrap();
    assert_eq!(gate.began(), ["live"]);
    assert_eq!(bodies_stored(&store), ["live"]);
}

#[tokio::test]
async fn a_call_whose_request_was_not_handed_on_is_refused() {
    let (store, gate) = (store(), Gate::default());
    let mut client = Client::start(server(&store, &gate)).await;
    let arguments = json!({"content": "no", "type": "project"});
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "memory_write", "arguments": arguments}});
    let message = serde_json::from_value(call).unwrap();
    client.say.unbounded_send(message).unwrap();
    assert_eq!(
        client.hear().await["error"],
        json!({"code": -32603, "message": "the request is lost"})
    );
    client.write(2, "yes");
    assert_eq!(client.hear().await["result"]["isError"], false);
    assert_eq!(bodies_stored(&store), ["yes"]);
}

#[tokio::test]
async fn a_call_that_waits_does_not_hold_its_request_as_it_was_read() {
    let (store, gate) = (store(), Gate::default());
    let server = server(&store, &gate);
    let held = server.bodies.clone().acquire_many_owned(40).await.unwrap();
    let mut client = Client::start(server).await;
    client.write(1, "waits");
    let read = client.last_read.clone();
    assert!(read.upgrade().is_some());
    client.ping().await;
    assert!(read.upgrade().is_none());
    drop(held);
    assert_eq!(client.hear().await["result"]["isError"], false);
    assert_eq!(bodies_stored(&store), ["waits"]);
}

#[test]
fn an_empty_list_has_no_text_block() {
    let shown = |reply| serde_json::to_string(&result(reply)).unwrap();
    assert_eq!(
        shown(ToolReply::List(Vec::new())),
        r#"{"resultType":"complete","content":[],"structuredContent":{"result":[]},"isError":false}"#
    );
    assert_eq!(
        shown(ToolReply::List(vec![json!({"b": 1, "a": "é"})])),
        r#"{"resultType":"complete","content":[{"type":"text","text":"[{\"b\":1,\"a\":\"é\"}]"}],"structuredContent":{"result":[{"b":1,"a":"é"}]},"isError":false}"#
    );
}

#[test]
fn the_tools_are_shown_as_they_are_embedded() {
    let store = store();
    let server = Server::new(store.state(None));
    let embedded: Value = serde_json::from_str(TOOLS_JSON).unwrap();
    assert_eq!(
        serde_json::to_string(&server.tools).unwrap(),
        embedded.to_string()
    );
}
