# Git Easy

A friendly Git app for beginners, written in Rust with [GPUI](https://www.gpui.rs) (+ gpui-component).
Open or download a project, see what changed, save (commit), send (push) and get (pull) — with extra help for **Godot** projects
(scene files like `game.tscn` never get conflict markers; readable scene diffs; safe discard; Git LFS setup).

## Download
Grab `GitEasy-windows-x64.zip` from the [Releases](../../releases) page, unzip, run `GitEasy.exe`. Git must be installed.

## Features
- Welcome screen: open, download (clone), start a new project, recent projects
- Changes: pick files, write a summary, save; discard with a 30-day safety copy; undo last save; set changes aside
- Branches: switch, create, merge; Get / Send / Check
- History with a branch graph and per-file diffs
- Godot helpers: one-click setup, incoming-scene warning, simple scene view, conflict buttons (Keep mine / Keep theirs)
- Sign-in help for GitHub tokens, Git LFS setup, “What Git did” (shows the real commands)
- Light / dark theme, animated start-up

## Build
```
cargo build --release
```
On Windows run it from the *x64 Native Tools Command Prompt for VS 2022* (needs the C++ build tools + Windows SDK).
`vendor/` holds small patches so GPUI 0.3 compiles on older Rust versions; it is harmless on newer ones.

## GPUI notes
Release build ≈ 10 min on 2 cores; Linux binary ≈ 40 MB. Pre-1.0 API; no built-in text input (uses gpui-component);
`gpui_platform` needs the `x11`/`wayland` features on Linux. Backend (`src/git.rs`) just shells out to the real `git`.
