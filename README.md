# taskrs

A small and fast replacement for the Windows 11 Task Manager, written in Rust with Win32 and Direct2D.

[Русская версия](README.ru.md)

![Processes](docs/processes.png)

| Dark | Light |
|---|---|
| ![Performance, dark](docs/performance-dark.png) | ![Performance, light](docs/performance-light.png) |

## Why

- Rows are on screen about 0.1 s after start, and about 0.15 s when it is already kept in memory.
- About 25 MB of private memory (the built-in one used about 100 MB on the same machine).
- A single exe without installer or runtime.

Measured on one machine, yours will differ.

## Features

- Processes, Performance, App history, Startup apps, Users, Details, Services and Settings pages, laid out like the original.
- Context menus of the original: end task and process tree, priority, affinity, efficiency mode, memory dump, services, startup entries.
- Can replace Task Manager, so Ctrl+Shift+Esc opens taskrs.
- Asks for administrator rights once, when you turn the replacement on.
- Light and dark theme and number format follow Windows. English and Russian.

## Download

Take `taskrs.exe` from [Releases](../../releases/latest). The exe is not signed, so SmartScreen may warn on the first start ("More info" → "Run anyway"). Or build it yourself, see below.

## Replace the built-in Task Manager

Turn it on in Settings, or run from the folder with the exe:

```powershell
.\taskrs.exe --install
```

This copies the exe to `Program Files\taskrs`, registers a logon task with highest privileges and sets the `Debugger` value of `taskmgr.exe` under Image File Execution Options. Use it from an administrator account.

Turn it off:

```powershell
& "$env:ProgramFiles\taskrs\taskrs.exe" --uninstall
```

The folder `Program Files\taskrs` can be deleted afterwards. Do not delete it while the replacement is on. If you did and Task Manager no longer opens, run this as administrator:

```powershell
reg delete "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe" /v Debugger /f
```

## What differs from the original

- Without administrator rights there is no per-process network usage and no startup impact.
- App history counts only since taskrs was started.
- Process grouping uses its own rules, so groups may differ.
- Not there yet: wait chain analysis, UAC virtualization, debugging, per-resource disk values, "minimize on use".
- Tested on Windows 11. Windows 10 gets a solid background instead of Mica and has not been tested.

## Build

```powershell
cargo build --release
```

Needs Rust 1.85 or newer with the MSVC toolchain.

## Add a language

1. Copy `src/lang/ru.txt` to `src/lang/xx.txt` and translate the right side of each line.
2. Add `("xx", include_str!("lang/xx.txt"))` to `LANGUAGES` in `src/lang.rs`.
3. `cargo test` lists the lines you missed.

`TASKRS_LANG=xx` and `TASKRS_THEME=light` or `dark` override the system settings for testing.

## License

[MIT](LICENSE). Not affiliated with Microsoft. The Task Manager icon is read from your own Windows at run time.
