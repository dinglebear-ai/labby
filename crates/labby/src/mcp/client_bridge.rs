//! Runs the local stdio bridge that a registered client launches: it relays the
//! client's MCP messages to the gateway that the saved credentials belong to.

use std::path::PathBuf;

#[cfg(feature = "gateway")]
use anyhow::Context as _;
use anyhow::Result;
#[cfg(not(feature = "gateway"))]
use anyhow::bail;

#[cfg(feature = "gateway")]
use crate::dispatch::setup::client_bridge::{connect, credentials, saved_evidence};

/// Forward a byte-stream client to an authenticated gateway without
/// constructing a second gateway or owning local OAuth state.
#[cfg(feature = "gateway")]
async fn serve<R, W>(
    gateway: &crate::live_gateway::LiveGateway,
    read: R,
    write: W,
    evidence: Option<&str>,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use rmcp::ServiceExt as _;
    let service = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        gateway.connect_service_with_evidence(super::bridge::BridgeClientHandler::new(), evidence),
    )
    .await
    .context("Client bridge initialization timed out")??;
    let handler = super::bridge::BridgeServerHandler::new(service);
    let running = handler.serve((read, write)).await?;
    running.waiting().await?;
    Ok(())
}

#[cfg(feature = "gateway")]
pub(crate) async fn run_io<R, W>(root: PathBuf, gateway: String, read: R, write: W) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    run_io_with_evidence(root, gateway, read, write, None).await
}

#[cfg(feature = "gateway")]
async fn run_io_with_evidence<R, W>(
    root: PathBuf,
    gateway: String,
    read: R,
    write: W,
    evidence: Option<String>,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let live = connect(&root, &gateway).await?;
    serve(&live, read, write, evidence.as_deref()).await
}

pub async fn run_stdio(
    root: PathBuf,
    gateway: String,
    client: Option<crate::dispatch::setup::client_registration::ExternalClient>,
) -> Result<()> {
    #[cfg(feature = "gateway")]
    {
        let evidence = match client {
            Some(client) => saved_evidence(&root, &gateway, client)?,
            None => None,
        };
        return run_io_with_evidence(
            root,
            gateway,
            tokio::io::stdin(),
            tokio::io::stdout(),
            evidence,
        )
        .await;
    }
    #[cfg(not(feature = "gateway"))]
    {
        let _ = (root, gateway, client);
        bail!("This Labby build does not include the MCP gateway bridge");
    }
}

/// Verify the same byte transport clients launch: stdio framing, HTTP
/// authentication, initialize and one bounded tools/list round trip.
/// This proves the local bridge, not that an external application has used it.
pub async fn verify(root: PathBuf, gateway: String) -> Result<usize> {
    #[cfg(feature = "gateway")]
    {
        use rmcp::ServiceExt as _;
        let (client_io, bridge_io) = tokio::io::duplex(256 * 1024);
        let (read, write) = tokio::io::split(bridge_io);
        credentials(&root, &gateway)?;
        let mut task = tokio::spawn(run_io(root, gateway, read, write));
        let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let client = ().serve(client_io).await?;
            let result = client.peer().list_tools(None).await;
            drop(client.cancel().await);
            anyhow::Ok(result?.tools.len())
        })
        .await;
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(2), &mut task).await;
        match stopped {
            Ok(Ok(Err(error))) => return Err(error),
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => {
                task.abort();
                drop(task.await);
            }
            Ok(Ok(Ok(()))) => {}
        }
        result.context("Saved client bridge verification timed out")?
    }
    #[cfg(not(feature = "gateway"))]
    {
        let _ = (root, gateway);
        bail!("This Labby build does not include the MCP gateway bridge");
    }
}

#[cfg(all(test, unix, feature = "gateway"))]
#[path = "client_bridge_tests.rs"]
mod tests;
