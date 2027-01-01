use super::*;

#[tokio::test]
async fn exact_limit_crlf_preserves_the_next_frame() {
    for mode in [Overflow::Stop, Overflow::Drain] {
        let mut input = BufReader::with_capacity(9, &b"exactly8\r\nnext\n"[..]);
        for expected in ["exactly8", "next"] {
            assert_eq!(
                read_line(&mut input, 8, mode).await.unwrap(),
                Some((expected.as_bytes().to_vec(), false))
            );
        }
        for mut line in [&b"exactly8\r"[..], b"exactly8X\n", b"exactly8\rX\n"] {
            assert_eq!(
                read_line(&mut line, 8, mode).await.unwrap(),
                Some((b"exactly8".to_vec(), true))
            );
        }
    }
}
