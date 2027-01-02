use super::*;

#[test]
fn corrupt_or_missing_files_do_not_load() {
    let dir = tempfile::tempdir().unwrap();
    assert!(Model::load(dir.path()).is_none());
    std::fs::write(dir.path().join(WEIGHTS.name), b"bad").unwrap();
    assert!(Model::load(dir.path()).is_none());
    assert!(!WEIGHTS.valid(b"bad"));
}

#[test]
fn wordpieces_pool_subwords_and_skip_unknown_words() {
    let mut weights = vec![0; 2 * WIDTH * 4];
    weights[..4].copy_from_slice(&1.0_f32.to_le_bytes());
    let second = (WIDTH + 1) * 4;
    weights[second..second + 4].copy_from_slice(&1.0_f32.to_le_bytes());
    let model = Model {
        vocab: [("play".into(), 0), ("##ing".into(), 1)].into(),
        weights,
    };
    let v = model.vector("PLAYING xyz");
    assert_eq!(&v[..2], &[1.0, 1.0]);
    assert_eq!(model.vector("playxyz"), [0.0; WIDTH]);
}

#[tokio::test]
#[ignore = "downloads the pinned public embedding model into a temporary directory"]
async fn real_install_and_semantic_search() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let dir = tempfile::tempdir().unwrap();
    install(dir.path()).await;
    let file = dir.path().join(DIRECTORY).join(WEIGHTS.name);
    let stamp = file.metadata().unwrap().modified().unwrap();
    install(dir.path()).await;
    assert_eq!(stamp, file.metadata().unwrap().modified().unwrap());
    let model = Model::installed(dir.path()).unwrap();
    let query = model.vector("automobile repair");
    let related = model.similarity(&query, "fixing a broken car");
    let other = model.similarity(&query, "baking chocolate cake");
    println!("related={related}, unrelated={other}");
    assert!(related > other && related > 0.0);
}
