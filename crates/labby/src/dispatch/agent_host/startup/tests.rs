use super::*;
use std::sync::Arc;
use tokio::sync::oneshot;

#[tokio::test]
async fn canceled_caller_leaves_owned_initialization_for_shutdown_to_join() {
    let owner = Arc::new(StartupOwner::new());
    let (started, began) = oneshot::channel();
    let (finish, finishing) = oneshot::channel();
    let caller = {
        let owner = owner.clone();
        tokio::spawn(async move {
            owner
                .ensure(
                    || false,
                    || {
                        Ok(async move {
                            started.send(()).unwrap();
                            finishing.await.unwrap();
                            Ok(())
                        })
                    },
                )
                .await
        })
    };
    began.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let mut shutdown = Box::pin(owner.close_and_join());
    assert!(futures::poll!(&mut shutdown).is_pending());
    finish.send(()).unwrap();
    shutdown.await.unwrap();

    assert!(
        owner
            .ensure(
                || false,
                || Ok(async { panic!("closed owner started work") })
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn unsuccessful_admission_starts_no_initializer_and_can_be_retried() {
    let owner = StartupOwner::new();
    assert!(
        owner
            .ensure::<std::future::Ready<Result<(), ToolError>>>(|| false, || Err(closed()),)
            .await
            .is_err()
    );
    owner
        .ensure(|| false, || Ok(async { Ok(()) }))
        .await
        .unwrap();
    owner.close_and_join().await.unwrap();
}

#[tokio::test]
async fn unknown_worker_exit_cannot_be_replayed() {
    let owner = StartupOwner::new();
    let error = owner
        .ensure(
            || false,
            || Ok(async { panic!("synthetic worker failure") }),
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "service_unavailable");
    assert!(owner.close_and_join().await.is_err());
    assert!(
        owner
            .ensure(
                || false,
                || Ok(async { panic!("ambiguous startup replayed") })
            )
            .await
            .is_err()
    );
}
