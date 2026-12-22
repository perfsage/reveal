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
    /// Enables the `/login` form (`PERFSAGE_ADMIN_PASSWORD`).
    pub admin_password: Option<String>,
    /// Lower-case header an SSO proxy sets to the signed-in user (`REVEAL_TRUSTED_USER_HEADER`).
    pub trusted_user_header: Option<String>,
    /// Allow a non-loopback bind without authentication (`REVEAL_INSECURE_NO_AUTH`).
    pub insecure_no_auth: bool,
    /// Extra `Host` names served while authentication is off (`REVEAL_ALLOWED_HOSTS`), lower-case.
    pub allowed_hosts: Vec<String>,
    /// Take the client address from `X-Forwarded-For` (`REVEAL_TRUSTED_PROXY`).
    pub trusted_proxy: bool,
}

/// `.env` (without overriding real variables) merged with the process environment.
pub fn env_vars() -> HashMap<String, String> {
    let mut vars: HashMap<String, String> = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(".env") {
        vars.extend(parse_dotenv(&text));
    }
    vars.extend(std::env::vars());
    vars
}

/// Whether binding to `host` only accepts connections from this machine.
pub fn is_loopback(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.eq_ignore_ascii_case("localhost")
        || bare.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The database file named by `DATABASE_URL` (environment or `.env`), else the default.
pub fn database_path_from_vars(vars: &HashMap<String, String>) -> PathBuf {
    let url = vars.get("DATABASE_URL").map(|v| v.trim()).filter(|v| !v.is_empty());
    database_path_from_url(url.unwrap_or(DEFAULT_DATABASE_URL))
}

pub const DEFAULT_MAX_UPLOAD: u64 = 64 << 30;
const DEFAULT_DATABASE_URL: &str = "sqlite:///./data/perfsage.db";

impl Settings {
    /// Reads `.env` (without overriding real variables) and the process environment.
    pub fn from_env() -> Result<Settings, ConfigError> {
        Settings::from_map(&env_vars())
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
        let flag = |key: &'static str| match get(key) {
            None => Ok(false),
            Some(v) => match v.to_ascii_lowercase().as_str() {
                "true" | "1" => Ok(true),
                "false" | "0" => Ok(false),
                _ => Err(ConfigError::Invalid { key, value: v, reason: "use true or false".into() }),
            },
        };
        let insecure_no_auth = flag("REVEAL_INSECURE_NO_AUTH")?;
        let trusted_proxy = flag("REVEAL_TRUSTED_PROXY")?;
        let trusted_user_header = match get("REVEAL_TRUSTED_USER_HEADER") {
            None => None,
            Some(v) => {
                let valid = v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
                if !valid {
                    return Err(ConfigError::Invalid {
                        key: "REVEAL_TRUSTED_USER_HEADER",
                        value: v,
                        reason: "must be an HTTP header name (letters, digits, - and _)".into(),
                    });
                }
                Some(v.to_ascii_lowercase())
            }
        };
        let allowed_hosts = match get("REVEAL_ALLOWED_HOSTS") {
            None => Vec::new(),
            Some(list) => {
                let hosts: Vec<String> = list
                    .split(',')
                    .map(|h| h.trim().to_ascii_lowercase())
                    .filter(|h| !h.is_empty())
                    .collect();
                let name_char = |c: char| c.is_ascii_alphanumeric() || "-._:[]".contains(c);
                if !hosts.iter().all(|h| h.chars().all(name_char)) {
                    return Err(ConfigError::Invalid {
                        key: "REVEAL_ALLOWED_HOSTS",
                        value: list,
                        reason: "use a comma-separated list of host or host:port, without scheme or path"
                            .into(),
                    });
                }
                if hosts.iter().any(|h| !h.starts_with('[') && h.matches(':').count() > 1) {
                    return Err(ConfigError::Invalid {
                        key: "REVEAL_ALLOWED_HOSTS",
                        value: list,
                        reason: "write IPv6 addresses in brackets, e.g. [2001:db8::1]".into(),
                    });
                }
                hosts
            }
        };
        Ok(Settings {
            debug: matches!(get("DEBUG").as_deref(), Some("1" | "true" | "True" | "TRUE")),
            database_url: get("DATABASE_URL").unwrap_or_else(|| DEFAULT_DATABASE_URL.into()),
            data_dir: PathBuf::from(get("DATA_DIR").unwrap_or_else(|| "data".into())),
            secret,
            max_upload_bytes: num("MAX_UPLOAD_BYTES", DEFAULT_MAX_UPLOAD)?,
            host: get("HOST").unwrap_or_else(|| "127.0.0.1".into()),
            port,
            chrome_bin: get("CHROME_BIN").map(PathBuf::from),
            admin_password: get("PERFSAGE_ADMIN_PASSWORD"),
            trusted_user_header,
            insecure_no_auth,
            allowed_hosts,
            trusted_proxy,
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
    fn binds_loopback_by_default_with_no_auth_configured() {
        let s = Settings::from_map(&vars(&[("PERFSAGE_SECRET", "s")])).unwrap();
        assert_eq!(s.host, "127.0.0.1");
        assert!(s.admin_password.is_none() && s.trusted_user_header.is_none() && !s.insecure_no_auth);
    }

    #[test]
    fn auth_settings_are_read_and_validated() {
        let s = Settings::from_map(&vars(&[
            ("PERFSAGE_SECRET", "s"),
            ("PERFSAGE_ADMIN_PASSWORD", "pw"),
            ("REVEAL_TRUSTED_USER_HEADER", "X-Forwarded-User"),
            ("REVEAL_INSECURE_NO_AUTH", "true"),
        ]))
        .unwrap();
        assert_eq!(s.admin_password.as_deref(), Some("pw"));
        assert_eq!(s.trusted_user_header.as_deref(), Some("x-forwarded-user"));
        assert!(s.insecure_no_auth);
        for (key, value) in
            [("REVEAL_INSECURE_NO_AUTH", "maybe"), ("REVEAL_TRUSTED_USER_HEADER", "bad header")]
        {
            let e =
                Settings::from_map(&vars(&[("PERFSAGE_SECRET", "s"), (key, value)])).unwrap_err().to_string();
            assert!(e.contains(key) && e.contains(value), "{e}");
        }
    }

    #[test]
    fn allowed_hosts_are_a_validated_comma_list() {
        let s = Settings::from_map(&vars(&[
            ("PERFSAGE_SECRET", "s"),
            ("REVEAL_ALLOWED_HOSTS", " Reveal.corp , perf.corp:8443,,"),
        ]))
        .unwrap();
        assert_eq!(s.allowed_hosts, ["reveal.corp", "perf.corp:8443"]);
        for bad in ["http://reveal.corp", "a b", "reveal.corp/x", "*"] {
            let v = vars(&[("PERFSAGE_SECRET", "s"), ("REVEAL_ALLOWED_HOSTS", bad)]);
            let e = Settings::from_map(&v).unwrap_err().to_string();
            assert!(e.contains("REVEAL_ALLOWED_HOSTS") && e.contains(bad), "{e}");
        }
    }

    #[test]
    fn allowed_hosts_need_bracketed_ipv6() {
        let load =
            |v: &str| Settings::from_map(&vars(&[("PERFSAGE_SECRET", "s"), ("REVEAL_ALLOWED_HOSTS", v)]));
        let ok = load("[2001:db8::1],[2001:db8::2]:8443,reveal.corp:8000").unwrap();
        assert_eq!(ok.allowed_hosts.len(), 3);
        for bad in ["2001:db8::1", "::1", "reveal.corp,fe80::1"] {
            let e = load(bad).unwrap_err().to_string();
            assert!(
                e.contains("REVEAL_ALLOWED_HOSTS") && e.contains(bad) && e.contains("[2001:db8::1]"),
                "{e}"
            );
        }
    }

    #[test]
    fn the_trusted_proxy_flag_defaults_off() {
        let with = |extra: &[(&str, &str)]| {
            let mut v = vars(&[("PERFSAGE_SECRET", "s")]);
            v.extend(vars(extra));
            Settings::from_map(&v)
        };
        assert!(!with(&[]).unwrap().trusted_proxy);
        assert!(with(&[("REVEAL_TRUSTED_PROXY", "true")]).unwrap().trusted_proxy);
        let e = with(&[("REVEAL_TRUSTED_PROXY", "10.0.0.1")]).unwrap_err().to_string();
        assert!(e.contains("REVEAL_TRUSTED_PROXY") && e.contains("10.0.0.1"), "{e}");
    }

    #[test]
    fn loopback_hosts_are_recognised() {
        for host in ["127.0.0.1", "127.8.9.1", "::1", "[::1]", "localhost", "LOCALHOST"] {
            assert!(is_loopback(host), "{host}");
        }
        for host in ["0.0.0.0", "::", "192.168.1.4", "reveal.internal", ""] {
            assert!(!is_loopback(host), "{host}");
        }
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
