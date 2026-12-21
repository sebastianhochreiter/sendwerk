use super::*;
use http_body_util::BodyExt;

#[tokio::test]
async fn storage_and_scanner_failures_do_not_masquerade_as_client_errors() {
    let errors = [
        (
            ApiError::Store(StoreError::S3 {
                status: 403,
                message: "private upstream details".into(),
            }),
            StatusCode::BAD_GATEWAY,
            "storage_unavailable",
        ),
        (
            ApiError::Store(StoreError::Io {
                path: "test".into(),
                source: std::io::Error::other("disk error"),
            }),
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage_error",
        ),
        (
            ApiError::Db(DbError::Backend("database unavailable".into())),
            StatusCode::INTERNAL_SERVER_ERROR,
            "database_error",
        ),
        (
            ApiError::ScanUnavailable("scanner timeout".into()),
            StatusCode::SERVICE_UNAVAILABLE,
            "scan_unavailable",
        ),
        (
            ApiError::Infected("test signature".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "infected",
        ),
        (
            ApiError::ArchiveTooLarge,
            StatusCode::PAYLOAD_TOO_LARGE,
            "archive_too_large",
        ),
        (
            ApiError::Transfer(TransferError::Chunk(ChunkError::ZeroChunkSize)),
            StatusCode::BAD_REQUEST,
            "invalid_chunk_grid",
        ),
        (
            ApiError::Transfer(TransferError::Chunk(ChunkError::IndexOutOfRange {
                index: 2,
                chunks: 1,
            })),
            StatusCode::BAD_REQUEST,
            "chunk_not_in_file",
        ),
    ];
    for (error, status, code) in errors {
        assert_eq!(error.status(), status);
        let response = error.into_response();
        assert_eq!(response.status(), status);
        let body: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(body["error"], code);
        assert!(!body["message"].as_str().unwrap().is_empty());
        if code == "storage_unavailable" {
            assert!(body["message"].as_str().unwrap().contains("403"));
            assert!(
                !body["message"]
                    .as_str()
                    .unwrap()
                    .contains("private upstream details")
            );
        }
    }
    let response = ApiError::TooManyRequests { retry: 17 }.into_response();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::RETRY_AFTER], "17");
    let body: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["retry_after"], 17);
}
