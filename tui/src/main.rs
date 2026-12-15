mod control;
mod registry;
mod status;
mod system;
mod ui;

use anyhow::{Context, Result, bail};
use registry::Registry;
use status::Status;

const HELP: &str = "ygg-dir: every ygg app, up or down

  ygg-dir                  open the app
  ygg-dir status           print what's up and leave
  ygg-dir restart <id>     restart (or start) a local app

The list is apps.json in the ygg-dir repo; $YGG_APPS points at another one.";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let load = || Registry::load(&registry::default_path());
    match args[..] {
        [] => ui::run(load()?),
        ["status"] => {
            print_status(&load()?);
            Ok(())
        }
        ["restart", id] => {
            let reg = load()?;
            let app = reg.apps.iter().find(|a| a.id == id).with_context(|| format!("no app called {id}"))?;
            let took = control::restart(&reg, app)?;
            println!("{} is up ({:.1}s)", app.name, took.as_secs_f32());
            Ok(())
        }
        ["help" | "-h" | "--help"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => bail!("{HELP}"),
    }
}

fn print_status(reg: &Registry) {
    let agent = status::agent();
    let system = system::System::read();
    let (agent, system) = (&agent, &system);
    std::thread::scope(|s| {
        let rows: Vec<_> = reg
            .apps
            .iter()
            .map(|app| {
                let local = app.local.as_ref().map(|l| s.spawn(move || status::local(agent, system, l)));
                let pages = app.pages.as_ref().map(|_| s.spawn(move || status::pages(agent, app)));
                (app, local, pages)
            })
            .collect();
        println!("{:<24}{:<34}PAGES", "", "LOCAL");
        for (app, local, pages) in rows {
            let word = |s: Option<std::thread::ScopedJoinHandle<Status>>| match s.map(|h| h.join()) {
                Some(Ok(Status::Up(_))) => "up".to_string(),
                Some(Ok(Status::Partly(why))) => format!("partly: {why}"),
                Some(Ok(Status::Down(why))) => format!("down: {why}"),
                _ => "-".to_string(),
            };
            println!("{:<24}{:<34}{}", app.id, word(local), word(pages));
        }
    });
}
