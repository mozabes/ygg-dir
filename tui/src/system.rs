//! What this machine is running: processes, listening ports, tmux panes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};

pub type Pid = i32;

#[derive(Debug, Clone, Default)]
pub struct Process {
    pub ppid: Pid,
    /// Empty when it belongs to another user.
    pub cwd: PathBuf,
    pub cmd: String,
}

#[derive(Debug, Clone)]
pub struct Pane {
    pub id: String,
    pub pid: Pid,
    /// The program in front, e.g. `bash` at a prompt.
    pub command: String,
    pub cwd: PathBuf,
    /// Which of our processes it runs (`@ygg-app`), when we started it.
    pub owner: String,
}

#[derive(Debug, Default)]
pub struct System {
    pub procs: HashMap<Pid, Process>,
    pub ports: HashMap<u16, Vec<Pid>>,
    pub panes: Vec<Pane>,
}

impl System {
    pub fn read() -> Self {
        System { procs: processes(), ports: listeners(), panes: panes() }
    }

    fn within(&self, pid: Pid, dir: &Path) -> bool {
        self.procs.get(&pid).is_some_and(|p| p.cwd.starts_with(dir))
    }

    /// The listener on `port` if it runs from `dir`; `Err` names whatever else holds the port.
    pub fn listener(&self, port: u16, dir: &Path) -> Result<Option<Pid>, String> {
        let Some(pids) = self.ports.get(&port) else { return Ok(None) };
        match pids.iter().find(|p| self.within(**p, dir)) {
            Some(pid) => Ok(Some(*pid)),
            None => Err(pids.first().and_then(|p| self.procs.get(p)).map_or("another program".into(), |p| short(&p.cmd))),
        }
    }

    pub fn tree(&self, root: Pid) -> Vec<Pid> {
        let mut out = vec![root];
        let mut i = 0;
        while i < out.len() {
            let parent = out[i];
            out.extend(self.procs.iter().filter(|(_, p)| p.ppid == parent).map(|(pid, _)| *pid));
            i += 1;
        }
        out
    }

    /// The process to stop so that a listener stays stopped: up through `npm run dev` and the
    /// shell that runs it. Never climbs out of the app's folder, into a shell someone is typing
    /// in, past a program that isn't a runner, or over something that also serves another app.
    pub fn root(&self, listener: Pid, dir: &Path, others: &HashSet<Pid>) -> Pid {
        let mut top = listener;
        while let Some(parent) = self.procs.get(&top).map(|p| p.ppid) {
            let Some(p) = self.procs.get(&parent) else { break };
            if !p.cwd.starts_with(dir) || !is_runner(&p.cmd) || self.tree(parent).iter().any(|c| others.contains(c)) {
                break;
            }
            top = parent;
        }
        top
    }

    /// The pane `root` runs in, if restarting there disturbs nothing else.
    pub fn pane_of(&self, root: Pid) -> Option<&Pane> {
        let parent = self.procs.get(&root)?.ppid;
        self.panes.iter().find(|pane| {
            pane.pid == root
                || (pane.pid == parent
                    && self.procs.get(&parent).is_some_and(|p| is_prompt(&p.cmd))
                    && self.procs.values().filter(|p| p.ppid == parent).count() == 1)
        })
    }

    pub fn owned_pane(&self, owner: &str) -> Option<&Pane> {
        self.panes.iter().find(|p| p.owner == owner)
    }
}

fn program(cmd: &str) -> &str {
    let first = cmd.split_whitespace().next().unwrap_or("");
    first.rsplit('/').next().unwrap_or("").trim_start_matches('-')
}

pub fn is_runner_name(name: &str) -> bool {
    matches!(name, "node" | "npm" | "npx" | "yarn" | "corepack" | "tsx" | "vite" | "sh" | "bash" | "python3" | "python")
}

/// A shell with no command of its own: someone's prompt.
fn is_prompt(cmd: &str) -> bool {
    matches!(program(cmd), "bash" | "sh" | "zsh" | "fish") && cmd.split_whitespace().skip(1).all(|a| matches!(a, "-i" | "-l" | "--login"))
}

fn is_runner(cmd: &str) -> bool {
    is_runner_name(program(cmd)) && !is_prompt(cmd)
}

fn short(cmd: &str) -> String {
    let words: Vec<&str> = cmd.split_whitespace().take(3).map(|w| w.rsplit('/').next().unwrap_or(w)).collect();
    if words.is_empty() { "another program".into() } else { words.join(" ") }
}

fn processes() -> HashMap<Pid, Process> {
    let mut out = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<Pid>().ok()) else { continue };
        let dir = entry.path();
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else { continue };
        // The name is in brackets and can hold spaces; the state and the parent follow it.
        let Some(ppid) = stat.rsplit(')').next().and_then(|s| s.split_whitespace().nth(1)).and_then(|s| s.parse().ok()) else { continue };
        let cmd = std::fs::read(dir.join("cmdline")).unwrap_or_default();
        let cmd = String::from_utf8_lossy(&cmd).replace('\0', " ").trim().to_string();
        let cwd = std::fs::read_link(dir.join("cwd")).unwrap_or_default();
        out.insert(pid, Process { ppid, cwd, cmd });
    }
    out
}

fn listeners() -> HashMap<u16, Vec<Pid>> {
    let out = Command::new("ss").args(["-ltnpH"]).output();
    parse_ss(&out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default())
}

fn parse_ss(text: &str) -> HashMap<u16, Vec<Pid>> {
    let mut out: HashMap<u16, Vec<Pid>> = HashMap::new();
    for line in text.lines() {
        let Some(port) = line.split_whitespace().nth(3).and_then(|a| a.rsplit(':').next()).and_then(|p| p.parse().ok()) else { continue };
        let pids = out.entry(port).or_default();
        for part in line.split("pid=").skip(1) {
            if let Ok(pid) = part.split(',').next().unwrap_or("").parse() {
                pids.push(pid);
            }
        }
    }
    out
}

/// Run tmux and return what it printed.
pub fn tmux(args: &[&str]) -> Result<String> {
    let out = Command::new("tmux").args(args).output()?;
    if !out.status.success() {
        bail!("tmux: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn panes() -> Vec<Pane> {
    let format = "#{pane_id}\x1f#{pane_pid}\x1f#{pane_current_command}\x1f#{pane_current_path}\x1f#{@ygg-app}";
    let text = tmux(&["list-panes", "-a", "-F", format]).unwrap_or_default();
    // tmux prints the separator as an octal escape in some versions.
    let text = text.replace("\\037", "\x1f");
    let pane = |line: &str| {
        let f: Vec<&str> = line.split('\x1f').collect();
        let [id, pid, command, cwd, owner] = f[..] else { return None };
        Some(Pane { id: id.into(), pid: pid.parse().ok()?, command: command.into(), cwd: cwd.into(), owner: owner.into() })
    };
    text.lines().filter_map(pane).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(rows: &[(Pid, Pid, &str, &str)]) -> System {
        let procs = rows.iter().map(|(pid, ppid, cwd, cmd)| (*pid, Process { ppid: *ppid, cwd: cwd.into(), cmd: cmd.to_string() })).collect();
        System { procs, ..Default::default() }
    }

    #[test]
    fn climbs_to_the_shell_that_runs_the_app() {
        let s = system(&[(1, 0, "/", "tmux"), (2, 1, "/p/nba", "bash -c npm run dev; bash"), (3, 2, "/p/nba", "npm run dev"), (4, 3, "/p/nba/apps/web", "node vite")]);
        assert_eq!(s.root(4, Path::new("/p/nba"), &HashSet::new()), 2);
    }

    #[test]
    fn leaves_prompts_and_agents_alone() {
        let s = system(&[(1, 0, "/p/nba", "claude"), (2, 1, "/p/nba", "-bash"), (3, 2, "/p/nba", "npm run dev"), (4, 3, "/p/nba", "node vite"), (5, 1, "/p/nba", "node vite")]);
        assert_eq!(s.root(4, Path::new("/p/nba"), &HashSet::new()), 3);
        assert_eq!(s.root(5, Path::new("/p/nba"), &HashSet::new()), 5);
    }

    #[test]
    fn stops_below_anything_that_serves_another_app() {
        let s = system(&[(2, 1, "/p/ui", "bash -c yarn site & yarn storybook"), (3, 2, "/p/ui", "node site"), (4, 2, "/p/ui", "node storybook")]);
        assert_eq!(s.root(3, Path::new("/p/ui"), &HashSet::from([4])), 3);
    }

    #[test]
    fn a_port_held_from_another_folder_is_not_ours() {
        let mut s = system(&[(9, 1, "/p/other", "/usr/bin/node /x/vite --port 5187")]);
        s.ports.insert(5187, vec![9]);
        assert_eq!(s.listener(5187, Path::new("/p/gen")), Err("node vite --port".into()));
        assert_eq!(s.listener(5188, Path::new("/p/gen")), Ok(None));
    }

    #[test]
    fn reads_ss() {
        let ports = parse_ss("LISTEN 0 511 [::1]:5185 [::]:* users:((\"node\",pid=29,fd=28))\nLISTEN 0 5 *:80 *:*\n");
        assert_eq!(ports[&5185], vec![29]);
        assert!(ports[&80].is_empty());
    }
}
