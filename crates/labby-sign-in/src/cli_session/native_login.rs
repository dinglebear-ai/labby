//! CLI orchestration for a server-hosted callback; no local listener is needed.
use super::*;
use labby_auth::upstream::{native::NativeAuthorization, runtime::UpstreamOauthRuntime};
use labby_output::theme::CliTheme;

const LOGIN_TIMEOUT: Duration = Duration::from_mins(5);
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// A new automatic login may migrate the default CLI document to hosted DCR,
/// but a saved explicit client binding remains an operator choice.
pub(super) fn preserve_client_selection(
    server: &Url,
    explicit: Option<UpstreamOauthRegistration>,
    previous: Option<&UpstreamOauthRegistration>,
) -> Result<Option<UpstreamOauthRegistration>> {
    if explicit.is_some() {
        return Ok(explicit);
    }
    Ok(match previous {
        Some(saved @ UpstreamOauthRegistration::Preregistered { .. }) => Some(saved.clone()),
        Some(saved @ UpstreamOauthRegistration::ClientMetadataDocument { url })
            if url != server.join(CLIENT_METADATA_PATH)?.as_str() =>
        {
            Some(saved.clone())
        }
        _ => None,
    })
}

/// Prefer the hosted handoff only for automatic or explicit dynamic registration.
/// Validate advertised extensions even when an explicit identity preserves loopback.
pub(super) fn plan(
    server: &Url,
    metadata: &rmcp::transport::auth::AuthorizationMetadata,
    selection: Option<&UpstreamOauthRegistration>,
) -> Result<Option<NativeAuthorization>> {
    let native = NativeAuthorization::discover(server.as_str(), metadata)?;
    if !matches!(selection, None | Some(UpstreamOauthRegistration::Dynamic)) {
        return Ok(None);
    }
    Ok(native.filter(|_| metadata.registration_endpoint.is_some()))
}

/// The identity is fresh and unpublished. Schedule best-effort local cleanup
/// when the caller cancels; cancellation never publishes this identity or starts
/// further remote operations. Already executing SQLite work may finish separately.
struct StagedIdentityGuard {
    sqlite: labby_auth::sqlite::SqliteStore,
    upstream: String,
    armed: bool,
}
impl Drop for StagedIdentityGuard {
    fn drop(&mut self) {
        if self.armed {
            let sqlite = self.sqlite.clone();
            let upstream = self.upstream.clone();
            tokio::spawn(async move {
                if sqlite
                    .clear_upstream_oauth_identity(&upstream, SUBJECT)
                    .await
                    .is_err()
                {
                    tracing::warn!("abandoned CLI native login cleanup deferred");
                }
            });
        }
    }
}

pub(super) async fn authorize(
    runtime: &UpstreamOauthRuntime,
    config: &UpstreamConfig,
    native: NativeAuthorization,
    theme: CliTheme,
) -> Result<()> {
    authorize_with_browser(runtime, config, native, theme, |url| async move {
        super::super::upstream_stdio::open_in_browser(&url).await
    })
    .await
}

async fn authorize_with_browser<F, Fut>(
    runtime: &UpstreamOauthRuntime,
    config: &UpstreamConfig,
    native: NativeAuthorization,
    theme: CliTheme,
    browser: F,
) -> Result<()>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let mut guard = StagedIdentityGuard {
        sqlite: runtime.sqlite.clone(),
        upstream: config.name.clone(),
        armed: true,
    };
    let result = tokio::time::timeout(LOGIN_TIMEOUT, async {
        let manager = runtime
            .managers
            .get(&config.name)
            .context("CLI OAuth manager unavailable")?
            .clone();
        let issuer = native.issuer().to_owned();
        let authorization = manager.begin_authorization(SUBJECT).await?;
        let csrf =
            super::super::upstream_stdio::authorization_state(&authorization.authorization_url)?;
        let session = native.start(&authorization.authorization_url).await?;
        let browser = browser(session.authorization_url().to_owned()).await;
        if let Err(error) = &browser {
            tracing::debug!(subsystem = "gateway_client", phase = "oauth.cli.browser.unavailable",
                error = %format!("{error:#}"), "automatic OAuth browser launch failed; manual authorization required");
        }
        present(
            session.authorization_url(),
            browser.is_ok(),
            &mut std::io::stderr().lock(),
            theme,
        )?;
        tracing::info!(
            target: "labby::cli::audit",
            surface = "cli",
            service = "auth",
            action = "login",
            browser_opened = browser.is_ok(),
            "sign-in link shown; waiting for approval"
        );
        loop {
            if let Some(code) = session.poll().await? {
                manager
                    .complete_authorization_callback_with_issuer(
                        SUBJECT,
                        &code,
                        &csrf,
                        Some(&issuer),
                    )
                    .await?;
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    })
    .await;
    let result = match result {
        Ok(result) => result,
        Err(_) => Err(Failure::TimedOut.into()),
    };
    // Await normal failure cleanup. The drop guard remains armed until it succeeds
    // so cancellation while cleaning up still gets a best-effort cleanup task.
    if result.is_err() {
        runtime
            .sqlite
            .clear_upstream_oauth_identity(&config.name, SUBJECT)
            .await?;
    }
    guard.armed = false;
    result
}

fn present(url: &str, opened: bool, output: &mut impl Write, theme: CliTheme) -> Result<()> {
    if opened {
        writeln!(output, "{}", theme.info("Browser opened for sign-in."))?;
    } else {
        writeln!(
            output,
            "{}",
            theme.warn("Could not open a browser automatically.")
        )?;
    }
    writeln!(
        output,
        "{}\n{}",
        theme.section("Open this URL in your browser to authorize:"),
        theme.accent(url)
    )?;
    writeln!(
        output,
        "{}",
        theme.muted("Waiting for authorization. This terminal will continue automatically.")
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
