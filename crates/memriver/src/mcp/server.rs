//! The protocol side of the server: what it says of itself, and how a call is let in.
//! Everything a tool does is in `tools`. rmcp is used here, in `stdio` and, for the life of
//! the connection, in the module above; no other file knows it.

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::stdio::AsRead;
use super::tools::{ServerState, TOOLS_JSON, ToolReply, call};
use crate::protocol_text::{INSTRUCTIONS, SESSION_INSTRUCTIONS};
use crate::settings::TOOLS_AT_ONCE;

pub struct Server {
    state: Arc<ServerState>,
    tools: Vec<Tool>,
    /// Only limits how many tools run at once.
    bodies: Arc<Semaphore>,
    /// Set, for good, by the first write to stdout that fails.
    pub lost: CancellationToken,
    /// Every tool that has started and every answer handed over, until it is done. The
    /// process ends when it is empty.
    pub running: TaskTracker,
}

impl Server {
    pub fn new(state: ServerState) -> Server {
        Server {
            state: Arc::new(state),
            tools: serde_json::from_str(TOOLS_JSON).expect("the embedded tools are tools"),
            bodies: Arc::new(Semaphore::new(TOOLS_AT_ONCE)),
            lost: CancellationToken::new(),
            running: TaskTracker::new(),
        }
    }
}

/// The answer as the protocol carries it: the text an agent reads and the same as
/// structured content. An empty list has no text.
fn result(reply: ToolReply) -> CallToolResult {
    let (text, structured) = match reply {
        ToolReply::Error(text) => return CallToolResult::error(vec![ContentBlock::text(text)]),
        ToolReply::Text(text) => (Some(text.clone()), json!({"result": text})),
        ToolReply::List(items) => (
            (!items.is_empty()).then(|| Value::from(items.as_slice()).to_string()),
            json!({"result": items}),
        ),
        ToolReply::Object(members) => {
            let object = Value::Object(members);
            (Some(object.to_string()), object)
        }
    };
    let mut done = CallToolResult::success(text.into_iter().map(ContentBlock::text).collect());
    done.structured_content = Some(structured);
    done
}

/// Whether a request may begin, by what stands around its arguments. rmcp's types drop `task`
/// and take a `progressToken` of a wrong type for none, and the call would be carried out.
/// What else of this kind turns up belongs here, not into `stdio`.
fn may_begin(read: &Value) -> bool {
    let params = &read["params"];
    let token = match &params["_meta"]["progressToken"] {
        Value::Null | Value::Bool(_) | Value::String(_) => true,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        Value::Array(_) | Value::Object(_) => false,
    };
    token && params["task"].is_null()
}

/// In the words of Python's libraries.
fn refused() -> ErrorData {
    ErrorData::invalid_params("Invalid request parameters", Some(json!("")))
}

/// The list a client asks for, or the refusal where Python refuses: rmcp drops a `cursor`
/// that is no text.
fn listed<T>(context: &RequestContext<RoleServer>, list: T) -> Result<T, ErrorData> {
    match context.extensions.get() {
        Some(AsRead(read))
            if may_begin(read)
                && matches!(read["params"]["cursor"], Value::Null | Value::String(_)) =>
        {
            Ok(list)
        }
        _ => Err(refused()),
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let instructions = match self.state.names_sessions() {
            true => format!("{INSTRUCTIONS}\n\n{SESSION_INSTRUCTIONS}"),
            false => INSTRUCTIONS.to_string(),
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("memriver", env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let all = ListToolsResult::with_all_items(self.tools.clone());
        listed(&context, all)
    }

    // memriver has no resources and no prompts and advertises none, but a client may ask all
    // the same: Codex does.

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        listed(&context, ListResourcesResult::default())
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        listed(&context, ListResourceTemplatesResult::default())
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        listed(&context, ListPromptsResult::default())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // Taken out and dropped here: a call that waits holds its arguments once.
        let Some(AsRead(read)) = context.extensions.remove() else {
            return Err(ErrorData::internal_error("the request is lost", None));
        };
        if !may_begin(&read) {
            return Err(refused());
        }
        drop(read);
        // The order counts: a place that is free does not let in a call that is cancelled,
        // or one whose answer nobody can read. rmcp sends neither of the two errors.
        let permit = tokio::select! {
            biased;
            () = context.ct.cancelled() => {
                return Err(ErrorData::internal_error("cancelled", None));
            }
            () = self.lost.cancelled() => {
                return Err(ErrorData::internal_error("stdout is lost", None));
            }
            permit = self.bodies.clone().acquire_owned() => permit.expect("never closed"),
        };
        // From here on the call runs to its end, off the protocol's loop: a write that
        // waits for another process's lock must not stall it.
        let state = Arc::clone(&self.state);
        let body = move || {
            let _permit = permit;
            let arguments = request.arguments.unwrap_or_default();
            call(&state, &request.name, &arguments, &context.meta)
        };
        let reply = self.running.spawn_blocking(body).await;
        Ok(result(reply.expect("a tool never panics")).into())
    }
}
#[cfg(test)]
mod tests;
