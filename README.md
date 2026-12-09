# Dogr Shell

Dogr Shell is an early-stage Rust library for connecting to terminal session backends.
The first backend is [herdr-core](https://github.com/herdrdev/herdr-core); [Rex](https://www.superlogical.com/rex/docs/reference/api)
is the second. The goal is to let Dogr use the same machine, workspace, tab, and pane model with either backend.

**Status:** Milestones 1 and 2 are done: the unified model, the typed error, a fixture backend, the herdr-core adapter
(connection, world watch, terminal attachments with input and resize) and the services a desktop needs (documents,
machine administration, running a program, starting and killing terminals, file transfer). Milestone 3, the Rex adapter
for a server on this computer, is built (control connection, world watch, terminal attachments with snapshot restore,
input, resize and size ownership) and checked against a real Rex on an isolated socket. Rex over SSH is built too
(Milestone 4, first part: the system `ssh` program forwards the server's Unix socket, and a scratch `sshd` checks it);
the command-line flag for it and the benchmark scenarios are still to do. A stable API and releases do not exist yet.
Until the first tag the API may change at any time.

## Scope

- Normalize session discovery, terminal layout, and the operations each backend supports.
- Keep initial terminal state, live output, keyboard input, resize rules, and reconnection behind backend adapters.
- Keep rendering, desktop UI, and machine configuration outside this library. This project is not a shell or terminal emulator.

## Three ways to use it

| Use | How | State |
|---|---|---|
| Inside Dogr Desktop | A path dependency on the `dogr-shell/` submodule. | In progress (milestone M2e). |
| As a library in your own program | A git dependency with a release tag, `dogr-shell = { git = "https://github.com/mithyer/dogr-shell", tag = "vX.Y.Z" }`. Not on crates.io yet (`publish = false`; see the design, D20). | No tag exists yet. |
| As a command-line tool | One program, `dgr`, to look at a backend's world (`info`, `world`, `watch`) and to measure backends against each other (`bench`). | Planned (milestone M2f). Today the tool is still called `dogr-shell-bench` and has `info` and `world`, on built-in synthetic worlds only. |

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
cargo run -p dogr-shell-bench -- world              # a table on a terminal, JSON when piped
cargo run -p dogr-shell-bench -- info --stub rex --json
cargo run -p dogr-shell-bench -- world --redact --json
```

To keep build output off the internal disk, set `CARGO_TARGET_DIR`, or put `[build] target-dir = "<path>"` in a
`.cargo/config.toml` that you do not commit. Never commit a machine's own path.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
