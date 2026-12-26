//! Shared helpers for tests that run the server in a separate task.

use std::{error::Error, future::Future, time::Duration};

use tokio::{
    task::{LocalSet, spawn_local},
    time::timeout,
};

/// Run `clients` along with `server`.
///
/// The server runs in a task of its own, so that only what it waits for wakes it, rather than the
/// clients as well.
pub async fn with_server<Running, Clients>(
    server: Running,
    clients: Clients,
) -> Result<(), Box<dyn Error>>
where
    Running: Future<Output = zlink::Result<()>> + 'static,
    Clients: Future<Output = Result<(), Box<dyn Error>>>,
{
    let run = async {
        tokio::select! {
            ended = spawn_local(server) => panic!("the server ended: {ended:?}"),
            result = timeout(TIMEOUT, clients) => result?,
        }
    };

    LocalSet::new().run_until(run).await
}

/// How long a server waits before it looks for the same client again.
pub const LOOK_INTERVAL: Duration = Duration::from_secs(1);
/// How long a test gives a server to react, or to show that it doesn't.
pub const QUIET: Duration = Duration::from_millis(50);

const TIMEOUT: Duration = Duration::from_secs(10);
