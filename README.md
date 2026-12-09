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

## The `dgr` tool: commands and the backend calls behind them

`dgr` goes through the library, so one command runs on either backend. The tables say what each command does and which
calls of herdr-core and of Rex it makes. The facts are from the code (`src/herdr/`, `src/rex/`) and the design page
(sections 10 and 11).

### Commands

| Command | What it does | Changes anything on the backend? |
|---|---|---|
| `dgr info` | Which backend, its version, and what it can do (the capabilities a client decides by). | No |
| `dgr world` | One snapshot of the world: machines, workspaces, tabs, panes. A table on a terminal, JSON when piped. | No |
| `dgr watch` | The world again at every change, one JSON object per line, until the backend goes away. | No |
| `dgr bench run <scenario>` | Measures one scenario and prints JSON Lines (a short summary goes to standard error). | Yes: starts and ends one terminal. It does so on a scratch instance it makes itself, unless `--allow-attach` is given. |
| `dgr bench compare a.jsonl b.jsonl` | Compares two record files; exit status 2 when they were measured differently (`--force` compares anyway). | No (reads files) |

Options of every command: `--json` (also the default when the output is not a terminal) and `--redact` (replaces names,
folders, titles, hosts and ids with placeholders, so the output can be shared).

### Choosing the backend (the source)

| Option | Source | Contacts a backend? |
|---|---|---|
| `--stub herdr` or `--stub rex` | A built-in synthetic world. The default when nothing is given. | No |
| `--fixture <file>` | A world file written earlier by `world --json`. | No |
| `--socket <path>` | A running herdr-core, through its own Unix socket (an absolute path; a session name is not looked up yet). | Yes |
| `--rex <address>` | A running Rex server: `unix:///path`, an absolute path, or `ssh://[user@]host[:port]` (with `--ssh-config` and `--ssh-identity`). The system `ssh` forwards the server's socket; the tool never starts a Rex server. | Yes |
| `--backend herdr` or `--backend rex` (only `bench run`) | A scratch instance that `dgr` starts and removes itself. The programs come from `--hc` and `--rex-program`, or from `DOGR_SHELL_HC` and `DOGR_SHELL_REX`. | Only its own |

### What each backend is asked

| Step | Used by | herdr-core | Rex |
|---|---|---|---|
| Connect and learn the capabilities | every live command | `hello` on the core's Unix socket (JSON-RPC 2.0, one message per line; the reply lists the methods) | WebSocket `GET /api/control`, then `server.version` and `server.status` |
| Read the world | `world`, `watch`, `bench` | The event stream `events.subscribe` (its first message holds the terminals), `machine.list`, and `doc.get` for the layout document of each machine | `session.list`; for each session `session.view` and `session.list_blocks`; for each terminal block `com.superlogical.terminal.` `title`, `pwd`, `process`, `program_status`, `size` |
| Keep it current | `watch` | The event stream says when a terminal or a document changed; a slow tick asks `machine.list` again | `session.attach_all` once; an event such as `session_view_changed` makes the watch read that session again; terminal facts are polled |
| Start a terminal | `bench run` | `terminal.run` (a shell, with a label) | `session.create` (one window, the terminal flavor `com.superlogical.terminal.shell`) |
| Attach to it | `bench run` | `terminal.attach`: a framed channel on the same socket (DATA, CREDIT, CLOSE and RESIZE frames, 256 KiB credit), with a history option | `data.connect` (a single-use ticket), then WebSocket `GET /api/data`: one libghostty snapshot of the screen and its history, then live output with APC messages |
| Type | `bench run` | A DATA frame of bytes | `com.superlogical.terminal.write`, UTF-8 text only (no byte-safe route) |
| Resize | `bench run` | A RESIZE frame (the newest viewer leads) | `session.own_block`, `com.superlogical.terminal.resize`, `session.disown_block` |
| End the terminal | `bench run` | `terminal.kill` | `session.destroy` (the session that the benchmark made for it) |

The library also has calls that `dgr` does not use: herdr-core's `machine.add`, `machine.rm`, `machine.connect`,
`machine.exec`, `doc.set` and `terminal.put`; Rex's `block.close` and the layout calls `session.new_split`,
`session.move_block`, `session.swap_blocks`, `session.resize_pane` and `session.new_window`. They are for Dogr Desktop.

### The benchmark scenarios

| Scenario | What it measures | herdr-core | Rex |
|---|---|---|---|
| `first_byte` | Time from attach to the first byte of any item | yes | yes |
| `live_ready` | Time from attach until a request typed right after attach is answered (the whole initial state has arrived by then) | yes | yes |
| `ready_offset` | The size of the drawable part of the restore snapshot | skipped (no snapshot) | yes |
| `echo_latency` | The round trip of one typed request on a steady attachment (p50, p95, p99) | yes | yes |
| `resize_settle` | Time for a size change to arrive: the effective size, and output that shows it | yes, as `size_output` (the time to output that shows the new size); `resize_item` is skipped because the controlling attachment gets no `Resize` item | yes, both `size_output` and `resize_item` |

Every record says how many bytes were sent and received and how many inputs the backend refused, so a number never hides a
loss. The first numbers are in `docs/design.md`, section 12.4.

### What `dgr` does not do yet

| Gap | Why, and what is planned |
|---|---|
| Six scenarios are not built: `input_integrity`, `flood`, `reconnect`, `world_latency`, `scale`, `transport` | They are Milestone 6. Until then nothing measures SSH latency, a flood of output, reconnection, many panes, memory or a slow consumer, and the first numbers are one run each on one computer over a local socket. |
| No command that starts, attaches to, types into, resizes or ends a terminal by itself | Only `bench` does these, on a scratch instance. The commands that connect to a running backend only read (design D21). The library has the calls; a command for them needs its own safety rules. Planned, not built: `dgr use <name>` saves a connection and the commands of `hc` (`ls`, `run`, `kill`, `send` and so on) then work on whichever backend it names, with the backend in every JSON result (design D30, section 11.1, milestone M7). |
| herdr-core is reached only by an absolute socket path, and only on this computer | Finding the socket from a session name needs the endpoint rules of the design (Q4). Rex has `ssh://`; for herdr-core the core reaches its other machines itself. |
| No release | There is no tag and no install step: build it with `cargo build --release -p dogr-shell-cli` (D20). |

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
