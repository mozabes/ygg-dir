//! Is an app up? Local apps by their ports and an HTTP request, Pages sites by the request alone.

use std::time::{Duration, Instant};

use ureq::Agent;

use crate::registry::{App, Local};
use crate::system::System;

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Checking,
    Up(Duration),
    /// Running, but not all of it works.
    Partly(String),
    Down(String),
}

pub fn agent() -> Agent {
    Agent::config_builder().timeout_global(Some(Duration::from_secs(8))).http_status_as_error(false).build().into()
}

fn get(agent: &Agent, url: &str) -> Result<Duration, String> {
    let start = Instant::now();
    match agent.get(url).call() {
        Ok(r) if r.status().as_u16() < 400 => Ok(start.elapsed()),
        Ok(r) => Err(format!("HTTP {}", r.status().as_u16())),
        Err(ureq::Error::Timeout(_)) => Err("no answer".into()),
        Err(ureq::Error::HostNotFound) => Err("offline?".into()),
        Err(e) => Err(e.to_string()),
    }
}

pub fn local_url(local: &Local) -> String {
    format!("http://localhost:{}/", local.open)
}

pub fn local(agent: &Agent, system: &System, local: &Local) -> Status {
    let mut missing = Vec::new();
    let mut total = 0;
    for proc in &local.procs {
        for port in &proc.ports {
            total += 1;
            match system.listener(*port, &proc.dir) {
                Ok(Some(_)) => {}
                Ok(None) => missing.push(*port),
                Err(other) => return Status::Down(format!(":{port} used by {other}")),
            }
        }
    }
    if missing.len() == total {
        return Status::Down("not running".into());
    }
    if let Some(port) = missing.first() {
        return Status::Partly(format!("nothing on :{port}"));
    }
    match get(agent, &local_url(local)) {
        Ok(t) => Status::Up(t),
        Err(e) => Status::Partly(e),
    }
}

pub fn pages(agent: &Agent, app: &App) -> Status {
    match get(agent, app.pages.as_deref().unwrap_or_default()) {
        Ok(t) => Status::Up(t),
        Err(e) => Status::Down(e),
    }
}
