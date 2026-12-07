# Project guidelines

- Write code comments, documentation, and commit messages in English. Use Conventional Commits.
- Keep this crate independent of UI toolkits and the private Dogr Desktop repository. Separate shared types from backend-specific wire details.
- Document each public API, including its arguments, result, and failure behavior where applicable. Cover protocol behavior with fixtures before testing a live backend.
- Use isolated server instances for live tests. Do not connect to or change a running user session without permission. Do not record real terminal history, credentials, or connection tokens.
- Before committing, run `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `cargo test --locked --workspace`, and `git diff --check`.
