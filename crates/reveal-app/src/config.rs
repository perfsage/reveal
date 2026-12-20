//! Runtime settings from the environment (and an optional `.env` file).

use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("PERFSAGE_SECRET must be set to a non-default value in .env or environment")]
    MissingSecret,
    #[error("invalid value {value:?} for {key}: {reason}")]
    Invalid { key: &'static str, value: String, reason: String },
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub debug: bool,
    /// SQLAlchemy-style (`sqlite:///./data/perfsage.db`) or a plain path.
    pub database_url: String,
    pub data_dir: PathBuf,
    pub secret: String,
    pub max_upload_bytes: u64,
    pub host: String,
    pub port: u16,
    /// Chrome/Chromium executable for PDF export (`CHROME_BIN`); searched for when unset.
    pub chrome_bin: Option<PathBuf>,
}

pub const DEFAULT_MAX_UPLOAD: u64 = 64 << 30;

impl Settings {
    /// Reads `.env` (without overriding real variables) and the process environment.
    pub fn from_env() -> Result<Settings, ConfigError> {
        let mut vars: HashMap<String, String> = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(".env") {
            vars.extend(parse_dotenv(&text));
        }
        vars.extend(std::env::vars());
        Settings::from_map(&vars)
    }

    pub fn from_map(vars: &HashMap<String, String>) -> Result<Settings, ConfigError> {
        let get = |k: &str| vars.get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let secret = get("PERFSAGE_SECRET").unwrap_or_default();
        if secret.is_empty() || secret == "change-me-in-production" {
            return Err(ConfigError::MissingSecret);
        }
        let num = |key: &'static str, default: u64| -> Result<u64, ConfigError> {
            match get(key) {
                None => Ok(default),
                Some(v) => v.parse().map_err(|e: std::num::ParseIntError| ConfigError::Invalid {
                    key,
                    value: v.clone(),
                    reason: e.to_string(),
                }),
            }
        };
        let port = num("PORT", 8000)?;
        let port = u16::try_from(port).map_err(|_| ConfigError::Invalid {
            key: "PORT",
            value: port.to_string(),
            reason: "must be at most 65535".into(),
        })?;
        Ok(Settings {
            debug: matches!(get("DEBUG").as_deref(), Some("1" | "true" | "True" | "TRUE")),
            database_url: get("DATABASE_URL").unwrap_or_else(|| "sqlite:///./data/perfsage.db".into()),
            data_dir: PathBuf::from(get("DATA_DIR").unwrap_or_else(|| "data".into())),
            secret,
            max_upload_bytes: num("MAX_UPLOAD_BYTES", DEFAULT_MAX_UPLOAD)?,
            host: get("HOST").unwrap_or_else(|| "0.0.0.0".into()),
            port,
            chrome_bin: get("CHROME_BIN").map(PathBuf::from),
        })
    }

    /// Filesystem path of the SQLite database.
    pub fn database_path(&self) -> PathBuf {
        database_path_from_url(&self.database_url)
    }
}

/// `sqlite:///./x.db` (relative), `sqlite:////tmp/x.db` (absolute) or a plain path.
pub fn database_path_from_url(url: &str) -> PathBuf {
    match url.strip_prefix("sqlite://") {
        Some(rest) => PathBuf::from(rest.strip_prefix('/').unwrap_or(rest)),
        None => PathBuf::from(url),
    }
}

fn parse_dotenv(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
            Some((k.trim().to_string(), v.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn secret_is_mandatory_and_must_not_be_the_placeholder() {
        assert!(matches!(Settings::from_map(&vars(&[])), Err(ConfigError::MissingSecret)));
        let placeholder = vars(&[("PERFSAGE_SECRET", "change-me-in-production")]);
        assert!(matches!(Settings::from_map(&placeholder), Err(ConfigError::MissingSecret)));
    }

    #[test]
    fn defaults_and_overrides() {
        let s = Settings::from_map(&vars(&[("PERFSAGE_SECRET", "s"), ("PORT", "9001")])).unwrap();
        assert_eq!(s.port, 9001);
        assert_eq!(s.max_upload_bytes, DEFAULT_MAX_UPLOAD);
        assert_eq!(s.database_path(), PathBuf::from("./data/perfsage.db"));
        let e = Settings::from_map(&vars(&[("PERFSAGE_SECRET", "s"), ("PORT", "99999")])).unwrap_err();
        assert!(e.to_string().contains("99999"), "{e}");
    }

    #[test]
    fn sqlalchemy_urls_map_to_paths() {
        let mk = |u: &str| {
            Settings::from_map(&vars(&[("PERFSAGE_SECRET", "s"), ("DATABASE_URL", u)]))
                .unwrap()
                .database_path()
        };
        assert_eq!(mk("sqlite:////tmp/x.db"), PathBuf::from("/tmp/x.db"));
        assert_eq!(mk("sqlite:///./d/x.db"), PathBuf::from("./d/x.db"));
        assert_eq!(mk("/var/data/x.db"), PathBuf::from("/var/data/x.db"));
    }

    #[test]
    fn dotenv_lines_are_parsed() {
        let m = parse_dotenv("# c\nA=1\nB = \"two\"\n\nBAD\n");
        assert_eq!(m.get("A").map(String::as_str), Some("1"));
        assert_eq!(m.get("B").map(String::as_str), Some("two"));
        assert_eq!(m.len(), 2);
    }
}
