# Architecture

How the workspace is split, which way the crates depend on each other, and the rules that keep
it that way. [CONTRIBUTING.md](../CONTRIBUTING.md) has the ground rules for the code itself.

## Crates

| Crate | What it holds | Depends on |
| --- | --- | --- |
| `hay-formats` | File formats H-files reads: Office Open XML, Markdown, EXIF, text encodings, highlighting, design files' thumbnails | nothing of H-files |
| `hay-notes` | The changeset format and the changelogs (app and xtask) | nothing of H-files |
| `hay-core` | The directory model, sorting, filtering, the index, archives, `wide()` | formats |
| `hay-remote` | SFTP, WebDAV and phones behind the `Fs` trait | core |
| `hay-ui` | The design system and GPUI widgets: theme, icons, motion, text input, popups | core |
| `hay-platform` | What the app asks of the operating system, behind neutral types | core, remote |
| `hay-indexd` | The optional search service (NTFS MFT and USN journal) | core |
| `hay-app` | The app: windows, tabs, panes, settings, and the glue to the platform layer | all of the above |

`hay-app` is a library (`hay_app`); `hay.exe` is a `main.rs` that calls `hay_app::run`, so
tests and benchmarks use the same code.

Dependencies only point down the table. Nothing depends on `hay-app`, and only `hay-app` and
`hay-ui` depend on GPUI. Cargo enforces both: a crate can't name what it doesn't depend on.

GPUI and its Windows platform are patched copies of the crates.io packages in `third_party/`;
the changes are kept as patch files there, and `cargo xtask gpui-patches check` compares the
copies with them ([third_party/README.md](../third_party/README.md)).

## The platform layer

Everything that calls the operating system lives in `hay-platform`, one module per system
(`hay_platform::windows`; Linux and macOS get theirs beside it). Its root modules (`types`,
`error`, `paths`, `http`, `takeover`, `tray`, `menu_handler`) hold the neutral types every
system shares.

The app sees the platform through `crates/app/src/platform.rs`:

- `crate::shell::Shell`, the trait for everything tests replace with a fake (file operations,
  menus, places, icons...). `SystemShell` is the real one; its implementation is glue in
  `crates/app/src/platform/windows.rs`, because it combines the platform with app state.
- `platform::sys`, plain functions for system queries tests don't replace, with the same
  signatures on every system.
- Facades (`takeover`, `tray`, `http`, `context_menu`) for the larger pieces.

When the platform needs something of the app (a setting, translated words, the version), the app
passes it in. The text users see for a platform error is the app's: `PlatformError` converts to
`ShellError`, whose messages are in the app's locales.

Code that only exists on Windows by nature (the uninstaller, the legacy tools) is declared under
`#[cfg(windows)]` and may call `hay_platform::windows` directly. Everything else goes through the
facades, so a port adds modules instead of editing shared code.

## Shared helpers

Use these instead of writing another copy:

- `hay_core::wide(s)`: a NUL-terminated UTF-16 string for the Windows API.
- `hay_platform::spawn_thread(name, f)`: a named background thread whose spawn failure is logged.
- `hay_platform::paths`: H-files's folders under `%APPDATA%` and `%LOCALAPPDATA%`.

## Components

`hay_ui::components` holds the controls every page draws the same way: `Button` (outlined,
accent, subtle, danger; row and dialog sizes), `IconButton`, `Toggle` (a toolbar button that stays
pressed), `Switch`, `Checkbox`, `Card` (a settings or Properties card), `MenuRow` and
`DialogButtons`. Each is a GPUI `RenderOnce` built from explicit inputs (its text, icon, state and
handlers): it reads no app state or settings, takes its sizes and colors from the theme, and
reports its role, name and state to screen readers. New UI uses them instead of writing a local
copy; when a control needs a look none of them has, add it as a variant there. `into_div()` hands
back the drawn `div` for what only the app adds (a tooltip below a toolbar button, the toolbar's
keys).

## Rendering

- `render` draws. It doesn't talk to the system, write files, or build a copy of the state only
  to compare it with the last frame's. To find out whether something changed, compare a revision
  counter (`Selection::revision`, the listing's generation and version) or the fields in place.
- State that a view shows is changed through methods that call `cx.notify()`.
- Lists that can be long are shared (`Arc<[T]>`, `Rc<[T]>`) or borrowed, not cloned per frame.

## What checks this

- **Cargo:** the dependency direction above.
- **Lints** (workspace `Cargo.toml`, `clippy.toml`): every `unsafe` block does one operation and
  has a `// SAFETY:` comment; modules are `foo.rs` beside `foo/` (no `mod.rs`); std's locks are
  disallowed in favor of `parking_lot`.
- **Source checks** (`crates/app/src/tests/source_checks.rs`): shared app code names neither the
  `windows` crate nor `platform::windows`; no `#[path]`; no other copy of `wide()`; nothing starts
  PowerShell but "Open in Terminal"; UI text comes from the locales; colors and sizes come from
  the theme; no source names one particular third-party program.
- **CI:** the portable crates (`hay-core`, `hay-formats`, `hay-notes`, `hay-remote`,
  `hay-platform`) are also checked on Linux, so Windows-only code can't slip into them unnoticed.
