//! Restarting a local app. Each process goes back into the tmux window it was in, or a new window
//! in the registry's session. Only processes running from the app's own folder are ever stopped.

use std::collections::HashSet;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::registry::{App, Proc, Registry};
use crate::status::{self, Status};
use crate::system::{Pane, Pid, System, is_runner_name, tmux};

fn owner(app: &App, index: usize) -> String {
    format!("{}/{index}", app.id)
}

/// Every listener that belongs to some other app or process in the registry.
fn other_listeners(reg: &Registry, system: &System, proc: &Proc) -> HashSet<Pid> {
    let all = reg.apps.iter().flat_map(|a| &a.local).flat_map(|l| &l.procs).flat_map(|p| &p.ports);
    all.filter(|p| !proc.ports.contains(p)).filter_map(|p| system.ports.get(p)).flatten().copied().collect()
}

fn roots(reg: &Registry, system: &System, proc: &Proc) -> Result<Vec<Pid>> {
    let others = other_listeners(reg, system, proc);
    let mut roots = Vec::new();
    for port in &proc.ports {
        match system.listener(*port, &proc.dir) {
            Ok(Some(pid)) => roots.push(system.root(pid, &proc.dir, &others)),
            Ok(None) => {}
            Err(other) => bail!("port {port} is used by {other}; left it alone"),
        }
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// A pane we started this process in earlier, unless it's now being used for something else.
fn our_pane<'a>(system: &'a System, owner: &str, proc: &Proc) -> Option<&'a Pane> {
    system.owned_pane(owner).filter(|p| p.cwd.starts_with(&proc.dir) && is_runner_name(&p.command))
}

/// The tmux pane showing this app's output: the process that is down, or else its first one.
pub fn log_pane(reg: &Registry, system: &System, app: &App) -> Option<String> {
    let procs = &app.local.as_ref()?.procs;
    let pane = |(i, proc): (usize, &Proc)| {
        let running = roots(reg, system, proc).ok()?.into_iter().find_map(|r| system.pane_of(r));
        running.or_else(|| system.owned_pane(&owner(app, i))).map(|p| p.id.clone())
    };
    let down = |p: &Proc| p.ports.iter().any(|port| !system.ports.contains_key(port));
    let broken = procs.iter().enumerate().filter(|(_, p)| down(p)).find_map(pane);
    broken.or_else(|| procs.iter().enumerate().find_map(pane))
}

fn alive(pid: Pid) -> bool {
    // Zombies still answer signals, so look at the state instead.
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z'))
}

fn stop(pids: &[Pid]) -> Result<()> {
    // A shell left at its prompt ignores SIGTERM but leaves on SIGHUP.
    for (signals, wait) in [(&[libc::SIGTERM, libc::SIGHUP][..], 5), (&[libc::SIGKILL], 2)] {
        for pid in pids.iter().filter(|p| alive(**p)) {
            for signal in signals {
                unsafe { libc::kill(*pid, *signal) };
            }
        }
        let until = Instant::now() + Duration::from_secs(wait);
        while Instant::now() < until {
            if !pids.iter().any(|p| alive(*p)) {
                return Ok(());
            }
            sleep(Duration::from_millis(100));
        }
    }
    bail!("it would not stop")
}

fn start(reg: &Registry, app: &App, index: usize, proc: &Proc, pane: Option<String>) -> Result<()> {
    if !proc.dir.is_dir() {
        bail!("no folder {}", proc.dir.display());
    }
    let dir = proc.dir.to_string_lossy();
    // Opened from the launcher there is no node on PATH until nvm adds it. The second shell keeps
    // the output on screen after a crash.
    let nvm = r#"command -v npm >/dev/null || . "${NVM_DIR:-$HOME/.config/nvm}/nvm.sh""#;
    let run = format!("{nvm}; {}; exec bash", proc.run);
    let command = ["bash", "-c", run.as_str()];
    let pane = match pane {
        Some(id) => {
            tmux(&[&["respawn-pane", "-k", "-t", &id, "-c", &dir], &command[..]].concat())?;
            id
        }
        None => {
            let session = reg.tmux.as_str();
            let exact = format!("={session}");
            let target = format!("={session}:");
            let place = match tmux(&["has-session", "-t", &exact]) {
                Ok(_) => vec!["new-window", "-d", "-t", &target],
                Err(_) => vec!["new-session", "-d", "-s", session],
            };
            let name = if index == 0 { app.id.clone() } else { format!("{}-{}", app.id, index + 1) };
            tmux(&[&place[..], &["-n", &name, "-c", &dir, "-P", "-F", "#{pane_id}"], &command[..]].concat())?
        }
    };
    tmux(&["set-option", "-p", "-t", &pane, "@ygg-app", &owner(app, index)])?;
    Ok(())
}

/// Restart (or start) every process of an app, then wait until it answers.
pub fn restart(reg: &Registry, app: &App) -> Result<Duration> {
    let Some(local) = &app.local else { bail!("GitHub hosts it: nothing to restart") };
    let begun = Instant::now();
    let system = System::read();

    // Check them all before stopping any, so a refusal leaves the app as it was.
    let mut plan = Vec::new();
    for (i, proc) in local.procs.iter().enumerate() {
        let roots = roots(reg, &system, proc)?;
        let pane = roots.iter().find_map(|r| system.pane_of(*r)).or_else(|| our_pane(&system, &owner(app, i), proc));
        let mut pids: Vec<Pid> = roots.iter().flat_map(|r| system.tree(*r)).collect();
        if let Some(pane) = pane.filter(|_| roots.is_empty()) {
            // Still starting, or hung before it opened its port.
            pids = system.tree(pane.pid);
        }
        plan.push((i, proc, pane.map(|p| p.id.clone()), pids));
    }
    for (_, _, pane, pids) in &plan {
        if let Some(id) = pane {
            // Or the window closes, and takes the session along if it was the last.
            tmux(&["set-option", "-p", "-t", id, "remain-on-exit", "on"])?;
        }
        stop(pids)?;
    }
    for (i, proc, pane, _) in plan {
        start(reg, app, i, proc, pane.clone())?;
        if let Some(id) = pane {
            tmux(&["set-option", "-p", "-u", "-t", &id, "remain-on-exit"])?;
        }
    }

    let agent = status::agent();
    let mut last = Status::Checking;
    while begun.elapsed() < Duration::from_secs(60) {
        sleep(Duration::from_millis(400));
        last = status::local(&agent, &System::read(), local);
        if let Status::Up(_) = last {
            return Ok(begun.elapsed());
        }
    }
    match last {
        Status::Partly(why) | Status::Down(why) => bail!("not up after a minute: {why}"),
        _ => bail!("not up after a minute"),
    }
}
