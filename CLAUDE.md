# DiskTest – Projektübersicht

## Was ist DiskTest?

DiskTest ist eine Desktop- und CLI-Anwendung für nicht-destruktive Festplattentests auf Dateisystem-Ebene (inspiriert von Linux `badblocks`). In Version 2.0.0 wurde die Anwendung vollständig von Python/PySide6 nach **Rust** portiert.

## Architektur (Cargo Workspace)

- `crates/disktest-core`: Geteilte Library (`patterns`, `profiles`, `health`, `probe`, `platform`, `disk_info`, `file_manager`, `file_analyzer`, `session`, `settings`, `logger`, `error`, `engine`)
- `crates/disktest-cli`: CLI-Binary `disktest` (`clap`, `indicatif`, `ctrlc`, NDJSON-Option `--json`)
- `crates/disktest-gui`: GUI-Binary `disktest-gui` (`eframe` / `egui` 0.31, `rfd` für native Ordnerdialoge, System/Hell/Dunkel-Theme)

## Wichtige Design-Details

- **Musterreihenfolge:** `0x00` (`00`), `0xFF` (`FF`), `0xAA` (`AA`), `0x55` (`55`), `Random` (`RND`).
- **Random-Muster:** `ChaCha8Rng` mit `u64`-Seed. `skip_bytes` nutzt `set_word_pos` für schnelles Fortsetzen.
- **Chunk-Größe:** Standardmäßig `32 MiB` (`DEFAULT_CHUNK_SIZE`). `FileAnalyzer` nutzt dieselbe Chunk-Größe wie `TestEngine`.
- **Direct I/O:** Unter Windows wird `FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN` mit sektor-ausgerichteten `AlignedBuffer`-Instanzen und `K32EmptyWorkingSet`/`FlushFileBuffers` verwendet.
- **Session-Kompatibilität:** `disktest_session.json` (Version 1) wird atomar gespeichert (`.tmp` + `sync_all` + `rename`) und unterstützt Legacy-Felder der Python-Version (z.B. `"RANDOM"` → `"RND"`).
- **Dateinamen:** `disktest_001.dat` bis 6-stellig (`disktest_999999.dat`) mit automatischer Migration.
- **Sprache:** Alle UI-Texte, CLI-Ausgaben und Logs sind auf Deutsch.

## Build-Hinweis (Windows)

Falls `link.exe` nicht im Standard-`PATH` liegt, vor `cargo` die VS-2022-Build-Umgebung laden:

```powershell
cmd /c "`"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" && cargo test --workspace"
```

Hinweis: In PowerShell müssen Komma-Listen wie `--patterns '00,ff,aa,55,rnd'` in Anführungszeichen übergeben werden.
