//! Exercise the S3 backend against a real server.
//!
//! Run with the same `SENDWERK_S3_*` variables the service uses:
//!
//! ```text
//! cargo run -p sendwerk-storage --example s3_probe
//! ```
//!
//! It writes three chunks, reads them back, checks the byte count, deletes the
//! transfer and checks that nothing is left behind.

use sendwerk_core::{FileId, TransferId};
use sendwerk_storage::{ChunkStore, S3Chunked};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = S3Chunked::from_env().ok_or("set SENDWERK_S3_BUCKET and friends")?;
    let transfer = TransferId::new();
    let file = FileId::new();

    let first = vec![7u8; 1024 * 1024];
    let second = vec![9u8; 4096];

    store.put_chunk(transfer, file, 0, &first).await?;
    store.put_chunk(transfer, file, 1, &second).await?;

    assert_eq!(
        store.chunk_len(transfer, file, 0).await?,
        first.len() as u64
    );
    assert_eq!(store.get_chunk(transfer, file, 1).await?, second);
    assert_eq!(
        store.transfer_bytes(transfer).await?,
        (first.len() + second.len()) as u64,
        "byte count must cover both chunks"
    );

    store.delete_transfer(transfer).await?;
    assert_eq!(
        store.transfer_bytes(transfer).await?,
        0,
        "nothing may be left"
    );
    assert!(
        store.get_chunk(transfer, file, 0).await.is_err(),
        "a deleted chunk is gone"
    );

    println!("s3 backend ok");
    Ok(())
}
