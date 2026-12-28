use std::str::FromStr;

use sap_store::Store;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool, Row};

#[tokio::test]
async fn concurrent_connect_applies_migrations_once() {
    let base_url = std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
    let admin = PgPool::connect(&base_url)
        .await
        .expect("connect to admin database");
    let database = format!("sap_migrations_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .expect("create temporary database");
    let database_url = PgConnectOptions::from_str(&base_url)
        .expect("parse test database url")
        .database(&database)
        .to_url_lossy()
        .to_string();

    let mut connections = Vec::new();
    for _ in 0..4 {
        let url = database_url.clone();
        connections.push(tokio::spawn(async move {
            Store::connect(&url)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        }));
    }
    for connection in connections {
        connection
            .await
            .expect("migration task")
            .expect("concurrent migrations should succeed");
    }

    let verify = PgPool::connect(&database_url)
        .await
        .expect("connect to migrated database");
    let row = sqlx::query(
        "SELECT (SELECT count(*) FROM _sqlx_migrations WHERE success), \
                to_regclass('public.recordings') IS NOT NULL",
    )
    .fetch_one(&verify)
    .await
    .expect("inspect migrations");
    let applied: i64 = row.get(0);
    let has_recordings: bool = row.get(1);
    assert!(applied > 0, "expected applied migrations");
    assert!(has_recordings, "expected migrated schema");
    verify.close().await;
    drop(admin);

    let admin = PgPool::connect(&base_url)
        .await
        .expect("reconnect to admin database");
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE {database} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .expect("drop temporary database");
    admin.close().await;
}
