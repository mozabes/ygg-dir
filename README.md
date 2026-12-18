# ygg-dir

Every ygg app in one place, two ways in:

- **The page** (`index.html`): links for a phone home screen. Static, live at ygg-dir.mikeobrien.io. Serve locally with `python3 -m http.server 5180`.
- **The terminal app** (`tui/`): the same apps on this machine and on GitHub Pages, whether each is up, and a key to restart it. An Omarchy TUI: it uses the terminal's colours, so it follows the theme.

Both read **`apps.json`**. Add an app there once:

| Field | |
|---|---|
| `id`, `name` | `id` is what `ygg-dir restart <id>` takes |
| `pages` | its public address. Puts it under Public on the page |
| `local` | `open` is the port to open in a browser; `procs` are the commands to run, each with its folder (from `projects`) and every port it listens on. Puts it under Home Wi-Fi on the page, so the command must listen on the network (`--host`) |
| `icon` | for the page: a copy of the app's apple-touch-icon in `icons/`. Leave it out to keep the app off the page |

## Terminal app

```bash
cargo install --path tui     # puts ygg-dir in ~/.cargo/bin
omarchy-tui-install ygg-dir ~/.cargo/bin/ygg-dir tile "$PWD/apple-touch-icon.png"   # app launcher entry

ygg-dir                      # open it
ygg-dir status               # print what's up
ygg-dir restart ygg-nba      # restart, or start
```

Keys: arrows or `j`/`k`, `enter` opens the link, `r` restarts, `l` shows the app's tmux window (detach to come back), `tab` jumps between local and Pages, `q` quits.

- **Up** means every port in `apps.json` is open, held by a process running from the app's own folder, and the page answers. Local apps are checked every 2 seconds, Pages every minute.
- **Restart** puts an app back in the tmux window it was in, or a new window in the `ygg` session. It only stops processes running from the app's folder, and refuses when something else holds the port.
- **Code:** `registry.rs` reads `apps.json`, `system.rs` reads processes, ports and tmux, `status.rs` decides up or down, `control.rs` restarts, `ui.rs` draws.
