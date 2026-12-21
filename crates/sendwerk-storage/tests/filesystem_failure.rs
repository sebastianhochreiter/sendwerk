use sendwerk_core::{FileId, TransferId};
use sendwerk_storage::{ChunkStore, FileSystemChunked, StoreError};

#[tokio::test]
async fn a_broken_directory_is_not_mistaken_for_a_missing_chunk() {
    let root =
        std::env::temp_dir().join(format!("sendwerk-storage-failure-{}", uuid::Uuid::new_v4()));
    let store = FileSystemChunked::new(&root).await.unwrap();
    let transfer = TransferId::new();
    let file = FileId::new();
    assert!(
        matches!(store.chunk_len(transfer,file,1).await,Err(StoreError::NotFound{file_id,index:1}) if file_id==file)
    );
    let transfer_path = root.join(transfer.to_string());
    tokio::fs::write(&transfer_path, b"not a directory")
        .await
        .unwrap();
    assert!(matches!(
        store.put_chunk(transfer, file, 1, b"data").await,
        Err(StoreError::Io { .. })
    ));
    assert!(matches!(
        store.get_chunk(transfer, file, 1).await,
        Err(StoreError::Io { .. })
    ));
    assert!(matches!(
        store.chunk_len(transfer, file, 1).await,
        Err(StoreError::Io { .. })
    ));
    assert!(matches!(
        store.transfer_bytes(transfer).await,
        Err(StoreError::Io { .. })
    ));
    assert!(matches!(
        store.delete_transfer(transfer).await,
        Err(StoreError::Io { .. })
    ));
    assert!(FileSystemChunked::new(&transfer_path).await.is_err());
    tokio::fs::remove_dir_all(&root).await.unwrap();
}
#[tokio::test]
async fn byte_accounting_ignores_objects_outside_the_file_chunk_level() {
    let root =
        std::env::temp_dir().join(format!("sendwerk-storage-account-{}", uuid::Uuid::new_v4()));
    let store = FileSystemChunked::new(&root).await.unwrap();
    let transfer = TransferId::new();
    let file = FileId::new();
    store.put_chunk(transfer, file, 0, b"abc").await.unwrap();
    let transfer_path = root.join(transfer.to_string());
    tokio::fs::write(transfer_path.join("stray"), b"ignored")
        .await
        .unwrap();
    tokio::fs::create_dir(transfer_path.join(file.to_string()).join("nested"))
        .await
        .unwrap();
    assert_eq!(store.transfer_bytes(transfer).await.unwrap(), 3);
    tokio::fs::remove_dir_all(&root).await.unwrap();
}
