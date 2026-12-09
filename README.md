# Dogr Shell

Dogr Shell is an early-stage Rust library for connecting to terminal session backends.
The first backend is [herdr-core](https://github.com/herdrdev/herdr-core); [Rex](https://www.superlogical.com/rex/docs/reference/api)
is the second. The goal is to let Dogr use the same machine, workspace, tab, and pane model with either backend.

**Status:** Milestones 1 and 2 are done: the unified model, the typed error, a fixture backend, the herdr-core adapter
(connection, world watch, terminal attachments with input and resize) and the services a desktop needs (documents,
machine administration, running a program, starting and killing terminals, file transfer). Milestone 3, the Rex adapter
for a server on this computer, is built (control connection, world watch, terminal attachments with snapshot restore,
input, resize and size ownership) and checked against a real Rex on an isolated socket. Milestone 4 is built: Rex over SSH
(the system `ssh` program forwards the server's Unix socket, and a scratch `sshd` checks it), the `dgr` command-line tool
with live sources (`--socket`, `--rex`), and the benchmark (`dgr bench run` and `dgr bench compare`) that measures herdr-core
and Rex with the same scenarios. The library side of Milestone 5 is built too: the small `live::Live` trait (the calls both
backends share: show the world, start a terminal, attach, stop, close; implemented by `herdr::HerdrLive` and
`rex::RexLive`), closing one Rex block without ending its session, and the Rex layout calls (split, move, swap, resize a
border, new window). Dogr Desktop uses both backends through them. The remaining benchmark scenarios (Milestone 6) are
not built. A stable API and releases do not exist yet. Until the first tag the API may change at any time.

## Scope

- Normalize session discovery, terminal layout, and the operations each backend supports.
- Keep initial terminal state, live output, keyboard input, resize rules, and reconnection behind backend adapters.
- Keep rendering, desktop UI, and machine configuration outside this library. This project is not a shell or terminal emulator.

## Three ways to use it

| Use | How | State |
|---|---|---|
| Inside Dogr Desktop | A path dependency on the `dogr-shell/` submodule. | Built; Dogr Desktop runs on the library's types and offers herdr-core or Rex when a machine is added. |
| As a library in your own program | A git dependency with a release tag, `dogr-shell = { git = "https://github.com/mithyer/dogr-shell", tag = "vX.Y.Z" }`. Not on crates.io yet (`publish = false`; see the design, D20). | No tag exists yet. |
| As a command-line tool | One program, `dgr`, to look at a backend's world (`info`, `world`, `watch`) and to measure backends against each other (`bench`). | Built (`cargo run -p dogr-shell-cli -- ...`). Sources: built-in synthetic worlds, a saved world file, a running herdr-core or a running Rex (also over SSH). |

Cargo features: `herdr` (the herdr-core adapter) and `rex` (the Rex adapter; it brings in `tungstenite` for the WebSocket framing), both on by default.

## Design

The design draft, decisions, unified model, output format, packaging and benchmark plan are in [docs/design.md](docs/design.md).
Section 3.1 says how each of the three uses depends on the library, and section 11 fixes the command-line output.

## Development

The pinned Rust toolchain is declared in `rust-toolchain.toml`. The library builds on its own; it does not require a Dogr Desktop checkout.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

The live tests (`tests/herdr_live.rs`) start their own isolated herdr-core and are skipped unless asked for. They need
the `hc` program of a herdr-core installation:

```sh
DOGR_SHELL_HC=$(command -v hc) cargo test --test herdr_live -- --ignored --test-threads=1
```

The Rex live tests (`tests/rex_live.rs`) do the same with a scratch Rex server (own socket, state folder and `HOME`, under
`/tmp`). They need the `rex` program of a Rex installation, and there is deliberately no default for it:

```sh
DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" cargo test --test rex_live -- --ignored --test-threads=1
```

Try the command-line tool on its built-in synthetic worlds (no backend is contacted):

```sh
cargo run -p dogr-shell-cli -- world              # a table on a terminal, JSON when piped
cargo run -p dogr-shell-cli -- info --stub rex --json
cargo run -p dogr-shell-cli -- world --redact --json
```

Look at a running backend (read only; `watch` prints one world per change, as JSON Lines):

```sh
cargo run -p dogr-shell-cli -- world --socket /path/to/herdr.sock
cargo run -p dogr-shell-cli -- watch --count 3 --rex ssh://me@host
```

Measure a backend. By default `bench run` starts a scratch instance of the backend it is told to (its own folder under
`/tmp`, a clean environment, only its own processes stopped, and an error if one is left), so nothing of yours is touched:

```sh
export DOGR_SHELL_HC=$(command -v hc)
export DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex"
cargo run --release -p dogr-shell-cli -- bench run echo-latency --backend herdr > herdr.jsonl
cargo run --release -p dogr-shell-cli -- bench run echo-latency --backend rex   > rex.jsonl
cargo run --release -p dogr-shell-cli -- bench compare herdr.jsonl rex.jsonl
```

The scenarios are `first-byte`, `live-ready`, `ready-offset`, `echo-latency` and `resize-settle`; `--samples`, `--warmup`,
`--history N[,N...]` and `--grid COLSxROWS` change them. Running on a backend that is already running (`--socket`, `--rex`)
adds and removes one terminal there and therefore needs `--allow-attach`. `compare` exits with status 2 and says why when
the two files were measured differently (grid, credit policy, probe, transport); `--force` compares anyway and lists the
differences as warnings. Use a release build for numbers you want to quote: a debug build is several times slower.

The benchmark's live tests start scratch instances too and need both programs:

```sh
cargo test -p dogr-shell-cli --test live_cli --test live_bench -- --ignored --test-threads=1
```

To keep build output off the internal disk, set `CARGO_TARGET_DIR`, or put `[build] target-dir = "<path>"` in a
`.cargo/config.toml` that you do not commit. Never commit a machine's own path.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
