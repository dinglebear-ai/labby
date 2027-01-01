//! The model that finds facts by meaning: all-MiniLM-L6-v2, on the processor,
//! in this process.
//!
//! Its two files are fetched once from a fixed version on Hugging Face, and
//! checked against the sums below each time they are read. Nothing that a
//! person wrote leaves the machine. Until the model is there, and when it
//! cannot be, memory searches by words alone.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rten::{Model as Network, NodeId, RunOptions, ThreadPool};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;
use sha2::{Digest as _, Sha256};

use super::tokens::Tokenizer;

const HOME: &str = "https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/751bff37182d3f1213fa05d7196b954e230abad9";
const TOKENIZER: (&str, &str) = (
    "tokenizer.json",
    "da0e79933b9ed51798a3ae27893d3c5fa4a201126cef75586296df9b4d2c62a0",
);
const NETWORK: (&str, &str) = (
    "onnx/model_quantized.onnx",
    "afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1",
);
/// Names what made a vector. Change it with the files, or with how text is
/// prepared: vectors from another maker are made again.
pub(crate) const MAKER: &str = "all-MiniLM-L6-v2/afdb6f1a/1";
const MAX_BYTES: usize = 64 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_mins(2);
const TRY_AGAIN: Duration = Duration::from_mins(10);
/// Where the files are kept, below the folder of Labby. They are fetched
/// again, so a backup leaves them out.
pub(crate) const FOLDER: &str = "memory/model";

/// Turns a text into a vector of length 1. Near vectors mean near texts.
pub(crate) trait Embed: Send + Sync {
    fn embed(&self, text: &str) -> Result<Vec<f32>, String>;
}

/// Where the model's files come from.
#[derive(Debug, Clone)]
pub(crate) enum Source {
    Web(String),
    /// `LABBY_MEMORY_OFFLINE` is on.
    Nowhere,
    /// Panics, as a fault in a library would.
    #[cfg(test)]
    Broken,
}

impl Source {
    pub(crate) fn from_env() -> Self {
        let set = |name: &str| std::env::var(name).unwrap_or_default().trim().to_owned();
        if matches!(set("LABBY_MEMORY_OFFLINE").as_str(), "1" | "true") {
            return Self::Nowhere;
        }
        let mirror = set("LABBY_MEMORY_MODEL_URL");
        Self::Web(if mirror.is_empty() {
            HOME.to_owned()
        } else {
            mirror
        })
    }
}

enum State {
    Idle,
    Loading,
    Ready(Arc<dyn Embed>),
    Failed { why: String, at: Instant },
}

pub(crate) struct Model {
    folder: PathBuf,
    source: Source,
    state: Mutex<State>,
    settled: tokio::sync::Notify,
}

impl Model {
    pub(crate) fn new(root: &Path, source: Source) -> Self {
        Self {
            folder: root.join(FOLDER),
            source,
            state: Mutex::new(State::Idle),
            settled: tokio::sync::Notify::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn ready(embed: Arc<dyn Embed>) -> Self {
        Self {
            folder: PathBuf::new(),
            source: Source::Nowhere,
            state: Mutex::new(State::Ready(embed)),
            settled: tokio::sync::Notify::new(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The model once it is loaded. The first call starts loading it and does
    /// not wait for it. A load that failed is tried again after a while.
    pub(crate) fn get(self: &Arc<Self>) -> Option<Arc<dyn Embed>> {
        let mut state = self.state();
        match &*state {
            State::Ready(embed) => return Some(Arc::clone(embed)),
            State::Loading => return None,
            State::Failed { at, .. } if at.elapsed() < TRY_AGAIN => return None,
            State::Idle | State::Failed { .. } => {}
        }
        *state = State::Loading;
        drop(state);
        let model = Arc::clone(self);
        tokio::spawn(async move {
            let started = Instant::now();
            // In a task of its own: a load that panics has failed too, and who
            // waits for it must hear so.
            let loading = Arc::clone(&model);
            let loaded = tokio::spawn(async move { loading.load().await })
                .await
                .unwrap_or_else(|_| Err("loading the model broke off".to_owned()));
            *model.state() = match loaded {
                Ok(embed) => {
                    tracing::info!(
                        subsystem = "memory",
                        elapsed_ms = started.elapsed().as_millis(),
                        "the memory model is loaded"
                    );
                    State::Ready(embed)
                }
                Err(why) => {
                    tracing::warn!(
                        subsystem = "memory",
                        why,
                        "the memory model did not load; memory searches by words alone"
                    );
                    State::Failed {
                        why,
                        at: Instant::now(),
                    }
                }
            };
            model.settled.notify_waiters();
        });
        None
    }

    /// The model, after waiting for it to load. Nothing when it cannot.
    pub(crate) async fn loaded(self: &Arc<Self>) -> Option<Arc<dyn Embed>> {
        loop {
            // Listen before looking, so that the end of a load is not missed.
            let settled = self.settled.notified();
            if let Some(embed) = self.get() {
                return Some(embed);
            }
            if matches!(*self.state(), State::Failed { .. }) {
                return None;
            }
            settled.await;
        }
    }

    /// Why facts are found by their words alone, for a person.
    pub(crate) fn problem(&self) -> Option<String> {
        match &*self.state() {
            State::Failed { why, .. } => {
                Some(format!("Memory finds facts by their words alone: {why}."))
            }
            State::Idle | State::Loading | State::Ready(_) => None,
        }
    }

    async fn load(&self) -> Result<Arc<dyn Embed>, String> {
        let tokenizer = self.file(TOKENIZER).await?;
        let network = self.file(NETWORK).await?;
        tokio::task::spawn_blocking(move || {
            MiniLm::load(&tokenizer, network).map(|model| -> Arc<dyn Embed> { Arc::new(model) })
        })
        .await
        .map_err(|_| "the model could not be read".to_owned())?
    }

    /// One of the model's files, from the folder or else from the web.
    async fn file(&self, (name, sum): (&'static str, &'static str)) -> Result<Vec<u8>, String> {
        let path = self.folder.join(name.rsplit('/').next().unwrap_or(name));
        let kept = path.clone();
        let kept = tokio::task::spawn_blocking(move || {
            std::fs::read(kept).ok().filter(|bytes| is_sum(bytes, sum))
        })
        .await
        .ok()
        .flatten();
        if let Some(bytes) = kept {
            return Ok(bytes);
        }
        let base = match &self.source {
            Source::Web(base) => base,
            Source::Nowhere => {
                return Err("LABBY_MEMORY_OFFLINE keeps Labby from getting the model".to_owned());
            }
            #[cfg(test)]
            Source::Broken => std::panic::resume_unwind(Box::new("broken")),
        };
        let bytes = tokio::time::timeout(FETCH_TIMEOUT, fetch(base, name))
            .await
            .map_err(|_| "it took too long to get the model".to_owned())??;
        let folder = self.folder.clone();
        tokio::task::spawn_blocking(move || {
            if !is_sum(&bytes, sum) {
                return Err("a file of the model is not the one Labby expects".to_owned());
            }
            if let Err(error) = keep(&folder, &path, &bytes) {
                tracing::warn!(
                    subsystem = "memory",
                    kind = ?error.kind(),
                    "the memory model could not be kept and is fetched again next time"
                );
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| "the model could not be read".to_owned())?
    }
}

fn is_sum(bytes: &[u8], sum: &str) -> bool {
    hex::encode(Sha256::digest(bytes)) == sum
}

fn keep(folder: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    crate::installation::secure_file::create_private_dir(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

/// Whether `url` is safe to get the model from: https, or this machine.
fn is_allowed(url: &url::Url) -> bool {
    url.scheme() == "https"
        || (url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
}

async fn fetch(base: &str, name: &str) -> Result<Vec<u8>, String> {
    let failed = |why: &str| format!("the model could not be fetched, {why}");
    let url = url::Url::parse(&format!("{}/{name}", base.trim_end_matches('/')))
        .ok()
        .filter(is_allowed)
        .ok_or_else(|| {
            "LABBY_MEMORY_MODEL_URL is not an https address or one on this machine".to_owned()
        })?;
    // Without a provider the builder panics. The program sets one as it starts,
    // and a second one is refused, so this matters only to who did not.
    drop(rustls::crypto::ring::default_provider().install_default());
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 5 && is_allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .user_agent("labby")
        .build()
        .map_err(|_| failed("because no connection could be opened"))?;
    let mut response = client.get(url).send().await.map_err(|error| {
        tracing::debug!(
            subsystem = "memory",
            error = %error.without_url(),
            "the memory model could not be reached"
        );
        failed("because its address could not be reached")
    })?;
    if !response.status().is_success() {
        return Err(failed(&format!("it answered with {}", response.status())));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| failed("because its answer broke off"))?
    {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err(failed("because its answer is too long"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

struct MiniLm {
    tokenizer: Tokenizer,
    network: Network,
    /// The tokens, which of them count, and which of two texts each is in.
    inputs: [NodeId; 3],
    output: NodeId,
    /// One thread, so that a search never takes the whole machine.
    threads: Arc<ThreadPool>,
}

impl MiniLm {
    fn load(tokenizer: &[u8], network: Vec<u8>) -> Result<Self, String> {
        let network =
            Network::load(network).map_err(|_| "the model could not be read".to_owned())?;
        let node = |name| {
            network
                .node_id(name)
                .map_err(|_| "the model is not the one Labby expects".to_owned())
        };
        Ok(Self {
            tokenizer: Tokenizer::read(tokenizer)?,
            inputs: [
                node("input_ids")?,
                node("attention_mask")?,
                node("token_type_ids")?,
            ],
            output: node("last_hidden_state")?,
            threads: Arc::new(ThreadPool::with_num_threads(1)),
            network,
        })
    }
}

impl Embed for MiniLm {
    /// The mean of the tokens' vectors, at length 1, as the model was trained.
    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let ids = self.tokenizer.encode(text);
        let count = ids.len();
        let shape = [1, count];
        let [tokens, counted, parts] = self.inputs;
        let mut options = RunOptions::default();
        options.thread_pool = Some(Arc::clone(&self.threads));
        let [states] = self
            .network
            .run_n(
                vec![
                    (tokens, NdTensor::from_data(shape, ids).into()),
                    (counted, NdTensor::<i32, 2>::full(shape, 1).into()),
                    (parts, NdTensor::<i32, 2>::zeros(shape).into()),
                ],
                [self.output],
                Some(options),
            )
            .map_err(|error| error.to_string())?;
        let states: NdTensor<f32, 3> = states
            .try_into()
            .map_err(|_| "the model gave no vectors".to_owned())?;
        let width = states.size(2);
        let mut sum = vec![0.0_f32; width];
        for token in states.to_vec().chunks_exact(width.max(1)) {
            for (total, value) in sum.iter_mut().zip(token) {
                *total += value;
            }
        }
        let length = sum.iter().map(|value| value * value).sum::<f32>().sqrt();
        if !(length.is_finite() && length > 0.0) {
            return Err("the model gave an empty vector".to_owned());
        }
        for value in &mut sum {
            *value /= length;
        }
        Ok(sum)
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
