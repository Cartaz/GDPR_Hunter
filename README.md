# GDPR Hunter

GDPR Hunter is a local-first Linux desktop privacy application written in **native Rust** (`iced` + `tiny-skia` Dark Neumorphism + `rusqlite` + `aes-gcm` + `zbus`).

## Architecture

- [`crates/gdpr-core`](crates/gdpr-core): Pure domain crate (zero UI, OS, SQLite, or network I/O dependencies) owning Case/Investigation/Claim state machines, GDPR Articles 12/15/17/19/21 policy & deterministic request composition, calendar/holiday deadline engine (`IT` statutory holidays from 2001 onward including 4 October from 2026+), deterministic artifact analyzer, SSRF network policy, strict model proposal parser, one-use proposal review registry, and RFC 6068 `mailto:` builder.
- [`crates/gdpr-infra`](crates/gdpr-infra): Persistence, cryptography, and bounded I/O (`AES-256-GCM` wire-format `GH1` 100% compatible with legacy Python archives, `org.freedesktop.secrets` keyring integration with `ExistingArchiveKeyMissing` hard-fail guard, atomic SQLite `v1..v11` migrations with 15 append-only/immutability triggers and lazy decryption, DNS-pinned SSRF-safe async research client, bounded cancellable OpenAI-compatible inference client, native `mailto:` handoff).
- [`crates/gdpr-ui`](crates/gdpr-ui): Native Dark Neumorphism desktop UI (`gdpr-hunter` binary) built on `Cartaz/rust-suite-common` (`suite-platform`, `suite-dbus`, `suite-ui`), zero WebEngine/Chromium runtime, clean `SIGINT`/`SIGTERM` shutdown.

## Install

```bash
./install.sh
```

Installs the optimized release binary exclusively into `~/Programmi/gdpr_hunter/gdpr-hunter`, together with the desktop entry and SVG icon.

## Run

```bash
~/Programmi/gdpr_hunter/gdpr-hunter
```

## Development validation

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

## Data locations & security

- Data directory (`0700`): `$XDG_DATA_HOME/gdpr-hunter/` (`gdpr_hunter.sqlite3` `0600`, `artifacts/` `0600`)
- Configuration (`0700`): `$XDG_CONFIG_HOME/gdpr-hunter/settings.json` (`0600`)
- Master encryption key: Linux Secret Service (`service="gdpr-hunter"`, `username="master-encryption-key-v1"`). If an existing archive is present and its key is missing, GDPR Hunter refuses to start without generating a replacement key or modifying archive files.
