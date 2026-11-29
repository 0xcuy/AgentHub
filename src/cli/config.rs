//! CLI configuration: where `aghub` finds the hub URL and its bearer token.
//! Precedence: an explicit `AGHUB_CONFIG` profile, then `AGHUB_URL` +
//! `AGHUB_TOKEN` env vars, then the default config file
//! (`~/.config/aghub/config.json`, mode 600).

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Config {
    pub url: String,
    pub token: String,
}

impl Config {
    /// Config file location: `AGHUB_CONFIG` or `~/.config/aghub/config.json`.
    pub fn path() -> Result<PathBuf, String> {
        if let Ok(p) = std::env::var("AGHUB_CONFIG") {
            if !p.trim().is_empty() {
                return Ok(PathBuf::from(p));
            }
        }
        let home = std::env::var("HOME")
            .map_err(|_| "HOME is not set; pass the config path via AGHUB_CONFIG".to_string())?;
        Ok(PathBuf::from(home)
            .join(".config")
            .join("aghub")
            .join("config.json"))
    }

    /// Parse a config file at `path`. Kept separate from `from_file` so tests
    /// can exercise parsing without touching process-global env vars.
    pub fn read_from(path: &Path) -> Result<Config, String> {
        let raw = std::fs::read_to_string(path).map_err(|_| {
            format!(
                "no aghub config at {} — run `aghub config set` or set AGHUB_URL + AGHUB_TOKEN",
                path.display()
            )
        })?;
        let cfg: Config = serde_json::from_str(raw.trim())
            .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
        if cfg.url.trim().is_empty() || cfg.token.is_empty() {
            return Err(format!(
                "{} must set non-empty \"url\" and \"token\"",
                path.display()
            ));
        }
        Ok(cfg)
    }

    pub fn from_file() -> Result<Config, String> {
        let path = Self::path()?;
        Self::read_from(&path)
    }

    /// Env vars win; the config file is the fallback. `env` and `file` are
    /// injected so tests never race on process-global state.
    pub fn load_with(
        env: impl Fn(&str) -> Option<String>,
        file: Option<&Path>,
    ) -> Result<Config, String> {
        let env_url = env("AGHUB_URL").filter(|s| !s.trim().is_empty());
        let env_token = env("AGHUB_TOKEN").filter(|s| !s.trim().is_empty());
        if let (Some(url), Some(token)) = (env_url, env_token) {
            return Ok(Config {
                url: url.trim().trim_end_matches('/').to_string(),
                token,
            });
        }
        let Some(path) = file else {
            return Err(
                "no aghub config found — run `aghub config set` or set AGHUB_URL + AGHUB_TOKEN"
                    .into(),
            );
        };
        let mut cfg = Self::read_from(path)?;
        cfg.url = cfg.url.trim().trim_end_matches('/').to_string();
        Ok(cfg)
    }

    pub fn load() -> Result<Config, String> {
        let explicit_profile = std::env::var("AGHUB_CONFIG")
            .ok()
            .filter(|p| !p.trim().is_empty());
        let file = Self::path().ok();
        if explicit_profile.is_some() {
            if let Some(path) = file.as_deref() {
                return Self::read_from(path);
            }
        }
        Self::load_with(|k| std::env::var(k).ok(), file.as_deref())
    }

    /// Write the config file with restrictive permissions (dir 700, file 600).
    pub fn save(path: &Path, cfg: &Config) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if let Some(dir) = path.parent() {
            let existed = dir.exists();
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            let dedicated_config_dir = dir.file_name().is_some_and(|n| n == "aghub")
                && dir
                    .parent()
                    .and_then(|p| p.file_name())
                    .is_some_and(|n| n == ".config");
            if !existed || dedicated_config_dir {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
        let body = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot chmod {} before writing: {e}", path.display()))?;
        file.set_len(0)
            .map_err(|e| format!("cannot truncate {}: {e}", path.display()))?;
        file.write_all(body.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(())
    }
}
