# Rojo Manager

[![Release](https://img.shields.io/github/v/release/lClayk/Rojo-Manager)](https://github.com/lClayk/Rojo-Manager/releases/latest) [![Downloads](https://img.shields.io/github/downloads/lClayk/Rojo-Manager/total)](https://github.com/lClayk/Rojo-Manager/releases) [![Build](https://img.shields.io/github/actions/workflow/status/lClayk/Rojo-Manager/check.yml?branch=main&label=build)](https://github.com/lClayk/Rojo-Manager/actions/workflows/check.yml) [![License](https://img.shields.io/github/license/lClayk/Rojo-Manager)](LICENSE)

A tray app for Windows and macOS that runs the [Rojo](https://rojo.space) servers for all your Roblox projects, with an MCP server so AI agents can run them too.

![Rojo Manager with four projects, one of them serving](assets/screenshot.png)

- Start, stop, and watch a Rojo server per project, each on its own port, from the window or the tray menu.
- Link a project to its place, open it in Studio with one click, and let Rojo connect on its own.
- Install Rojo, Rokit, Wally, and other tools, and a project's pinned tools and packages.
- Crashed servers restart, failures and updates show as notifications, and app updates install with one click.
- Agents can do all of it through the bundled MCP server, and run Luau in Studio.

Questions, feedback, and release updates are on the [DevForum thread](https://devforum.roblox.com/t/4980026).

## Download and run

**Windows 10 or 11, x64.** Download **RojoManager-1.5.2-windows-x64.zip** from [Releases](https://github.com/lClayk/Rojo-Manager/releases/latest), extract it, and double-click **RojoManager.exe**. There is no installer and no administrator access is needed. The download is not code signed yet, so Windows SmartScreen may block the first run: click **More info**, then **Run anyway**. Or ask an agent to install it, as described under [Agents](#agents).

**macOS 11 or later (beta).** Download **RojoManager-1.5.2-macos.zip**, open it, and move **Rojo Manager.app** to Applications. It runs in the menu bar. The app is not notarized yet, so macOS blocks the first launch: open **System Settings > Privacy & Security** and click **Open Anyway**.

## Projects

Click **Add project** to add a folder with a `*.project.json` file, make a new project with `rojo init`, or convert a `.rbxl` place into a project (Rojo 7.7 or later). Each project gets a free port and its folder's name, with a number when another project has that name, such as the same folder in a git worktree. Click **Start**.

- **Set place** links the project to a Roblox place: paste a place ID or link, and **Open Studio** opens it. Type `local` for an unpublished place file the manager builds from the project.
- **Auto-connect** connects Rojo on its own while that place is open in Studio and the server runs.
- **Accept** and **Abort** show when Rojo waits for its first sync to be confirmed, with what accepting would add, change, and remove.
- **Pull** writes what Studio has back into the project's files with `rojo syncback`, for work done in Studio. It lists the files first. Studio's version wins, so files for instances Studio does not have are removed. Needs Rojo 7.7 or later and Lune.
- **Idle close** closes the place's Studio after that many minutes with nothing happening in it. Unsaved changes there are lost. Settings can turn it off for every project and for agents.
- **Show Studio** shows a Studio window that an agent opened hidden, and **Hide Studio** hides an open one again. One that belongs to no project gets a banner with **Show** instead, which turns to **Hide** once it is shown. A multiplayer playtest's server and client windows stay hidden with it and show with it, and showing it also brings back any dialog that waits for an answer. On Windows, a hidden Studio is also muted with its playtests until it is shown; turn that off with **Mute hidden Studio** in **Settings > Agents**. On macOS, a hidden Studio keeps its Dock icon, and clicking it shows the Studio. Playtests in a hidden Studio keep the mouse unlocked, so Studio can't move your cursor to it in first person or shift lock. **Settings > Agents** leaves that to the agent that opened it (it keeps the cursor unless the agent needs mouse lock), or makes it always or never happen.
- A **history icon** restores instances Rojo removed from Studio. The last 20 backups are kept per project.
- **Autostart** starts the server with the manager, and **Sourcemap** keeps `sourcemap.json` current for [luau-lsp](https://github.com/JohnnyMorganz/luau-lsp).
- **Wally**, **Rokit**, and **Aftman** install the project's packages and pinned tools. **Settings > Tools** installs and updates global tools through Rokit.
- **Remove** takes the project off the list and keeps its files, except a local place file the manager built.

The sync preview, Pull, Idle close, backups, and keeping your cursor need the bridge plugin described under [Agents](#agents).

Closing the window leaves the manager and its servers running in the tray. A dot on the tray icon is yellow while a server runs, green while Studio is connected, and red when a port is taken. **Quit** in the tray menu stops the servers.

## Agents

AI agents can run your Rojo servers, open places in Studio, connect the Rojo plugin, and run Luau in Studio through the MCP server that ships with the app. A short setup on first launch walks through the steps below, and **Settings > Agents** has them too.

1. In **Settings > Agents**, click **Install** next to **Studio plugin with agent bridge**, then restart Studio. Turn off the Creator Store Rojo in Studio so only one Rojo runs.
2. Under **Add to an agent**, click **Claude Code** or **Codex**, or **Other** for the config to paste into any other MCP client.

**Or let an agent set it up.** Ask an agent that runs shell commands, such as Claude Code or Codex, to "install Rojo Manager from github.com/lClayk/Rojo-Manager and set it up". It follows these steps:

1. `irm https://raw.githubusercontent.com/lClayk/Rojo-Manager/main/install.ps1 | iex` downloads the latest release, checks it against `SHA256SUMS.txt`, extracts it to `%LOCALAPPDATA%\Programs\RojoManager` (or uses the copy that is running), starts it, and adds the MCP server to Claude Code and Codex.
2. `RojoManagerMCP.exe setup` shows what is installed and what is missing. Every tool runs this way with `key=value` arguments, so the agent can finish before its session loads the MCP server: `setup install=bridge` installs the bridge plugin (with Rojo, Lune, and Rokit when they are missing), `app_settings changes.tray=true` changes a setting, and `setup done=true` closes the window's first-run setup.
3. You restart Studio, turn off the Creator Store Rojo if `setup` warns about it, and start a new agent session to load the tools.

| Tool | What it does |
| --- | --- |
| `list_projects` | Projects with their server state, port, linked place, and Rojo's status in Studio |
| `rojo_server` | Starts, stops, or restarts a project's server |
| `open_place` | Opens a project's place, a place ID, a saved version of a place, a `.rbxl` file, or a new baseplate in Studio, optionally connecting Rojo, without a window, or with an idle close |
| `rojo_session` | Connects or disconnects Rojo, accepts or aborts the first sync, restores backups, and pulls from Studio |
| `lane` | Gives an agent its own copy of a project, with its own server and Studio, for parallel work |
| `server_logs` | Reads a project's recent Rojo output |
| `studio_output` | Reads the Output of one Studio window and its playtest server |
| `manage_project` | Adds, creates, converts, changes, or removes projects |
| `setup` | Shows what is installed and what needs the user, installs app and bridge updates, and finishes the first-run setup |
| `app_settings` | Reads or changes the app's settings |
| `get_connected_instances` | Lists the Studio windows the bridge reaches |
| `close_studio` | Closes a Studio window, losing unsaved changes there |
| `execute_luau` | Runs Luau in a Studio window with plugin permissions |

`get_connected_instances`, `close_studio`, `execute_luau`, and `studio_output` can each be turned off in **Settings > Agents**, for when another Studio MCP already gives your agents the same tools. Settings and the setup note which of your agents' Studio MCPs have them.

Rojo Manager owns every server, so the window always shows what an agent did. Agents reach it through a local API protected by a random token. The bridge is the official Rojo plugin with a [small module](rojo_bridge/RojoManagerBridge.luau) added on your machine, and it talks to the manager on `localhost:34871`.

## Updates and data

The app checks for a newer release on launch and offers **Update now**, which installs it and restarts with the same servers running. Turn on **Beta updates** in Settings to also be offered beta versions: new versions published as GitHub pre-releases a day or so before everyone else gets them.

Projects and settings are in `%LOCALAPPDATA%\RojoManager` on Windows and `~/Library/Application Support/RojoManager` on macOS. The app has no account and no analytics. It contacts GitHub for releases and Roblox's public APIs to look up a place you link.

To uninstall, turn off startup in Settings, quit from the tray menu, and delete the application folder and the data folder. On Windows, also delete the **Rojo Manager** shortcut from the Start menu.

## Develop and build

The app is written in Rust, with a native window drawn by [GPUI](https://gpui.rs) and [GPUI Kit](https://gpui-kit.com). On Windows you need [Rust](https://rustup.rs) with the MSVC toolchain and the Windows SDK.

```powershell
cargo test --workspace
cargo build --release --workspace
cargo install cargo-about
.\package.ps1
```

`cargo run -p rojo-manager` runs the app, and `ROJO_MANAGER_DATA_DIR` points it at a separate data folder for testing. On macOS, build for `aarch64-apple-darwin` and `x86_64-apple-darwin`, then run `./package-macos.sh`.

## License

[GPL-3.0](LICENSE). Versions before 1.5 were released under MIT. Bundled dependencies keep their own licenses, included in the download's `licenses` folder. Rojo Manager is an independent project and is not affiliated with Roblox or the Rojo maintainers.

The files in [`rojo_bridge`](rojo_bridge) modify the Rojo plugin and are licensed under the [MPL-2.0](rojo_bridge/LICENSE), like [Rojo](https://github.com/rojo-rbx/rojo). Neither the app nor this repository contains Rojo. Rojo, its plugin, and Lune are downloaded from their official GitHub releases on your machine.
