//! `/stash-links/{token}`: one upload or download for whoever holds the
//! address, with no sign-in. The token is the whole authority, so it works once
//! and only for the file it was made for.

use super::*;
use crate::file_stash::LinkTarget;

const PATH: &str = "/stash-links/{token}";

pub(crate) fn public_descriptors() -> Vec<RouteDescriptor> {
    [
        ("GET", "stash_link_download", "uses up the link"),
        (
            "PUT",
            "stash_link_upload",
            "creates a file and uses up the link",
        ),
    ]
    .into_iter()
    .map(|(method, handler, effects)| {
        RouteDescriptor::new(method, PATH, handler, "stash", RouteAuth::Public)
            .when("Linux; a one-time link made by a signed-in caller is the only credential")
            .private_no_store()
            .non_enumerating()
            .side_effects(effects)
    })
    .collect()
}

pub(crate) fn public_routes(_state: AppState) -> RouteGroup {
    public_descriptors()
        .into_iter()
        .fold(RouteGroup::empty(), |group, descriptor| {
            let method = if descriptor.method == "PUT" {
                axum::routing::put(receive)
            } else {
                get(send)
            };
            group.route(descriptor, method)
        })
}

async fn send(
    State(state): State<AppState>,
    DownloadTransport { method, peer }: DownloadTransport,
    Path(token): Path<String>,
) -> Result<Response, ApiError> {
    let started = std::time::Instant::now();
    // A link preview or a check must not use the link up.
    if method == Method::HEAD {
        return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let stash = service(&state);
    let sent: Result<Response, ApiError> = async {
        let LinkTarget::Download { file_id } = stash.find_link(&token).await?.target else {
            return Err(stable("not_found"));
        };
        let (taken, owner, _lease) = stash.take_link(&token).await?;
        match stash.open_download(&owner, &file_id, false).await {
            // The body owns the link from here: a response that fails to
            // build, is dropped unread, or fails its first read gives it back.
            Ok((file, opened)) => attachment_or(
                opened,
                &file,
                false,
                started,
                peer,
                Some(give_back(stash, taken)),
            ),
            Err(error) => {
                stash.return_link(taken).await;
                Err(error.into())
            }
        }
    }
    .await;
    // Once a body exists it records its own terminal outcome.
    if let Err(error) = &sent {
        observe_failure("stash.download", started, error);
    }
    sent
}

/// Give `taken` back from wherever the download body ends, which is not async.
fn give_back(stash: FileStashService, taken: crate::dispatch::file_stash::TakenLink) -> Unsent {
    Box::new(move || {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { stash.return_link(taken).await });
        } else {
            tracing::warn!("file stash one-time link was not given back: no runtime");
        }
    })
}

async fn receive(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    observe_api("stash.upload", None, None, false, async {
        validate_header_budget(&headers, state.config.file_stash.max_header_bytes)?;
        let stash = service(&state);
        let LinkTarget::Upload { max_bytes, .. } = stash.find_link(&token).await?.target else {
            return Err(stable("not_found"));
        };
        let declared = exact_content_length(&headers)?;
        validate_transfer_headers(&headers)?;
        if declared > max_bytes {
            return Err(stable("quota_exceeded"));
        }
        crate::dispatch::file_stash::capture_observation_details(None, None, Some(declared));
        let content_type = content_type_header(&headers).map(str::to_owned);
        let reader = StreamReader::new(body.into_data_stream().map_err(std::io::Error::other));
        let cancel = CancellationToken::new();
        let mut guard = CancelOnDrop(Some(cancel.clone()));
        // Owned like a signed-in upload: a sender who goes away must not leave
        // the link used up with nothing stored.
        let sender = stash.clone();
        let (owner, file) = tokio::spawn(async move {
            let (taken, owner, _lease) = stash.take_link(&token).await?;
            let received = stash
                .receive_link_upload(
                    &owner,
                    &taken.link,
                    content_type.as_deref(),
                    declared,
                    reader,
                    cancel,
                )
                .await;
            match &received {
                // Stored for good: tell whoever watches the folder.
                Ok(file) => stash.announce_landed(&owner, &file.file_id),
                Err(_) => stash.return_link(taken).await,
            }
            received.map(|file| (owner, file))
        })
        .await
        .map_err(|_| stable("service_unavailable"))??;
        guard.0 = None;
        crate::dispatch::file_stash::capture_observation_details(
            Some(&file.file_id),
            None,
            Some(declared),
        );
        Ok((
            StatusCode::CREATED,
            with_addresses(
                &sender,
                &owner,
                serde_json::json!({"file_id": file.file_id, "uri": file.uri}),
            )?,
        )
            .into_response())
    })
    .await
}

fn observe_failure(action: &str, started: std::time::Instant, error: &ApiError) {
    crate::dispatch::file_stash::observe_operation(
        "api",
        action,
        "error",
        None,
        None,
        None,
        false,
        u64::try_from(started.elapsed().as_millis())
            .unwrap_or(u64::MAX)
            .max(1),
        Some(error.error.kind()),
    );
}
