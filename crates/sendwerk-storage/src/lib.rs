//! Chunk storage.
//!
//! The trait is deliberately small: a transfer is a directory, a file is a
//! directory inside it, and every chunk is one file. That is the same shape as
//! FileSender's `StorageFilesystemChunked` and it is what makes a later S3
//! backend a drop in replacement, because the keys are just paths.

mod s3;
pub use s3::{S3Chunked, S3Config};

use async_trait::async_trait;
use sendwerk_core::{FileId, TransferId};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("chunk {index} of file {file_id} does not exist")]
    NotFound { file_id: FileId, index: u64 },
    #[error("object storage answered {status}: {message}")]
    S3 { status: u16, message: String },
}

fn io(path: &Path, source: std::io::Error) -> StoreError {
    StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[async_trait]
pub trait ChunkStore: Send + Sync {
    async fn put_chunk(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
        data: &[u8],
    ) -> Result<(), StoreError>;

    async fn get_chunk(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
    ) -> Result<Vec<u8>, StoreError>;

    async fn chunk_len(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
    ) -> Result<u64, StoreError>;

    async fn delete_transfer(&self, transfer: TransferId) -> Result<(), StoreError>;

    async fn transfer_bytes(&self, transfer: TransferId) -> Result<u64, StoreError>;
}

/// Chunks on the local filesystem.
///
/// Layout: `<root>/<transfer>/<file>/chunk-<index>`. Writes go to a temporary
/// name in the same directory and are renamed into place, so a reader never
/// sees a half written chunk and a crash leaves no truncated file behind.
#[derive(Debug, Clone)]
pub struct FileSystemChunked {
    root: PathBuf,
}

impl FileSystemChunked {
    pub async fn new(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        tokio::fs::create_dir_all(&root)
            .await
            .map_err(|e| io(&root, e))?;
        Ok(Self { root })
    }

    fn transfer_dir(&self, transfer: TransferId) -> PathBuf {
        self.root.join(transfer.to_string())
    }

    fn file_dir(&self, transfer: TransferId, file: FileId) -> PathBuf {
        self.transfer_dir(transfer).join(file.to_string())
    }

    fn chunk_path(&self, transfer: TransferId, file: FileId, index: u64) -> PathBuf {
        self.file_dir(transfer, file)
            .join(format!("chunk-{index:08}"))
    }
}

#[async_trait]
impl ChunkStore for FileSystemChunked {
    async fn put_chunk(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
        data: &[u8],
    ) -> Result<(), StoreError> {
        let dir = self.file_dir(transfer, file);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| io(&dir, e))?;

        let target = self.chunk_path(transfer, file, index);
        let temporary = dir.join(format!(".incoming-{}", uuid::Uuid::new_v4()));
        tokio::fs::write(&temporary, data)
            .await
            .map_err(|e| io(&temporary, e))?;
        tokio::fs::rename(&temporary, &target)
            .await
            .map_err(|e| io(&target, e))?;
        Ok(())
    }

    async fn get_chunk(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
    ) -> Result<Vec<u8>, StoreError> {
        let path = self.chunk_path(transfer, file, index);
        match tokio::fs::read(&path).await {
            Ok(data) => Ok(data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(StoreError::NotFound {
                file_id: file,
                index,
            }),
            Err(e) => Err(io(&path, e)),
        }
    }

    async fn chunk_len(
        &self,
        transfer: TransferId,
        file: FileId,
        index: u64,
    ) -> Result<u64, StoreError> {
        let path = self.chunk_path(transfer, file, index);
        match tokio::fs::metadata(&path).await {
            Ok(meta) => Ok(meta.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(StoreError::NotFound {
                file_id: file,
                index,
            }),
            Err(e) => Err(io(&path, e)),
        }
    }

    async fn delete_transfer(&self, transfer: TransferId) -> Result<(), StoreError> {
        let dir = self.transfer_dir(transfer);
        match tokio::fs::remove_dir_all(&dir).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io(&dir, e)),
        }
    }

    async fn transfer_bytes(&self, transfer: TransferId) -> Result<u64, StoreError> {
        let dir = self.transfer_dir(transfer);
        let mut total = 0_u64;
        let mut files = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(io(&dir, e)),
        };

        while let Some(entry) = files.next_entry().await.map_err(|e| io(&dir, e))? {
            let file_dir = entry.path();
            if !file_dir.is_dir() {
                continue;
            }
            let mut chunks = tokio::fs::read_dir(&file_dir)
                .await
                .map_err(|e| io(&file_dir, e))?;
            while let Some(chunk) = chunks.next_entry().await.map_err(|e| io(&file_dir, e))? {
                if let Ok(meta) = chunk.metadata().await
                    && meta.is_file()
                {
                    total += meta.len();
                }
            }
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> (FileSystemChunked, PathBuf) {
        let root = std::env::temp_dir().join(format!("sendwerk-store-{}", uuid::Uuid::new_v4()));
        let store = FileSystemChunked::new(&root).await.expect("store");
        (store, root)
    }

    #[tokio::test]
    async fn chunks_round_trip() {
        let (store, root) = store().await;
        let transfer = TransferId::new();
        let file = FileId::new();

        store
            .put_chunk(transfer, file, 0, b"hello ")
            .await
            .expect("put 0");
        store
            .put_chunk(transfer, file, 1, b"world")
            .await
            .expect("put 1");

        assert_eq!(
            store.get_chunk(transfer, file, 0).await.expect("get 0"),
            b"hello "
        );
        assert_eq!(
            store.get_chunk(transfer, file, 1).await.expect("get 1"),
            b"world"
        );
        assert_eq!(store.chunk_len(transfer, file, 1).await.expect("len"), 5);
        assert_eq!(store.transfer_bytes(transfer).await.expect("bytes"), 11);

        tokio::fs::remove_dir_all(&root).await.ok();
    }

    #[tokio::test]
    async fn a_missing_chunk_is_reported_as_missing() {
        let (store, root) = store().await;
        let transfer = TransferId::new();
        let file = FileId::new();
        assert!(matches!(
            store.get_chunk(transfer, file, 7).await,
            Err(StoreError::NotFound { index: 7, .. })
        ));
        tokio::fs::remove_dir_all(&root).await.ok();
    }

    #[tokio::test]
    async fn overwriting_a_chunk_leaves_no_temporary_files_behind() {
        let (store, root) = store().await;
        let transfer = TransferId::new();
        let file = FileId::new();

        store
            .put_chunk(transfer, file, 0, b"first")
            .await
            .expect("first");
        store
            .put_chunk(transfer, file, 0, b"second")
            .await
            .expect("second");

        assert_eq!(
            store.get_chunk(transfer, file, 0).await.expect("get"),
            b"second"
        );

        let mut entries =
            tokio::fs::read_dir(root.join(transfer.to_string()).join(file.to_string()))
                .await
                .expect("dir");
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.expect("entry") {
            names.push(entry.file_name().to_string_lossy().to_string());
        }
        assert_eq!(names, vec!["chunk-00000000".to_string()]);

        tokio::fs::remove_dir_all(&root).await.ok();
    }

    #[tokio::test]
    async fn deleting_a_transfer_removes_its_bytes() {
        let (store, root) = store().await;
        let transfer = TransferId::new();
        let file = FileId::new();
        store
            .put_chunk(transfer, file, 0, b"data")
            .await
            .expect("put");

        store.delete_transfer(transfer).await.expect("delete");
        assert_eq!(store.transfer_bytes(transfer).await.expect("bytes"), 0);

        tokio::fs::remove_dir_all(&root).await.ok();
    }

    #[tokio::test]
    async fn deleting_an_unknown_transfer_is_not_an_error() {
        let (store, root) = store().await;
        store
            .delete_transfer(TransferId::new())
            .await
            .expect("delete is idempotent");
        tokio::fs::remove_dir_all(&root).await.ok();
    }
}
