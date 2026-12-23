# Voxi

<img src="assets/voxi-readme.svg" alt="Voxi icon" width="96" height="96">

Copy text & press `Alt+1` to hear it. Press again to stop. Voxi runs in the Windows tray & reads locally with Microsoft Guy or Eva.

## Install or upgrade

1. Download the Windows x64 ZIP & its `.sha256` file from [Releases](https://github.com/JamesMDon/Voxi/releases/latest).
2. Compare the checksum with `Get-FileHash .\voxi-*-windows-x64.zip -Algorithm SHA256` before extracting.
3. Extract to a permanent folder & run `Voxi.exe`. To upgrade, exit Voxi first & replace the package files in the same folder. Keep `runtime\natural` if you have Guy installed.

The portable app uses an installed Microsoft Eva voice. For the optional offline Guy voice, exit Voxi & run this in the extracted folder.

```powershell
powershell -ExecutionPolicy Bypass -File scripts/setup-guy.ps1
```

## Controls

| Default | Action |
| --- | --- |
| `Alt+1` | Read the clipboard or stop playback |
| `Alt+2` | Cycle Slow, Mid & Fast (SAPI rates 0, 5 & 10) |
| `Alt+3` | Switch voice |
| `Alt+4` | Exit |

Left-click the tray icon to read or stop. Hover to check voice, speed & playback state. Right-click for the menu. Read/Stop, speed & voice update while the menu is open. Selecting Stop never starts another reading.

Choose **Hotkeys** to switch the modifier to `Ctrl+Alt` or `Ctrl+Shift`. The number keys stay the same. If another app has claimed a shortcut, Voxi keeps your working set. If the conflict happens at launch, the tray stays usable. Choose the same preset to retry. Bare Alt still works normally.

Speed changes keep your place. Eva changes speed directly. Guy restarts at the current word & may repeat it. New speed announcements replace previous ones.

Voxi queues two seconds of silence to reduce clipped Bluetooth endings. If the output rejects that silence, the reading keeps playing. The icon shows Ready during silence. Polling stops when the queue finishes or you stop playback.

If a device disconnects, reconnect it or select the desired output in Windows, then press Read. Voxi can reopen a failed output on request. It won't automatically replay a reading on another device.

## Filters

- **Cleanup** reads Markdown labels & table cells, skips divider rows, shortens URLs, decodes HTML entities & removes standalone UI prompts. An intentional `:|` still reaches the voice.
- **Pronunciation** applies custom words, name corrections & spoken math such as `!=`, `≤` & `2*3`.
- **Acronyms** expands shorthand such as AFAIK & the standalone uppercase FR.
- **Emoji** reads common emoji as words.

Choose **All**, **None** or individual categories. Custom marks a mix of categories. None still normalizes whitespace & unsafe control characters. Voxi escapes XML for Eva. Voice & speed announcements use built-in rules only.

### Custom pronunciations

Choose **Filters > Edit pronunciations…**. Add one entry per line to `%APPDATA%\Voxi\words.txt` & save. With Pronunciation on, changes apply to the next clipboard reading.

```text
SQL = sequel
Studio Ghibli = Studio Ghee-blee
C++ = C plus plus
```

Matches ignore case. The longest matching phrase wins. For duplicates, the last valid entry wins. Voxi skips comments starting with `#` & blank entries. Replacements are spoken literally, so they cannot trigger another dictionary entry.

Voxi saves voice, speed, filters & hotkeys in `%APPDATA%\Voxi\settings.txt`.

## Build

Voxi requires Windows, Rust 1.80 or newer & the Windows SDK resource compiler.

```powershell
cargo build --release --locked
```

The executable is written to `target/release/Voxi.exe`.

Guy is the default. Voxi enables the tray & shortcuts before warming Guy in the background. An early read cancels the muted warmup. If Guy cannot initialize or rejects a reading, Voxi can fall back to Eva.

Voxi uses registration-free COM activation & accepts only a confirmed local Guy voice. During enumeration it uses a temporary offline configuration. Setup & cleanup are transactional. Voxi leaves existing or modified adapter settings alone.

To add Guy to the release build, run this from the repository root.

```powershell
powershell -ExecutionPolicy Bypass -File scripts/setup-guy.ps1 -Destination .\target\release\runtime\natural
```

The script verifies both downloads by SHA-256 & extracts only the 64-bit runtime files Voxi needs. Microsoft files stay outside version control. See [third-party notices](THIRD_PARTY_NOTICES.md) for sources & licenses.

## Development

```powershell
cargo fmt -- --check
cargo test --all-targets --locked
cargo clippy --all-targets --locked -- -D warnings
```

## Releases

Run `pwsh -NoProfile -File scripts/package.ps1` to build a Windows x64 ZIP &
SHA-256 checksum in `dist/`. Packaging requires PowerShell 7 & the
`x86_64-pc-windows-msvc` Rust target. It includes setup instructions & licenses,
but excludes downloaded Microsoft components.

Update the version in `Cargo.toml` & `Cargo.lock`, merge the change, then push a
matching `vX.Y.Z` tag. CI checks formatting, tests, & Clippy before packaging
that exact revision & creating a draft GitHub release. Review its notes & ZIP
before publishing.

## License

Choose [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE).
