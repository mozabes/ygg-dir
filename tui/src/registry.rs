//! `apps.json`: the one list of apps, shared with the ygg-dir page.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct Registry {
    /// Folder the `dir` of every process is relative to.
    pub projects: String,
    /// tmux session that apps are started in when they have no window yet.
    pub tmux: String,
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    /// Its GitHub Pages address.
    pub pages: Option<String>,
    /// Its dev servers on this machine.
    pub local: Option<Local>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Local {
    /// The port to open in a browser.
    pub open: u16,
    pub procs: Vec<Proc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Proc {
    pub dir: PathBuf,
    pub run: String,
    /// Every port it listens on when it is healthy.
    pub ports: Vec<u16>,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(path),
    }
}

/// `$YGG_APPS`, or the registry in the ygg-dir checkout.
pub fn default_path() -> PathBuf {
    match std::env::var("YGG_APPS") {
        Ok(p) => expand(&p),
        Err(_) => home().join("Yggdrasil/Projects/ygg-dir/apps.json"),
    }
}

impl Registry {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut reg: Registry = serde_json::from_str(text)?;
        let projects = expand(&reg.projects);
        let mut ids = std::collections::HashSet::new();
        let mut ports = std::collections::HashSet::new();
        for app in &mut reg.apps {
            ensure!(ids.insert(app.id.clone()), "two apps have the id {}", app.id);
            let Some(local) = &mut app.local else { continue };
            for proc in &mut local.procs {
                proc.dir = projects.join(&proc.dir);
                for port in &proc.ports {
                    ensure!(ports.insert(*port), "port {port} is listed twice ({})", app.id);
                }
            }
            ensure!(local.procs.iter().any(|p| p.ports.contains(&local.open)), "{}: nothing listens on its open port", app.id);
        }
        Ok(reg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_real_registry_is_valid() {
        let reg = Registry::parse(include_str!("../../apps.json")).unwrap();
        assert!(reg.apps.iter().all(|a| a.pages.is_some() || a.local.is_some()));
    }

    #[test]
    fn a_port_belongs_to_one_app() {
        let app = |id: &str| format!(r#"{{"id":"{id}","name":"x","local":{{"open":1,"procs":[{{"dir":"x","run":"x","ports":[1]}}]}}}}"#);
        let text = format!(r#"{{"projects":"/p","tmux":"t","apps":[{},{}]}}"#, app("a"), app("b"));
        assert!(Registry::parse(&text).unwrap_err().to_string().contains("port 1"));
    }
}
