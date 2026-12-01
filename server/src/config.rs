//! Runtime configuration from environment variables.

use std::path::PathBuf;

/// Default listen port; also used by the `healthcheck` subcommand.
pub const DEFAULT_PORT: u16 = 8080;

#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub database_url: String,
    /// Path to reference.db built by hanabira-build-reference (read-only).
    pub reference_db: String,
    /// Next.js static export (`frontend-next/out`) served for non-API routes.
    pub static_dir: PathBuf,
    /// Audio root: `/audio/*` is served from here.
    pub audio_dir: PathBuf,
    /// d-api `/d-api/v1/audio/:filename` dir; defaults to `<audio_dir>/jitendex_audio`.
    pub jitendex_audio_dir: PathBuf,
    /// Optional HTTP Basic auth password (any username). Never logged.
    pub password: Option<String>,
}

fn nonempty(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

pub fn port_from_env() -> u16 {
    nonempty("HANABIRA_PORT")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

impl Config {
    pub fn from_env() -> Self {
        let audio_dir =
            PathBuf::from(nonempty("HANABIRA_AUDIO_DIR").unwrap_or_else(|| "/data/audio".into()));
        let jitendex_audio_dir = nonempty("HANABIRA_JITENDEX_AUDIO_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| audio_dir.join("jitendex_audio"));
        Self {
            host: std::env::var("HANABIRA_HOST").unwrap_or_else(|_| "0.0.0.0".into()),
            port: port_from_env(),
            database_url: std::env::var("HANABIRA_DATABASE_URL")
                .unwrap_or_else(|_| "sqlite://hanabira.db".into()),
            reference_db: std::env::var("HANABIRA_REFERENCE_DB")
                .unwrap_or_else(|_| "reference.db".into()),
            static_dir: PathBuf::from(
                nonempty("HANABIRA_STATIC_DIR").unwrap_or_else(|| "/app/static".into()),
            ),
            audio_dir,
            jitendex_audio_dir,
            password: nonempty("HANABIRA_PASSWORD"),
        }
    }

    pub fn listen_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

// Manual Debug so the password can never reach a log line.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database_url", &self.database_url)
            .field("reference_db", &self.reference_db)
            .field("static_dir", &self.static_dir)
            .field("audio_dir", &self.audio_dir)
            .field("jitendex_audio_dir", &self.jitendex_audio_dir)
            .field("password", &self.password.as_ref().map(|_| "<set>"))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_password() {
        let c = Config {
            host: "h".into(),
            port: 1,
            database_url: "d".into(),
            reference_db: "r".into(),
            static_dir: "s".into(),
            audio_dir: "a".into(),
            jitendex_audio_dir: "a/j".into(),
            password: Some("hunter2-secret".into()),
        };
        let s = format!("{c:?}");
        assert!(!s.contains("hunter2-secret"));
        assert!(s.contains("<set>"));
    }
}
