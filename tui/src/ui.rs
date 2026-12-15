//! The screen. Colours are the terminal's own sixteen, so it follows the Omarchy theme.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::registry::{App, Registry};
use crate::status::{self, Status};
use crate::system::{System, tmux};
use crate::control;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Host {
    Local,
    Pages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Row {
    host: Host,
    app: usize,
}

enum Msg {
    Status(Row, Status),
    /// The tmux pane with each app's output.
    Panes(HashMap<usize, String>),
    Restarted(usize, Result<Duration, String>),
}

struct Ui {
    reg: Arc<Registry>,
    rows: Vec<Row>,
    selected: usize,
    status: HashMap<Row, Status>,
    panes: HashMap<usize, String>,
    restarting: HashMap<usize, Instant>,
    /// What the last key did, and whether it went wrong.
    note: Option<(String, bool)>,
    log: Vec<String>,
    log_read: Option<(usize, Instant)>,
    tx: Sender<Msg>,
}

pub fn run(reg: Registry) -> Result<()> {
    let (tx, rx) = channel();
    let mut ui = Ui::new(reg, tx.clone());
    watch_local(ui.reg.clone(), tx.clone());
    watch_pages(ui.reg.clone(), tx);
    let mut terminal = ratatui::init();
    let result = ui.main_loop(&mut terminal, &rx);
    ratatui::restore();
    result
}

fn watch_local(reg: Arc<Registry>, tx: Sender<Msg>) {
    thread::spawn(move || {
        let agent = status::agent();
        loop {
            let system = System::read();
            let mut panes = HashMap::new();
            thread::scope(|s| {
                for (i, app) in reg.apps.iter().enumerate() {
                    let Some(local) = &app.local else { continue };
                    if let Some(pane) = control::log_pane(&reg, &system, app) {
                        panes.insert(i, pane);
                    }
                    let (tx, agent, system) = (tx.clone(), &agent, &system);
                    s.spawn(move || tx.send(Msg::Status(Row { host: Host::Local, app: i }, status::local(agent, system, local))));
                }
            });
            if tx.send(Msg::Panes(panes)).is_err() {
                return;
            }
            thread::sleep(Duration::from_secs(2));
        }
    });
}

fn watch_pages(reg: Arc<Registry>, tx: Sender<Msg>) {
    thread::spawn(move || {
        let agent = status::agent();
        loop {
            thread::scope(|s| {
                for (i, app) in reg.apps.iter().enumerate().filter(|(_, a)| a.pages.is_some()) {
                    let (tx, agent) = (tx.clone(), &agent);
                    s.spawn(move || tx.send(Msg::Status(Row { host: Host::Pages, app: i }, status::pages(agent, app))));
                }
            });
            thread::sleep(Duration::from_secs(60));
        }
    });
}

impl Ui {
    fn new(reg: Registry, tx: Sender<Msg>) -> Self {
        let of = |host, has: fn(&App) -> bool| reg.apps.iter().enumerate().filter(move |(_, a)| has(a)).map(move |(app, _)| Row { host, app });
        let rows = of(Host::Local, |a| a.local.is_some()).chain(of(Host::Pages, |a| a.pages.is_some())).collect();
        Ui {
            reg: Arc::new(reg),
            rows,
            selected: 0,
            status: HashMap::new(),
            panes: HashMap::new(),
            restarting: HashMap::new(),
            note: None,
            log: Vec::new(),
            log_read: None,
            tx,
        }
    }

    fn main_loop(&mut self, terminal: &mut DefaultTerminal, rx: &Receiver<Msg>) -> Result<()> {
        loop {
            for msg in rx.try_iter() {
                self.receive(msg);
            }
            self.read_log();
            terminal.draw(|f| self.draw(f))?;
            if !event::poll(Duration::from_millis(200))? {
                continue;
            }
            let Event::Key(key) = event::read()? else { continue };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
                KeyCode::Down | KeyCode::Char('j') => self.select(self.selected + 1),
                KeyCode::Up | KeyCode::Char('k') => self.select(self.selected.saturating_sub(1)),
                KeyCode::Home | KeyCode::Char('g') => self.select(0),
                KeyCode::End | KeyCode::Char('G') => self.select(usize::MAX),
                KeyCode::Tab => {
                    let host = self.row().host;
                    let next = self.rows.iter().position(|r| r.host != host).unwrap_or(0);
                    self.select(next);
                }
                KeyCode::Enter | KeyCode::Char('o') => self.open(),
                KeyCode::Char('r') => self.restart(),
                KeyCode::Char('l') => self.attach(terminal)?,
                _ => {}
            }
        }
    }

    fn receive(&mut self, msg: Msg) {
        match msg {
            Msg::Status(row, status) => {
                self.status.insert(row, status);
            }
            Msg::Panes(panes) => self.panes = panes,
            Msg::Restarted(app, result) => {
                self.restarting.remove(&app);
                let name = &self.reg.apps[app].name;
                self.note = Some(match result {
                    Ok(t) => {
                        self.status.insert(Row { host: Host::Local, app }, Status::Up(t));
                        (format!("{name} is up ({:.1}s)", t.as_secs_f32()), false)
                    }
                    Err(why) => (format!("{name}: {why}"), true),
                });
            }
        }
    }

    fn row(&self) -> Row {
        self.rows[self.selected]
    }

    fn app(&self) -> &App {
        &self.reg.apps[self.row().app]
    }

    fn select(&mut self, to: usize) {
        self.selected = to.min(self.rows.len() - 1);
        self.note = None;
    }

    fn url(&self, row: Row) -> String {
        let app = &self.reg.apps[row.app];
        match row.host {
            Host::Local => app.local.as_ref().map(status::local_url).unwrap_or_default(),
            Host::Pages => app.pages.clone().unwrap_or_default(),
        }
    }

    fn open(&mut self) {
        let url = self.url(self.row());
        let opened = Command::new("setsid").args(["xdg-open", &url]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        self.note = Some(match opened {
            Ok(mut child) => {
                thread::spawn(move || child.wait());
                (format!("Opened {url}"), false)
            }
            Err(e) => (format!("Couldn't open {url}: {e}"), true),
        });
    }

    fn restart(&mut self) {
        let row = self.row();
        if row.host == Host::Pages {
            self.note = Some(("GitHub hosts this one: nothing to restart".into(), false));
            return;
        }
        if self.restarting.contains_key(&row.app) {
            return;
        }
        self.restarting.insert(row.app, Instant::now());
        self.note = None;
        let (reg, tx) = (self.reg.clone(), self.tx.clone());
        thread::spawn(move || {
            let result = control::restart(&reg, &reg.apps[row.app]).map_err(|e| e.to_string());
            tx.send(Msg::Restarted(row.app, result))
        });
    }

    /// Hand the terminal to the app's tmux window; detaching (or switching back) returns here.
    fn attach(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let pane = self.panes.get(&self.row().app).filter(|_| self.row().host == Host::Local);
        let Some(pane) = pane.cloned() else {
            self.note = Some(("No tmux window for this one. Restart it to give it one.".into(), false));
            return Ok(());
        };
        if std::env::var_os("TMUX").is_some() {
            if let Err(e) = tmux(&["switch-client", "-t", &pane]) {
                self.note = Some((e.to_string(), true));
            }
            return Ok(());
        }
        ratatui::restore();
        let _ = Command::new("tmux").args(["attach-session", "-t", &pane]).status();
        *terminal = ratatui::init();
        Ok(())
    }

    fn read_log(&mut self) {
        let row = self.row();
        let fresh = self.log_read.is_some_and(|(app, at)| app == row.app && at.elapsed() < Duration::from_secs(1));
        if fresh {
            return;
        }
        self.log_read = Some((row.app, Instant::now()));
        let pane = self.panes.get(&row.app).filter(|_| row.host == Host::Local);
        let text = pane.and_then(|p| tmux(&["capture-pane", "-p", "-J", "-S", "-100", "-t", p]).ok()).unwrap_or_default();
        self.log = text.lines().map(str::to_string).collect();
    }

    fn look(&self, row: Row) -> (Style, String) {
        if row.host == Host::Local && let Some(since) = self.restarting.get(&row.app) {
            return (Style::new().yellow(), format!("restarting {}s", since.elapsed().as_secs()));
        }
        match self.status.get(&row).unwrap_or(&Status::Checking) {
            Status::Checking => (Style::new().dark_gray(), "checking".into()),
            Status::Up(_) => (Style::new().green(), "up".into()),
            Status::Partly(why) => (Style::new().yellow(), why.clone()),
            Status::Down(why) => (Style::new().red(), if why == "not running" { "down".into() } else { why.clone() }),
        }
    }

    fn draw(&self, f: &mut Frame) {
        let area = f.area().inner(Margin::new(3, 1));
        let [head, _, body, _, foot] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(3), Constraint::Length(1), Constraint::Length(1)]).areas(area);
        self.draw_head(f, head);
        if body.width >= 96 {
            let [list, _, side] = Layout::horizontal([Constraint::Length(52), Constraint::Length(3), Constraint::Min(30)]).areas(body);
            self.draw_list(f, list);
            self.draw_side(f, side);
        } else {
            self.draw_list(f, body);
        }
        self.draw_foot(f, foot);
    }

    fn draw_head(&self, f: &mut Frame, area: Rect) {
        let count = |want: fn(&Status) -> bool| self.status.values().filter(|s| want(s)).count();
        let mut spans = vec!["ygg-dir".bold().blue(), "    ".into(), format!("{} up", count(|s| matches!(s, Status::Up(_)))).green()];
        for (n, word, style) in [
            (count(|s| matches!(s, Status::Partly(_))), "partly up", Style::new().yellow()),
            (count(|s| matches!(s, Status::Down(_))), "down", Style::new().red()),
        ] {
            if n > 0 {
                spans.push("   ".into());
                spans.push(Span::styled(format!("{n} {word}"), style));
            }
        }
        f.render_widget(Line::from(spans), area);
    }

    fn draw_list(&self, f: &mut Frame, area: Rect) {
        let mut lines = Vec::new();
        let mut at = 0;
        let mut host = None;
        for (i, row) in self.rows.iter().enumerate() {
            if host != Some(row.host) {
                if host.is_some() {
                    lines.push(Line::default());
                }
                host = Some(row.host);
                lines.push(Line::from(if row.host == Host::Local { "Local" } else { "GitHub Pages" }).bold().dark_gray());
                lines.push(Line::default());
            }
            if i == self.selected {
                at = lines.len();
            }
            lines.push(self.row_line(*row, i == self.selected));
        }
        // Keep the selection away from the edges so its neighbours and heading stay in view.
        let height = area.height as usize;
        let scroll = (at + height / 2).saturating_sub(height).min(lines.len().saturating_sub(height));
        f.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), area);
    }

    fn row_line(&self, row: Row, selected: bool) -> Line<'_> {
        let app = &self.reg.apps[row.app];
        let (style, word) = self.look(row);
        let name = format!("{:<23}", app.name);
        let port = match (&app.local, row.host) {
            (Some(l), Host::Local) => format!("{:<8}", format!(":{}", l.open)),
            _ => String::new(),
        };
        Line::from(vec![
            if selected { "▌ ".blue() } else { "  ".into() },
            Span::styled("●  ", style),
            if selected { name.bold().blue() } else { name.into() },
            port.dark_gray(),
            Span::styled(word, style),
        ])
    }

    fn draw_side(&self, f: &mut Frame, area: Rect) {
        let row = self.row();
        let app = self.app();
        let block = Block::bordered().border_style(Style::new().dark_gray()).title(format!(" {} ", app.name).bold());
        let inner = block.inner(area).inner(Margin::new(2, 1));
        f.render_widget(block, area);

        let (style, word) = self.look(row);
        let field = |k: &'static str, v: Span<'static>| Line::from(vec![format!("{k:<9}").dark_gray(), v]);
        let mut lines = vec![field("status", Span::styled(word, style))];
        if let Some(Status::Up(t)) = self.status.get(&row) && row.host == Host::Pages {
            lines.push(field("answered", format!("in {} ms", t.as_millis()).into()));
        }
        lines.push(field("link", self.url(row).into()));
        if let (Some(local), Host::Local) = (&app.local, row.host) {
            for proc in &local.procs {
                let ports: Vec<String> = proc.ports.iter().map(|p| format!(":{p}")).collect();
                lines.push(Line::default());
                lines.push(field("folder", tilde(&proc.dir.to_string_lossy()).into()));
                lines.push(field("runs", proc.run.clone().into()));
                lines.push(field("ports", ports.join("  ").into()));
            }
        }
        let [top, _, log] = Layout::vertical([Constraint::Length(lines.len() as u16), Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        f.render_widget(Paragraph::new(lines), top);
        if row.host == Host::Local {
            self.draw_log(f, log, row);
        }
    }

    fn draw_log(&self, f: &mut Frame, area: Rect, row: Row) {
        if area.height < 4 {
            return;
        }
        let mut lines = vec![Line::from("Output").bold().dark_gray(), Line::default()];
        if self.panes.contains_key(&row.app) {
            let room = area.height as usize - lines.len();
            lines.extend(self.log[self.log.len().saturating_sub(room)..].iter().map(|l| Line::from(l.as_str())));
        } else {
            lines.push(Line::from("Not in a tmux window. Restarting moves it into one.").dark_gray());
        }
        f.render_widget(Paragraph::new(lines), area);
    }

    fn draw_foot(&self, f: &mut Frame, area: Rect) {
        if let Some((text, bad)) = &self.note {
            let style = if *bad { Style::new().red() } else { Style::new().green() };
            f.render_widget(Line::styled(text.as_str(), style), area);
            return;
        }
        let start = matches!(self.status.get(&self.row()), Some(Status::Down(_)));
        let mut keys = vec![("enter", "open")];
        if self.row().host == Host::Local {
            keys.extend([("r", if start { "start" } else { "restart" }), ("l", "logs")]);
        }
        keys.extend([("tab", "local / pages"), ("q", "quit")]);
        let gap = " ".repeat(if area.width < 80 { 3 } else { 5 });
        let spans = keys.into_iter().flat_map(|(k, what)| [k.blue(), format!(" {what}{gap}").dark_gray()]);
        f.render_widget(Line::from(spans.collect::<Vec<_>>()), area);
    }
}

fn tilde(path: &str) -> String {
    match std::env::var("HOME").ok().and_then(|h| path.strip_prefix(&h).map(str::to_string)) {
        Some(rest) => format!("~{rest}"),
        None => path.to_string(),
    }
}
