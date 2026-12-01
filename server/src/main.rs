mod config;
mod d_api;
mod e_api;
mod f_api;
mod web;

use axum::{extract::State, routing::get, Json, Router};
use serde::Serialize;
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
    db: bool,
}

async fn health(State(pool): State<SqlitePool>) -> Json<Health> {
    let db = sqlx::query("SELECT 1").execute(&pool).await.is_ok();
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        db,
    })
}

/// API routes only (tests); `app()` adds the UI, audio and auth layers.
#[cfg(test)]
fn api(pool: SqlitePool, ref_pool: SqlitePool) -> Router {
    api_with(
        pool,
        ref_pool,
        d_api::AiConfig::from_env(),
        std::path::PathBuf::from("/nonexistent/jitendex_audio"),
    )
}

fn app(pool: SqlitePool, ref_pool: SqlitePool, config: &config::Config) -> Router {
    let api = api_with(
        pool,
        ref_pool,
        d_api::AiConfig::from_env(),
        config.jitendex_audio_dir.clone(),
    );
    let ui = web::with_ui(api, &config.static_dir, &config.audio_dir);
    web::with_auth(ui, config.password.as_deref())
}

fn api_with(
    pool: SqlitePool,
    ref_pool: SqlitePool,
    ai: d_api::AiConfig,
    jitendex_audio_dir: std::path::PathBuf,
) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .with_state(pool.clone())
        .merge(e_api::router(e_api::EApiState {
            pool: ref_pool.clone(),
        }))
        .merge(d_api::router(d_api::DApiState::new(
            pool.clone(),
            ref_pool.clone(),
            ai,
            jitendex_audio_dir,
        )))
        .merge(f_api::router(f_api::FApiState { pool, ref_pool }))
}

fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("healthcheck") => {
            let ok = web::healthcheck(config::port_from_env(), std::time::Duration::from_secs(3));
            std::process::exit(if ok { 0 } else { 1 });
        }
        Some("--version" | "-V") => {
            println!("hanabira-server {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(other) => {
            eprintln!(
                "usage: hanabira-server [healthcheck | --version]\nunknown argument: {other}"
            );
            std::process::exit(2);
        }
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve())
}

async fn serve() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "hanabira_server=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let config = config::Config::from_env();
    tracing::info!(?config, "starting hanabira-server");

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(
            config
                .database_url
                .parse::<sqlx::sqlite::SqliteConnectOptions>()?
                .create_if_missing(true),
        )
        .await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    tracing::info!("migrations applied");

    // reference.db is a built artifact (hanabira-build-reference) — read-only.
    let ref_pool = SqlitePoolOptions::new()
        .max_connections(10)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&config.reference_db)
                .read_only(true)
                // never changes at runtime; skips locking and -shm/-journal files
                .immutable(true),
        )
        .await?;
    tracing::info!(path = %config.reference_db, "reference.db open (read-only)");

    // Load both embedded tokenizer dictionaries before accepting requests.
    let t0 = std::time::Instant::now();
    tokio::task::spawn_blocking(d_api::tokenizers).await?;
    tracing::info!(ms = t0.elapsed().as_millis() as u64, "tokenizers loaded");

    let listener = tokio::net::TcpListener::bind(config.listen_addr()).await?;
    tracing::info!(addr = %config.listen_addr(), "listening");
    axum::serve(listener, app(pool, ref_pool, &config)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_ok() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let ref_pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let resp = api(pool, ref_pool)
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
