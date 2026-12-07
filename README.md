# Dogr Shell

Dogr Shell is an early-stage Rust library for connecting to terminal session backends.
The first planned backends are [herdr-core](https://github.com/herdrdev/herdr-core)
and [Rex](https://www.superlogical.com/rex/docs/reference/api).
The goal is to let Dogr use the same machine, workspace, tab, and pane model with either backend.

**Status:** Milestone 1. The unified model, the typed error, a fixture backend and the `dogr-shell-bench` commands `info` and `world` exist. There are no backend adapters, stable APIs, or releases yet.

## Scope

- Normalize session discovery, terminal layout, and the operations each backend supports.
- Keep initial terminal state, live output, keyboard input, resize rules, and reconnection behind backend adapters.
- Keep rendering, desktop UI, and machine configuration outside this library. This project is not a shell or terminal emulator.

The first integration check will attach to a local Rex terminal, restore its initial Ghostty snapshot,
follow live output, and verify input and resize behavior. The client remains responsible for terminal rendering.

## Design

The design draft, decisions, unified model, output format and benchmark plan are in [docs/design.md](docs/design.md).

## Development

The pinned Rust toolchain is declared in `rust-toolchain.toml`. The library builds on its own; it does not require a Dogr Desktop checkout.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Try the command-line tool on its built-in synthetic worlds (no backend is contacted):

```sh
cargo run -p dogr-shell-bench -- world              # a table on a terminal, JSON when piped
cargo run -p dogr-shell-bench -- info --stub rex --json
cargo run -p dogr-shell-bench -- world --redact --json
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
