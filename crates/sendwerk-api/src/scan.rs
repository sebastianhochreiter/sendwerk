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

/// clamd refuses a stream longer than its `StreamMaxLength`, 25 MiB unless the
/// operator raised it. Files up to this size go through in one piece, which is
/// what lets the scanner see across what were chunk boundaries and unpack
/// archives. `SENDWERK_CLAMAV_STREAM_MAX` (bytes) follows a raised setting.
const DEFAULT_STREAM_MAX: u64 = 25 * 1024 * 1024;

/// For files above that size, each chunk is scanned together with this much of
/// the one before, so a signature that straddles a boundary is still seen.
const OVERLAP: usize = 1024 * 1024;

/// Per file, so a scanner that hangs ends the upload with an error instead of
/// holding the transfer for ever.
const FILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn stream_max() -> u64 {
    std::env::var("SENDWERK_CLAMAV_STREAM_MAX")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_STREAM_MAX)
}

/// Scans every file of a transfer, one at a time.
pub async fn scan_transfer(
    address: &str,
    store: &Arc<dyn ChunkStore>,
    transfer: &Transfer,
) -> Result<Verdict, ScanError> {
    scan_transfer_within(address, store, transfer, FILE_TIMEOUT).await
}

async fn scan_transfer_within(
    address: &str,
    store: &Arc<dyn ChunkStore>,
    transfer: &Transfer,
    timeout: std::time::Duration,
) -> Result<Verdict, ScanError> {
    let limit = stream_max();
    for file in transfer.files() {
        let verdict =
            tokio::time::timeout(timeout, scan_file(address, store, transfer, file, limit))
                .await
                .map_err(|_| ScanError::Unreachable("the scan timed out".into()))??;
        if let Verdict::Infected(name) = verdict {
            return Ok(Verdict::Infected(format!("{} in {}", name, file.name())));
        }
    }
    Ok(Verdict::Clean)
}

async fn scan_file(
    address: &str,
    store: &Arc<dyn ChunkStore>,
    transfer: &Transfer,
    file: &sendwerk_core::FileEntry,
    limit: u64,
) -> Result<Verdict, ScanError> {
    let chunk_of = |index| async move {
        store
            .get_chunk(transfer.id(), file.id(), index)
            .await
            .map_err(|error| ScanError::Unreachable(error.to_string()))
    };

    if file.size() <= limit {
        // One stream for the whole file, one chunk in memory at a time.
        let mut stream = Instream::open(address).await?;
        for index in 0..file.grid().chunk_count() {
            stream.send(&chunk_of(index).await?).await?;
        }
        return stream.finish().await;
    }

    let mut tail: Vec<u8> = Vec::new();
    for index in 0..file.grid().chunk_count() {
        let chunk = chunk_of(index).await?;
        let mut window = std::mem::take(&mut tail);
        window.extend_from_slice(&chunk);
        if let Verdict::Infected(name) = scan_bytes(address, &window).await? {
            return Ok(Verdict::Infected(name));
        }
        tail = chunk[chunk.len().saturating_sub(OVERLAP)..].to_vec();
    }
    Ok(Verdict::Clean)
}

/// One buffer through INSTREAM.
pub async fn scan_bytes(address: &str, data: &[u8]) -> Result<Verdict, ScanError> {
    let mut stream = Instream::open(address).await?;
    stream.send(data).await?;
    stream.finish().await
}

/// An open INSTREAM conversation: the command, any number of data pieces, and
/// the zero length that ends it.
struct Instream {
    stream: TcpStream,
}

impl Instream {
    async fn open(address: &str) -> Result<Self, ScanError> {
        let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address))
            .await
            .map_err(|_| ScanError::Unreachable("connecting timed out".into()))?
            .map_err(|error| ScanError::Unreachable(error.to_string()))?;
        stream
            .write_all(b"zINSTREAM\0")
            .await
            .map_err(|error| ScanError::Unreachable(error.to_string()))?;
        Ok(Self { stream })
    }

    async fn send(&mut self, data: &[u8]) -> Result<(), ScanError> {
        // Blocks of 64 KiB stay far below every clamd default.
        for block in data.chunks(64 * 1024) {
            let len = u32::try_from(block.len())
                .map_err(|_| ScanError::Unexpected("block too large".into()))?;
            self.stream
                .write_all(&len.to_be_bytes())
                .await
                .map_err(|error| ScanError::Unreachable(error.to_string()))?;
            self.stream
                .write_all(block)
                .await
                .map_err(|error| ScanError::Unreachable(error.to_string()))?;
        }
        Ok(())
    }

    async fn finish(mut self) -> Result<Verdict, ScanError> {
        self.stream
            .write_all(&0u32.to_be_bytes())
            .await
            .map_err(|error| ScanError::Unreachable(error.to_string()))?;
        self.stream
            .flush()
            .await
            .map_err(|error| ScanError::Unreachable(error.to_string()))?;

        let mut reply = Vec::new();
        let mut buffer = [0u8; 256];
        loop {
            let read = self
                .stream
                .read(&mut buffer)
                .await
                .map_err(|error| ScanError::Unreachable(error.to_string()))?;
            if read == 0 {
                break;
            }
            reply.extend_from_slice(&buffer[..read]);
            if reply.len() > MAX_REPLY || reply.contains(&0) {
                break;
            }
        }
        parse_reply(&String::from_utf8_lossy(&reply))
    }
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

    /// A scanner that counts connections and what each one received.
    async fn counting_scanner(answer: &'static str) -> (String, Arc<std::sync::Mutex<Vec<usize>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr").to_string();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let mut header = vec![0u8; 10];
                    socket.read_exact(&mut header).await.expect("command");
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
                    log.lock().expect("log").push(received);
                    socket.write_all(answer.as_bytes()).await.expect("reply");
                });
            }
        });
        (address, seen)
    }

    async fn stored_transfer(
        sizes: &[(u64, u64)],
    ) -> (Arc<dyn ChunkStore>, Transfer, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("sendwerk-scan-{}", uuid::Uuid::new_v4()));
        let store: Arc<dyn ChunkStore> = Arc::new(
            sendwerk_storage::FileSystemChunked::new(&root)
                .await
                .expect("store"),
        );
        let mut transfer = Transfer::new(
            sendwerk_core::Validity::default(),
            sendwerk_core::DownloadPolicy::new(0),
        );
        for (n, (size, chunk)) in sizes.iter().enumerate() {
            let id = transfer
                .add_file(format!("f{n}.bin"), *size, *chunk)
                .expect("file");
            let grid = transfer.file(id).expect("file").grid();
            for index in 0..grid.chunk_count() {
                let len = grid.chunk_len(index).expect("len") as usize;
                store
                    .put_chunk(transfer.id(), id, index, &vec![7u8; len])
                    .await
                    .expect("put");
            }
        }
        (store, transfer, root)
    }

    /// A file is one stream, not one per chunk: the scanner can then see across
    /// chunk boundaries and open archives.
    #[tokio::test]
    async fn a_file_goes_to_the_scanner_as_one_stream() {
        let (address, seen) = counting_scanner("stream: OK\0").await;
        let (store, transfer, root) = stored_transfer(&[(10_000, 4_000), (500, 500)]).await;
        let verdict = scan_transfer(&address, &store, &transfer)
            .await
            .expect("scan");
        assert_eq!(verdict, Verdict::Clean);
        let mut sizes = seen.lock().expect("log").clone();
        sizes.sort_unstable();
        assert_eq!(
            sizes,
            vec![500, 10_000],
            "one connection per file, every byte"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_infected_file_is_named() {
        let (address, _) = counting_scanner("stream: Eicar-Signature FOUND\0").await;
        let (store, transfer, root) = stored_transfer(&[(100, 40)]).await;
        let verdict = scan_transfer(&address, &store, &transfer)
            .await
            .expect("scan");
        assert_eq!(
            verdict,
            Verdict::Infected("Eicar-Signature in f0.bin".to_string())
        );
        std::fs::remove_dir_all(root).ok();
    }

    /// Above the stream limit the chunks go one by one, each with the end of the
    /// one before, so a signature on a boundary is still inside one window.
    #[tokio::test]
    async fn a_file_above_the_stream_limit_is_scanned_with_overlap() {
        let (address, seen) = counting_scanner("stream: OK\0").await;
        let (store, transfer, root) = stored_transfer(&[(3_000_000, 1_500_000)]).await;
        let file = transfer.files().first().expect("file");
        let verdict = scan_file(&address, &store, &transfer, file, 1_000_000)
            .await
            .expect("scan");
        assert_eq!(verdict, Verdict::Clean);
        let mut sizes = seen.lock().expect("log").clone();
        sizes.sort_unstable();
        // First window: the first chunk. Second: 1 MiB of the first plus the second.
        assert_eq!(sizes, vec![1_500_000, 1_048_576 + 1_500_000]);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_scanner_that_never_answers_is_an_error_not_a_hang() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr").to_string();
        tokio::spawn(async move {
            let _held = listener.accept().await;
            std::future::pending::<()>().await;
        });
        let (store, transfer, root) = stored_transfer(&[(10, 10)]).await;
        let started = std::time::Instant::now();
        let result = scan_transfer_within(
            &address,
            &store,
            &transfer,
            std::time::Duration::from_millis(200),
        )
        .await;
        assert!(
            matches!(result, Err(ScanError::Unreachable(_))),
            "{result:?}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        std::fs::remove_dir_all(root).ok();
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
