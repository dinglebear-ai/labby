//! Pinned Potion static embeddings for topic search. Only server setup
//! downloads files. Search reads verified data, never provider code.
use sha2::{Digest as _, Sha256};
use std::{
    collections::HashMap,
    fmt::Write as _,
    io::{Read as _, Write as _},
    path::Path,
    time::Duration,
};

const BASE: &str = "https://huggingface.co/minishlab/potion-base-8M/resolve/bf8b056651a2c21b8d2565580b8569da283cab23";
const WIDTH: usize = 256;
const ROWS: usize = 29_528;
const HEADER: usize = 88;
struct Asset {
    name: &'static str,
    size: usize,
    digest: &'static str,
}
const WEIGHTS: Asset = Asset {
    name: "model.safetensors",
    size: HEADER + ROWS * WIDTH * 4,
    digest: "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2",
};
const TOKENS: Asset = Asset {
    name: "tokenizer.json",
    size: 683_666,
    digest: "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50",
};
impl Asset {
    fn valid(&self, data: &[u8]) -> bool {
        if data.len() != self.size {
            return false;
        }
        let mut hash = String::with_capacity(64);
        for byte in Sha256::digest(data) {
            let _ = write!(hash, "{byte:02x}");
        }
        hash == self.digest
    }
    fn read(&self, dir: &Path) -> Option<Vec<u8>> {
        let path = dir.join(self.name);
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() != self.size as u64 {
            return None;
        }
        let mut data = Vec::with_capacity(self.size);
        std::fs::File::open(path)
            .ok()?
            .take(meta.len() + 1)
            .read_to_end(&mut data)
            .ok()?;
        self.valid(&data).then_some(data)
    }
}

async fn fetch(dir: &Path) -> Option<()> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(90))
        .build()
        .ok()?;
    for asset in [&TOKENS, &WEIGHTS] {
        if asset.read(dir).is_some() {
            continue;
        }
        let mut response = client
            .get(format!("{BASE}/{}", asset.name))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let mut data = Vec::with_capacity(asset.size);
        while let Some(chunk) = response.chunk().await.ok()? {
            if chunk.len() > asset.size - data.len() {
                return None;
            }
            data.extend_from_slice(&chunk);
        }
        if !asset.valid(&data) {
            return None;
        }
        std::fs::create_dir_all(dir).ok()?;
        let mut file = tempfile::NamedTempFile::new_in(dir).ok()?;
        file.write_all(&data).ok()?;
        file.as_file().sync_all().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o644))
                .ok()?;
        }
        file.persist(dir.join(asset.name)).ok()?;
    }
    Some(())
}

/// Directory shared by the Linux system installer and its unprivileged service.
pub const SYSTEM_ROOT: &str = "/usr/local/share/labby";
const DIRECTORY: &str = "models/potion-base-8M-bf8b0566";

/// Optional acceleration must never prevent server installation.
pub async fn install(root: &Path) {
    if std::env::var("LABBY_SKIP_TOPIC_MODEL").as_deref() == Ok("1") {
        return;
    }
    if fetch(&root.join(DIRECTORY)).await.is_none() {
        tracing::warn!("Could not install verified chat embeddings; word search remains available");
    }
}

pub(crate) struct Model {
    vocab: HashMap<String, usize>,
    weights: Vec<u8>,
}
impl Model {
    pub(crate) fn installed(root: &Path) -> Option<Self> {
        Self::load(&root.join(DIRECTORY))
    }
    fn load(dir: &Path) -> Option<Self> {
        let mut tokens: serde_json::Value = serde_json::from_slice(&TOKENS.read(dir)?).ok()?;
        let vocab: HashMap<String, usize> =
            serde_json::from_value(tokens["model"]["vocab"].take()).ok()?;
        if vocab.len() != ROWS || vocab.values().any(|&idx| idx >= ROWS) {
            return None;
        }
        // Only this hash-pinned layout: one [29528,256] F32 tensor.
        let mut weights = WEIGHTS.read(dir)?;
        weights.drain(..HEADER);
        Some(Self { vocab, weights })
    }

    // Greedy WordPiece over case-folded words. Skip incomplete words rather
    // than assigning evidence to unknown tokens. Cosine cancels mean scaling.
    pub(crate) fn vector(&self, text: &str) -> [f32; WIDTH] {
        let mut out = [0.0; WIDTH];
        for word in text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
        {
            if word.chars().count() > 100 {
                continue;
            }
            let lower = word.to_lowercase();
            let mut rest = lower.as_str();
            let mut ids = Vec::new();
            while !rest.is_empty() {
                let prefix = if ids.is_empty() { "" } else { "##" };
                let candidate = format!("{prefix}{rest}");
                let mut end = candidate.len();
                let mut found = false;
                while end > prefix.len() {
                    if let Some(&id) = self.vocab.get(&candidate[..end]) {
                        ids.push(id);
                        rest = &rest[end - prefix.len()..];
                        found = true;
                        break;
                    }
                    end = candidate.floor_char_boundary(end - 1);
                }
                if !found {
                    ids.clear();
                    break;
                }
            }
            for id in ids {
                let offset = id * WIDTH * 4;
                for (value, bytes) in out
                    .iter_mut()
                    .zip(self.weights[offset..offset + WIDTH * 4].as_chunks::<4>().0)
                {
                    *value += f32::from_le_bytes(*bytes);
                }
            }
        }
        out
    }

    pub(crate) fn similarity(&self, query: &[f32; WIDTH], text: &str) -> f64 {
        let (mut dot, mut a, mut b) = (0.0, 0.0, 0.0);
        for (&x, y) in query.iter().zip(self.vector(text)) {
            let (x, y) = (f64::from(x), f64::from(y));
            dot += x * y;
            a += x * x;
            b += y * y;
        }
        if a * b > 0.0 {
            (dot / (a * b).sqrt()).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

#[cfg(test)]
#[path = "topic_model_tests.rs"]
mod tests;
