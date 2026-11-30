//! Runtime configuration from environment variables.

#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub database_url: String,
    /// Path to reference.db built by hanabira-build-reference (read-only).
    pub reference_db: String,
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            host: std::env::var("HANABIRA_HOST").unwrap_or_else(|_| "0.0.0.0".into()),
            port: std::env::var("HANABIRA_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(8080),
            database_url: std::env::var("HANABIRA_DATABASE_URL")
                .unwrap_or_else(|_| "sqlite://hanabira.db".into()),
            reference_db: std::env::var("HANABIRA_REFERENCE_DB")
                .unwrap_or_else(|_| "reference.db".into()),
        }
    }

    pub fn listen_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}
