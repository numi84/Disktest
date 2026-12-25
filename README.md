# DiskTest (Rust Edition)

Nicht-destruktive Festplattentests auf Dateisystem-Ebene – inspiriert von Linux `badblocks`.
In Version **2.0.0** vollständig nach **Rust** refaktoriert, als Cargo-Workspace mit geteilter Core-Bibliothek, vollwertiger **CLI** und nativer **egui/eframe-GUI**.

> Der frühere Python/PySide6-Stand bleibt vollständig in der Git-Historie erhalten.

## Projektstruktur

```text
Disktest/
├── Cargo.toml                  # Workspace-Manifest
├── Cargo.lock                  # Genaue Abhängigkeitsversionen
└── crates/
    ├── disktest-core/          # Geteilte Kernbibliothek
    │   └── src/
    │       ├── engine.rs       # Test-Engine (Schreiben/Verifizieren, Double-Buffering, Direct I/O, adaptives Timeout)
    │       ├── patterns.rs     # Muster: 0x00, 0xFF, 0xAA, 0x55, Random (ChaCha8Rng mit Seed)
    │       ├── profiles.rs     # Geräte-Profile (Auto, SSD/NVMe, HDD, USB)
    │       ├── health.rs       # NVMe Health-/SMART-Snapshot (Vorher/Nachher)
    │       ├── probe.rs        # Schneller Fake-Kapazitätstest (Wrap-Around / Null-Seiten)
    │       ├── file_manager.rs # Dynamische Dateinamen (disktest_001.dat bis 6-stellig) & Migration
    │       ├── file_analyzer.rs# Muster-Erkennung, Kategorisierung, Lückenfüllung & Expansion
    │       ├── session.rs      # Atomare JSON-Session-Persistenz (kompatibel mit v1) & Laufwerk-Scan
    │       ├── settings.rs     # Persistente Benutzereinstellungen (settings.json)
    │       ├── disk_info.rs    # Laufwerks-, Bus- (NVMe/SATA/USB) & FAT32-Erkennung
    │       ├── logger.rs       # Datei-Logger (disktest_YYYYMMDD_HHMMSS.log)
    │       ├── error.rs        # Typisierte Fehler (thiserror)
    │       └── platform/       # Windows (FILE_FLAG_NO_BUFFERING Read/Write, IOCTL) & POSIX
    ├── disktest-cli/           # Kommandozeilen-Programm (`disktest`)
    └── disktest-gui/           # Desktop-GUI (`disktest-gui`, egui/eframe + rfd)
```

## Features

- **Geräte-Profile (`auto` / `ssd` / `hdd` / `usb`) & Muster-Vorschlag vor Teststart:** Erkennt `NVMe`/`SATA`/`USB`/`SD` und `SSD`/`HDD` automatisch (unter Windows per IOCTL, unter Linux via `/proc/mounts` + `/sys/block`). `ssd` und `usb` nutzen standardmäßig schonendes 1× `Random` (spart ~80 % TBW, erkennt Fake-Sticks); `usb` verwendet 8-MB-Chunks. Die GUI zeigt unterhalb der Testmuster ein Empfehlungsbanner samt Button **„Empfehlung übernehmen“** und fragt vor dem Start nach, falls die Auswahl vom erkannten Laufwerkstyp abweicht. Die CLI bietet `disktest info` mit Typ/Empfehlung/Begründung sowie `disktest run --confirm` für eine interaktive Vorab-Bestätigung.
- **Dateisystem- & FAT32-Schutz:** Erkennt u. a. `NTFS`, `exFAT`, `FAT32` und begrenzt die Dateigröße auf FAT32 automatisch auf ≤ 2 GB (4-GB-Limit)
- **Direct I/O (Lesen & Schreiben) + Double-Buffering:** Sektor-ausgerichtete `AlignedBuffer` für `FILE_FLAG_NO_BUFFERING` beim Lesen und Schreiben sowie Producer-Consumer-Pipelining für hohe NVMe-Durchsätze
- **Adaptives Slow-I/O-Timeout & Chunk-Auswahl:** Wählbare Chunk-Größe (`4`–`64 MB`) in CLI & GUI sowie dynamisch skalierende Timeout-Schwelle gegen Falsch-Warnungen auf USB-2.0-Sticks
- **NVMe-Health-/SMART-Snapshot:** Optionales Auslesen von Temperatur, Available Spare, Percentage Used und Media Errors vor und nach dem Test (ohne Admin-Rechte, sauberer Fallback auf USB)
- **Fake-Kapazitäts-Schnelltest (`probe`):** Erkennt Wrap-Around und Null-Seiten deutlich schneller als ein Volltest
- **5 Testmuster:** `0x00`, `0xFF`, `0xAA`, `0x55`, `Random` (reproduzierbar via `ChaCha8Rng`-Seed inkl. O(1)-Sprung bei Resume)
- **Pause/Resume & atomare Sessions:** Speichert `disktest_session.json` atomar (`.tmp` + `sync_all` + `rename`), kompatibel mit Version 1
- **Automatische Recovery:** Erkennung verwaister Testdateien, Kategorisierung, Datei-Expansion und Lückenfüllung

## Voraussetzungen

- Rust-Toolchain (`rustc` / `cargo`, getestet mit `1.92.0`)
- Unter Windows: MSVC Build Tools (Visual Studio 2022 Build Tools mit C++-Workload)

## Build & Tests

```powershell
# Wenn link.exe nicht im PATH liegt (Windows Build Tools):
cmd /c "`"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" && cargo build --workspace --release"

# Tests ausführen
cargo test --workspace

# Linting
cargo clippy --workspace --all-targets
```

Nach dem Release-Build liegen die eigenständigen Binaries unter:
- `target\release\disktest.exe` (CLI)
- `target\release\disktest-gui.exe` (GUI)

### Build unter Linux

Die gesamte Workspace-Codebasis ist plattformübergreifend ausgelegt (`posix_fadvise`, `statvfs`, `/proc/mounts` + `/sys/block`).

```bash
# CLI (ohne zusätzliche Desktop-Bibliotheken)
cargo build --release -p disktest-cli

# GUI (Debian/Ubuntu: Systembibliotheken für egui/eframe & rfd)
sudo apt install libgtk-3-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libgl1-mesa-dev
cargo build --release -p disktest-gui
```

> Hinweis: `O_DIRECT` und NVMe-S.M.A.R.T. fallen unter Linux derzeit sauber auf `posix_fadvise(POSIX_FADV_DONTNEED)` bzw. deaktiviertes Health-Monitoring zurück.

### Automatische Builds (GitHub Actions)

Der Workflow [`.github/workflows/build.yml`](.github/workflows/build.yml) führt bei jedem Push auf `main`, bei Pull Requests, manuell (`workflow_dispatch`) sowie bei Release-Tags (`v*`) automatisch `clippy`, Tests und Release-Builds für **Linux** (`ubuntu-latest`) und **Windows** (`windows-latest`) aus:
- **Artefakte:** Unter dem Tab **Actions** stehen `disktest-linux-x86_64` (`.tar.gz` + `.sha256`) und `disktest-windows-x86_64` (`.zip` + `.sha256`) 30 Tage zum Download bereit.
- **Releases:** Ein Tag-Push (z. B. `git tag v2.0.0 && git push origin v2.0.0`) veröffentlicht beide Archive automatisch als GitHub Release.

## GUI starten

```powershell
.\target\release\disktest-gui.exe
```

Tastenkürzel in der GUI:
- `Ctrl+S` – Start / Fortsetzen
- `Ctrl+P` – Pause
- `Esc` – Stop (mit Bestätigung)
- `Ctrl+L` – Log leeren
- `Ctrl+Q` – Beenden

## CLI-Verwendung

```powershell
# Verfügbare Laufwerke (inkl. Dateisystem, Bus, Medientyp & empfohlenem Profil) anzeigen
disktest info
disktest info D:\ --json

# Neuen Test mit automatischer Profil-Erkennung (SSD/NVMe, HDD, USB) starten
disktest run D:\ --size-gb 50

# Vor Teststart Laufwerkserkennung & Muster-Empfehlung interaktiv bestätigen
disktest run D:\ --size-gb 50 --confirm

# Explizites Profil oder eigene Muster / Chunk-Größe / Timeout angeben
disktest run D:\ --profile ssd --size-gb 50
disktest run E:\ --profile usb --whole-drive --io-timeout-secs 60
# Hinweis: In PowerShell die Musterliste in Anführungszeichen setzen
disktest run D:\ --size-gb 50 --file-size-mb 1024 --patterns '00,ff,aa,55,rnd'

# Schneller Fake-Kapazitätstest (erkennt Wrap-Around / Null-Seiten)
disktest probe E:\ --size-gb 1 --block-size-mb 1

# Ganzes Laufwerk testen und Logs im Benutzerordner ablegen
disktest run D:\ --whole-drive --log-in-userdir

# Unterbrochene Session fortsetzen (z.B. nach Ctrl+C)
disktest resume D:\

# Nach Sessions und verwaisten Dateien auf allen Laufwerken scannen
disktest scan --depth one

# Vorhandene Testdateien analysieren
disktest analyze D:\ --file-size-mb 1024

# Session aus verwaisten Dateien rekonstruieren (optional Lücken füllen & Dateien vergrößern)
disktest recover D:\ --file-size-mb 1024 --expand-smaller --fill-gaps --start

# Testdateien löschen
disktest clean D:\
disktest clean D:\ --include-session --yes
```

Alle Hauptbefehle unterstützen `--json` für maschinenlesbare Ausgabe (bei `run`/`resume` als NDJSON-Stream).

### Exit-Codes der CLI

| Code | Bedeutung |
|------|-----------|
| `0` | Erfolgreich abgeschlossen, 0 Fehler |
| `1` | Kritischer Fehler / ungültige Eingabe |
| `2` | Test abgeschlossen, aber Verifikations-/IO-Fehler gefunden |
| `130` | Durch `Ctrl+C` unterbrochen (Session wurde gespeichert) |
