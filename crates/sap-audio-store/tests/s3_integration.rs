#![cfg(feature = "s3")]

use sap_audio_store::{AudioStore, AudioStoreError, S3AudioStore, S3Credentials};
use tokio::io::AsyncReadExt;

fn store() -> Option<S3AudioStore> {
    let endpoint = std::env::var("TEST_S3_ENDPOINT").ok()?;
    let bucket = std::env::var("TEST_S3_BUCKET").unwrap_or_else(|_| "my-bucket".into());
    let region = std::env::var("TEST_S3_REGION").unwrap_or_else(|_| "us-east-1".into());
    let access = std::env::var("TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "admin".into());
    let secret = std::env::var("TEST_S3_SECRET_KEY").unwrap_or_else(|_| "secret".into());
    Some(
        S3AudioStore::new(endpoint, bucket, region, S3Credentials::new(access, secret))
            .expect("construct S3 store"),
    )
}

#[tokio::test]
async fn s3_roundtrip_streams_small_and_multipart_objects() {
    let Some(store) = store() else {
        assert_ne!(
            std::env::var("REQUIRE_S3_TESTS").as_deref(),
            Ok("1"),
            "TEST_S3_ENDPOINT is required when REQUIRE_S3_TESTS=1"
        );
        return;
    };
    let prefix = format!("sap-tests/{}", uuid::Uuid::new_v4());
    for size in [17_usize, 9 * 1024 * 1024] {
        let key = format!("{prefix}/{size}.opus");
        let data: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
        let mut reader: &[u8] = &data;
        let metadata = store.put(&key, &mut reader).await.expect("put");
        assert_eq!(metadata.size, data.len() as u64);
        assert_eq!(
            store.head(&key).await.expect("head").size,
            data.len() as u64
        );
        assert!(
            store
                .signed_get_url(&key)
                .await
                .expect("signed url")
                .is_some()
        );

        let mut stream = store.get(&key).await.expect("get");
        let mut roundtrip = Vec::new();
        stream.read_to_end(&mut roundtrip).await.expect("read");
        assert_eq!(roundtrip, data);

        store.delete(&key).await.expect("delete");
        assert!(matches!(
            store.head(&key).await,
            Err(AudioStoreError::NotFound(_))
        ));
    }
}
