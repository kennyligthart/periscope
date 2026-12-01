# Periscope

A Windows tray app that shows whether the programs you picked are running, including background programs that Windows keeps out of sight.

## Why

Plex Media Server, Radarr, Sonarr, Bazarr and SABnzbd run in the background from boot, as Windows services or startup tasks in Task Scheduler. Background programs get no tray icon, so there is no quick way to see what is running.

## Version 1

- **Your list.** The main window lists the programs you added. Each row shows Running or Not running, refreshed every 3 seconds.
- **Add from what is running.** "Add program" lists everything running on the PC, including programs in other sessions such as services and boot tasks. A Windows service that runs in its own process is one entry, named by the service's display name, and covers the service's process and every process it starts. So Bazarr, which runs `python.exe` under the service "Bazarr", appears as "Bazarr" rather than "python". All other processes are grouped by file name, for example "Radarr.Console". Search filters by name, file name or port. Nothing about which programs exist is built in.
- **Open.** A running program that listens on a TCP port gets an "Open" button. It opens `http://127.0.0.1:<port>` when the program listens on all IPv4 addresses, `http://[::1]:<port>` when it listens on all IPv6 addresses or on IPv6 loopback, and the address the program listens on otherwise.
- **Rename, reorder and remove.** Use the "..." menu on a row, or right-click the row. "Move up" and "Move down" change the order, which is saved.
- **Tray.** Minimizing or closing the window sends it to the tray. Clicking the tray icon brings it back. The tray menu has "Open Periscope", "About Periscope" and "Exit".
- **Window size.** The window opens at the size it had when you last closed it, sent it to the tray or chose "Exit". If it was maximized then, Periscope opens at the last saved size instead, or at its default size when none is saved yet.
- **Light and dark.** The window follows the Windows light or dark setting.

Periscope only reads process, service and port information. It never starts, stops or changes a program.

### How status is decided

| Added from | Saved as | Running when |
| --- | --- | --- |
| A Windows service (own process) | The service name | Windows reports the service as Running |
| Any other program | The file name, such as `radarr.console.exe` | A process with that file name runs that does not belong to a service entry |

A program added by file name matches every such process with that name. Adding a generic one such as `python.exe` therefore watches all of them; pick its service entry instead when there is one.

If Windows refuses the process or service list, the window says so and keeps showing the last known state.

The port behind "Open" is detected on each refresh: the lowest port the program's own processes listen on, otherwise the lowest port of its child processes. A program added by file name skips child processes that belong to a service entry.

## Portable

Periscope is a single `periscope.exe` with no installer. Put it in any folder you can write to and run it. It keeps your list and window size in `periscope.json` next to the exe.

- If `periscope.json` cannot be read at start, Periscope shows an error and saves no changes, so the file is never overwritten. Fix or delete it, then restart Periscope.
- If a change to the list cannot be saved, Periscope shows an error and undoes the change.
- Only one Periscope runs per Windows user session. Starting it again while it runs, from any folder or under any file name, shows the open window and asks Windows to bring it to the front instead of starting a second copy.

To start Periscope at sign-in, put a shortcut to `periscope.exe` in the folder that `shell:startup` opens.

## Build

Requirements on Windows:

- Rust (stable) from [rustup](https://rustup.rs/), with the `x86_64-pc-windows-msvc` toolchain.
- Visual Studio 2022 Build Tools with the "Desktop development with C++" workload, for the MSVC linker.

```sh
cargo build --release
```

The result is `target/release/periscope.exe`. It links the C runtime statically, so it runs on a PC without the Visual C++ redistributable.

Run the tests with:

```sh
cargo test
```

For development, `cargo run` builds and starts a debug copy; its `periscope.json` lands next to the debug exe in `target/debug`. A debug copy runs beside a release copy, and only one debug copy runs at a time. Keep the two in different folders: each saves its whole list to its own folder's `periscope.json`, so copies sharing a folder undo each other's changes.

## Code

| Path | Role |
| --- | --- |
| `src/win.rs` | Reads processes, services and listening ports from Windows |
| `src/model.rs` | Builds the "Add program" list and decides status and port |
| `src/settings.rs` | Loads and saves `periscope.json` |
| `src/main.rs` | Refresh loop, window and tray wiring |
| `ui/app.slint` | The window, pages and tray menu |

Built with Rust and [Slint](https://slint.dev/) in its Fluent style.

## License

Periscope's code is under the [MIT license](LICENSE): copy, change and reuse it as you like.

Slint is used under the [Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md). It requires Slint's credit in the app, which Periscope shows on its "About Periscope" page in the tray menu. If you share a build of your own, keep that page, or use Slint under GPL-3.0 instead.

This is a personal project. Pull requests are not accepted; fork it instead.

## Later

- Check that a program's web address answers, not only that it runs.
- A tray icon color for the overall state, and a Windows notification when a program stops.
- Start or restart a program from the app.
- Details from the programs' own APIs, such as SABnzbd download speed or Radarr and Sonarr queues.
