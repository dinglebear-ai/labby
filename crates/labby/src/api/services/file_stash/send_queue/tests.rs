use super::*;
use std::io::{Read as _, Write as _};

#[test]
fn unacknowledged_bytes_follow_what_the_peer_reads() {
    for bind in ["127.0.0.1:0", "[::1]:0"] {
        let Ok(listener) = std::net::TcpListener::bind(bind) else {
            continue; // no IPv6 on this host
        };
        let mut client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, peer) = listener.accept().unwrap();
        assert_eq!(unacknowledged_bytes(peer), Some(0), "{bind}");

        server.set_nonblocking(true).unwrap();
        let chunk = vec![0_u8; 64 * 1024];
        let mut sent = 0;
        // Loopback delivery is asynchronous: fill until it stays full.
        for _ in 0..5 {
            while let Ok(count) = server.write(&chunk) {
                sent += count;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let full = unacknowledged_bytes(peer).unwrap();
        assert!(full > 0 && full <= sent as u64, "{bind}: {full} of {sent}");

        client.read_exact(&mut vec![0_u8; sent]).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while unacknowledged_bytes(peer) != Some(0) {
            assert!(std::time::Instant::now() < deadline, "{bind}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[test]
fn unknown_peers_and_malformed_lines_have_no_queue() {
    assert_eq!(unacknowledged_bytes("192.0.2.1:9".parse().unwrap()), None);
    for line in [
        "",
        "  sl  local_address rem_address   st tx_queue rx_queue",
        "0: 0100007F:1F90 0100007F:0001",
        "0: 0100007F:1F90 0100007F:0001 01 zz:00",
    ] {
        assert_eq!(queued_for(line, "0100007F:0001"), None, "{line}");
    }
}
