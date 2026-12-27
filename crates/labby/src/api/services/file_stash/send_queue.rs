//! How much of a response its client has yet to acknowledge.

use std::net::SocketAddr;

/// Bytes the kernel still holds for TCP connections to `peer`: written but
/// not acknowledged. `None` when the platform or its socket table cannot tell.
///
/// Reads the socket table, so call it from a blocking context.
#[cfg(target_os = "linux")]
pub(super) fn unacknowledged_bytes(peer: SocketAddr) -> Option<u64> {
    use std::io::BufRead as _;

    let table = match peer {
        SocketAddr::V4(_) => "/proc/self/net/tcp",
        SocketAddr::V6(_) => "/proc/self/net/tcp6",
    };
    let wanted = table_address(peer);
    std::io::BufReader::new(std::fs::File::open(table).ok()?)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| queued_for(&line, &wanted))
        // One peer port may reach several local addresses.
        .reduce(u64::saturating_add)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn unacknowledged_bytes(_peer: SocketAddr) -> Option<u64> {
    None
}

/// `peer` as the socket table spells it: each 32-bit word of the address in
/// host byte order, then the port.
#[cfg(target_os = "linux")]
fn table_address(peer: SocketAddr) -> String {
    use std::fmt::Write as _;

    let octets = match peer {
        SocketAddr::V4(peer) => peer.ip().octets().to_vec(),
        SocketAddr::V6(peer) => peer.ip().octets().to_vec(),
    };
    let mut address = String::with_capacity(37);
    for word in octets.as_chunks::<4>().0 {
        let _infallible = write!(address, "{:08X}", u32::from_ne_bytes(*word));
    }
    let _infallible = write!(address, ":{:04X}", peer.port());
    address
}

/// The send queue of a table line whose remote address is `wanted`.
#[cfg(target_os = "linux")]
fn queued_for(line: &str, wanted: &str) -> Option<u64> {
    // sl local_address rem_address st tx_queue:rx_queue ...
    let mut fields = line.split_ascii_whitespace().skip(2);
    if fields.next()? != wanted {
        return None;
    }
    let (queued, _) = fields.nth(1)?.split_once(':')?;
    u64::from_str_radix(queued, 16).ok()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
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
}
