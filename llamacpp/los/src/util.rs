// Shared utilities: the one log line and the one drain loop that both the
// control API (api.rs) and the request path (proxy.rs) need. They were
// duplicated verbatim -- same constants, same loop, same comment -- and the
// only difference was the stream type (UnixStream vs TcpStream).

use std::io::Read;
use std::time::Duration;

/// How much of a refused request is drained before closing: enough to let
/// the client finish its write, bounded so a flood cannot tie the thread up.
pub const DRAIN_CAP: usize = 1024 * 1024;

/// A short deadline for the drain read: a client that stopped sending is
/// done, not waiting.
pub const DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// The daemon's journal line. Both the daemon and the request path log
/// through this; one definition so the output shape never drifts.
pub fn log(line: &str) {
    println!("{line}");
}

/// Drain what is left on a connection after a refusal, so the close is clean
/// and the answer arrives. A socket closed with unread bytes in the receive
/// queue makes the kernel send a RST instead of a FIN, and the client reads
/// the RST as a dead router instead of the refusal.
///
/// The caller must set a short read timeout on the inner stream before
/// calling this (see DRAIN_TIMEOUT); a dead client would otherwise block the
/// thread for the full read timeout.
pub fn drain_rest<R: Read>(reader: &mut R) {
    let mut sink = [0u8; 8192];
    let mut total = 0usize;
    while total < DRAIN_CAP {
        match reader.read(&mut sink) {
            // EOF, or the deadline (a client that stopped sending): done.
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
}
