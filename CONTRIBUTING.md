# Contributing

Rojo Manager is built and maintained by one person, me. That shapes how contributions work: reviewing takes my time, so the best help is the kind that is quick to check. Bug fixes and small improvements from people who use the app every day are the most welcome.

## The best way to help

You don't need to write code to help:

- **Report bugs** with the [bug template](https://github.com/lClayk/Rojo-Manager/issues/new/choose), including the version and steps to reproduce.
- **Point out duplicates** by commenting with a link to the original issue.
- **Say when something is fixed.** If an open issue no longer happens on the latest release, comment with the version you checked.
- **Test an open pull request** and comment with what you saw. That beats opening a second pull request for the same thing.

Search open issues and pull requests before opening a new one. Ideas go in the feature request template.

## What Rojo Manager holds to

Changes that break these are unlikely to land, however well they're written:

- **Light at rest.** It sits in the tray next to Studio all day. Idle CPU stays at zero: no timers that tick for nothing, no repainting animations, no polling faster than the thing it watches can change.
- **Portable and private.** No installer, no admin rights, no account, no analytics. Settings live in the data folder, never next to the app.
- **No redistributed tools.** Rojo, its plugin, Lune, and robloxstudio-mcp are downloaded from their official sources on the user's machine. Don't vendor or bundle their code.
- **Agents are first-class.** What a person can do in the window, an agent should be able to do through MCP, and the window shows what an agent did.
- **Simple over clever.** The smallest change that fully solves the problem. Deleting code beats adding it.

## Pull requests

### Fix one problem

One bug or one improvement per pull request, with everything it needs: code, tests, and docs. Cleanups, refactors, and a second fix go in their own pull requests. A small fix for an obvious bug needs no issue. For anything bigger, open an issue first, so we can agree on the shape before you build it.

### Show that it works

Say how you found the problem, what you changed, and how you checked it. "Tests pass" alone is not enough. UI changes need before and after screenshots, and changes to motion or timing need a short video. Upload them to the pull request instead of committing them.

Take screenshots with a test data folder and made-up projects (see [Setup](#setup)), so no real project names, paths, or place IDs show up.

### Hit every surface

Before you open it, run:

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Then check every place your change reaches:

- **Window:** the main list, Settings, banners, notices, dialogs, and the tray menu.
- **Agents:** a new capability usually needs an MCP tool in `crates/mcp/src/tools.rs` and a control API route in `crates/core/src/control.rs`.
- **Bridge:** a change to `rojo_bridge/RojoManagerBridge.luau` needs `BRIDGE_VERSION` in `crates/core/src/tooling.rs` raised to match its `VERSION` (a test checks this). Older bridges stay in use until people update them, so keep them working.
- **Ways back:** anything you can turn on, you can turn off and see.
- **Docs:** the README is the user guide. Update the section your change makes wrong.

Tests should cover behavior that can break, at the lowest layer that fails without your fix. Extend an existing test before adding a new one.

### Title and description

A conventional commit title in plain words: `fix: bridge reconnects after a server restart`. Start the description with the problem in a sentence or two, then the fix, then how you checked it. Keep the pull request mergeable with `main`. Pull requests are squash-merged.

### How pull requests land

Small fixes and improvements that look right are usually merged as they are.

A big feature is usually not merged directly. It works as a reference instead: I look at how it behaves, take what fits, and rebuild or adjust it to match the rest of the app. That's still a real help, since a working version answers most of the design questions. If you'd rather your code land as written, keep the change small or talk it through in an issue first.

There is no promised review time, and a pull request that follows all of this can still be closed if it doesn't fit. I'll say why when I close one.

## Forks

Forks are welcome, including for changes that don't fit here. Give yours its own name, and make clear it isn't the official Rojo Manager.

## Setup

See [Develop and build](README.md#develop-and-build). Run the app against a separate data folder, so testing never touches your real projects or settings:

```powershell
$env:ROJO_MANAGER_DATA_DIR = "$env:TEMP\rm-test"
cargo run -p rojo-manager
```

## Security

Report security problems privately, as described in [SECURITY.md](SECURITY.md), not in a public issue.

By contributing, you agree that your work is licensed under the [MIT license](LICENSE), or the [MPL-2.0](rojo_bridge/LICENSE) for files in `rojo_bridge`.
