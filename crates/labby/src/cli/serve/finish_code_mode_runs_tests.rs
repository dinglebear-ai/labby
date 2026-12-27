use super::*;

#[tokio::test(start_paused = true)]
async fn scripts_may_finish_until_the_stop_and_are_then_cut() {
    let started = tokio::time::Instant::now();
    let sleep = |seconds| tokio::time::sleep(Duration::from_secs(seconds));
    finish_code_mode_runs(sleep(20), sleep(30)).await;
    assert_eq!(started.elapsed().as_secs(), 20);

    let started = tokio::time::Instant::now();
    finish_code_mode_runs(std::future::pending(), sleep(30)).await;
    assert_eq!(started.elapsed().as_secs(), 31);
}
