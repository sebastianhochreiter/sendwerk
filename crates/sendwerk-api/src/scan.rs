//! Virus scanning through ClamAV, spoken directly.
//!
//! ClamAV on the same machine listens on a TCP port and speaks a small protocol:
//! you send `zINSTREAM\0`, then the data as length-prefixed blocks, then a zero
//! length, and it answers with one line. No C library, no daemon in the image,
//! no second process to babysit: if `SENDWERK_CLAMAV_ADDR` is unset, nothing is
//! scanned and nothing breaks.
//!
//! The scan runs when an upload is completed, before the link is handed out, so
//! nobody ever downloads something that was already known to be infected.

use sendwerk_core::Transfer;
use sendwerk_storage::ChunkStore;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// How much of the answer we are willing to read. clamd sends one short line.
const MAX_REPLY: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Clean,
    Infected(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("the scanner could not be reached: {0}")]
    Unreachable(String),
    #[error("the scanner answered something we do not understand: {0}")]
    Unexpected(String),
}

/// Reads the clamd address from the environment. `None` switches scanning off.
#[must_use]
pub fn from_env() -> Option<String> {
    std::env::var("SENDWERK_CLAMAV_ADDR")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Sends every chunk of every file to the scanner, one file at a time.
pub async fn scan_transfer(
    address: &str,
    store: &Arc<dyn ChunkStore>,
    transfer: &Transfer,
) -> Result<Verdict, ScanError> {
    for file in transfer.files() {
        for index in 0..file.grid().chunk_count() {
            let chunk = store
                .get_chunk(transfer.id(), file.id(), index)
                .await
                .map_err(|error| ScanError::Unreachable(error.to_string()))?;
            if let Verdict::Infected(name) = scan_bytes(address, &chunk).await? {
                return Ok(Verdict::Infected(format!("{} in {}", name, file.name())));
            }
        }
    }
    Ok(Verdict::Clean)
}

/// One buffer through INSTREAM. Used per chunk so a huge file never has to fit
/// in memory twice.
pub async fn scan_bytes(address: &str, data: &[u8]) -> Result<Verdict, ScanError> {
    let mut stream = TcpStream::connect(address)
        .await
        .map_err(|error| ScanError::Unreachable(error.to_string()))?;

    stream
        .write_all(b"zINSTREAM\0")
        .await
        .map_err(|error| ScanError::Unreachable(error.to_string()))?;

    // clamd accepts blocks up to its StreamMaxLength. 64 KiB per block keeps us
    // far below every default and costs nothing.
    for block in data.chunks(64 * 1024) {
        let len = u32::try_from(block.len())
            .map_err(|_| ScanError::Unexpected("block too large".into()))?;
        stream
            .write_all(&len.to_be_bytes())
            .await
            .map_err(|error| ScanError::Unreachable(error.to_string()))?;
        stream
            .write_all(block)
            .await
            .map_err(|error| ScanError::Unreachable(error.to_string()))?;
    }
    stream
        .write_all(&0u32.to_be_bytes())
        .await
        .map_err(|error| ScanError::Unreachable(error.to_string()))?;
    stream
        .flush()
        .await
        .map_err(|error| ScanError::Unreachable(error.to_string()))?;

    let mut reply = Vec::new();
    let mut buffer = [0u8; 256];
    loop {
        let read = stream
            .read(&mut buffer)
            .await
            .map_err(|error| ScanError::Unreachable(error.to_string()))?;
        if read == 0 {
            break;
        }
        reply.extend_from_slice(&buffer[..read]);
        if reply.len() > MAX_REPLY {
            break;
        }
        if reply.contains(&0) {
            break;
        }
    }
    parse_reply(&String::from_utf8_lossy(&reply))
}

/// `stream: OK` is clean, `stream: <signature> FOUND` is not, everything else is
/// a scanner that is not answering the way it should.
fn parse_reply(reply: &str) -> Result<Verdict, ScanError> {
    let line = reply.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    let Some(rest) = line.strip_prefix("stream: ") else {
        return Err(ScanError::Unexpected(line.chars().take(80).collect()));
    };
    if rest == "OK" {
        return Ok(Verdict::Clean);
    }
    match rest.strip_suffix(" FOUND") {
        Some(signature) => Ok(Verdict::Infected(signature.trim().to_string())),
        None => Err(ScanError::Unexpected(rest.chars().take(80).collect())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Ein winziger clamd, der genau das Protokoll spricht, das wir senden.
    async fn fake_scanner(answer: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr").to_string();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut header = vec![0u8; 10];
            socket.read_exact(&mut header).await.expect("command");
            assert_eq!(&header, b"zINSTREAM\0", "the scanner speaks INSTREAM");

            let mut received = 0usize;
            loop {
                let mut len = [0u8; 4];
                socket.read_exact(&mut len).await.expect("length");
                let len = u32::from_be_bytes(len) as usize;
                if len == 0 {
                    break;
                }
                let mut block = vec![0u8; len];
                socket.read_exact(&mut block).await.expect("block");
                received += len;
            }
            assert!(received > 0, "some bytes arrived");
            socket.write_all(answer.as_bytes()).await.expect("reply");
        });
        address
    }

    #[tokio::test]
    async fn a_clean_answer_is_clean() {
        let address = fake_scanner("stream: OK\0").await;
        assert_eq!(
            scan_bytes(&address, b"harmlos").await.expect("scan"),
            Verdict::Clean
        );
    }

    #[tokio::test]
    async fn a_found_answer_names_the_signature() {
        let address = fake_scanner("stream: Eicar-Signature FOUND\0").await;
        assert_eq!(
            scan_bytes(&address, b"boese").await.expect("scan"),
            Verdict::Infected("Eicar-Signature".to_string())
        );
    }

    #[tokio::test]
    async fn a_broken_answer_is_an_error_and_not_a_pass() {
        let address = fake_scanner("was auch immer\0").await;
        assert!(matches!(
            scan_bytes(&address, b"x").await,
            Err(ScanError::Unexpected(_))
        ));
    }

    #[test]
    fn parsing_is_strict_about_the_shape() {
        assert_eq!(parse_reply("stream: OK\0").ok(), Some(Verdict::Clean));
        assert_eq!(
            parse_reply("stream: Win.Test.EICAR FOUND\0").ok(),
            Some(Verdict::Infected("Win.Test.EICAR".into()))
        );
        assert!(parse_reply("INSTREAM size limit exceeded. ERROR\0").is_err());
    }
}
