//! Share CLI login/logout's file lock with SDK refreshes from long-lived bridges.

use std::{future::Future, path::PathBuf, pin::Pin};

use labby_auth::upstream::store::SqliteCredentialStore;
use rmcp::transport::auth::{
    AuthError, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};

type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AuthError>> + Send + 'a>>;

pub(super) struct ProfileCredentialStore {
    path: PathBuf,
    upstream_name: String,
    inner: SqliteCredentialStore,
}

impl ProfileCredentialStore {
    pub(super) fn new(
        path: PathBuf,
        upstream_name: impl Into<String>,
        inner: SqliteCredentialStore,
    ) -> Self {
        Self {
            path,
            upstream_name: upstream_name.into(),
            inner,
        }
    }
}

impl CredentialStore for ProfileCredentialStore {
    fn load<'life0, 'async_trait>(
        &'life0 self,
    ) -> StoreFuture<'async_trait, Option<StoredCredentials>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let profile = super::read_profile(&self.path)
                .map_err(|error| AuthError::CredentialStoreError(error.to_string()))?;
            if !profile.is_some_and(|profile| profile.upstream_name == self.upstream_name) {
                return Ok(None);
            }
            self.inner.load().await
        })
    }

    fn save<'life0, 'async_trait>(
        &'life0 self,
        credentials: StoredCredentials,
    ) -> StoreFuture<'async_trait, ()>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.save(credentials)
    }

    fn clear<'life0, 'async_trait>(&'life0 self) -> StoreFuture<'async_trait, ()>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.clear()
    }

    fn acquire_refresh_guard<'life0, 'async_trait>(
        &'life0 self,
    ) -> StoreFuture<'async_trait, Option<CredentialRefreshGuard>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            // Match startup/login ordering: file lock, then the SDK store guard.
            let file = super::lock_profile(&self.path, super::Doing::Using)
                .await
                .map_err(|error| AuthError::CredentialStoreError(error.to_string()))?;
            let inner = self.inner.acquire_refresh_guard().await?;
            Ok(Some(CredentialRefreshGuard::new((file, inner))))
        })
    }
}

#[cfg(test)]
mod tests;
