//! `memriver serve`: the MCP server over stdin and stdout.

pub mod error_map;
mod server;
mod stdio;
#[cfg(test)]
mod test_store;
#[cfg(test)]
mod tests;
pub mod tools;

use std::io::Write as _;
use std::path::Path;

use memriver_core::Services;
use memriver_core::settings::Env;
use rmcp::service::ServerInitializeError;
use rmcp::transport::Transport;
use rmcp::{RoleServer, ServiceExt};

use crate::cli::args::AnyHarness;
use server::Server;
use stdio::Stdio;
use tools::ServerState;

/// Serves until the input ends or nobody reads the answers any more, and returns the exit
/// code. Every tool that has started is then done and every answer handed over is written,
/// however long that takes.
///
/// Called with the locks of stdin, stdout and stderr free: tokio reads and writes them
/// from other threads, and would wait for ever.
pub fn serve(
    services: Services,
    harness: Option<AnyHarness>,
    project_dir: &Path,
    env: &Env,
) -> i32 {
    let server = Server::new(ServerState::new(services, harness, project_dir, env));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let Ok(runtime) = runtime else {
        return failed();
    };
    let stdio = Stdio::new(server.lost.clone(), server.running.clone());
    let code = runtime.block_on(until_done(server, stdio));
    // not a plain drop: that waits for the read of stdin that may still be pending
    runtime.shutdown_background();
    code
}

/// Speaks over `transport` until the connection ends, and then waits for every tool that
/// has started and every answer handed over.
async fn until_done(server: Server, transport: impl Transport<RoleServer> + 'static) -> i32 {
    let running = server.running.clone();
    let code = match server.serve(transport).await {
        Ok(service) => match service.waiting().await {
            Ok(_) => 0,
            Err(_) => failed(),
        },
        // the client left before it set up a session: that is no failure
        Err(ServerInitializeError::ConnectionClosed(_)) => 0,
        Err(_) => failed(),
    };
    running.close();
    running.wait().await;
    code
}

/// One fixed line: the library's own text can hold the client's whole message.
fn failed() -> i32 {
    let _ = writeln!(std::io::stderr(), "memriver: the MCP connection failed");
    1
}
