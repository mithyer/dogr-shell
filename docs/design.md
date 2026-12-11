# Dogr Shell design

Status: design draft, revision 32, 2026-12-11. Revision 2 answered an independent review (2 blockers, 16 major, 3 minor
findings). Revision 3 merged three source audits of the desktop's current code (world model, services and
lifecycle, terminal stream and input) and listed seven proposals; revision 4 records that the owner accepted all of
them as D12 to D18; revision 5 records the packaging decisions D19 to D21 (one command-line tool named `dgr`,
distribution by git tag, safe defaults for the tool); revision 6 records the finished milestones M3 and M4 and the benchmark rules D26; the Rex snapshot limits the owner chose on 2026-12-08 are D27; revision 7 records the owner's plan for terminal commands in `dgr` (D30, milestone M7); revision 8 gives that plan one set of types for the Rust call, the command line and the JSON (a `Terminals` trait, a `Command` and a `Reply` enum, section 11.1); revision 9 records phase 1 of it as built (`ls`, `get`, `run`, `kill`, `rm`, `label`, `keep`, `send`, `keys`, `interrupt`, `use`, and `scratch`, D31) with the places where the code differs from the plan, and answers Q18 and Q19; revision 10 records phase 2 as built (`read` and `wait`, D32) and answers Q17; revision 11 records `layout` as built, the Rex-only first part of phase 3 (D33); revision 12 records the read-only part of the rest of phase 3 as built (`machine ls`, `file read`, `doc get`, D34); revision 13 corrects D34 (7): Rex does have a host list, so `machine ls` works on both backends and shows Rex's host list as address-book entries (D35); revision 14 records `machine add`, `machine rm` and `machine connect` as built, the first commands of phase 3 that change something (D36), and `machine rename`, the first part of 3c-2 (D37); revision 15 records `exec` as built, the second part of 3c-2 (D38), with the exit status 5 for a program that ran and failed; revision 16 records `doc set` as built, the first part of 3c-3 (D39); revision 17 records `put` as built, its second part (D40); revision 18 records `file edit` as built, its third part (D41); revision 19 records `file write` as built, its last part (D42), which finishes the commands of phase 3 that change something; revision 20 records the benchmark scenario `world_latency` as built, the first of M6 (D43); revision 21 records `input_integrity` as built, the second (D44); revision 22 records `flood` as built, the third (D45), and the first measured behavior of a stalled consumer; revision 23 records `scale` as built, the fourth (D46), with the first measured memory and the first measured cost of many attached terminals; revision 24 defines `reconnect` (D47) before it is built; revision 25 records `reconnect` as built, the fifth (D47), with the first measured cost of a cut and one fix in the library that its first run found (a line that closes during the WebSocket upgrade was taken for a protocol fault, so a resume gave up at the first try). Revision 26 defines `transport` (D48) before it is built. Revision 27 records `transport` as built, the sixth and last scenario of M6 (D48), with the first measured cost of an `ssh` hop (about 58 ms, the same for both backends) and three things the build found (the dead forward must be noticed by the caller, a forward is not a backend process, a loopback forward measures ssh and nothing else). Revision 28 records the owner's choice to stay on the newest Rust (1.100.1, for the library, the tool and the desktop; Q16 answered) and most of M2g: 26 more public enums are `non_exhaustive`, every feature set builds without warnings, the documentation builds with warnings as errors, and a CI workflow runs green on macOS and Linux (D49). Revision 29 records that every command that talks to a backend now stands behind `shell` (`dgr shell ls`), that a showing command with no source is an error and no longer sample data, and the new `version` command with the backend versions the library was tested against (D50). The audit findings that are not decisions are open questions (section 15) or milestone gates
(section 14).
Revision 30 records eleven deliberately failing command-line preflight regressions, without implementation changes
(section 11.2).
Revision 31 verifies their fix at `51f6b0d` and adds twelve further failing CLI regressions, without changing the
implementation (section 11.3).
Revision 32 (2026-12-11) states the project's position in section 1: the backend adapter for ADEs (agentic
development environments), with three more goals (G3 to G5); it changes no behavior.
Milestone 1 is implemented (2026-12-07): the model types with serde, the typed error, the `Backend` trait with a
fixture backend, the pure change detection of D13, redaction, and the `info` and `world` commands. Milestone 2 (the
herdr-core adapter and the services, section 14) is implemented too, and so are milestones 3 and 4 (the Rex adapter,
Rex over SSH, `watch`, and the benchmark with five scenarios on both backends, first numbers in section 12.4); the
library side of the desktop integration (M5: the `Live` trait D28, the Rex layout calls D29, `Restore` items) is built, and the desktop's own side is recorded in the desktop repository; the six scenarios of M6, `world_latency` (D43), `input_integrity` (D44), `flood` (D45), `scale` (D46), `reconnect` (D47) and `transport` (D48), are built. Phases 1 and 2 of the terminal commands of `dgr` (M7) are implemented, and so are `layout`, the Rex-only first part of phase 3, and the read-only commands `machine ls`, `file read` and `doc get`; `machine add`, `machine rm` and `machine connect` (D36), `machine rename` (D37) `exec` (D38), `doc set` (D39), `put` (D40), `file edit` (D41) and `file write` (D42), which are all the commands of phase 3 that change something; `attach`, `resize` and a command that shows the arrangement are a plan. Facts are marked **verified** (read in
documentation or source, with the source named) or **unverified** (an assumption that a fixture or a live check must
settle before code depends on it).

## 1. Purpose

Dogr Shell is the backend adapter for ADEs (agentic development environments; owner, 2026-12-11). It lets a client
(first Dogr Desktop) work with different terminal backends through one model and one output format, and lets us
measure the backends against each other. It is the layer an ADE stands on, not an ADE: the name of the repository, the
crate and the tool stay as they are, and the position is stated in the README and the crate descriptions.

| Goal | What it means |
|---|---|
| G1. One interface for the UI | When a machine is created, the person picks a backend (first herdr-core, then Rex). Everything above Dogr Shell sees the same machines, workspaces, tabs, panes, terminal stream and input API. The UI never branches on the backend's name; it reads the backend's information and its capabilities. |
| G2. Comparable performance | A command-line tool built on the same library measures each backend through the same code path, so the numbers can be compared. |
| G3. A new backend can join | A better backend is added by implementing the library's traits (section 11.1, "Adding a backend later"); what it cannot do is `unsupported`, and the interface above does not change. Today there is no shared conformance test and `dgr` needs a source flag for it. |
| G4. Use without a screen | The same calls are a command line with structured output, so an agent, a script or a CI job can start, type into, read and wait for terminals on either backend. |
| G5. Work without a live backend | Synthetic worlds, saved world files and golden files let an interface be built and tested before any backend runs, and scratch backends let a live test stay away from the session in use. |

Non-goals: rendering, terminal emulation, desktop UI, machine configuration storage, installing backends, and
Dogr-specific policy (agent names and icons, floating-window rules, the contents of Dogr's own documents).
The client stays responsible for drawing a terminal.

## 2. Decisions

All decisions of 2026-12-07 (owner). D11 was added after the first review; D12 to D18 come from the second audit round (revision 3) and were accepted by the owner as recommended. D19 to D21 (revision 5, 2026-12-08) are the packaging decisions; for each the owner chose the option marked as recommended. "Recommended" means the owner accepted the recommendation. D22 to D24 (2026-12-08) were made while the Rex adapter was built (M3); they follow D8, D10 and section 6.4, are listed here so they can be reviewed, and have not been confirmed one by one. D27 (2026-12-08) records the Rex snapshot limits the owner chose (option A); its two 16 MiB figures are proposals the owner has not confirmed.

| # | Decision | Reason | Cost |
|---|---|---|---|
| D1 | **Workspace of two crates**: the library `dogr-shell` and one command-line tool, `dgr` (D19; first written as the benchmark tool `dogr-shell-bench`). | The library stays free of command-line dependencies; both consumers share the same types, and the tool's JSON is the library's own types serialized. | The commit commands use `--workspace` (done in M1: `AGENTS.md`, `README.md`). |
| D2 | **Input is bytes plus paste**: `Input::Bytes` and `Input::Paste`. Automatic terminal replies have their own call (section 6.3). | `Paste` lets Rex use its own paste event so the server applies bracketed paste by its own terminal modes. | The herdr adapter cannot know terminal modes, so a paste carries a hint from the client's terminal state. Rex limits `Bytes` (D11). |
| D3 | **World updates are whole snapshots with an epoch and a sequence number**, published through a latest-wins slot. | Matches how the desktop already consumes the world; simple to test and to serialize; a slow consumer cannot make the adapter queue worlds. | More data than diffs on large worlds; the adapter must coalesce events. |
| D4 | **The herdr-core connection moves from `dogr-hc` into `dogr-shell`** (framing, JSON-RPC, terminal streams, world mapping, the generic document and machine services). `dogr-hc` keeps what is not connection code and uses `dogr-shell` for the connection (section 9). | One implementation of the connection for the desktop and for the benchmark. | A larger first migration. Copied code keeps its license headers and gets a `NOTICE` entry **in this repository**, because the notice in the private parent does not travel with a public library (Apache-2.0). |
| D5 | **Rex milestone 1 is local plus SSH.** | Local proves the protocol and snapshot handling; SSH is how most people reach a Rex machine (Rex's own recommendation). | A slower first milestone than local only. |
| D6 | **One set of Rust types, serialized as JSON** is the unified output, in process and on the command line. | One source of truth; golden fixtures check raw backend data against the unified JSON. | Types need a stable, versioned serde shape from the start. |
| D7 | **Initial terminal state is a stream item** (`Restore`), not hidden in output bytes. One attachment has at most one `Restore`; a new initial state means a new attachment (section 6.1). | Rex starts a data stream with a Ghostty snapshot, herdr with plain VT bytes; one ordered item stream keeps resize and theme messages in order. | The client needs an "init from snapshot" entry in its terminal code. |
| D8 | **Rex is spoken directly over its WebSocket protocol.** The `rex` command is used only to find a remote server's socket and to install. | The protocol is public and self-describing (section 10); a wrapper process in the hot path would distort measurements. | We implement and maintain a protocol client. |
| D9 | **herdr-core locally connects to the core's Unix socket**, not through a child `hc connect`. The endpoint rules and the "start the core if nobody listens" policy are specified in section 8. Remote machines are still reached by the core itself. | One hop fewer; the benchmark must use equal hop counts. | We must copy the core's endpoint rules and keep them in step; starting a core is a policy the caller chooses. |
| D10 | **No async runtime**: threads and channels, as `dogr-hc` does today. | The desktop uses GPUI's executor; a second runtime would be a dependency only for this crate. | Blocking WebSocket client, manual timeouts; ownership and cancellation rules must be explicit (section 7). |
| D11 | **Rex accepts `Input::Bytes` only when the bytes are valid UTF-8.** Anything else fails with `InputError::Unsupported`; the capability `BinaryInput` is absent for Rex and present for herdr-core. No lossy conversion, no buffering of a partial sequence. A binary-safe route was searched for in the documentation and not found (section 10); the question stays open (Q9) until the server's own method schemas can be read. | Rex's control channel is text-only: a binary message closes the connection (1003) and invalid UTF-8 text closes it (1007), and `terminal.write` takes a JSON string. Pretending to carry arbitrary bytes would corrupt input silently. | Legacy X10 mouse reports cannot be sent once the column or row is 96 or more (the coordinate byte is the value plus 32, so it reaches 0x80); the extended mouse formats are ASCII or valid UTF-8 and are fine. The client must send whole UTF-8 sequences in one `Input::Bytes`. |
| D12 | **Credit and queue space come back when the consumer acknowledges bytes it has processed** (`Attachment::acknowledge`). `AckMode::OnTake` (default, used by the benchmark) acknowledges when an item is taken; `AckMode::Explicit` (the desktop) acknowledges after its terminal parser has consumed the bytes. One in-flight byte budget bounds queued plus unacknowledged bytes (section 6.5). | The desktop's renderer keeps its own backlog and returns credit only after parsing. "Return credit when an item is taken" would let that backlog grow without a limit and would change what a 32 MiB burst does. | The desktop makes one more call. A consumer in `Explicit` mode that forgets to acknowledge stalls its stream. Alternative not chosen: keep "on take" only and let the desktop bound its own backlog; simpler API, but the library can no longer promise a bound. |
| D13 | **A bounded, ordered change channel next to the latest-world slot** (`WorldWatch::changes()`): per-pane activity transitions, with `Gap` and `Resync` markers, and a `WatchState` (Live, Resyncing, Ended). | The desktop's memory of "finished but not yet seen" needs the Working-to-Done transition; a newest-only slot can skip it (a queued Working that becomes Done again before the consumer looks). Today every queued world is applied. | A second consumer path and a defined overflow rule. Alternative not chosen: a bounded queue of whole worlds; simpler to explain, but more copying and memory on large worlds. |
| D14 | **One typed error**: kind, backend code, the backend's own kind text, a safe message and an optional `ActionRequired` reason (section 7.2). | Callers branch on nine concrete herdr reasons (login needed, host key, name taken, ...) and retry a compare-and-set only on a conflict. Coarse kinds would lose the help text the machine-add page shows. | A wider public enum that has to stay stable. |
| D15 | **Input has a ticket**: `send` returns a `Ticket` when the input is accepted into the queue; a failure after acceptance arrives as `StreamItem::InputFailed`. Nothing is replayed. | Today input is fire-and-forget over one unbounded queue; an accepted input can still fail later (lost connection, closed attachment). Without a ticket the client cannot tell. | A new stream item and bookkeeping. Alternative not chosen: report only `Full` and `Unsupported` at once and end the attachment on any later failure; simpler, but a lost keystroke is invisible. |
| D16 | **The caller owns reconnecting.** A herdr connection never reconnects by itself (as today); it reports `Connection::state()` and ends visibly. A new connection has a new `epoch`, and attachments get new generations. Rex continues a stream inside the adapter only when it can resume the exact byte stream. | Keeps backoff and the offline display with the app, which already shows offline machines; no hidden state in the library. | Every caller writes a reconnect loop; a helper can be added later. |
| D17 | **An explicit `EndpointContext`** (session name plus an environment map given by the caller; `from_process_env()` is a separate, explicit call) instead of reading the process environment inside the library (section 8). | Today a scratch test session sets only four `XDG_*` variables. With the rule "`HC_SOCKET` wins", an inherited `HC_SOCKET` would send an isolated test to the owner's real core. | The desktop passes its environment once at startup. |
| D18 | **A `TerminalAdmin` capability** (`run`, `kill`, `set_labels`), herdr-core only for now, and `FileTransfer::put_file` (section 9.1; built in M2d). | The desktop starts, kills and labels terminals and uploads files today; the draft had no operation for them, so the desktop could not move onto the library. | Rex starts blocks through its session methods; how to unify that with layout editing is Q1, so Rex has no `TerminalAdmin` yet. |
| D19 | **One command-line tool, named `dgr`**: package `dogr-shell-cli` in `cli/`, one binary with the subcommands `info`, `world`, `watch`, `bench run`, `bench compare` and a hidden `probe` (sections 11 and 12). It replaces the benchmark-only tool `dogr-shell-bench`. | Looking at a world and measuring a backend are the same tool over the same library, so there is one thing to install and one set of output rules. `dgr` is short enough to type all day. | The rename touches this document, `README.md` and the crate's tests. `cargo install dogr-shell` would install the library crate, which has no program; the install name is `dogr-shell-cli` (section 3.1). Whether another program called `dgr` is on a user's `PATH` has not been checked. Alternatives not chosen: keep `dogr-shell-bench` and add `watch` (the name says benchmark only), or two programs, one to look and one to measure (two installs and a shared third crate). |
| D20 | **The library is distributed by git address and tag; `publish = false` stays until after M4.** Release tags are `vX.Y.Z`; before 1.0 a minor version may break the API and a patch version does not. | The API is still moving: Rex adds a backend, and the desktop is the first real user. A tag is enough for the desktop (a path dependency) and for early outside users. | A crate that depends on a git address cannot itself be published to crates.io, so outside libraries cannot build on `dogr-shell` yet. Alternative not chosen: publish to crates.io now (easiest to depend on, but needs an API promise, a free crate name that has not been checked, and the API will change with Rex). |
| D21 | **Safe defaults for the tool.** The read-only commands (`info`, `world`, `watch`) may connect to any instance, including a person's running one. A command that attaches to a terminal, resizes, or writes (`bench run`) runs only on an instance the tool creates itself; connecting it to an existing instance needs an explicit address and the flag `--allow-attach`. (D30 (6) sets the rule for the terminal commands that change something: section 11.1.) | Looking is harmless, so the tool is useful on a real session; measuring attaches and resizes, and the owner's terminals must never be disturbed by a benchmark. | The tool needs a helper that creates an isolated instance (Q15). Alternative not chosen: require an isolated instance for every command (safest, but a person could not look at their own world with it). |
| D22 | **Rex WebSocket framing is done by `tungstenite`, behind the cargo feature `rex`.** The crate only reads and checks the frames of the peer and encodes ours (no TLS, no compression, no handshake helper beyond the HTTP upgrade); the library moves the bytes itself on two threads per link with a bounded writer queue (`src/rex/ws.rs`), so a slow peer never blocks a sender. | Masking, fragmentation, ping and the close handshake are easy to get subtly wrong; a framer that is not ours costs one small dependency and keeps D10 (threads, no async runtime) and the limits of section 7.3. | A new dependency for outside users who turn `rex` on (it is on by default). Alternative not chosen: write the framing ourselves (no dependency, but a second protocol implementation to audit). |
| D23 | **Rex structure is event driven, Rex content is polled.** The watch calls `session.attach_all` once and reads a session again when an event says it changed (`session_created`, `session_destroyed` and `session_moved` read the list again; `session_view_changed` reads the session only when its revision is higher than the one held; `block_created`, `block_closed` and `block_owner_changed` read the session's blocks; `event_dropped` reads everything it names). Title, folder, foreground process, program status and size have no event in Rex 1.0.1, so the worker asks the block methods again on a slow tick (default 3 s, `WatchConfig::tick`), a block with no answer yet at once; a read that fails keeps the old value and marks its source stale. | It is the only way to get those values without parsing every terminal stream, which belongs to the attachment and not to the world (Q10). | A change of title or folder shows up to one tick late, and an idle server costs a few small calls per terminal every tick. Alternative not chosen: read the same facts from the terminal stream of every pane (fast, but needs an attachment per pane). |
| D24 | **Taking and giving up the size is an explicit, queued call.** `AttachmentHandle::claim_size(SizeClaim::Take or Request)` and `release_size()` return `OwnershipOutcome::Accepted` or `Unsupported` (an observer, and every herdr-core attachment: its last-active-viewer rule has nothing to claim). The call is ordered with the input and the resizes of the attachment, so a resize that follows a claim is the owner's resize. Who owns the size afterwards is read from `Pane.size_owner` in the world, never from the reply. | Every call of the trait is non-blocking (section 7.1), and Rex answers a claim only after the server has queued it (`request` waits for the current owner). A reply that said "granted" would be a promise the library cannot keep. | A caller that needs to know has to watch the world. A refused claim has no ticket and is silent, like a refused resize. Alternative not chosen: a blocking call that waits for the owner (simple to read, but it breaks the rule that no call blocks). |
| D25 | **Rex over SSH runs the system `ssh` program and forwards the server's Unix socket; the library never starts a Rex server on its own (D53 adds one call that a caller makes for a person's click).** `SshTunnel` reads the socket path with `rex server status --json` (or takes it from the caller), then holds one `ssh -L <local>:<remote> host cat` and the connection dials the local socket (`rex::open_over_ssh`). Discovery runs with `REX_AUTOSTART=0`, so asking never starts a server. A failed `ssh` becomes a typed `Error` (`AuthFailed`, `HostKey`, `Unreachable`, `BackendMissing`) whose message never repeats what `ssh` printed. | It is what Rex's own command line and rexy do, and it keeps everything the user already set up working (keys, agent, `~/.ssh/config`, jump hosts, host-key checks) without an SSH library in the crate. | It needs an `ssh` program on the client, costs one extra process per machine, and the classification reads OpenSSH's messages (a test covers the known ones). The tunnel has no reconnect of its own: a lost link closes the connection and the caller opens a new tunnel. Alternative not chosen: an embedded SSH library (no extra process, but a large new dependency, and the user's `ssh` configuration would not apply). |
| D26 | **The benchmark's rules (M4).** (1) `bench run` always runs on a scratch instance the tool starts and removes itself (`--backend herdr` or `rex`; programs from `--hc`, `--rex-program` or `DOGR_SHELL_HC`, `DOGR_SHELL_REX`); a backend that is already running needs `--herdr` (`--socket` until D51) or `--rex` **and** `--allow-attach`, and the two ways cannot be mixed. A scratch instance that leaves a process behind is an error. (2) Every record carries its whole configuration, and `compare` refuses runs whose grid, credit policy, probe, transport or unit differ (exit status 2) unless `--force`. (3) A series that cannot exist on a backend is a `skipped` record with the reason, never a zero and never a timeout. (4) A timeout is a censored sample and stays in the file; loss counters are in every sample and summary. (5) Output is flushed per line, so a run that is cut off keeps what it measured, and an error in a later series does not discard the earlier ones. (6) A refused attach (Rex `Conflict`) is retried outside the timed region and counted (section 12.3, rule 8). (7) The tool never starts a backend it did not create, and the benchmark runs the same library calls the desktop makes, through one `Live` trait (`cli/src/live.rs`). | The numbers are only worth comparing when two files were measured the same way, and a benchmark must be safe to run next to a person's real session. A scratch instance is the only way to know nothing else is attached; the retry rule comes from a real failure, and hiding it in a retry without a count would hide a backend difference. |
| D27 | **Rex snapshot limits (owner's choice A, 2026-12-08):** a whole snapshot is at most 64 MiB (`Limits::snapshot_bytes`), and one record's payload is at most the image storage limit plus 64 KiB, that is 16 MiB + 64 KiB. The library does not decode a snapshot, so the image storage limit and the continuation limit of the decoder are set by the program that decodes it (the desktop, once it takes in a Rex snapshot): 16 MiB each, so that a record cannot be larger than 16 MiB + 64 KiB. As built, the library has the fields `snapshot_bytes` (64 MiB), `snapshot_record_bytes` (32 MiB, twice this decision) and `snapshot_wait` (30 s) in `Limits`; `snapshot_record_bytes` is to be set to 16 MiB + 64 KiB. | A real Rex 1.0.1 snapshot was at most about 16 MB (its own bounded scrollback) and its largest record about 1 MiB with an image (`rex-live-research.md` section 3), so 64 MiB leaves four times the room, and the record limit follows the image limit instead of a number picked on its own. | A hostile or buggy server can make one attachment hold up to 64 MiB while it assembles, and decoding text history used about four times its input in the one measurement (extrapolated, not measured, at that size: up to about 250 MiB); one aggregate budget across attachments (D12) must cover it. A Rex that keeps more than 64 MiB of history is refused with `LimitExceeded`, not truncated. The two 16 MiB figures are proposals of this document, not yet confirmed by the owner, and the 32 MiB record limit of the code is still to be lowered to match. |
| D28 | **A small `Live` trait is part of the library (M5, owner's choice, 2026-12-09).** The six calls both backends share (`kind`, `route`, `watch`, `start`, `attach`, `stop`, `close`) are the trait `live::Live`, implemented by `herdr::HerdrLive` and `rex::RexLive`; before this they were private to `dgr`, so a second client would have copied them and the benchmark and the desktop could have drifted apart. The trait is only what both can do. What one backend has (herdr-core's machines, documents, exec and file put; Rex's layout calls) stays on that backend's connection type, reached through `connection()`, and is shown to a client by a capability. A start never drops a field silently: a program, folder, label or `keep` that Rex cannot apply is `Unsupported`, and the size is only a hint (a Rex terminal takes the size of its first controller). `dgr` keeps what is policy and not mechanism: the shell it starts for a benchmark (zsh without setup and a `dgr.bench` label on herdr-core), its deadline and how it opens a source. The record format of `bench` is unchanged (checked 2026-12-09 with `echo_latency` before and after: same keys, same schema `dogr-shell.bench/1`, numbers within noise). `Live::stop` on Rex ends the whole session, which is right for a terminal that `start` made (its session holds nothing else); a block among others in a session a person made is closed with `RexLive::close_block` (`block.close`), which leaves the session and its other blocks alone (added 2026-12-09 for the desktop's close button). |
| D29 | **Rex owns its layout; the client edits it by calls and reads the result from the watch (answer to Q1, M5, 2026-12-09).** `rex::RexLive` has five layout calls: `split_block` (a new shell beside a block), `move_block` (a block into a split beside another), `swap_blocks`, `resize_split` (a border, named by one block on each side) and `new_window` (a new tab with one shell, not focused). Each is a changing call, never replayed. The caller says where with `Placement` (axis, `Side`, optional share). A share outside 0 to 1, or the same block twice, is refused before any call as `ErrorKind::Protocol` with `ActionRequired::InvalidInput`, the shape of the server's own `bad_request`; a share goes out rounded to four decimals, inside 0.0001 to 0.9999. The change is not applied to a local copy: it comes back as a new `Layout` in the tab through the watch, the same way a change made by another client does, so a client has one source of truth. herdr-core is the other way round (the client keeps its layout document, `Documents`), so none of this is in the `Live` trait. Floating layers, zoom and window order are not wrapped: the desktop floats panes locally. Checked live on Rex 1.0.1 (`tests/rex_live.rs[layout_edits_come_back_through_the_watch]`, `docs/rex-live-research.md` section 7). |
| D30 | **Terminal commands for `dgr`: choose a backend once, then use `hc`'s command set (owner, 2026-12-09; phases 1 and 2, `layout`, the read-only commands of phase 3, `machine add`, `rm`, `connect`, `rename`, `exec`, `doc set`, `put`, `file edit` and `file write` are built, see D31 to D42 and the as-built lists in section 11.1).** *(Since D50 every command here that talks to a backend is typed behind `shell`: `dgr shell ls`.)* (1) `dgr use <name>` saves a named connection (the backend kind and its address: a socket path, or a Rex address with its `ssh` options; never a password) and makes it the current one. A command takes its backend in this order: a source option on the command line, then the environment variable `DGR_BACKEND`, then the saved current connection. The word `attach` keeps the meaning it has in `hc` (put this terminal on a terminal) and is not used for choosing. (2) The commands follow `hc`: `ls`, `get`, `run`, `kill`, `rm`, `label`, `keep`, `send`, `keys`, `interrupt`; then `read` and `wait`; then the herdr-core only `machine`, `exec`, `file`, `put`, `doc` and a Rex only `layout` group (phases in section 11.1). (3) Every command prints one envelope, `{"schema":"dogr-shell.cmd/1","backend":{"kind","version","connection"},"command","ok","result"}` or, on failure, `"error":{"kind","message"}` in place of `result`; a command that streams prints one envelope per line. `result` holds the library's unified model, never a backend's native JSON. (4) A command the backend has no capability for fails with the error kind `unsupported` and its own exit status (3); it never guesses or half does it. `dgr info` lists which commands the connection supports. (5) One set of types serves the Rust call, the command line and the JSON (owner, 2026-12-09). The library gets a `Terminals` trait with one typed method per command (the desktop calls these directly), a `Command` enum (the request: one variant per command, and its serde name is the command's name) and a `Reply` enum (the answer), and a provided `execute(Command) -> Result<Reply, Error>` that is one exhaustive `match` calling one method per variant. The envelope of (3) is a Rust struct and the JSON on standard output is its serde output, so there is no second format; the CLI only parses arguments into a `Command`, prints the envelope and maps the error kind to an exit status. The methods are the source of truth and the enum is a thin serialisable layer over them. A new backend implements the trait and passes the same conformance test. (6) Safety, extending D21: a saved connection is read-only until it is saved with `--write`; a scratch instance that must last over several commands is made with `dgr scratch start` and removed with `dgr scratch stop`; `kill`, `rm`, `label`, `send`, `keys` and `interrupt` act only on terminals this tool made unless `--force` is given. | One command set on either backend lets a person or a script do the same thing on both, shows by a field which backend answered, and makes a new backend a matter of filling in a table. `hc` is a thin client of herdr-core's methods (36 methods, checked with `hc schema` on 2026-12-09, and every `hc` command is one of them), so the herdr-core side is mostly wrapping calls that exist. The owner first chose to follow `hc` in full, then shaped it into the choose-once form above. | A larger tool to keep in step with `hc`; the schema is compatibility-tested and only grows within a generation, so the cost is adding rows. A saved choice is hidden state, which is why a flag and the environment variable win over it, every result names its backend, and a saved connection is read-only by default. Commands without a counterpart are `unsupported`, not emulated. `read` and `wait` are built on both backends from methods read in a scratch Rex (D32, Q17). Alternatives not chosen: keep `dgr` read-only (nothing uniform on the command line); only `new`, `kill` and `send` (smaller, but the owner wanted the whole set); copying `hc`'s native JSON (Rex could not give the same fields); `attach` as the word for choosing (the same word with two meanings); methods only (the link from a command to a method would be a naming habit, and a request could not be written down or replayed); an enum only (every Rust caller would pick its answer out of `Reply` by hand). The cost of keeping both is that a new command needs a method and a variant; a test lists the methods against the variants, because the compiler checks only the variants. |
| D31 | **`dgr scratch start`, `list` and `stop` keep a scratch backend alive across commands, and `stop` trusts only a record that matches its own folder (planned in D30 (6), built 2026-12-09).** `scratch start herdr|rex` starts a backend that outlives the command that started it, in `/tmp/dgr-s<pid>-<hc|rex>` (a Rex gets its own process group, so the end of the starting command does not reach it), writes the facts file `scratch.json` in it (mode 0600: schema `dgr.scratch/1`, id, kind, folder, program, session, process ids, socket, creation time) and prints them as one JSON value. `--use NAME` also saves a connection to it that allows changes and makes it current, so the terminal commands that follow need no flag. `scratch list` shows the instances found and whether each still answers; `scratch stop [ID]` stops one, removes its folder and forgets the saved connections that point at its socket (without an id it takes the only instance, and with several it lists their names). A facts file counts only when its schema is ours, its folder is the one it lies in, the folder is named `dgr-<id>`, the folder starts with `/tmp/dgr-s` and the kind is herdr or rex. `stop` refuses a folder that is not exactly `/tmp/<its own name>`, and signals a Rex process only when that process's command line names the folder. It takes no source option (`--herdr`, `--rex`, `-c`, `--stub`, `--fixture`): it makes its own backend. | The benchmark's helper (D21, Q15) makes an instance for one run and removes it at the end. The terminal commands need one that lasts over several commands, and without it a person would try them on a running session, which D30 (6) forbids. The facts are kept in a file because the command that starts the instance ends. | An instance the person never stops stays behind (its folder name says what it is, and `scratch list` finds it). A forged or damaged facts file under `/tmp/dgr-s...` cannot make `stop` remove or signal anything outside the naming scheme (`a_forged_facts_file_is_not_trusted`), but it can hide an instance from `list`. Unix only. |
| D32 | **`dgr read` and `dgr wait` (phase 2 of D30, owner's choices, built 2026-12-09).** (1) `read` gives the text of a terminal as each backend really has it, and does not hide the difference: herdr-core reads the screen and, with `--lines N`, N lines of history above it (`terminal.read`); Rex reads the whole scrollback and the screen (`com.superlogical.terminal.format` as trimmed text, and `blob_read` for the parts of a long answer, all parts of one stored result). Each backend answers the other's way with `Unsupported` (exit status 3): `--lines` on Rex, `--all` on herdr-core. The answer says what it holds (`kind`: `screen`, `history` or `all`) and whether it is complete (`complete`, and `note` in the backend's words: herdr-core says when a busy full-screen program shows only its screen). The text has no escape sequences, and the library never parses it. `--redact` with `read` is refused, because what a screen shows cannot be made safe to share by replacing names. (2) `wait` holds until the terminal's program ends (always), a wanted activity (`--idle`, `--done`, `--blocked`; `working` and `unknown` cannot be waited for and are refused with `Protocol`), a text (`--output TEXT`: printed after the wait began, so what is on the screen now does not count) or the limit (`--timeout SECONDS`, default 180, at most one day). The answer has `reason` (`exit`, `state`, `output` or `timeout`), the last known `state`, `exit_code` and `signal` (herdr-core only) and `waited_ms`. A limit is an answer and not a failure: the envelope is `ok: true` with `reason: timeout`, and the tool's exit status is 4, so a script tells "it ended" from "it did not end yet" without reading the JSON. (3) herdr-core: one `get` first (an activity that already holds ends the wait at once), then `terminal.wait` for the time left, asked again after a `status` change nobody wanted; the request's own limit is the time left plus 15 seconds. Rex: no wait call is used, because Rex has no event for a program's status or its end (section 5.4), so the library asks `com.superlogical.terminal.program_status` every 250 ms; a terminal that is gone after the first look is the ending (a wrong address is an error at the first look), and Rex does not say how a program ended, so there is no exit code. For `--output` the library reads the text and counts how often it occurs, and the wait ends when the count is higher than at the first read (a count and not a position, because the text Rex keeps is cut at its start when it is full); reads start 250 ms apart and grow to 2 s, because a read of a long scrollback is large. | (1) The owner chose to show the difference and not to fake one backend with the other: cutting the last N lines of Rex's text would mean deciding which lines belong to the screen, which is reading terminal text, and a whole-scrollback read on herdr-core does not exist as a call. (2) A wait is how a script follows an agent or a command that takes time; a limit that is a failure would be a normal event reported as an error. A wait is one call and one answer, not a stream, because it ends once; a stream of changes is for a later `events` command. (3) Rex gives nothing to wait on, so polling is the only way; the pause is short enough for a person and cheap for a small answer. | `--idle`, `--done` and `--blocked` end only for a terminal whose program reports an activity (a coding agent): on a plain shell both backends say `unknown`, and the wait runs to its limit (checked 2026-12-09 on scratch instances). A `wait --output` on Rex reads the whole scrollback every 0.25 to 2 s, so its cost grows with the scrollback, and a text that appears in the same moment as an older one leaves a full buffer is not seen (the count does not rise). Rex gives no exit code. The caller's `CancelToken` ends a wait with `Cancelled` on both backends (Rex checks it at each look, herdr-core in each request). |
| D33 | **`dgr layout` changes how the terminals of one Rex window are arranged (first part of phase 3, built 2026-12-09).** (1) One command name, `layout`, with five subcommands, one `LayoutAction` each: `split` (a new shell beside a terminal, prints its address), `move` (a terminal into a new split beside another), `swap` (two terminals trade places), `resize` (the border between two terminals) and `new-window` (a window with one shell in the session of a terminal, prints the window and the terminal). It is one `CommandName::Layout`, one `Command::Layout { action }` and one `Terminals::layout`, so the list of commands, the envelope and the support check stay as they were. (2) Where a terminal goes is two words and a share: `--place right|left|below|above` (default `right`) and `--ratio SHARE`, the share the left or upper part gets, above 0 and below 1 (an even split without it). `resize` names a border by one terminal on each side, the left or upper one first, and `--along horizontal|vertical` says how the two sit. A share outside 0 to 1 is refused by the tool itself (exit status 2, the same text on every backend), and the library refuses the same shares and the same block twice before any call (D29). (3) Rex: each action is the call of D29 (`session.new_split`, `session.move_block`, `session.swap_blocks`, `session.resize_pane`, `session.new_window`). Every terminal an action names must be in one session, because every call names one session; terminals of two sessions are refused before any call (`ErrorKind::Protocol`, exit status 2). herdr-core: `supports(Layout)` is false, so the command ends with `Unsupported` (exit status 3), nothing is sent, and `dgr info` leaves it out, because herdr-core keeps its layout in a document that the client edits (D29) and not behind a terminal command. (4) Safety, extending D30 (6): every terminal an action names must be one this tool made, unless `--force` is given, because a swap or a move changes the place of both and a split or a new window changes the window the terminal is in; the refusal names the terminal that is not ours. The terminal that a split or a new window starts is recorded as made, so the next command may use it. (5) The support check now comes before the safety check for every command: a command the backend cannot do ends with status 3 and does not ask for `--force` first. Before this, `label` on Rex with a terminal that was not ours ended with status 2 and the advice to add `--force`, which would then have ended with status 3. | (1) A person who arranges terminals by hand wants the same words as the desktop does, and a script wants one envelope shape; one command name keeps the table of commands short, and the five actions are the five calls Rex has. (2) "Left", "right", "above" and "below" are what a person says, and the axis and the side of D29 are what the wire needs; the word-to-pair mapping is one small function with a test. (3) A move or a swap across sessions would need a call that does not exist, and a refusal before the call is cheaper and clearer than the server's. herdr-core is left out on purpose: writing its document (`Documents`) is a different kind of change with its own risks, and the owner decided in D29 that the client owns that document. (4) `swap` and `move` touch two terminals, so a check on one would let a person rearrange a terminal that is not theirs. (5) A person who is told to add `--force` for a command that then fails is told something false. | `layout` changes what the people looking at the window see at once, so it is not a command to run on a session someone uses; the scratch instance of D31 is the place to try it. There is no `layout show`: the arrangement is in the tabs of `dgr world` and `dgr watch` (D29). Every `dgr run` on Rex makes its own session, so two terminals made by two `run` commands cannot be swapped or moved next to each other until one `split` has put a new terminal beside the first; this follows from (3) and is a limit of `run` (it starts one session per shell), not of the library. The server's own refusal (for example a border that does not exist between two terminals) comes back as it is (`Protocol`, `InvalidInput`, exit status 2). Floating layers, zoom and window order are not commands (D29). Alternatives not chosen: five command names (the list would grow by five and `info` would show five names for one idea); `layout` on herdr-core through `Documents` (a document write is a different kind of change); a `layout show` with its own format (the world already carries the layout, and a second format would drift from it). |
| D34 | **`dgr machine ls`, `dgr file read` and `dgr doc get` read the machine list, lines of a text file and a named document (second part of phase 3, built 2026-12-09; the commands that change something stay a plan).** (1) Three commands with three names in the library (`machine_ls`, `file_read`, `doc_get`) and a verb each on the command line (`machine ls`, `file read PATH`, `doc get NAME`). Each asks the core for one method (`machine.list`, `file.read`, `doc.get`) and `supports` is answered per method, so a core without `file.read` still lists machines and reads documents. The verbs leave room for `machine add` and `doc set` later without a rename. (2) A machine is named by the text that `machine ls` shows: `--on MACHINE` takes its name or its id. The library hands the text to the core as it is; the core resolves it and answers `machine_unknown` (mapped to `NotFound`, exit status 1) when it is wrong, so there is no list call before the read. The core's own machine is the default, and an empty `--on` is refused before any call. (3) `file read PATH` takes `--cwd`, `--offset` (counted from 1; the tool refuses 0 because the core would read it as the first line) and `--limit`. The answer is the lines as they are in the file, with their line ends, the numbers of the first and last line given (an empty file has `last` below `first`) and the number of lines in the file. A reply without one of these numbers is a `Protocol` error and never 0 lines. A file whose bytes are not UTF-8 is `not_text`, mapped to `Protocol` with `InvalidInput` (exit status 2: name another file); a NUL byte alone does not make it so (**verified** on a scratch core 2026-12-09); a missing file is `NotFound`; `needs_update` (a core on another machine that is too old for the call) is `Unsupported` with `Incompatible`. (4) `doc get NAME` prints the version and the value. A document that was never written has version 0 and a `null` value (`Document::exists` is false), and a deleted one keeps its version, so a later write can name it. Reading is the whole of it: writing a document is not part of this decision (the desktop keeps its layout in one, D29). (5) All three only read, so D30 (6) lets any person send them through a connection that was saved without `--write`, and they need no terminal of theirs. (6) `--redact` hides the personal texts of the machine list (names, ids, hosts, routes and the reason of a down link, as the machines of `world` are) and the saved connection's name; it is refused with exit status 2, before anything connects, for `file read` and `doc get`, as for `read`, because the lines of a file and the value of a document are the person's own words. (7) Rex: `file read` and `doc get` are `Unsupported` (exit status 3) and nothing is sent, because Rex has no file read call and no documents; `dgr info` leaves them out. **Corrected the same day by D35:** this item first said that `machine ls` was unsupported on Rex too, "because Rex has no machine registry". That was wrong: Rex keeps a host list (`hosts.list`), and D35 maps it. | (1) The same split as D33: one method behind one command keeps the support check honest, and a machine registry, a file and a document are three different things to a script. (2) The core already knows its names and ids and answers with the list of its machines when a name is wrong, so the library adds neither a lookup call nor a second naming scheme. (3) The line numbers let a script ask for the next part (`--offset last+1`) without counting, and refusing 0 turns a silent "from the first line" into an error. (4) A `null` for a missing document is what the core says; `exists` keeps the library from treating `null` as a value. (5) A read cannot hurt a terminal or a machine, so asking for `--force` would be asking for nothing. (6) The same reason as `read`: a placeholder cannot make a file safe to share. (7) A command without a counterpart is `unsupported`, not emulated (D30 (4)). Limits: there is no streaming read; what the core does with a file larger than its own size limit was not tried (**unverified**); reading a file on a machine that was added to the core needs a core there that has `file.read`, and the `needs_update` answer for an old one is taken from the core's schema, not tried live (**unverified**). Alternatives not chosen: one `machine` command with an action field in the library (`supports` would be one answer for four methods); looking the machine up in `machine.list` first (one more call, and a second place that decides what a name means); a `file write` and a `doc set` in the same step (they change a person's files and documents, with their own safety rules, and the owner chose read-only first). | `machine_ls`, `file_read`, `doc_get`; tests `commands_herdr[machines_files_and_documents_are_read]`, `herdr_services[a_text_file_is_read_by_lines]`, `commands_model[a_machine_entry_has_no_terminals_and_is_redacted]`, `live_terminals` |
| D35 | **On Rex, `machine ls` is the server's host list, shown as address-book entries (built 2026-12-09; it corrects D34 (7)).** (1) The list has the server of the connection first (its `host_id` as the id, origin `host`, link `connected`, its version) and then every entry of `hosts.list` in the server's order. This is the same shape as herdr-core's list, which also names its own host first, so a script reads both backends the same way. (2) An entry of the host list has the origin `address_book`, its addresses in a new field `endpoints` (in the order the server tries them; an entry whose endpoints are not set has none) and **no link state**: the field `link` of a machine entry is now an `Option` and is not written for such an entry. Rex does not connect a listed host; a client opens its own connection to each (Q2), so any state the library wrote would be made up and would read as "unreachable" or "connected". (3) The id of an entry is the id the server gave it in the list (`host:<uuid>`), or its label when there is none; the name is the label. An entry whose `host_id` (what that host reported about itself) is the connection's own server is skipped, so the server is not listed twice. An entry without a label, a non-list `endpoints` or an address that is not text is a `Protocol` error; a missing or `null` `hosts` is an empty list. (4) `--redact` hides the endpoints too, each as its own stable placeholder, and keeps the origin. The text form shows `NAME (id ID, address book, at ADDRESS, ADDRESS)`. (5) `file read` and `doc get` stay unsupported on Rex. Rex does have `com.superlogical.terminal.download_begin`, `upload_begin` and `list_dir` on terminal blocks; whether they can serve `file read` or a later `put` is **unverified** and is looked at with the commands that change machines and files. (6) Changing the host list (`hosts.put`, and `hosts.remove`, which takes the host `id`, not the label) is not part of this decision; D36 does it. **Verified** on a scratch Rex Server 1.0.1 (2026-12-09): `hosts.put` with `{host:{label, endpoints}}` stores one entry with an id `host:<uuid>`, `hosts.list` returns it with `{hosts:[...], hash}`, and `hosts.remove` with that id empties the list. | (1) The server first keeps the two backends alike and gives a script one place for "where am I". (2) An honest absence beats a guessed state, and the type says that a list can hold both kinds of entry. (3) The label is what a person sees and types, and the list's own id is the one `hosts.remove` takes, so the id of a line is the id a later `machine rm` needs. The list's id is not the host's own `host_id`, so the same computer has two ids (the server's `host_id` on its own line, the list id in another server's list); matching them is left to the caller (**unverified** whether the two can be joined). Skipping the server's own entry keeps the count right. (4) The endpoints are addresses of the person's computers. (5) Saying "not known" is cheaper than a wrong mapping. Alternatives not chosen: keeping `machine ls` unsupported on Rex (a Rex machine list exists, and a desktop that offers a choice of backend would need a special case for the one that has a list); turning an `ssh` target into a host entry in `machine add` (the host list holds addresses, not ssh targets, so that would invent an "ssh host" idea that Rex lacks; it needs its own rules first). Limits: an entry that is only an address cannot be opened by this command (use `--rex` or an ssh connection, D25); a host's version and link are not read, because that needs a second connection. | `machine_ls` on Rex; tests `commands_rex[the_host_list_is_the_machine_list, files_and_documents_are_unsupported]`, `rex_hosts[the_server_comes_first_then_its_host_list, a_host_list_that_cannot_be_read_is_a_protocol_error]`, `commands_model[an_address_book_entry_has_endpoints_and_no_link]`, `commands_rex_live[every_command_works_on_a_real_server]`, `live_terminals` |
| D36 | **`dgr machine add`, `machine rm` and `machine connect` change the machine list, with one request for both backends (third part of phase 3, built 2026-12-10).** (1) Three commands, three library methods (`Terminals::machine_add`, `machine_rm`, `machine_connect`; the default is `Unsupported`) and three names in the envelope (`machine_add`, `machine_rm`, `machine_connect`). `supports` is answered per method. (2) **One request type, `MachineAdd`**, with the fields of both backends: `name`, and for herdr-core `target` (an ssh destination; `--ssh`), `via` (a command that carries the connection; `--via`), `session`, `temporary`, and for Rex `endpoints` (`--endpoint`, repeatable). A backend refuses a field that is not its own, before it sends anything, with `Protocol` and `InvalidInput` (exit status 2, "change the request"). So a Dogr Desktop form can fill one value and each backend says what it cannot take. An empty text is refused the same way and names the field. (3) **herdr-core:** exactly one of `--ssh` and `--via` (the argument parser catches both on the command line; the library catches both and neither); a machine added with `--via` needs a name. `machine.add` dials the machine before it answers, so it has its own limit of 90 seconds when the caller sets none, and a refusal comes back as one of the reasons of D14 (a login, a host key, a name in use). (4) **Rex:** `hosts.put` with `{host: {label, endpoints}}` and **never an `id`**, because the server replaces the host that has the id: an add must not overwrite. Without an id the server makes one and answers 409 `conflict` for a label already in use, **compared without case** (verified: `Studio` against `studio`); the library maps it to `Conflict` with `NameTaken`, as herdr-core's `name_taken`. The server also needs at least one endpoint and a label of at most 64 characters (verified: both are 400); the library checks both (the length in characters) before it sends. Rex stores the addresses and does not connect: the entry is an address-book entry, as D35 says. (5) **Naming.** `machine rm MACHINE` and `machine connect MACHINE` take what `machine ls` shows, an id or a name, **an id first**. The library lists the machines and finds the one named (`commands::find_machine`), for both backends, so the rule is one rule: Rex has no call that takes a label, and `hosts.remove` wants the list's id; herdr-core's own resolution (D34 (2)) is not used here because a second rule would let the same text mean two machines. The backend's own machine (the first line of the list) is refused with `Unsupported` before anything is sent; a text nobody has is `NotFound` and the message says to look at `machine ls`. Rex's `hosts.remove` answers `removed: false` for an id that is not listed (verified: it is not an error), which the library turns into `NotFound` for a host that went between the list and the removal. (6) **`connect` is herdr-core only**: `machine.connect` dials again now and waits for the answer (90 seconds). A Rex client dials a host itself (Q2), so there the command is `Unsupported` (exit status 3) and `dgr info` leaves it out. (7) **Safety (extends D30 (6)).** A new machine is the tool's own by definition, like a new terminal. `made.json` therefore also keeps the machines this tool added, per backend address, for **180 days** (a terminal is remembered for 30; a machine is added once and lives on). `rm` and `connect` need a machine in that record, or `--force` (the person's decision). The typed name is turned into the id **before** the check, so a name that looks like a machine of the tool's can never stand for another one. A removed machine is forgotten. A connection saved without `--write` refuses all three, as for every change. (8) `--redact` hides the answers of `add` and `connect` as it hides `machine ls`. **Verified 2026-12-10** on scratch instances: on herdr-core, a machine added through `sh -c` is listed, connected by its name and by its id (state `connected`), refused a second time (`NameTaken` or `AlreadyAdded`), removed, and then not found; a target nothing listens on (`127.0.0.1:1`) is refused and stays out of the list; on Rex Server 1.0.1, an add, a case-different second add (conflict, the first host unchanged), a removal by name and by id (also by a second configuration folder with `--force`), a second removal (`NotFound`) and the server's own id (`Unsupported`). The owner's `~/.ssh/known_hosts` was read before and after and did not change during the runs. | (1) The same split as D33 and D34: one method behind one command keeps the support check honest. (2) The desktop offers one choice of backend when a machine is created (the aim of the project), and its form is the same for both; the cost is a few fields that one backend ignores, and the benefit is that the refusal is in the library and not in each caller. (3) herdr-core refuses both and neither too, but only after the connection is asked; refusing first costs nothing. (4) An id would turn an add into an overwrite, which is the worst thing an add can do; the server's own 409 is the guard for a label, and a check before the call would only be a race. (5) One rule over the list is the only rule both backends can follow, and it is what `machine ls` shows, so a person types what they read. An id wins because an id never points at another machine and a name can be edited and reused. (6) A state the library writes for a Rex host would be made up (D35). (7) The same reason as D30 (6): the tool changes only what it made, and a machine can hold a person's work. The record lasts longer than the terminal's because the thing it guards lives longer. Resolving first makes the check about the machine, not about the words. Alternatives not chosen: two request types, one per backend (the desktop would need a branch for each, and a script could not move from one backend to the other without rewriting); `machine add` on Rex turning an ssh target into a host entry (the host list holds addresses, not ssh targets; D35 left it open and this decision still does not invent an "ssh host" for Rex); letting `rm` of a machine that this tool did not add through without `--force` (a machine added by the desktop is a person's, and removing it loses its link and its terminals' place in the list); a `machine rename` and a `hosts.put` that edits an existing host (a later step, with the id of a host in the request; the library never sends an id today). Limits: a Rex host with an invalid address (for example one with a space) was not tried, so what the server does with it is **unverified**; `--ssh` to a computer that needs a real login, a host key to confirm or a program to install was not tried here (only the refusal of a target that cannot be reached), so the `needs_login` and `host_key_unknown` actions of D14 are as tested in `herdr_live` and **unverified through the tool**; a machine id that herdr-core or Rex reuses after a removal would count as the tool's own (unverified whether either does); the record is per address of the backend, so a machine added through one socket and listed through another is not recognised. | `machine_add`, `machine_rm`, `machine_connect`; tests `commands_model[a_machine_add_request_is_plain_and_leaves_out_what_is_not_set, a_machine_is_found_by_id_then_by_name]`, `commands_herdr[a_machine_is_added_connected_and_removed, a_machine_request_with_a_field_of_the_other_backend_is_refused, a_core_without_machine_add_is_unsupported_for_it_alone]`, `commands_rex[a_host_is_added_and_removed, a_host_request_with_a_field_of_herdr_core_is_refused]`, `rex_hosts[a_host_is_put_by_name_and_endpoints_and_never_by_id, a_request_with_a_field_of_the_other_backend_is_refused]`, `commands_herdr_live[a_machine_is_added_connected_and_removed_on_a_real_core]`, `commands_rex_live[every_command_works_on_a_real_server]`, `live_terminals[machines_are_added_and_removed_through_the_tool_on_rex, machine_commands_are_refused_through_the_tool_on_herdr]`, `saved[added_machines_are_remembered_for_a_long_time]`, `term[a_machine_change_needs_a_machine_this_tool_added]` |
| D37 | **`dgr machine rename` gives a machine a new name, on both backends, with one request (first part of 3c-2, built 2026-12-10).** (1) One command, one library method (`Terminals::machine_rename`, by default `Unsupported`), one command name (`machine_rename`), one `MachineAdmin::rename` for herdr-core's services. The answer is the machine as the backend has it afterwards, shown as one line like `machine ls` shows it. (2) **Naming is D36 (5):** the typed text is an id or a name from `machine ls`, an id first, found in the list on both backends; the backend's own machine is `Unsupported` before anything is sent (its message now says "removed, renamed or connected"). An empty or blank new name is `InvalidInput` (exit status 2) before the call. (3) **herdr-core:** `machine.rename {machine, new_name}`, where `machine` is the name the machine has now, so the library turns an id into that name first (D34 (2)). The text of the new name goes to the core as it was typed: the core decides what it accepts. A name another machine has is `Conflict` with `NameTaken` (the core's `name_taken`). The machine keeps its id, its link and the terminals it holds. A core that does not list `machine.rename` makes the command `Unsupported` and nothing is sent. (4) **Rex:** there is no rename call; a rename is `hosts.put` **with the id**, which **replaces the whole host**. So the library reads `hosts.list`, takes the record of the host, changes only `label`, drops `updated_at` (the server sets it) and sends every other field back (`icon`, `added_from`, `host_id`, `endpoints`), because a field left out is lost (verified: an omitted `icon` and `added_from` are dropped). The label rules of D36 (4) hold (labels are compared without case, at most 64 characters, 409 for another host's label, mapped to `NameTaken`); a rename to the host's own label in other letters is allowed (verified). A host with a non-empty `source` is declared in the server's configuration file, which would undo the rename at the next reload, so it is `Unsupported` and says to edit the file. (5) **A put with an id the server no longer knows ADDS a host under a new id** (verified on Rex Server 1.0.1). That is the race "the host went between the list and the put". The library compares the id of the answer with the one it asked for; when they differ it removes the host it just made (by its new id only) and answers `NotFound`, so a lost race leaves no new host behind. (6) **Safety (extends D36 (7)).** A rename is a change to a machine, so it needs a machine this tool added, or `--force`; the typed name is turned into the id before the check. After the rename the tool's record follows the machine when the answer carries another id than the one asked for (not seen on either backend so far); a machine renamed with `--force` that the tool never added does not become the tool's own. A connection saved without `--write` refuses it. (7) `--redact` hides the answer like that of `add` and `connect`. **Verified 2026-12-10** on scratch instances: on a real herdr-core, a machine added through `sh -c` is renamed by its name and then by its id and keeps its id, the old name is `NotFound`, and the core's own machine is `Unsupported`; on Rex Server 1.0.1, through the library and the tool, the id and the address are kept and no second host appears, a case-only change of its own label works, another host's label in other letters is a name-taken conflict, a blank name is refused with status 2, the server's own id is `Unsupported`, and a second configuration folder needs `--force`. The owner's `~/.ssh/known_hosts` and `known_hosts.old` did not change during the runs, and the process list was the same before and after. | (1) The same split as D33 to D36: one method behind one command keeps the support check honest, and the desktop's form for a machine has one more action that both backends take. (2) One rule for naming, so the same text never means two machines. (3) The core wants the current name, and an id cannot change meaning between the list and the call, so the library resolves it first. Not trimming the new name keeps the library from deciding what a name may be. (4) The server's put replaces, so a rename that sent only the label would silently drop the icon and the origin of the host; sending every field back is the only safe form. A `source` host is not the tool's to change. (5) The only way to rename that does not need a second, unsafe step is to check the answer, and the check is cheap; the alternative, a "put only if it exists" call, does not exist. (6) The same reason as D36 (7): a person's machine is changed only on request. Alternatives not chosen: remove and add again on Rex (it loses the id, the icon and the origin, and a failure between the two steps loses the host); asking Rex's own `hosts edit` (it is a command of the server's program, not of the protocol this library speaks); renaming the Rex host's `host_id` or `source` fields (the server owns them). Limits: a herdr-core machine that was reached with a real login, or one that is not connected, was not renamed here (only a machine through `sh -c`); what happens to terminal addresses that use the old name is as the schema says ("addresses with the old name stop working") and was **not** tried; a Rex host with a `source` was **not** tried live (no configuration-declared host on the scratch server): the refusal is covered by `rex_hosts` on made-up data only; a server that rewrites other fields of a host on a put (beyond `updated_at`) would be sent the old values back, which is the safe direction but is not tested against a server that does it. | `machine_rename`; tests `commands_model[every_command_has_a_name_and_one_variant_each, every_command_round_trips_through_json]`, `commands_herdr[a_machine_is_renamed, a_core_without_machine_rename_is_unsupported_for_it_alone]`, `herdr_services[a_machine_is_renamed_by_its_id]`, `commands_rex[a_host_is_renamed]`, `rex_hosts[a_host_is_renamed_with_every_field_it_had]`, `commands_herdr_live[a_machine_is_added_connected_and_removed_on_a_real_core]`, `commands_rex_live[every_command_works_on_a_real_server]`, `live_terminals[machines_are_added_and_removed_through_the_tool_on_rex, machine_commands_are_refused_through_the_tool_on_herdr]`, `term[a_rename_keeps_the_record_of_a_machine_ours, a_machine_change_needs_a_machine_this_tool_added, machine_requests_keep_what_was_typed]`, `cli_terminals` (the usage errors) |
| D38 | **`dgr exec` runs a program on a machine and gives back its output, its exit code and its time (second part of 3c-2, built 2026-12-10).** (1) One command, one library method (`Terminals::exec`, by default `Unsupported`), one command name (`exec`), `Command::Exec { on, job }` and `Reply::Exec(ExecOutcome)`. Underneath, `MachineExec::exec_with` takes an `ExecRequest` (a program list or one shell line, folder, variables, input, time limit); the older `exec` method of the library stays. (2) **The job** (`ExecJob`) is written as a nested object like `file_read`'s `file`: `argv` (a program and its arguments, run without a shell) or `line` (one line for the machine's shell), never both and never neither; `cwd`; `env` (name to value); `input_base64` (the program's standard input, which is closed after it, at most 8 MiB); `timeout_ms`. A job with no limit gets 60 seconds. A bad job (an empty program, an empty line, a variable name that is empty or has `=`, input that is too long, a limit of 0) is `Protocol` with `InvalidInput` (exit status 2) before anything is sent. (3) **The outcome** (`ExecOutcome`): `code` (absent when a signal or the limit ended the program), `signal`, `stdout` and `stderr` as text (bytes that are not UTF-8 become the replacement character), the exact bytes as `stdout_base64` and `stderr_base64` **only when the text lost something**, `truncated` (the core keeps the first 8 MiB of the standard output and 1 MiB of the error output), `timed_out` and `elapsed_ms`. A program that failed is an answer, not an error of the command. (4) **herdr-core:** `machine.exec` with `argv` or `line`, `timeout` in seconds (with a fraction), `on`, `cwd`, `env` (sent only when there is one) and `input` in base64 (sent only when there is one). The typed machine goes to the core as it was typed, because the core takes a name (an empty text is `InvalidInput`; a machine the core does not know is `NotFound`); no `--on` means the core's own machine. A program that cannot be started (a missing file) is **not** an outcome: the core answers `Protocol` with the backend kind `spawn_failed` and a message such as "cannot start X: No such file or directory (os error 2)", exit status 1. A core that does not list `machine.exec` makes the command `Unsupported` and nothing is sent. (5) **Rex:** `Unsupported`, nothing sent. Rex runs programs only inside a terminal block; a program run through a terminal would need markers in its output to find where it ends, would have no separate error stream and no exit code (Rex does not report how a program ended, D32), so the library does not fake it. (6) **Time (a bug found while building this):** the tool gave every call a fixed 20 seconds, which would have cut any program that runs longer and also the 90 seconds that `machine add` and `machine connect` wait for the dial of D36. A call now has its own deadline, `Command::deadline()`: the job's limit plus 3 seconds for exec, 90 seconds for add and connect, and the old default for everything else. (7) **Safety (extends D30 (6)).** `exec` can do anything the person's account can do on a machine, so it is a command that changes something: a connection saved without `--write` refuses it (exit status 2 with the hint `dgr use NAME --write`), exactly like `run` and `send`. It does **not** need a machine this tool added, because it changes no machine entry and the person names the machine themselves; the guard is the write permission, not the machine's origin. `--redact` is refused, because what a program writes cannot be cleaned (a person who needs it uses the JSON as it is). (8) **Command line.** `dgr exec [--on MACHINE] [--cwd DIR] [--env NAME=VALUE]... [--timeout SECONDS] [--stdin] (--line TEXT | -- PROGRAM [ARGS...])`. `--stdin` reads the tool's own standard input **before any connection is made**, at most 8 MiB; more is exit status 2 with the reason. `--timeout` takes seconds, also with a fraction. On a terminal the exact bytes of the program's output go to standard output, its error bytes to standard error, and a `note:` line (also on standard error) says how it ended when that was not a plain success: the exit code, the signal, "ran past its time limit and was ended after N ms", "ended without an exit code", or that the core cut the output; when the output is piped the JSON envelope is always written, whatever the program did. (9) **A new exit status, 5:** the program ran and did not end with code 0 (a code other than 0, a signal, or the limit). The envelope is still `ok: true` with the code inside, so a script can read both; status 1 stays for what the backend or the connection did wrong, so "the command failed" and "the program failed" are not mixed. **Verified 2026-12-10** on scratch instances. On a real herdr-core, through the library and through the tool: `echo` on the core's own machine, without a name and by its name; a shell line that uses a variable and a working folder and a pipe; standard input with a NUL byte through `cat`; exit code 3 with text on the error stream (status 5 in the tool); `printf` of a byte that is not UTF-8 gives the replacement character in the text and `/w==` in `stdout_base64`; a limit of 500 ms ends `sleep 20` in well under 10 seconds with `timed_out` (status 5); a missing program is `spawn_failed` (status 1); an unknown machine is `not_found` (status 1); usage errors are status 2. On Rex: `unsupported` (status 3). A connection saved read-only refuses `exec` with status 2 and accepts it after `dgr use NAME --write`. The owner's `~/.ssh/known_hosts.old` did not change during the runs and the process list was the same before and after. | (1) The same split as D33 to D37: one method behind one command keeps the support check honest, and the desktop's "run on this machine" has one call that both backends answer, one by running and one by saying no. (2) A script must be able to give any bytes as input and get any bytes back; a JSON string cannot hold either, so the exact bytes go in base64 and the readable text beside them. Sending the base64 only when the text lost something keeps the usual answer small and readable. (3) A failing program is the normal case for `exec` ("did the tests pass?"), so it must not look like a broken tool: the envelope says `ok: true`, and status 5 lets a shell script branch on it. (5) Faking it with a terminal would give an answer whose exit code is a guess; an honest `unsupported` lets the desktop show "not available here" and lets a script fall back by itself. (6) A fixed deadline that is shorter than the work it guards is a defect of the tool, not a limit of the backend; the deadline belongs with the command that knows how long it may take. (7) A write guard of one kind (the connection's write flag) is the rule the person already knows from `send`; a second kind (machine origin) would not protect anything here, because the machine is not what changes. Alternatives not chosen: a streaming `exec` that prints output while the program runs (the core answers once, at the end, so there is nothing to stream; a long-running program belongs in a terminal with `run` and `wait`); running through a terminal on Rex with markers around the output (fragile and a guess, see (5)); a `--shell` default so that every argument list is run through a shell (it would turn quoting mistakes into command injection; `--line` is the explicit way). Limits: only the core's own machine was run on (by name and without); a machine added through `sh -c` or a real login was **not** run on, and neither was one that is not connected; the core's own limits on output (8 MiB and 1 MiB) and on input are as the schema says, and the cut was **not** provoked live (the note is covered on made-up data only); the limit goes to the core as seconds with a fraction and a 500 ms limit ended `sleep 20` well inside 10 seconds, but how finely the core keeps that time was **not** measured; a program that starts a child that outlives it was **not** tried. | `exec`; tests `commands_model[an_exec_job_becomes_a_request_or_is_refused, an_exec_outcome_keeps_bytes_that_are_not_text, every_command_has_a_name_and_one_variant_each, every_command_round_trips_through_json]`, `commands_herdr[a_program_is_run_on_a_machine, a_core_without_machine_exec_is_unsupported_for_it_alone]`, `commands_rex[files_and_documents_are_unsupported]`, `herdr_services[a_program_is_run_with_input_and_environment]`, `commands_herdr_live[a_program_is_run_on_a_real_core]`, `live_terminals[every_command_runs_through_the_tool_on_herdr, every_command_runs_through_the_tool_on_rex, a_saved_connection_*]`, `term[an_exec_request_becomes_a_job, a_program_that_failed_has_status_5]`, `render[an_exec_note_says_how_the_program_ended, exec_writes_the_program_streams_as_they_are]`, `cli_terminals[exec_refuses_redaction, exec_reads_its_input_up_to_the_limit]` |
| D39 | **`dgr doc set` writes a named document of a machine, only if nobody wrote it since the caller read it (first part of 3c-3, built 2026-12-10).** (1) One command, one library method (`Terminals::document_set`, by default `Unsupported`), one command name (`doc_set`, so the library has 22 command names now), `Command::DocSet { on, name, version, value }` and `Reply::DocSet(Document)`. (2) **A write is never blind.** The version the caller read is required and has no default: 0 for a document that was never written, otherwise the number `doc get` gave. When it is still the current one, the document gets the value and the next version, and the answer carries both; when somebody wrote in between, the answer is `Conflict` (exit status 1, kind `conflict`), nothing changes, and the caller reads again and retries. (3) **Refused before anything is sent** (`Protocol` with `InvalidInput`, exit status 2): a value that is `null` (the core deletes a document that is set to `null`, and deleting is not this command), a value of more than 1 MiB as JSON text (the core's own limit, checked here so a script is told at once), and an empty machine name. (4) **herdr-core:** `doc.set` with `name`, `value` and `version`, and `on` only when a machine is named (by name or id, as it is typed; no `--on` means the core's own machine). A machine the core does not know is `NotFound`. A core that does not list `doc.set` makes the command `Unsupported` and nothing is sent. (5) **Rex:** `Unsupported`, nothing sent, like `doc get` (D34): Rex has no documents, and a layout or a setting of a client is not one. (6) **Safety (extends D30 (6)).** A write changes something, so a connection saved without `--write` refuses it (exit status 2 with the hint `dgr use NAME --write`), exactly like `exec`, `run` and `send`; there is no rule about which machine, because the document belongs to the machine the person names. `--redact` is refused, because the value is the person's own data and cannot be cleaned by name or address. (7) **Command line.** `dgr doc set NAME --version N (--value JSON | --stdin) [--on MACHINE]`. The value is JSON text: a number, `true`, a list, an object, or a string **with its quotes** (`'"text"'`); plain words that are not JSON are exit status 2, so a typing mistake never stores a different value than the person meant. `--stdin` reads the tool's standard input as the value, at most 1 MiB, **before any connection is made**; `--value` and `--stdin` together, or neither, are exit status 2, and so is a missing `--version`. On a terminal the tool prints `version N` (the version to name in the next write); piped, the JSON envelope has the whole document (`version`, `value`). **Verified 2026-12-10** on scratch instances. On a real herdr-core, through the library and through the tool: a first write with version 0 gives version 1 and reads back as written; a second write with version 1 (from the standard input in the tool) gives version 2; a write that names version 0 or 1 again is a conflict, exit status 1, and the document is still at version 2 with its last value; writing by the name of the core's own machine reaches the same document; an unknown machine is `not_found`; a `null`, plain words, a missing version and `--redact` are exit status 2; a connection saved read-only refuses the write with the `--write` hint and accepts it after `dgr use NAME --write`. On Rex: `unsupported` (exit status 3) through the library and the tool. The owner's `~/.ssh/known_hosts.old` did not change and the process list was the same before and after. | (1) The same split as D33 to D38: one method behind one command keeps the support check honest. (2) The core already offers compare and set, and a document is where several writers meet (the desktop, a script, another person's tool): a write without a version could silently throw away somebody else's change, and a default of 0 would make the common mistake (forgetting to read first) look like it worked. A conflict that is an error with its own kind lets a script loop "read, change, write" without parsing text. (3) The deletion by `null` is a real feature of the core, but a command whose name says "set" must not delete because a variable was empty; a person who needs it can use the library. (7) JSON text, not free text, because a document holds a value of any shape; accepting plain words would have turned `--value 10x` into the string `10x` with no warning. Alternatives not chosen: a blind write with `--force` (it would give up the one protection the core offers; if it is ever needed it is a separate decision); merging a patch into the document (the core has no such call, and a merge rule would be ours to get wrong); a `doc rm` for the `null` write (not asked for). Limits: only the core's own machine was written on (by name and without), a machine added through `sh -c` or a real login was **not**; the 1 MiB check counts the JSON text this tool makes (compact), the core's own count was **not** measured at the edge; two writers that race at exactly the same moment were **not** provoked (the library test covers the conflict answer on a made-up core, the live test covers a stale version). | `doc set`; tests `commands_model[every_command_has_a_name_and_one_variant_each, every_command_round_trips_through_json]`, `commands_herdr[a_document_is_written_only_with_its_version, a_core_without_doc_set_is_unsupported_for_it_alone]`, `commands_rex[files_and_documents_are_unsupported]`, `herdr_services[a_document_is_read_and_written_with_its_version, a_stale_document_write_is_a_conflict]`, `commands_herdr_live[machines_files_and_documents_work_on_a_real_core]`, `commands_rex_live[every_command_works_on_a_real_server]`, `live_terminals[every_command_runs_through_the_tool_on_herdr, every_command_runs_through_the_tool_on_rex, a_saved_connection_*]`, `term[a_document_write_becomes_a_command]`, `cli_terminals[doc_set_refuses_redaction, doc_set_needs_a_version_and_one_value, doc_set_reads_its_value_up_to_the_limit]` |
| D40 | **`dgr put` saves a file beside a terminal, on the terminal's own machine, and gives back its path (second part of 3c-3, built 2026-12-10).** (1) One command, one library method (`Terminals::put`, by default `Unsupported`), one command name (`put`, so the library has 23 command names now), `Command::Put { terminal, name, data_base64 }` (the bytes travel as base64 in the JSON form; `Command::put(terminal, name, bytes)` builds it from raw bytes) and `Reply::Put(FileSaved { path, bytes })`. (2) **What it does.** The core saves the bytes in a folder of its own beside the terminal, on the machine the terminal runs on, and answers with the path of the file, which the caller then names to the program in the terminal (a picture, a patch). Nothing is typed into the terminal. The folder is the core's: it goes away when the core **removes** the terminal (`rm`; ending the program with `kill` is not enough, which the live test found), a name that is taken lands under another name and the earlier file stays as it was, and an empty file is a file. (3) **Refused before anything is sent** (exit status 2): a name that is empty or has a `/` in it (the file is named, not placed), and, in the tool, a `--file` that is a folder, a pipe or missing. More than the smaller of the connection's upload limit and 8 MiB is `limit_exceeded`, said before the bytes are queued; the tool says it from the file's size, without reading the file, and holds `--stdin` to the same 8 MiB while it reads. (4) **herdr-core:** `terminal.put` with `terminal`, `name` and `data`; the answer's `path` is passed on, and an answer without one is a `Protocol` error. A core that does not list `terminal.put` makes the command `Unsupported` and nothing is sent. The call has its own deadline of 60 seconds (`FILE_WRITE_TIMEOUT`), because a large file takes longer than a short command and a caller must not be left unsure whether a file that was cut off by the deadline landed. (5) **Rex:** `Unsupported`, nothing sent, like `file read` and `doc get` (D34): Rex has no call that saves a file beside a terminal. (6) **Safety (extends D30 (6)).** A put changes something, so a connection saved without `--write` refuses it (exit status 2 with the hint `dgr use NAME --write`). Unlike `exec` and `doc set`, a put goes to a terminal, and the file lands where that terminal's program works and may read it, so the rule of `send` holds: the terminal must be one this tool made, or `--force` is given. `--redact` is refused: the path is a folder of the person's own machine, and no name or address in it can be told from the rest. (7) **Command line.** `dgr put TERMINAL (--file PATH \| --stdin --name NAME) [--name NAME] [--force]`. `--file` reads a regular file of this computer and names it by its own file name unless `--name` is given; `--stdin` reads the tool's standard input and needs `--name`, because a pipe has none; `--file` and `--stdin` together, or neither, are exit status 2. At most 8 MiB, read **before any connection is made**. On a terminal the tool prints the path alone; piped, the JSON envelope has `result.path` and `result.bytes`. **Verified 2026-12-10** on scratch instances. On a real herdr-core, through the library and through the tool: a file with every byte value from 0 to 255 is saved and read back from the returned path unchanged; the same name again lands under another path and the first file is unchanged; a file from the standard input and an empty file are saved; a name with a `/` is exit status 2; a terminal that the core does not know is `not_found`; a person who did not make the terminal is refused with the `--force` hint, and `--force` lets the put through; `--redact` is exit status 2; the terminal's screen never shows the file's name afterwards; in the library test the folder is gone after the terminal is killed and removed. On Rex: `unsupported` (exit status 3) through the library and the tool, also for a person who did not make the terminal (what a backend cannot do is said before `--force` is asked for). The owner's `~/.ssh/known_hosts.old` did not change and the process list was the same before and after. | (1) The same split as D33 to D39: one method behind one command keeps the support check honest. (2) The core already has the call and the folder rules, so the tool adds none of its own: no choice of folder (a file the person wants in a folder of their choice is `file write`, which is a different, riskier command with its own rule), no overwrite (a taken name lands under another name, so a put cannot destroy a file), no cleanup (the folder follows the terminal). (3) A name with a folder in it would turn "drop a file beside the terminal" into "write anywhere"; a script is told at once and nothing is sent. (4) A deadline of its own because the other commands are short and a file is not. (6) A put is the way to hand a file to an agent that runs in a terminal, so it is held to the terminals this tool made, as a `send` is; `exec` and `doc set` touch no terminal. (7) `--stdin` needs a name instead of guessing one (`stdin` or a time stamp would fill the folder with files nobody can tell apart). Alternatives not chosen: a `--dir` to pick the folder (see (2)); typing the path into the terminal after the put (the library has `send`, and what to type depends on the program); streaming a larger file in pieces (the core takes at most 8 MiB per call, and there is no call to continue a file). Limits: the exact limit of the core (8 MiB) was **not** tried at the core, only in the tool and in the library's own check; a terminal on a machine that the core reaches over `ssh` was **not** tried, so the path of a file saved there (it is a path on that machine, not on this computer) is as the core's documentation says and not measured; the permissions of the saved file and folder were **not** looked at; two puts of the same name at the same moment were **not** provoked. | `put`; tests `commands_model[every_command_has_a_name_and_one_variant_each, every_command_round_trips_through_json, a_put_request_carries_its_bytes_as_base64]`, `commands_herdr[a_file_is_put_beside_a_terminal, a_core_without_put_is_unsupported_for_it_alone]`, `commands_rex[files_and_documents_are_unsupported]`, `commands_herdr_live[a_file_is_put_beside_a_real_terminal]`, `commands_rex_live[every_command_works_on_a_real_server]`, `live_terminals[every_command_runs_through_the_tool_on_herdr, every_command_runs_through_the_tool_on_rex]`, `term[a_put_request_becomes_a_command, a_put_needs_a_terminal_this_tool_made]`, `cli_terminals[put_refuses_redaction, put_needs_one_source_and_a_name_for_stdin, put_reads_a_file_up_to_the_limit, put_reads_stdin_up_to_the_limit]` |
| D41 | **`dgr file edit` replaces exact texts in a text file of a machine, all or none (third part of 3c-3, built 2026-12-10).** (1) One command, one library method (`Terminals::edit_file`, by default `Unsupported`) over one service call (`FileAccess::edit_text` with an `EditFile { path, cwd, edits }`, each edit a `TextEdit { old, new }`), one command name (`file_edit`, so the library has 24 command names now), `Command::FileEdit { on, edit }` and `Reply::FileEdit(FileSaved { path, bytes })`. `FileSaved` moved from the commands to the services, because both file commands answer with it; it is exported from both places. (2) **What it does.** The core reads the file (a regular file of valid UTF-8, up to 64 MB), looks for each `old` text in the file **as it was before the edit**, and makes every replacement only when each text is found exactly once and no two overlap; one that is missing, found more than once or overlapping another stops the whole edit and the file is as it was. It then writes the new content to a temporary file in the same folder with the old file's permissions and renames it over the file, so a reader sees the old file or the new one and never half of it; a link stays a link and its target changes. An empty `new` deletes the text. (3) **Refused before anything is sent** (exit status 2): no path, no replacement, an empty old text (the message names which one), replacements together over the smaller of the connection's upload limit and 8 MiB (`limit_exceeded`), an old list and a new list of different lengths (said by the tool before a backend is looked for), and a relative path with no folder to start from. (4) **The path rule.** A path must be absolute, or `--cwd` must say where it starts. A relative path would start in the core's own folder (on this computer) or at the home folder (on another machine), which a person typing a command rarely has in mind, and the file that was changed would not be the one they meant. A path that begins with `~` counts as relative, because the core does not expand it. The library says this for every caller, before it looks for the machine, so a script is told at once and nothing is sent. (5) **Errors.** The core's `edit_failed` (not found, found more than once, overlap) is a `Conflict` (exit status 1, kind `conflict`) with the core's own words, which say how many times the text was found; the file is as it was and the caller reads it again and retries. A file that is not text, and a path that is a folder, are invalid input (exit status 2); a file that is not there is `not_found` (exit status 1) and no file is made. A lost answer is never asked again (the call changes something), so it ends as an unknown outcome. (6) **herdr-core:** `file.edit` with `path`, `edits`, and `cwd` and `on` when given; the answer's `path` and `bytes` are passed on, and an answer without them is a `Protocol` error. A core that does not list `file.edit` makes the command `Unsupported` and nothing is sent. The call has the deadline of a file write (`FILE_WRITE_TIMEOUT`, 60 seconds). **Rex:** `Unsupported`, nothing sent: it has no call that edits a file. (7) **Safety (extends D30 (6)).** An edit changes something, so a connection saved without `--write` refuses it (exit status 2 with the hint `dgr use NAME --write`). Like `exec` and `doc set` it touches no terminal and no machine entry, so it needs no `--force`. `--redact` is refused: the path is a folder of the person's own machine. (8) **Command line.** `dgr file edit PATH --old TEXT --new TEXT [--old TEXT --new TEXT]... [--on MACHINE] [--cwd DIR]`. The `--old` and `--new` options are paired by place; a text that starts with a dash is taken as the text (so `--old --new x` takes `--new` as the old text); a newline inside a text needs the shell's own quoting (`$'...'`). On a terminal the tool prints the path and the new size; piped, the JSON envelope has `result.path` and `result.bytes`. **Verified 2026-12-10** on scratch instances. On a real herdr-core, through the library and through the tool: two replacements, one of them a deletion, are made in one call and a multibyte text is kept; the file keeps its permissions (0640); a relative path with `--cwd` edits the same file and the answer's path is absolute; an edit through a link changes the target and the link stays a link; a text that is missing, found twice, overlapping another, or good next to a missing one is a `conflict` and the file is unchanged; a file of bytes that are not UTF-8 and a folder are exit status 2 with the file unchanged; a missing file is `not_found` and nothing is created; no temporary file is left in the folder; a relative path without `--cwd` is exit status 2; a machine nobody has is `not_found`; `--redact` is exit status 2; a saved read-only connection refuses the edit with the hint and the file stays as it was, and the same edit goes through after `dgr use NAME --write`. On Rex: `unsupported` (exit status 3). The process list of herdr-core, Rex and `sshd` was the same before and after and the owner's `~/.ssh/known_hosts.old` did not change. | (1) The same split as D33 to D40: one method behind one command keeps the support check honest. (2) An exact-text edit is the safe way to change a file that someone else may also change: if the text the caller meant to replace is no longer there, the edit fails instead of overwriting, which is the nearest thing a file has to the version of `doc set` (D39). It is why the tool offers this command before `file write`, and why a caller who has only part of a file should use it and not write the whole file back. (3) Each of these is a mistake of the caller that the core would only find after it read the file, and an empty old text would match everywhere. (4) A file edit is the first command that can change a file the person did not name in full; a path without a start would make that a guess. Naming the start is one more option, and refusing is cheaper than the wrong file. (5) A conflict is the kind the other write commands use for "what you read is not what is there", so a script treats all of them the same way; the core's words are kept because they say which text and how often. (7) It is the same level of change as a program run beside the terminals, which `exec` already gates the same way. Alternatives not chosen: a match by regular expression or by line number (a file that changed makes either one change the wrong place without a word); a dry run (the core has none, and a second call to find out what the first would do is the race the exact text already guards against); texts read from files or from the standard input (the arguments can hold any text with the shell's quoting; add it when a real need shows up); a retry after a conflict (the file changed, so the caller must read it again). Limits: the core's 64 MB file limit and the 8 MiB limit of the call were **not** tried at the core, only the library's own check of the second; a file on a machine that the core reaches over `ssh` was **not** tried, so a relative path and its `--cwd` there (which start at the home folder of that machine) are as the core's documentation says and not measured; files with other line ends than `\n` and files without a final newline were **not** specially looked at (the texts are exact, so they are matched as they are); **a change made by another program between the core's read and its swap is lost**, because the core swaps in the content it computed from what it read and does not look again (read from its code, not provoked). | `file edit`; tests `commands_model[every_command_has_a_name_and_one_variant_each, every_command_round_trips_through_json, a_file_edit_request_is_one_object_with_its_replacements]`, `commands_herdr[a_file_is_edited_by_exact_text, a_core_without_file_edit_is_unsupported_for_it_alone]`, `commands_rex[files_and_documents_are_unsupported]`, `herdr_services[a_text_file_is_edited_by_exact_text, a_file_edit_that_cannot_work_is_refused_before_sending, a_core_without_the_method_is_unsupported]`, `herdr_wire[core_errors_map_to_typed_errors]`, `commands_herdr_live[a_text_file_is_edited_on_a_real_core]`, `commands_rex_live[every_command_works_on_a_real_server]`, `live_terminals[every_command_runs_through_the_tool_on_herdr, every_command_runs_through_the_tool_on_rex, a_saved_connection_is_read_only_until_it_is_allowed_to_write_on_herdr]`, `term[a_file_edit_becomes_a_command]`, `cli_terminals[file_edit_refuses_redaction, file_edit_needs_every_old_text_with_its_new_one]` |
| D42 | **`dgr file write` writes a whole file on a machine, and by default only makes a file that is not there (last part of 3c-3, built 2026-12-10).** (1) One command, one library method (`Terminals::write_file`, by default `Unsupported`) over one service call (`FileAccess::write_file` with a `WriteFile { path, cwd, replace }` and the bytes), one command name (`file_write`, so the library has 25 command names now), `Command::FileWrite { on, file, data_base64 }` (the bytes travel as base64 in the JSON form; `Command::file_write` takes them as bytes), `Reply::FileWrite(FileSaved { path, bytes })` and one new action word, `ActionRequired::FileExists` (`file_exists` in JSON). (2) **What it does.** The content is any bytes, not only text, up to 8 MiB. The core's `file.write` makes the folders that are missing on the way, writes the content to a temporary file in the same folder and renames it over the path, so a reader sees the old file or the new one and never half of it. A file that is replaced keeps its permissions, and a write through a link changes the link's target and leaves the link. (3) **Create-only is the default (owner's choice, 2026-12-10).** The core's `file.write` has no "only if new" mode: it always replaces. Without `replace` the library therefore asks first, with a read of one line of the path (`file.read`), and goes on only when the core says there is no such file. A file, an empty file, a file that is not text, a folder, a pipe, a file over the core's read limit and a link to a file all count as "there": the answer is a `Conflict` with `ActionRequired::FileExists` (exit status 1, kind `conflict`, action `file_exists`), its message says that nothing was written, and nothing was. Any other failure of the question (the machine is not known, the folder cannot be read, the link is down) is passed on unchanged, because it says nothing about the file, and nothing is written either. The question is not marked as a change, so a lost answer to it may be asked again; the write is marked, so a lost answer to it never is. With `replace` (`--replace`) the question is not asked. (4) **Refused before anything is sent** (exit status 2): no path, content over the smaller of the connection's upload limit and 8 MiB (`limit_exceeded`), and a relative path with no folder to start from (the rule of D41 (4), said before the machine is looked at). A create-only write on a core that lists `file.write` but not `file.read` is `Unsupported` and nothing is sent, because the question could not be asked. (5) **Errors.** A target that is a folder, or a path below a file, is refused by the core with its own `io` word even when `replace` is on: `Protocol` with `backend_kind` `io` and no action (exit status 1), and nothing is changed. A machine nobody has is `not_found`. A lost answer to the write is an unknown outcome. (6) **herdr-core:** `file.write` with `path`, `data` (base64), and `cwd` and `on` when given; the answer's `path` and `bytes` are passed on, and an answer without them is a `Protocol` error. The call has the deadline of a file write (`FILE_WRITE_TIMEOUT`, 60 seconds). A core that does not list `file.write` makes the command `Unsupported` and nothing is sent. **Rex:** `Unsupported`, nothing sent: it has no call that writes a file. (7) **Safety (extends D30 (6)).** A write changes something, so a connection saved without `--write` refuses it (exit status 2 with the hint `dgr use NAME --write`). Like `exec`, `doc set` and `file edit` it touches no terminal and no machine entry, so it needs no `--force`. `--redact` is refused: the answer is a path of the person's own machine. (8) **Command line.** `dgr file write PATH (--from FILE \| --stdin) [--replace] [--on MACHINE] [--cwd DIR]`. `--from` reads a regular file of this computer and `--stdin` reads the pipe; the tool reads it (at most 8 MiB) before it makes the connection, so a file that is missing, is not a regular file or is too large is exit status 2 and nothing is connected. Naming neither is an error, so an empty file is `--stdin` with nothing on it. On a terminal the tool prints the path and the size; piped, the JSON envelope has `result.path` and `result.bytes`. **Verified 2026-12-10** on scratch instances. On a real herdr-core, through the library: a file with every byte value from 0 to 255 in folders that were not there arrives unchanged; the same write again is a `conflict` with `file_exists` and the file is as it was; with `replace` the file is replaced and keeps its permissions (0640); an empty file is written, and an empty file that is there blocks a create-only write; a file that is not text, a folder and a link to a file block it too; a replace onto a folder is the core's `io` refusal and the folder is intact; a replace through a link changes the target and the link stays a link; a relative path with a folder to start from writes the file and the answer's path is absolute, and one without it is refused before the core is asked; a path below a file is refused and nothing is made; a machine nobody has is `not_found`; 8 MiB and one byte is `limit_exceeded` and nothing is made; no temporary file is left in the folder. Through the tool: a file of this computer is written, the same write again is exit status 1 with the action `file_exists` and the file is as it was; `--replace` with bytes from a pipe (a zero byte, 0xff, a newline, a carriage return, 0x80) arrives unchanged; an empty file; a relative path needs `--cwd` (exit status 2, no file); a machine nobody has is `not_found`; `--redact` is exit status 2; a saved read-only connection refuses the write with the hint and the same write goes through after `dgr use NAME --write`. On Rex: `unsupported` (exit status 3). The process list of herdr-core, Rex and `sshd` was the same before and after and the owner's `~/.ssh/known_hosts.old` did not change. | (1) The same split as D33 to D41: one method behind one command keeps the support check honest. (2) A whole file is the command a person reaches for when the file is new, or when they have the whole content (a generated file, a pipe); `file edit` stays the command for a change to a file somebody else may also change (D41). Any bytes are allowed, unlike `file edit`, because the content comes from the caller whole and is never matched against what is there. (3) Overwriting is the mistake that cannot be undone, and the tool already refuses the other such mistakes by default (a document needs the version that was read, D39; an edit needs the exact text, D41), so a write does too: the person says `--replace` when replacing is what they mean, and a script that forgets gets a conflict, not a lost file. The core cannot do it in one step, so the question comes first, and it is a read of one line, which sends almost nothing back. The conflict has its own action word so that a script can tell "a file is in the way" from the other conflicts (a stale document version, a taken machine name) without reading the words. Every case of "something is there" is a conflict, including the ones the core calls invalid input, because the person's answer to all of them is the same: choose another path, or say `--replace`. (4) The same reasons as D41 (4). (5) A replace that the core cannot do (a folder, a path below a file) is a failure of the machine, not a mistake in the request, so it keeps the core's own word and has no action. (7) It is the same level of change as a program run beside the terminals, which `exec` already gates the same way. Alternatives not chosen: replacing by default with a `--new-only` flag (the safe way should not be the one that needs a flag); a create-only call in the core (it has none, and the core is not ours to change); a lock or a temporary name and a rename with no-replace (the core offers neither; see the limits); a backup of the replaced file (the person can read the file first with `file read`, and the core's own replace is one step); a refusal of every existing file even with `--replace` unless its content matches a hash the caller read (that is the version of `doc set`; a file has none, and `file edit` is the safe command for a file that others change). Limits: create-only is a question before the write, not a lock, so **a file that another program makes between the question and the write is replaced**, because the core has no create-new call (read from its code, not provoked); the question makes the core read the file, up to its read limit of 64 MB (read from its code, not measured); a file over that limit, a pipe, and a link whose target is missing were **not** tried at the core (the first two count as "there" by the core's own words, the third as "not there" because the core's read says no such file; what the core's write then does with such a link is not known); the core's 8 MiB limit was **not** tried at the core, only the library's own check of it; a machine that the core reaches over `ssh` was **not** tried, so a relative path and its `--cwd` there (which start at the home folder of that machine) are as the core's documentation says and not measured; the permissions of a file that is newly made were not looked at; a refusal for lack of permission (a file or folder the core's user may not read or write) was tried only against the fake core. | `file write`; tests `commands_model[every_command_has_a_name_and_one_variant_each, every_command_round_trips_through_json, a_file_write_request_carries_its_bytes_as_base64]`, `commands_herdr[a_file_is_written_when_it_is_not_there, a_core_without_file_write_is_unsupported_for_it_alone]`, `commands_rex[files_and_documents_are_unsupported]`, `herdr_services[a_file_is_written_when_it_is_not_there, a_file_that_is_there_is_not_replaced_unless_allowed, a_file_write_that_cannot_work_is_refused_before_sending, a_core_without_the_method_is_unsupported]`, `commands_herdr_live[a_file_is_written_on_a_real_core]`, `commands_rex_live[every_command_works_on_a_real_server]`, `live_terminals[every_command_runs_through_the_tool_on_herdr, every_command_runs_through_the_tool_on_rex, a_saved_connection_is_read_only_until_it_is_allowed_to_write_on_herdr]`, `term[a_file_write_becomes_a_command]`, `cli_terminals[file_write_refuses_redaction, file_write_needs_a_path_and_one_source, file_write_reads_a_file_up_to_the_limit, file_write_reads_stdin_up_to_the_limit]` |
| D43 | **`world_latency` times how long a started or ended terminal takes to show in the world of one steady watch (2026-12-10; the first scenario of M6).** (1) One watch is opened and kept for the whole run, so the cost of opening a watch is not in the numbers; its first world is the starting point. (2) A round starts a terminal with `Live::start` and ends it with `Live::stop`; it has four series: `start_call` and `stop_call` (the call itself) and `create_visible` and `close_visible` (from the call's start to the first world, newer than the last one looked at, that shows or no longer shows the terminal, found by the native id of the pane). (3) The wait starts only when the call has returned. A backend that tells of a change before it answers the call (herdr-core does, in every sample) already shows it then, and the `_visible` series repeats the call's time; every `_visible` sample therefore carries `extra.at_return`, `true` when the world was ahead of the answer (the number is then an upper bound of the time to show) and `false` when the wait had to wait (Rex's `create_visible` is about a millisecond above its call). (4) A terminal that never shows is a censored `create_visible` at the time waited, its `close_visible` is `missing` and is not waited for, and it is ended all the same; a watch that ends stops the run with an `ended` sample and is not an error. (5) The two backends do different jobs for the same words: herdr-core starts a pane in its own world, Rex makes a session of its own (`session.create`) and ends it with `session.destroy`, so compare each backend's own series and the two backends' means of telling, not one call's time against the other as the price of the same work. (6) No probe runs and nothing is attached to, so the scenario runs once, whatever `--history` says. | The wait is measured at the library boundary on a watch, not by polling the world. | A short time to show hides in the answer of a fast backend (the flag says so); a cleaner number would need a second thread that listens while the call runs, which was left out. Code and tests: `cli/src/bench/world_latency.rs`; `bench_scenarios[a_terminal_is_found_in_a_world_by_its_native_id, a_change_is_measured_until_the_world_shows_it, a_world_ahead_of_the_answer_is_marked_at_return, a_world_that_never_shows_a_terminal_is_censored, a_watch_that_ends_stops_the_scenario_without_a_value]`, `live_bench[world_latency_runs_on_both_backends]` |
| D44 | **`input_integrity` checks whether bytes sent as input reach the program unchanged, one series per kind of input (2026-12-10; the second scenario of M6).** (1) The probe gets a fourth mode, `bytes` (additive to `dgr-probe/1`, no version change): for every read it prints `dgr-probe/1 B <total so far> <hex>`, so the exact bytes, in order, can be read back whatever they are, and the word `quit` is data there. (2) Eight cases, each its own series: `ascii`, `utf8`, `split_utf8` (a character cut between two `send` calls), `controls` (arrow key, Tab, DEL, NUL, CR, LF, `ESC O P`, Ctrl-C, Ctrl-Z, Ctrl-D), `mouse_x10` (two X10 reports with bytes above 127), `high_bytes` (0x80 to 0xff), `large_ascii` (32 KiB) and `paste_line` (`Input::Paste`). (3) Every case has a terminal of its own with a steady control attachment, because one case can change what the next meets (a terminal state, bytes still on their way); after a sample that is not `ok` the terminal is replaced. (4) A sample ends in exactly one outcome: `ok` (the value is the time from the first call to the report that completes the bytes), `refused:<word>` (a call itself was refused: `unsupported`, `full`, `outcome_unknown` or `input_failed`; calls accepted before it still count in `loss.sent`), `timeout` (3 s, censored, with what had arrived in `extra.bytes_received`), `wrong:altered` (the bytes differ; `extra.first_diff` is the first offset), `wrong:extra` (the bytes are right but more came in the 100 ms wait after they were complete; `extra.extra_bytes`), `missing:unreadable_report` or `ended`. `wrong` is its own count in the summary, apart from `refused` and `failed`, because a backend that changes bytes is a different finding from one that declines them. (5) `loss.sent` counts the accepted calls and `loss.received` the calls whose bytes arrived intact, so a clean series has them equal. (6) The scenario runs once, whatever `--history` says, with 10 samples and 1 warm-up per case, and starts its own probe terminals. | The question for the desktop is not speed but whether a key, a paste or a mouse report arrives as it was typed; a latency series next to a refused one would hide that. A hex report is the only way to see NUL, control bytes and bytes above 127 through a terminal that interprets them. | It checks the path to a program in a plain raw-mode terminal, not what a shell or an editor does with the bytes. The time includes the probe's output and the library's read of it. Ten samples are few, so the p99 is the maximum. Code and tests: `cli/src/bench/input_integrity.rs`, `cli/src/probe.rs`; `probe[a_report_line_reads_back, reports_are_collected_across_chunks, a_damaged_report_is_refused_and_counted, the_verdict_names_what_went_wrong]`, `bench_scenarios[the_cases_are_what_the_design_says, a_sample_is_judged_from_the_reports, every_ending_is_one_outcome, a_refusal_has_a_word, the_large_input_shows_a_swapped_or_dropped_stretch]`, `tests/probe[bytes_mode_reports_every_byte_and_ignores_quit]`, `live_bench[input_integrity_runs_on_both_backends]`; results in section 12.4 |
| D45 | **`flood` measures how much of a burst of output reaches the caller and how fast, with a caller that reads at once and with one that falls behind (2026-12-10; the third scenario of M6).** (1) The probe gets a fifth mode, `burst` (additive to `dgr-probe/1`, no version change): it prints nothing until a request `<nonce> <bytes>\r` names a size, and then prints that many bytes of numbered 64-byte records and the line `dgr-probe/1 FLOOD-END <records>`; there is no `R` reply, so the end line is the only marker, and a request is capped at 1 GiB. The scenario attaches first and asks afterwards, so what is measured is live output and not the restore of history. (2) Four cases, each its own series, each sample in a fresh terminal (a flood fills a scrollback, and a second flood would meet the first one's leftovers): `fast_1mib` and `fast_16mib` (the caller takes items as they come; the benchmark's usual extra credit of 32 MiB), `stalled_16mib` (16 MiB, **no** extra credit, the caller does not look at the stream for 2 s after asking and then reads on) and `stalled_16mib_credit` (the same stall with the 32 MiB the desktop asks for, so the credit is the only difference between the two). (3) The value is the time from just before the request to the moment the stream item that holds the end line was taken (stall included for the stalled cases, which therefore give no rate); `timeout` (30 s after the stall) is censored. (4) What arrived is counted at the boundary by `FloodCounter` over the whole lines of the stream: `loss.sent` is the number of records the burst had, `loss.received` the records seen, and `extra` has `records_generated`, `records_seen`, `breaks` (records that did not follow their predecessor), `first_record`, `last_record`, `first_break` and `last_break` (the record before a jump and the one after it, which gives the shape of a loss), `bytes_generated`, `bytes_delivered`, `items`, `stall_ms`, `end_reported` and, for the cases that do not stall, `bytes_per_s`. A burst with missing records is still `ok`, because the end line arrived: the loss is in the counts, never hidden in the outcome. (5) The scenario runs once, whatever `--history` says, with 5 samples and 1 warm-up per case. | The question is what the desktop gets when a program prints a lot (a build, a `cat` of a big file) and the window is slow, which the two backends handle differently (section 6): herdr-core repaints the screen instead of keeping a backlog, Rex pushes back through TCP. A count of bytes per second alone would call a repaint a success. Numbering every record is the only way to see a replacement. Two stalled cases make the finding about the credit and not about the machine. | The counter is part of the measured loop (about 7 ms for 16 MiB in a release build, under 10% of the fastest case), so compare backends with each other, not with another program. A 2 s stall and 16 MiB are one point on a curve: the result does not say what happens at 60 s or 1 GiB. The records are counted at the library's stream; whether a loss happened in the core or in the library is told only by the rules of section 6. Code and tests: `cli/src/bench/flood.rs`, `cli/src/probe.rs`; `probe[the_flood_counter_sees_gaps, markers_match_the_lines]`, `bench_scenarios[the_flood_cases_are_what_the_design_says, a_flood_sample_says_what_arrived]`, `tests/probe[burst_mode_floods_when_asked]`, `live_bench[flood_runs_on_both_backends]`; results in section 12.4 |
| D46 | **`scale` measures what many attached terminals cost in time and in memory (2026-12-10; the fourth scenario of M6).** (1) For each count in `--panes` (default 1, 8 and 32; every count 1 to 64, none twice) the scenario starts that many terminals in one scratch instance, attaches to all of them and measures six series whose names end in the count (`open_n8`, and so on): `open` (the time to start every terminal and have its probe ready, one sample), `attach_all` (one sample per round: attach to every terminal one after the other and take the **sum** of the times from the call to the first content; `extra` has the mean, the slowest and the wall time), `echo_idle` (a typed request answered on the first terminal while the others are quiet), `echo_busy` (the same, typed 10 ms after every other terminal was told to print 1 MiB of numbered records, each of them read by a thread of its own; only for counts above 1), and `rss_client` and `rss_server` (resident bytes, one sample each). (2) The first terminal runs the probe in `echo` mode and the others in `burst` mode (D45), so a flood on one never touches the terminal that is timed. The busy sample counts what the others did in `extra` (`records_generated`, `records_seen`, `breaks`, `others_finished`, `bytes_delivered`, `busy_us`, `bytes_per_s` when all finished) and not in `loss`, which stays the count of typed requests; a sample that leaves a terminal unfinished stops the series, because its leftovers would be read as the next flood's. (3) Memory is the resident set size from `ps`, read at three points (before the terminals, after they were started, with everything attached and read) and after the busy samples: the sample's value is the third reading and the others are in `extra` (`before_open`, `after_open`, `after_busy`, `per_pane_open`, `per_pane_attach`). The client is this process and everything it started that is not below the backend's own processes; the backend is every process of its kind that was not there before the instance started, without herdr-core's `connect` helper and without the terminals' programs below it. A run on a backend that was already running has no list of what was there before, so it has no `rss_server` series. A resident size is a high-water mark: a backend keeps what it took. (4) The echo is typed 10 ms after the floods are asked for, because with no lead the echo mostly went out before the floods had started (herdr-core p50 270 us at 8 terminals, against 10 to 35 ms with the lead). (5) `--panes` runs the counts in the order given in one instance, so a later count starts from what an earlier one left behind: read the per-terminal steps, and compare a count of one backend with the same count of the other. | The desktop keeps many terminals attached at once, and what each costs is a question about memory as much as about time. Two backends that match on one terminal can differ in how they grow, and a single attached terminal says nothing about it. A flood on the other terminals is the case where a person types in one window while a build runs in another. The memory of the backend is read from the process table because neither backend reports it. | The numbers are the process's resident size, not a measure of what the program needs: they include the allocator's reserve and, after the busy samples, the scrollback of the floods that were printed (12 MiB for each other terminal in a 10-sample run). What the scrollback limits are on each backend was not checked, so the `after_busy` readings say what the instance held, not what it needs. The first count includes the fixed cost of the instance (the first terminal of herdr-core brought its processes from 8 to 47 MiB; the reason was not investigated). The shells and probes are not counted, and neither is drawing. One run on one computer; counts above 64 and floods of another size are not measured. Code and tests: `cli/src/bench/scale.rs`, `cli/src/memory.rs`; `bench_scenarios[the_counts_of_a_scale_run_are_checked, an_attach_round_says_how_it_went, a_busy_sample_counts_what_the_others_did, a_memory_sample_has_its_steps_and_the_cost_per_terminal, a_memory_reading_names_its_two_sides]`, `live_bench[scale_runs_on_both_backends]`; results in section 12.4 |
| D47 | **`reconnect` measures how long a terminal takes to be usable again after a cut, and which output the caller no longer has (2026-12-10; the fifth scenario of M6, defined before it was built and built the same day).** (1) A small relay (`cli/src/cut.rs`) stands between the library and the backend's Unix socket. It forwards bytes unchanged, tells connections apart by their first line (Rex data `/api/data`, Rex control `/api/control`, anything else) and cuts either every connection or only the data connections; afterwards it accepts and closes new connections for an outage of 0 or 1 s. Terminals are started and ended through a direct connection that is never cut. (2) The probe gets a `tick` mode (additive, still `dgr-probe/1`): `tick <ms>` prints one numbered record every `<ms>` and `tick 0` stops it and prints the end line, so the number of records generated is exact; echo requests are still answered while it ticks. (3) Four cases, one series each in microseconds: `link_cut` (both backends: every connection is cut; the caller does what a desktop has to do: it sees that the connection ended, reopens one with a try every 50 ms, attaches again and types a request), `link_cut_1s` (the same with an outage of 1 s), `data_cut` (Rex only: only data connections are cut; the caller does nothing but type a request at once, and the library resumes the stream by itself) and `data_cut_1s`. On herdr-core the data cases are `skipped`, because one connection carries everything. (4) **Usable** is the time from the cut to the reply to the first request the caller typed after the cut, the same end point as `live_ready`. `extra` adds `detect_us` (cut to the caller seeing the end), `reopen_us` (link cases: cut to the new connection), `first_item_us` (cut to the first item of the stream that carries on) and `reattached`. (5) **Output.** Records are numbered. `loss.sent` is the number of records generated after the last one the caller had before the cut, and `loss.received` how many of those the stream that carries on delivered, each counted once (repeats are counted apart as `repeats`). A new attachment starts the caller's terminal afresh, so only what the new attachment delivered (its restore or repaint, then live output) counts; for a resumed stream everything the same attachment delivered counts. `first_record` shows how far back a repaint reaches; the link cases run once with 0 and once with 2000 lines of history, which is what the desktop asks for. (6) Limits, stated before the first number: Unix sockets only (an `ssh://` address is skipped with a reason); a cut here is a clean close, not a silent loss that has to time out, so the time to notice a real loss (equal for both backends) is not in it; an ssh tunnel that has to be rebuilt is `transport`. (7) **As built (same day).** The scenario is `cli/src/bench/reconnect.rs` and exists on Unix only (the relay is a Unix socket proxy; elsewhere the command says so). Each sample starts a terminal of its own that runs the probe in `tick 10` mode, attaches through the relay, waits for 20 records, cuts, types a request after the cut (the end of the usable time is its reply), and ends the terminal; the relay's connections are the only thing cut, so the world watch and the terminal's own start and end use a connection that is never cut. The defaults are 5 samples, 1 warm-up and histories 0 and 2000 (the link cases; the data cases run once, with 0). `Plan` has a `source` field so the scenario knows which socket to put the relay in front of; a named `--herdr` or `--rex` backend works as well as a scratch one, and `compare` takes the files like any other. `extra` carries `outage_ms`, `connections_cut` (1 on herdr-core, 2 on Rex for a link cut: control and data), `reattached`, `detect_us`, `reopen_us`, `first_item_us`, `restore_bytes`, `last_before_cut`, `records_generated`, `repeats`, `older_records`, `first_record`, `last_record`, `ended_how` and `count_missing`. `older_records` counts the records numbered before the cut that a new attachment delivers again as part of its restore: that is not a repeat, `repeats` is a record seen twice. **Two things the first run found.** (a) The library's resume gave up at once when the relay accepted a connection and closed it before the upgrade answer, because tungstenite's `HandshakeIncomplete` (end of input during the handshake) was mapped to `Protocol`, and a resume retries only `Closed`, `Transport` and `Timeout`. A server or a tunnel that closes during the upgrade is a closed line, so `ws.rs` now maps it to `Closed` (test `rex_wire[a_peer_that_closes_during_the_upgrade_is_closed_not_protocol]`, which fails without the change). (b) The resume's own back-off (200 ms, doubling to 1 s) shows in `data_cut_1s`: the stream is usable after 1.41 s, not after 1.0 s (the outage), because the dials at 0, 0.2 and 0.6 s fail and the next one is at 1.4 s. A caller that retries every 50 ms (the `link_cut_1s` cases) is back 0.4 s sooner than the library's resume is; that is a cost of the library's choice, not of Rex. | Rex's stream resume is its selling point and herdr-core has none, so the desktop's choice depends on what a cut costs each; one definition of usable keeps the two comparable although the recovery steps differ. | The relay adds a hop to every attachment of these cases (equally for both backends); the cases take seconds each, so the defaults are 5 samples and 1 warm-up. |
| D48 | **`transport` measures what an SSH hop costs and what a dead tunnel costs, on a scratch `sshd` the tool starts itself (2026-12-10; the sixth and last scenario of M6, defined before it was built).** (1) **The scratch server.** `cli/src/sshd.rs` starts an ordinary user's `sshd -D` on a spare loopback port, with its own host key, its own `authorized_keys`, a client key made for the run, a client configuration for `ssh -F` that names a scratch `known_hosts` (so nothing of the owner's `~/.ssh` is read or written) and a `ForceCommand` that runs what was asked with `/bin/sh -c`, so the owner's login-shell startup files neither slow a login nor change it. It is removed with the run, and a process of it that is still there afterwards is an error like a scratch backend's (D26). It is never started for a backend the tool did not create. (2) **`--transport unix|ssh` on `bench run`** (default `unix`; a scratch run only). With `ssh` every connection of the scenario is made through one `ssh -L` forward of the scratch instance's socket, for both backends with the same mechanism (the library's `SshTunnel` with `RemoteSocket::Path`; Rex through `RexLive::over_ssh`, herdr-core through the plain socket protocol over the forward and `HerdrLive::with_cleanup`, which ends the forward when the connection is closed), so the hop counts are equal (D9). The records say `transport: ssh-forward` and `hops: 2`. `reconnect` is skipped over ssh with the reason (its relay stands in front of a Unix socket and would cut the wrong link). The memory of `scale` does not include the `ssh` and `sshd` processes. (3) **The scenario `transport`** runs on a scratch instance with its own scratch `sshd`; the terminal is made and ended through a direct connection that is never cut, and every measured connection is a new tunnel (no shared connection: a new `ssh` process and a full login each time, as the library runs it). Series, in microseconds: `tunnel_open` (from the call that opens the forward until its local socket answers: the `ssh` start, the key exchange, the login and the forward), `open_ready` (from nothing to a usable stream: the tunnel, the connection and its first world, an attachment and a typed request that is answered) and `rebuild` (the probe ticks and the caller has an attachment; the server's logins are killed, which is what a dead link looks like to the client; the time from that instant to the reply of a request typed on the **new** attachment, after the caller has noticed, opened a new tunnel and connection and attached again with 0 and with 2000 lines of history). `rebuild` keeps its parts in `extra` (`detect_us`, `tunnel_us`, `connect_us`, `attach_us`) and counts what was lost exactly as `reconnect` does (D47: numbered records, `older_records`, `repeats`). The header of its records is `ssh-forward`, 2 hops. (4) **`compare --across-transport`** accepts two files that differ in `transport` and `hops` only (the same backend over a socket and over ssh), and still refuses a difference in grid, credit policy or probe; without it the old refusal stands (D26). (5) Limits, stated before the first number: a loopback link has no delay, jitter or loss, so the numbers are the **cost of ssh itself** (processes, encryption, extra copies, the login), not of a network; one key type (ed25519), no password, no agent; the `ssh` defaults of the library (`ServerAliveInterval` 15 s, `ServerAliveCountMax` 3) are used, which is why a silently lost link is not measured (the kill closes the connection cleanly); herdr-core's other ways to reach another computer (the core's own `machine.add`, `ssh host hc connect` over stdio) are different routes and are not measured here; the `ssh` and `sshd` of a Mac are not the ones of a Linux server. (6) **As built (same day).** The scenario is `cli/src/bench/transport.rs` and exists on Unix only (elsewhere the command says so). It shares the counting of lost output with `reconnect` (`finish`, `Carry`, `take` and `sample_of` in `reconnect.rs` are `pub(super)` for it), so a record is read the same way in both. `--transport ssh` is `TransportChoice` in `cli/src/bench/launch.rs`: the scratch `sshd` is started after the scratch backend and stopped before it, the run's own connection is `live::open_forwarded`, and any process still running afterwards is an error for both. It is refused with a named backend (`--herdr`, `--rex`: there is no scratch `sshd` that may forward a socket the tool did not make) and with the scenario `transport` (which makes its own forwards); `transport` on a named backend writes its series as `skipped` with that reason. `Plan` has two new fields, `forward` and `over_ssh`. The defaults are 5 samples, 1 warm-up and histories 0 and 2000 for `rebuild`. `open_ready` and `rebuild` keep `tunnel_us`, `connect_us` and `attach_us` in `extra`; `rebuild` also has `detect_us`, `reopen_us`, `connections_cut` (the processes below the scratch server that were killed: 3 in every sample here) and the numbered-record fields of `reconnect`. **Where the build differs from the plan.** (a) `rebuild` looks up the logins (`Forward::logins`) before its clock starts, because finding them takes longer than ending them. (b) The caller notices a dead forward by any of three signs: its attachment ended, its world watch ended, or `SshTunnel::is_up` is false. The third is needed on Rex: an attachment on a dead forward does not end, it keeps trying to resume, so a caller that waited for the attachment alone would measure the resume's own give-up time and not the loss of the forward. A client that owns the forward knows its state, so this is what a real client has to do too; `detect_us` is the time that took. (c) A forward is not a backend process: `memory.rs` told the backends' processes apart by their command lines, and the `ssh -L` of a forward names the socket of `hc` or `rex`, so `scale` over ssh counted it as the backend; `is_ssh_command` now leaves it out (test `bench_scenarios[the_backend_processes_are_told_by_their_command_lines]`). (d) `compare --across-transport` is `compare::compare_across`; it turns a difference of transport into the warning "across transports (a and b); the difference includes what the transport adds" and still refuses a different grid, credit policy, probe protocol or unit (test `bench_compare[a_comparison_across_transports_needs_the_flag]`). **First numbers** are in section 12.4. Their finding: the login of `ssh` is about 95 percent of every series, and the part that belongs to the backend (its connection and its attachment) is 2 to 5 ms; the two backends differ by that, and by nothing else, in what a hop costs. | Rex's design leans on one forward of one socket, and herdr-core has a choice of routes; the desktop must know what a hop costs each, and what a dead tunnel costs (a laptop that slept or changed network) before it decides what to keep alive. | The loopback numbers are a floor, not a forecast; a real network adds its own delay on top, equally for both. A second scratch server is one more thing to start and stop; it is tested for leftovers like the backends. |
| D49 | **The library stays on the newest Rust, and the public enums that will grow are `non_exhaustive` (owner, 2026-12-10; the first part of M2g).** (1) **Rust.** `rust-version` (library and tool) and `rust-toolchain.toml` name the newest stable compiler, the same one Dogr Desktop pins: 1.100.1 since 2026-12-10 (1.98.1 before). The owner chose this over lowering the minimum (it answers Q16: no lower bound is promised), so an outside user needs a current compiler, and the README says so. Facts, not promises: the library and the tool compile and pass all tests on 1.100.1; they compile on 1.98.1 and on 1.94.1 (`cargo check --workspace --all-targets --ignore-rust-version`, 48 crates) and not on 1.85.0 (`let` chains, `is_multiple_of`). The move needed one change in the library: `AtomicUsize::fetch_update` is deprecated in 1.100 and `try_update` (same arguments, stable since 1.95) replaces it in `herdr/channel.rs`. (2) **`non_exhaustive`.** 40 of the 53 public enums are marked (26 were added). Rule: an enum is marked when a new backend, a new protocol revision or a new feature can add a member that a caller has to meet: kinds, reasons, outcomes, states, scopes, origins, capabilities, input and error kinds (`ErrorKind`, `ActionRequired`, `Capability`, `CapabilityScope`, `BackendKind`, `Change`, `LimitKind`, `ValidationProblem`, `Origin`, `RouteKind`, `LinkState`, `ActivityState`, `SizeOwner`, `LayerKind`, `Input`, `InputError`, `AutomaticOutcome`, `ResizeOutcome`, `OwnershipOutcome`, both `CloseReason`s and both `SourceKind`s, `FrameError`, `ChannelEnd`, `ChannelItem`). It stays closed when its set is complete by nature (`Axis`, `Side`, `ColorScheme`, `LayoutNode`, `ConnectionState` of both backends, `WatchState`, `EventScope`) or is a choice that the caller makes and only the library reads (`AckMode`, `AttachMode`, `SizeClaim`, `ExecProgram`, `RemoteSocket`), because a wildcard arm there would hide nothing and cost the caller a line. Structs are not marked: outside code builds them with literals (`Size`, the request types) and, while the version is 0.x, a new field is a break that the tag's notes announce. (3) **What it cost.** Another crate has to add a wildcard arm. The tool needed 10 (in `render.rs`, `memory.rs`, `bench/record.rs`, `bench/scenarios.rs` and `bench/input_integrity.rs`); each says what an unknown member shows as (`other`, `unknown`, an empty text, or no process for an unknown backend), never a silent skip. Dogr Desktop needs two (`ActivityState` in `dogr-hc/src/facts.rs`, `Origin` in `dogr-app/src/store/legacy.rs`); a full `cargo check`, `clippy` and `cargo test --workspace` of the desktop passes with them (829 tests). The tool's crate and the `tests/` folder are other crates, so a missing wildcard stops the build: that is the check that the marks work. (4) **Feature sets, documentation and the workflow.** `cargo build --no-default-features` and `--features rex` printed warnings (an unused import of the secret-hiding type and a dead herdr-only file-path check); both are now gated with `cfg` like their users, and eight test files that use one adapter directly carry `required-features` in `Cargo.toml` (`herdr_attach`, `herdr_live`, `herdr_services`, `herdr_watch`, `herdr_wire`; `rex_data`, `rex_watch`, `rex_wire`), so `cargo test --lib --tests` in each of the four sets (none, `herdr`, `rex`, both) compiles and passes (24, 196, 230 and 375 library tests run; the ignored live tests are not counted, and the 154 tests of the tool come on top in the full run of 529). `cargo doc --workspace --no-deps` with `RUSTDOCFLAGS=-D warnings` failed on seven links (to private items, a module that is also a macro, an angle-bracket path in a help text); they are fixed, and the same flag is set in the workflow. `.github/workflows/ci.yml` runs on every push to `main` and every pull request: job `check` on `macos-latest` and `ubuntu-latest` (format, clippy with `-D warnings`, `cargo test --workspace`, documentation) and job `features` for the four sets (clippy and tests of the library). The Rust version is not written in it: `rustup toolchain install` with no argument installs what `rust-toolchain.toml` names. It uses no action but `actions/checkout@v4`. **First runs, 2026-12-10 (GitHub Actions).** Run 1 (commit `47551d8`) failed on Linux: clippy `collapsible_if` in `cli/src/bench/record.rs`, code that only Linux compiles (the read of `/proc/cpuinfo`); fixed with let chains, and `cargo clippy --target x86_64-unknown-linux-gnu --all-targets` now passes here too. Run 2 (`0824121`) was green on macOS and failed on Linux in `herdr_wire::credit_goes_back_when_an_item_is_taken`: the test read the fake core's byte counter right after the last byte arrived, but the fake stores it after it sends, so a slow runner saw 2031616 of 2097152 bytes. That is a race in the test, not in the library; the test now uses `wait_for_progress`, and the workflow gained `--no-fail-fast` because cargo stops at the first failing test file and had hidden the files after it. Run 3 (`08c7092`, run id 48537466008) is green in all six jobs: macOS and Linux with the full suite, and the library in the four feature sets. So the Linux tests have now passed once; one green run says little about other races in tests that wait on timing, so treat a later red run on a single test as a possible flake and fix the test's wait, not the run. Windows is not in the workflow (Q8). | Without the marks every new `ErrorKind`, `Capability` or `ActivityState` breaks the match of every outside user and needs a new major version; the desktop already pins an exact tag, so it pays one line when it moves. | Outside users and the desktop must keep a catch-all arm and decide what an unknown member means; a newest-compiler minimum shuts out users who cannot update quickly (the owner accepted this). |
| D50 | **Every command that talks to a backend stands behind `shell`; there is no sample data unless it is asked for; and `version` says what the library was tested with (owner, 2026-12-10).** (1) **The grammar.** `dgr shell <command>` holds what asks something of a backend: `info`, `world`, `watch`, `ls`, `get`, `run`, `kill`, `rm`, `label`, `keep`, `send`, `put`, `keys`, `interrupt`, `read`, `wait`, `layout`, `machine`, `exec`, `file` and `doc`. The tool's own commands stay at the top: `use`, `scratch`, `bench`, `version` (and the hidden `probe`). `--json` and `--redact` are options of the whole program and may stand anywhere. The address options (`--herdr`, `--rex`, `--ssh-config`, `--ssh-identity`; `--socket` until D51) belong to the commands that take an address: `shell` (together with `--stub` and `--fixture`), `use` and `bench run`; `scratch` takes none, so the parser now refuses them there (exit status 2, "unexpected argument") instead of the old run-time sentence. Nothing a command does changed, only how it is spelled. A command typed the old way (`dgr ls`) ends with exit status 2, and an unknown word that `shell` has gets one extra line: `tip: commands that talk to a backend go behind `shell`: dgr shell ls ...`. There is no alias: the tool is 0.x, and Dogr Desktop does not call it. (2) **No sample data by default.** A showing command (`info`, `world`, `watch`) used to fall back to the herdr stub when no backend was chosen, so a person with nothing set up read a world of invented machines as their own. Now it ends with exit status 2 and the sentence that names the ways to choose one: `--herdr`, `--rex`, `-c`, `DGR_BACKEND`, a saved connection, and, for sample data, `--stub` or `--fixture`. The order of the choice is unchanged (flag, then `DGR_BACKEND`, then the connection `dgr use` made current). (3) **`dgr version`** prints the version of the tool, the version of the library and, for every backend, the version, the protocol (generation 1 for herdr-core, API revision 31 for Rex) that this release was tried with: JSON `{"tool", "library", "tested"}` when piped, a short table on a terminal. It contacts no backend and reads no configuration. `dgr --version` stays the one line of the tool's own number. (4) **`shell info` sets a running backend against it.** The JSON gets `tested` (`version`, `generation` or `revision`, and `relation`: `same`, `newer`, `older` or `unknown`) and the table a `tested with` line. It appears only for a running backend: the version of a stub or a fixture is made up, so it is not compared. (5) **The library has the same table** (`dogr_shell::tested`: `TESTED`, `tested_for`, `relation`, `Relation`, `LIBRARY_VERSION`, `REX_API_REVISION`), so the desktop can show the same line without the tool. It is information, not a gate: whether a backend can be used is still decided at connection time from what it reports (its generation and revision and the methods it has, section 4.2), and the version text never refuses a backend. `relation` reads the first three numbers (a prefix such as `hc ` or `v` and a suffix such as `-rc1` are ignored) and says `unknown` when either text has no number. `REX_API_REVISION` is a copy of the Rex adapter's own constant because the adapter is not always compiled in; a test (feature `rex`) fails if the two differ. The numbers are changed by hand, in the same commit as the live run that checked the new version of a backend; the desktop's recommended herdr-core (`distribution/core-recommended`) is the desktop's own choice and is not read from here. | `dgr ls` was typed more often than any other word, and next to it stood `bench`, `use` and `scratch`, which do not talk to a backend at all; the tool will grow, and a top level that mixes the two kinds gets harder to read with every command. The source options were global but meant something different at each place (refused by `scratch`, a second meaning at `bench run`), which only a run-time check could tell. An invented answer is worse than an error when a person is looking at their own terminals. The tested versions answer the question "which backend did you try this with" without a person having to read a changelog. | One more word to type for the commands used most; the old spelling stops working at once (accepted: 0.x, no outside user, a tip points the way). A newer backend than the tested one is shown as `newer` and still used. `relation` compares three numbers only, so a backend that changes behavior in a patch release or in a build suffix is not told apart. **Verified 2026-12-10:** a scratch herdr-core (0.1.23, generation 1) and a scratch Rex (1.0.1, revision 31) both answer `relation: same`; the full run is 539 tests, plus 57 ignored live tests that passed on both backends (`live_cli`, `live_scratch`, `live_terminals`, `live_bench`, `live_transport` and the library's live files), with the process list and the owner's `known_hosts` files the same before and after. Code and tests: `src/tested.rs`, `cli/src/main.rs`, `cli/src/render.rs`; `tested[the_table_names_every_kind_once, the_rex_revision_is_the_adapter_revision, versions_are_compared_by_their_first_three_numbers, a_running_version_is_compared_with_its_own_kind]`, `render[version_lists_the_tool_the_library_and_the_tested_backends, a_running_backend_is_set_against_the_tested_version]`, `cli[a_command_with_no_source_is_refused, version_prints_the_tool_the_library_and_the_tested_backends, a_backend_command_outside_shell_gets_a_tip, source_options_belong_to_shell]`, `cli_scratch[scratch_takes_no_source]`, `cli_terminals[a_showing_command_follows_the_saved_connection]`, `live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]` |
| D51 | **`--herdr[=SESSION]` finds a herdr-core by its session name, a bare `--rex` finds the Rex server of this computer, `-c NAME` picks a saved connection, and `--socket` is gone (owner, 2026-12-10).** (1) **Why.** `--socket <path>` made the person look up a path that `hc` finds by itself from a session name, and `--rex` had no way to say "the server here". Both are now asked the way the programs ask. (2) **The library only looks, never starts.** `herdr::endpoint` (Unix only) holds the rules of section 8: `session_name` (blank is `default`; `.`, `..`, control characters and any of `/\:*?"<>|` are refused as invalid input), and `EndpointContext` (`from_env(uid)`, `socket(session)`, and `socket_with` that takes the two facts the OS gives so a test needs no real folder) with the order `HC_SOCKET`, the top-level `socket` line of `config.toml`, `$XDG_RUNTIME_DIR/herdr-core/<session>.sock`, `/run/user/<uid>/herdr-core/` when that folder exists, then the state folder (`$XDG_STATE_HOME` or `~/.local/state`), checked against herdr-core's own source (`paths.rs`, `config.rs`). `rex::local` (Unix only) has `find_program` (`PATH`, then `~/.local/bin`) and `local_socket`, which runs `rex server status --json` with `REX_AUTOSTART=0` and a timeout: exit 1 with "not running" is `NotFound`, any other failure is `Transport` with the exit status and none of the program's own words (they may hold paths). (3) **The command line.** `--herdr` and `--rex` take an optional value and the `=` is required (`--herdr=work`, `--rex=unix:///p`), so a command word after a bare flag is never taken as its value. `--herdr` finds the session from the value, else `HC_SESSION`, else `default`; a core that nobody listens to ends with exit status 1 and a sentence that names the session and the way out (`hc server start`, or another session with `--herdr=SESSION`); the tool never starts a core. A bare `--rex` asks the `rex` program (`DOGR_SHELL_REX` must be an absolute path to an existing file, else `rex` on `PATH` or in `~/.local/bin`; none found is exit status 1 with the way out); `--rex=<address>` is as before. `-c NAME` (`--conn`) is a fourth source beside `--stub`, `--fixture` and the two flags, counted with them ("choose one source"), and beats `DGR_BACKEND`, which beats the current connection; an unknown name is exit status 2. A socket **path** has no flag any more: `HC_SOCKET=<path> dgr shell --herdr ...` is how `hc` is told, and `--rex=/path` already takes one for Rex. (4) **Saved connections follow the session, not the socket.** `dgr use NAME --herdr[=SESSION]` saves kind `herdr` with the session name (empty means "decide at every use by the rules above", so a core that restarted somewhere else is still found) and `dgr use NAME --rex` saves a Rex connection with an empty address (the local server, asked at every use). The older kind `socket` (an exact path) is still read and still works; only `dgr scratch start --use` writes it, because a scratch core's folder is not on any rule. Files written before this change need no migration. (5) **Safety.** Nothing here writes or starts anything, so the person's running core is touched no more than by `hc` itself. A saved connection is still read-only until `--write`, and a source given on the command line is still an explicit choice (D30 (6)). (6) **Tests.** `src/herdr/endpoint.rs` unit tests (names, the order of the rules, the `config.toml` key), `tests/rex_local.rs` (a fake `rex` script: what it is asked, `REX_AUTOSTART`, not running, a failure with secret words, a missing program, a slow one), `cli/tests/cli_terminals.rs` (the session from the flag, the environment and the default, the refused names, discovery through a fake core socket at each rule, a saved connection that follows its session, `-c` against `DGR_BACKEND`, the fake `rex`), and live: `the_endpoint_rules_find_the_scratch_core` against a real scratch core, and the CLI live tests that now reach their core with `--herdr` and `HC_SOCKET`. |
| D52 | **A start carries an environment, and a backend says which start fields it applies (2026-12-10).** (1) `StartOptions::env` (a map, empty by default) goes to herdr-core as `env`, which is added to the core's own environment for that terminal (a variable named in it replaces the core's value as a whole, so a given `PATH` replaces the core's `PATH`; every other variable stays; checked against a real core 0.1.23); Rex refuses a non-empty one with `Unsupported`, like every other field it cannot apply. (2) `Live::start_support()` answers without a call with a `StartSupport` (`program`, `folder`, `labels`, `env`, `keep`; the constants `ALL` for herdr-core and `NONE` for Rex). A client leaves out the fields it only wants as defaults (an environment, labels, keep) where they are `false`, and passes the ones the person asked for (a program, a folder) so that the backend's own words explain a refusal. **Why:** the desktop sets `TERM`, `COLORTERM` and `TERM_PROGRAM` for every terminal it starts and needs to start through the one handle instead of the core's concrete connection; a name check on the backend is what the library exists to avoid. Tests: `live_start[a_backend_says_which_start_fields_it_applies, a_start_with_a_field_rex_cannot_honor_is_refused]`, `herdr_live[an_environment_given_at_start_is_added_to_the_cores_own]` (ignored, needs a real `hc`). |
| D53 | **The library starts a local Rex server only when a caller asks, with `rex::local::start_server` (owner, 2026-12-11; it narrows D25).** (1) **What.** `start_server(program, timeout, cancel)` runs `rex server start` (a detached, persistent server; when one already runs the command succeeds and changes nothing, so a second call is harmless) and then asks `local_socket` where the new server listens. The three standard streams of the command are closed, because the detached server would otherwise inherit a pipe of this process and keep it open for as long as it lives. A failure is `Transport` with the exit status and none of the program's own words (they may hold paths); a timeout and a cancel end the wait, and a start that leaves no server is `NotFound` from the question that follows. (2) **What stays as D25 and D51 say.** Opening a connection, asking (`local_socket`), the CLI's `--rex` and the SSH tunnel never start a server, and discovery still runs with `REX_AUTOSTART=0`. Only a caller that has a person's click in hand may call `start_server`; Dogr Desktop's add page does so for its "Start the server" and "Install and start" buttons. (3) **Checked against the real program (Rex 1.0.1, 2026-12-11, scratch `HOME`, macOS).** A `rex` that nothing had started answered `rex server status --json` with exit status 1 and "not running"; any other `rex` command started a server on its own with `exit_empty` true (it leaves about ten seconds after its last session), which is why a person who wants a lasting server needs `rex server start`. Fake-program tests: `tests/rex_local.rs` (the start, a start that fails, a slow one, a cancelled one, a missing program, a start that leaves no server). | Rex on macOS has no service that starts a server at login (`rex server install` is Linux and Windows only), so the person's Dogr needs a way to start one after a restart or a sign-out. A button is the smallest such way: it leaves the choice to the person and starts nothing at open. | A server started this way lives until it is stopped or the person signs out, and takes the program's default start options (no tailnet or extra listeners); changing them is `rex server stop` and a start by hand. Alternative not chosen: start the server whenever the app finds none (it would run terminals nobody asked for, and the person could not tell why a process appeared). |
| D54 | **The socket path of a Rex server is read decoded (2026-12-11).** (1) `rex server status --json` prints its `endpoint` as a URL, so a space is `%20` (`unix:///Users/a/Library/Application%20Support/rex/server.sock` on macOS), while `listeners[].addresses` hold the plain path. `parse_status` now percent-decodes the endpoint before it checks the path; a broken escape (`%2`, `%zz`, bytes that are not UTF-8) skips the endpoint and lets the listeners decide, and the checks of D25 (absolute, no colon, no control character) run on the decoded text, so an escape cannot smuggle in `:` or a newline. `rex::percent_decode` is public, so that a caller reading a `unix://` text a person pasted decodes it by the same rule. (2) **Why.** Dogr Desktop's "Install and start" button saved the encoded path and every connection then failed with "entity not found" (checked on a real Rex 1.0.1, 2026-12-11). It affects the local start (`local_socket`, `start_server`) and the SSH tunnel (a remote home with a space) alike, because both read the answer through `parse_status`. Tests: `rex_tunnel[an_endpoint_with_escapes_is_decoded]` (unit), `rex_local[a_socket_path_with_a_space_comes_back_plain]`. | A path in a URL is encoded by rule; reading it back plain is the only way it names the file. The listeners could have been preferred instead, but an older server may print no `listeners`, and the endpoint is what `rex` itself documents. | A literal `%` in a real path is printed as `%25` by Rex (assumed from URL rules, not checked on a real server); a server that printed a raw `%` would be misread, and the symptom would be the same "entity not found". |
| D55 | **The command line is a function of the library, so another program can carry it (2026-12-11).** (1) The body of `cli/src/main.rs` moved, unchanged, to `dogr_shell_cli::command` (a git rename); `command::run() -> u8` parses the process's own arguments, runs the command and returns the exit status, and `command::is_program_name(argv0)` says whether the program was started as `dgr` (the file name only: `dgr`, a path ending in `dgr`, a link named `dgr`, or `dgr.exe`). The `dgr` binary is now a few lines that call `run`. (2) A host program (Dogr Desktop) puts the command line in its own executable: first thing in `main` it asks `is_program_name` of its `argv[0]` and, when it was started as `dgr`, calls `run` and exits with the status, so a symbolic link named `dgr` to the host's executable is the tool. (3) `dgr bench run` starts its probe program from `std::env::current_exe()`. On macOS that is the path the program was started by (checked 2026-12-11: a link `/tmp/x/dgr` to a program printed `/tmp/x/dgr`), so the probe is started under the name `dgr` again and takes the same branch; where a system resolves the link, `--probe-path` names the link. Tests: `cli[a_program_started_as_dgr_is_recognised]`, and every test that runs the `dgr` binary. | A tool that must reach the person's terminals and an agent's shell is easier to ship as a link to a program the person already has than as a second program with its own signature, notarization and update path; the library stays free of command-line dependencies because only `dogr-shell-cli` has them. | A host that carries the command line also carries `clap` and the benchmark code (the host's size grows by what they weigh), and the tool's version is the host's. A host must run `is_program_name` before it starts anything of its own (threads, windows, files): the command line expects a plain process. |

## 3. Packaging

```text
dogr-shell/
  Cargo.toml            # package `dogr-shell` (the library) and [workspace] members = ["cli"]
  NOTICE                # attribution for code adapted from Apache-2.0 projects
  src/
    lib.rs
    model/              # ids, world, capabilities, backend info, validation, redaction (serde types, no I/O) [M1]
    error.rs            # the typed Error of D14 [M1]
    change.rs           # activity changes between two worlds and the bounded ChangeQueue of D13 [M1]
    fixture.rs          # FixtureBackend and the synthetic sample worlds [M1]
    limits.rs, cancel.rs  # `Limits` (7.3) and `CancelToken`/`CallOptions` [M2a]
    stream.rs           # StreamItem, EndReason, Input, AttachOptions and the results of input calls: no backend detail [M2c]
    attachment.rs       # `Attachment`, `AttachmentHandle` and the two small traits an adapter implements; the observer rule and
                        # the input counters live here, once for every backend [M2c]
    services.rs         # the neutral services: Documents, MachineAdmin, MachineExec, TerminalAdmin, FileTransfer and their
                        # plain request and reply types; no backend detail [M2d]
    backend.rs          # the Backend trait (M1: info and world only) and the connection description
    transport.rs        # unix socket and child stdio so far; tcp+tls and ssh forward later (byte streams only) [M2a]
    herdr/              # frame.rs, errors.rs, channel.rs, connection.rs [M2a]; events.rs (event lines), mapping.rs (records to
                        # the unified world), watch.rs (`Watch`) [M2b]; attachment.rs (`Connection::attach`) [M2c];
                        # services.rs (the traits of `src/services.rs` on a `Connection`), base64.rs [M2d]
    rex/                # ws.rs (WebSocket link, D22), control.rs (`RexConnection`: calls, events, attach helpers), handshake.rs (HELLO,
                        # WELCOME, RESUME, REJECT), snapshot.rs (where the Ghostty snapshot ends), apc.rs (Rex messages in the stream),
                        # terminal.rs (stream to items), attachment.rs (`RexConnection::attach_block`, input executor, ownership calls),
                        # mapping.rs (answers to the unified world), watch.rs (`Watch`, D23), errors.rs [M3]
                        # layout.rs (`RexLive` layout calls: `split_block`, `move_block`, `swap_blocks`, `resize_split`, `new_window`) [M5]
  tests/golden/         # golden unified JSON written from the sample worlds (`UPDATE_GOLDEN=1` rewrites them) [M1]
  tests/herdr_wire.rs   # the herdr wire layer against a fake core over a socket pair [M2a]
  tests/herdr_watch.rs  # the watch (first world, events, changes, stale sources, tick, refresh, limits) against a fake core [M2b]
  tests/herdr_attach.rs # attachments: request, observer, order, close table, paste, full queue, detach, end reasons [M2c]
  tests/herdr_services.rs # the services: exact parameters, routing by machine, errors, limits, unsupported cores [M2d]
  tests/common/         # the fake core shared by the herdr tests [M2a, M2b]
  tests/rexcommon/      # the fake Rex server (real WebSocket, `tungstenite` server side) shared by the Rex tests, and `isolated.rs`, the
                        # scratch Rex server of the live tests [M3]
  tests/rex_wire.rs, rex_data.rs, rex_watch.rs  # the control connection, the data stream and attachments, and the watch against the fake server [M3]
  tests/rex_layout.rs   # the layout calls of `RexLive` against the fake Rex: payloads, refusals before any call, ratio rounding [M5]
  tests/rex_live.rs     # `#[ignore]` checks against a real Rex on an isolated socket (section 13) [M3]
  tests/fixtures/       # synthetic wire transcripts (from M2b on)
  cli/                  # package `dogr-shell-cli` (binary `dgr`, D19): the commands of section 11 and the benchmark probe
                        # (`dgr probe`), the scratch instances of the benchmark and the benchmark itself (`cli/src/bench/`).
  docs/design.md
```

- The library root stays `dogr-shell` so a path dependency keeps working. The root `Cargo.toml` keeps its own
  `[workspace]` section (the crate must still build when nested in another workspace) and gains `members`.
- Backends sit behind cargo features `herdr` and `rex`, both on by default. The command-line crate enables both. Features
  decide which adapters exist; what a running server can do is discovered at run time (section 4.2).
- The library must not depend on the private Dogr Desktop repository or on a UI toolkit. Things the desktop
  customizes (for example how a child process is spawned on each OS) are injected through a small `Spawner`
  trait with a plain `std::process::Command` default.
- Why not a long-running daemon: an extra IPC hop would pollute the measurements and defeat the point of G2.

### 3.1 Consumers and distribution

One rule: dependencies point one way. The library knows neither the desktop nor the command line; the desktop and
the command line depend only on the library and never on each other. The command-line crate holds the command-line
dependencies (`clap`); the library carries none.

| Consumer | How it takes the library | What it needs | What we do |
|---|---|---|---|
| Dogr Desktop | A path dependency on the `dogr-shell/` submodule (no facade, section 9). | An edit in the library is visible at once; the library's types are used directly. | The root `[workspace]` section stays, so the library builds on its own when nested in the desktop's workspace. The library's artifacts go into the desktop's own `target/` when built as a dependency. |
| Outside users | `dogr-shell = { git = "https://github.com/mithyer/dogr-shell", tag = "vX.Y.Z" }` (D20). | Builds without the desktop; clear features; no break when an error or event kind is added; readable documentation. | The checklist below. |
| Command line | `cargo install --git https://github.com/mithyer/dogr-shell --tag vX.Y.Z dogr-shell-cli --locked` installs `dgr`. Prebuilt binaries are a later step. | A short name; stable output for scripts; no surprise on a running session (D21). | Section 11. |

What is still to do before the first tag (milestone M2g, section 14):

| Item | State on 2026-12-08 |
|---|---|
| `README.md` | **Current as of 2026-12-10** (scope, features, the Rust version and the growing enums, the tool and its commands, the scenarios). It is kept in step with each milestone; the first tag needs one more read-through. |
| Continuous checks | **Written and green on 2026-12-10 (D49 (4); two Linux-only problems found by the first runs and fixed).** `.github/workflows/ci.yml`: format, clippy, the tests without the `#[ignore]` live tests and the documentation build on macOS and Linux, and the library alone with no backend, with `herdr`, with `rex` and with both. |
| Growing enums | **Done 2026-12-10 (D49).** 40 of 53 public enums are `non_exhaustive`; the rule and the 13 that stay closed are in D49. The tool needed 10 wildcard arms and the desktop 2. |
| Lowest Rust version | **Decided 2026-12-10 (D49, Q16).** The owner keeps the newest compiler (1.100.1) for the library, the tool and the desktop; no lower bound is promised. |
| Feature list | `herdr` and `rex` are both on by default (`rex` since M3). Document both in `README.md` and in the crate's documentation (`README.md` done 2026-12-08). |
| Build output | Never commit a machine's path. The desktop's `tools/install-external-target.py` writes an ignored `.cargo/config.toml` in its own checkout of the library (target on the external disk); a standalone clone builds into `./target` or uses `CARGO_TARGET_DIR`. |

## 4. Layers

```text
  desktop / dgr
        |  unified types (model, StreamItem, Input)         <- the only API the UI sees
  +-----+-------------------------------+
  | Backend trait: herdr adapter | rex adapter |            protocol + mapping + reconnect policy
  +-----+-------------------------------+
        |  duplex byte stream
  Transport: unix socket | child stdio | tcp+tls | ssh forward
```

Backends and transports are separate on purpose: a protocol is spoken over any duplex byte stream.
The desktop's "add machine" flow therefore chooses a backend and a connection method separately.

### 4.1 Three different things

| Thing | Meaning | herdr-core | Rex |
|---|---|---|---|
| Address-book entry | An address the backend knows about. It is not connected by itself. | A machine in `machine.list` that is not connected | A host in the server's host list (`hosts.list`); `machine ls` shows it with the origin `address_book` and its endpoints (D35) |
| Connection | One endpoint this library dialed, with its own `BackendInfo`, epoch and threads. | One core (socket, or `hc connect` stdio) | One Rex server (Unix socket, SSH-forwarded socket, TLS) |
| Machine | A participant in a `World` that has terminals. | The core itself, and machines it reached for us (their terminals are named like `box/t7`) | The server of a connection |

Each `Connection` publishes its own `World`. Aggregating several connections into one list is the caller's job in
milestones M1 to M4; every id carries a `ConnectionId`, so merging is a plain concatenation. A Rex home
server does not proxy the terminals of the hosts in its list: the client opens its own connection to each (Q2, answered). So the
Rex adapter treats a host-list entry as an address-book entry only: `machine ls` shows it (D35), a `World` never has it.

### 4.2 Backend information and capabilities

```rust
/// Which kind of backend a connection talks to.
pub enum BackendKind { Herdr, Rex }

/// What a connected backend is, as read from the backend itself during the handshake.
pub struct BackendInfo {
    /// The backend kind.
    pub kind: BackendKind,
    /// The backend's own version text (herdr-core version, Rex server version).
    pub version: String,
    /// The protocol generation or major line, when the backend has one (herdr-core's generation).
    pub generation: Option<u32>,
    /// The negotiated protocol revision, when the backend has one (Rex `api_revision`).
    pub revision: Option<u32>,
    /// What this connection can do, each with the scope it was confirmed for.
    pub capabilities: Vec<ScopedCapability>,
}

/// A capability and the level at which the backend confirmed it.
pub struct ScopedCapability { pub capability: Capability, pub scope: CapabilityScope }

/// Where a capability was confirmed: the whole connection, one machine, or one attachment.
pub enum CapabilityScope { Connection, Machine(ScopedMachineId), Attachment }
```

Discovery happens at run time, never from cargo features: herdr-core from its `hello` reply (generation, version,
advertised methods and features) and, for path-dependent features, again from each `terminal.attach` reply; Rex
from `welcome` (negotiated revision, features) and, where needed, from the method and creator listings
(`help.all`, `block_creator.list`). A capability confirmed only for an attachment (for example herdr's
`automatic_input` and `resize_notifications`, which a relay may lose on reconnect) is reported with scope
`Attachment` and is withdrawn when the attachment ends.

| Capability | herdr-core | Rex | Meaning |
|---|---|---|---|
| `TerminalAttach` | yes | yes | Live terminal stream with input and resize. |
| `RestoreSnapshot` | no | yes | The stream begins with a `Restore` item. |
| `BinaryInput` | yes | no (D11) | `Input::Bytes` may hold any bytes. |
| `AutomaticReplies` | yes, confirmed per attachment | unverified policy (Q11) | The client's automatic terminal replies reach the program. |
| `ResizeNotifications` | optional, per attachment | yes (APC `resize`) | Effective size changes arrive in order with output. |
| `StreamResume` | no | yes (token plus exact byte count, 60 s) | A lost stream can continue without a new snapshot. |
| `ObserveOnly` | yes (`observe` viewer) | yes (viewer that owns nothing) | Attach without driving the terminal size. |
| `LayoutServerOwned` | no | yes | The backend owns splits; with herdr-core the client keeps its own layout document. |
| `Documents` | yes (`doc.get`, `doc.set` with a version check) | no | Opaque named JSON documents with compare-and-set. |
| `MachineAdmin` | yes (`machine.add`, `machine.rm`, `machine.connect`) | no | Add, remove and connect machines. |
| `MachineExec` | yes (`machine.exec`) | no | Run a command on the machine and read the result. |
| `TerminalAdmin` | yes (`terminal.run`, `terminal.kill`, `terminal.label`) | not as a capability; `RexLive` has start, close and the layout calls (D28, D29) | Start, close and label terminals (D18). |
| `AgentStatus` | yes (events) | partial (`program_status`) | Idle, working, blocked, done. |
| `FileTransfer` | yes (`terminal.put`, at most 8 MiB a call; the core's `put_begin` and chunk methods are between cores) | yes (`upload_begin`, `download_begin`) | Move files to and from the machine. Version 1 of the library has only the put, to a terminal's machine. |

The table is **verified** from the herdr-core schema notes and Rex's API reference as documented today; it states
documented support, not a guarantee about every installed server. The capability names are a proposal.

## 5. Unified model

### 5.1 Identity

```rust
/// Chosen by the caller; opaque to the library.
pub struct ConnectionId(String);
/// A machine's identity inside one connection; never an editable display name.
pub struct MachineId(String);
/// A machine anywhere: the connection it was read from plus its id there. Every reference to a machine uses this.
pub struct ScopedMachineId { pub connection: ConnectionId, pub machine: MachineId }
/// Where an object lives plus the backend's own text for it.
pub struct ObjectId { pub machine: ScopedMachineId, pub native: String }
// WorkspaceId and PaneId wrap ObjectId so kinds cannot be mixed up.
/// A tab's native id is unique only inside its workspace (herdr-core: `herdr-core.1`), so the id carries the workspace.
pub struct TabId { pub workspace: WorkspaceId, pub native: String }
```

- herdr-core reuses native ids across machines (every machine has a workspace `herdr-core` and a tab
  `herdr-core.1` for terminals without labels), so a native id alone is never unique; `machine` is part of every id.
- `MachineId` for herdr-core is the core's persistent id (the one remote routing accepts), not its name, because
  names can be reused by another machine. For Rex it is the server's `host_id` from `server.status` (Q12, answered
  2026-12-08): it survives a restart and a move of the endpoint while the state directory stays the same.
- Ids keep the backend's own text in `native` (`t7`, `block:<uuid>`), which is also what routing needs.
- Stability: ids survive reconnects as far as the backend's native ids do (Rex ids are never reused; herdr terminal
  ids belong to one core process run and are unverified across a core restart, which is why `epoch` exists).
- `ConnectionId` is stable for the caller's own bookkeeping; `epoch` marks one incarnation of the source. After an
  epoch change a native id such as `t7` may name a different terminal, so any cache keyed by native ids is dropped
  on an epoch change, and a preference that must outlive it is keyed by something stable (a machine's persistent id,
  or the caller's own key), never by a terminal id.
- The library never asks a caller to parse an id or to look for a `/` in one. Where a caller needs to know whether a
  machine is the connection's own host, it reads `Machine.origin` (section 5.2).

### 5.2 Types

```text
World     { epoch, seq, backend: BackendInfo, machines: [Machine] }
Machine   { id: ScopedMachineId, name, host?, origin: Host | Proxied, route?: Route, link: LinkState,
            link_detail?, version?, temporary, workspaces: [Workspace], unplaced: [Pane] }
Route     { target, kind: Ssh | Command | Other(text) }
Workspace { id, name?, label, implicit, folder?, tabs: [Tab] }
Tab       { id: TabId, name?, label, panes: [Pane], layout?: Layout }
Pane      { id, name?, title?, cwd?, program?, foreground?, activity: Activity,
            size?, size_owner, exited?, labels: {text: text} }
Activity  { state: Idle | Working | Blocked | Done | Unknown, failed: bool, since?: timestamp }
LinkState { Connected | Connecting | NeedsLogin | Unreachable | Other(text) }
Layout    { layers: [Layer] }       Layer { kind: Tiled | Floating, minimized, zoomed?, bounds?, tree? }
```

Why these fields: they are what the desktop reads today from `dogr-hc`'s world code (the agent word and its status,
the failed flag, the user-given name versus the printed title, the working folder, the foreground process, the age,
the grid size, the machine's link state and the core's own words for why it is not connected). Notes:

- `program` is the application name the program itself reported (herdr: `status.app`), exactly as reported, not
  normalized through any alias table. `foreground` is the foreground process (name, argv, cwd, pid) where the backend
  gives it, and is independent of `program`. Resolving an agent name or icon stays in the desktop (the agent list and
  aliases are Dogr policy); because the two fields are separate, the desktop can keep its present rule (a reported
  program wins, and an unknown reported program does not fall back to the foreground process). Unknown values are
  `None`, never invented.
- `Activity.state` is the backend's state as reported, mapped to the enum. Whether a state counts for a given pane
  (the desktop trusts it today only for a recognized reported program) is the client's policy.
- `name` is set only when the backend's own document names the object. `label` is the effective display text: the
  name when there is one, else a text the adapter derives (for herdr-core: the `where` component, then the first
  pane's folder name or an ordinal; the exact rules are fixture-checked). A client tells "named by a person" from
  "derived" by `name.is_some()`.
- `Workspace.implicit` is true for a group the adapter made because a terminal lacks a grouping label (herdr-core:
  the workspace `herdr-core`). A client must not recognize it by comparing id text.
- `Machine.origin` is `Host` for the machine the connection itself runs on and `Proxied` for a machine the
  connection's host reaches (herdr-core: added with `machine.add`). Whether a machine is local is never inferred from
  its name or host. `Machine.route` gives the target and kind of a proxied machine (`Ssh`, `Command`, `Other`);
  `link_detail` is only the reason a link is down and never a route.
- `LinkState::Other(text)` is a state this library does not know. A client must not read it as "away" or "broken".
- `cwd` is the effective current directory: the foreground process's directory when it is not empty, else the
  directory the terminal started in. `size` is `None` when the backend reports no grid (a zero is not a size).
- Projection rules of the herdr adapter, fixture-checked: panes appear in the core's terminal order inside their
  tab; only live terminals become panes; a terminal that lacks either grouping label goes to the implicit workspace,
  which is listed last; tabs follow the layout document's order and then unknown tabs in terminal order; empty
  groups that exist only in the document are not listed. Workspaces and tabs are recomputed whenever labels or the
  document change.
- `Activity.since` is a time in milliseconds since the Unix epoch: when the program last reported its state, else
  when the terminal was created, else `None` (the desktop's old convention of 0 for "unknown" is not carried over; an
  absent value means unknown and `null` has no second meaning). `failed` is the backend's error state, which the
  state enum shows as `Blocked`. Rex's `program_status` words are mapped to the same enum; whether Rex "waiting" is
  `Blocked` is **unverified** (Q10).
- `labels` are the backend's raw labels. The herdr adapter itself reads the labels `herdr.space` and `herdr.tab`
  and the layout document `herdr-app` to build workspaces and tabs, as `dogr-hc` and Collie do today.
  Other labels, such as Dogr's own float label, are left for the desktop's policy.
- `unplaced` holds panes that exist but are in no tab: Rex blocks that are detached (`session.list_blocks`, absent
  from `session.view`), and herdr-core terminals carrying a label that the caller named in the adapter options
  (`unplaced_label`; the desktop passes its float label, the library does not know it). A label counts only when its
  text is not empty; a key with an empty value is an ordinary pane.
- `Layout` is `None` for herdr-core. For Rex it carries the layers of a window (tiled and floating, bounds,
  minimized and zoomed state). The layout is edited by the layout calls of `RexLive` (D29) and read back through the watch.
- Per-machine failure and version information lives in `Machine.link`, `link_detail` and `version`; connection-level
  information lives in `World.backend`.

### 5.3 Mapping

| Unified | herdr-core | Rex | Notes |
|---|---|---|---|
| Workspace | label `herdr.space` plus a layout document (grouping done by the client, as Collie does) | session (`session:<uuid>`) | |
| Tab | label `herdr.tab` | window (`window:<uuid>`) | |
| Pane | core terminal (`t7`, `box/t7`) | block (`block:<uuid>`) of a terminal flavor | |
| Layout | none (the client's own document) | server-owned layers and splits | Asymmetric on purpose (`LayoutServerOwned`). |
| Activity | terminal status (`idle`, `working`, `blocked`, `error`, `done`) | `program_status` | |
| Machine | the core's own machine (its id comes from the hello), and the machines the core proxies | the server, identified by `host_id` of `server.status` (Q12), origin `Host`, link always `Connected` | One Rex connection is one machine (Q2). |
| Size owner (`Pane.size_owner`) | the last active viewer (not visible as an owner) | the `owner` of the block in `session.list_blocks` compared with this connection's `client_id`: `Me`, `Other` or `Nobody` | A block made by `session.create` has no owner. |

### 5.4 Keeping the world current

`epoch` changes whenever the sequence of the underlying source restarts: the connection is rebuilt, the control
channel reconnects, or herdr-core's own process restarts (its event sequence restarts with it). `seq` rises within
an epoch. A consumer discards a world whose `(epoch, seq)` is not newer than the one it holds; a late result from an
older epoch is discarded by the adapter before it reaches the slot.

| Step | herdr-core | Rex |
|---|---|---|
| Start | `events.subscribe` returns a snapshot with `seq`, then notifications | `session.bootstrap` (or attach), buffer events that arrive meanwhile, apply those with `seq` above the response's `seq` |
| Structure changes | notifications | `session_view_changed` carries only a revision; refetch the view only when the revision is higher than the one held; ignore older ones |
| Content changes (cwd, process, status, title) | notifications (`status`, `title`, `foreground`, `size`, ...) | No event in Rex 1.0.1 (Q10): the block methods `title`, `pwd`, `process`, `program_status` and `size` are asked again on a slow tick (D23); `session.view` describes structure only |
| Documents | document changes arrive as notifications; the adapter refreshes the document it holds | not applicable |
| Resync triggers | `missed` (fresh snapshot), reconnect | reconnect (sequence restarts, a fresh read is required), `event_dropped`, a gap in `seq` |

The world is published through a slot that keeps only the newest value; the adapter coalesces bursts so the
consumer never needs an unbounded queue.

- **Content changes wake the watcher.** A change of title, working folder, foreground process, status, size,
  labels, a document or a machine's link publishes a new world, not only a change of structure.
- **Transitions (D13).** A newest-only slot cannot show a Working-to-Done change that happened between two reads.
  `WorldWatch::changes()` is a bounded, ordered channel of per-pane activity changes with the `(epoch, seq)` of the
  world they belong to; when the consumer falls behind, the channel delivers one `Gap` marker and the client reads
  the slot. A `Resync` marker follows every fresh snapshot.
- **Watch state.** `WatchState` is `Live`, `Resyncing` or `Ended(reason)`, with the time of the last good read per
  source (machine list, each document). A source that fails is shown as stale with its time, never as healthy.
- **Documents.** A document has its own read (`Documents::get`) and its own watch: `WatchConfig::documents` names
  the documents a client wants, and `Watch::documents()` and `Watch::wait_documents_newer` give a `DocumentSnapshot`
  with one entry per machine and name, `{version, value}` or no document when the machine is not connected or the
  read failed (never an empty document), correlated with the world by epoch. The snapshot has its own `seq`, which
  rises only when a document changed, so terminal activity does not wake a document reader. A document event
  makes the watch read again; each read is one more source in `WatchStatus` (`SourceKind::NamedDocument`), stale
  when it failed. The library holds no Dogr document schema.

## 6. Terminal stream

### 6.1 Items and attachments

An **attachment** is one stream of one terminal for one consumer. `Backend::attach(pane, size, options)` returns an
`Attachment` with a `generation` number and an item receiver. Dropping the attachment detaches.

```rust
/// One ordered item of an attachment's stream.
pub enum StreamItem {
    /// The terminal's state at attach time in a backend-specific format. At most once, and only first.
    Restore(Restore),
    /// Program output bytes, in order.
    Output(Vec<u8>),
    /// The terminal's effective size changed.
    Resize { cols: u16, rows: u16, cell_px: Option<(u16, u16)> },
    /// The terminal's colors changed (Rex `theme` message). Added with the Rex adapter (M3); `StreamItem` is
    /// `#[non_exhaustive]`, so adding it breaks no caller.
    Theme(Theme),
    /// An accepted input failed after it was queued (D15). The ticket is the one `send` returned.
    InputFailed { ticket: Ticket, error: InputError },
    /// The program ended; the stream may stay open.
    Exited { exit_code: Option<i32>, signal: Option<i32> },
    /// The attachment is over; nothing follows. The reason says whether attaching again can help.
    Ended(EndReason),
}

/// Why an attachment ended.
pub enum EndReason {
    /// The caller detached.
    Detached,
    /// The terminal is gone for good (herdr: the terminal was removed; Rex: block closed, close code 4000). Do not reattach.
    Closed,
    /// The backend ended the stream normally (Rex close code 1000).
    StreamEnded,
    /// The connection was lost and the adapter could not continue the same stream. Attaching again may work and
    /// produces a new attachment with a new `Restore`.
    Lost,
    /// The consumer fell too far behind and the backend dropped the stream (Rex close code 1013). Attach again.
    Overrun,
    /// A configured limit was exceeded (section 7.3).
    LimitExceeded(LimitKind),
    /// The backend broke its protocol; the text has no secrets.
    Protocol(String),
}

/// The initial state of a terminal.
pub struct Restore {
    /// How to read `bytes`.
    pub format: RestoreFormat,
    /// The complete encoded state.
    pub bytes: Vec<u8>,
}

/// Formats of an initial state.
pub enum RestoreFormat { GhosttySnapshot { version: u16 } }
```

- **Generations.** A new initial state always means a new attachment with a higher `generation`; the client resets
  its terminal state when it opens one. The old attachment is over (`Ended`), so "at most once, and only first"
  holds for every attachment. An optional reattach policy in `AttachOptions` may open the next attachment
  automatically; it is the caller's choice, and the new attachment is still delivered as a new object.
- **Invisible resumption.** The adapter continues the same attachment without any item only when it can continue
  the byte stream exactly: Rex `RESUME` within its window. Otherwise the attachment ends with `Lost`.
- herdr-core never emits `Restore`: its first paint is plain VT bytes at the head of the data stream (current
  screen, optional history, status, `CSI ?9001h/l`), which is ordinary `Output`. A repaint after overrun is
  also in-stream (it starts with CAN) and needs no item.
- Rex emits `Restore` once, then `Output`, with Rex's APC messages turned into `Resize`, `Theme` and `Exited`
  and removed from the output (section 6.2).
- **Order is a contract.** Items are applied in order at the consumer's parser. `Resize`, `Theme`, `Exited` and
  `Ended` must not overtake `Output` that the consumer has taken but not yet parsed (herdr-core sends an ordered
  `RESIZE` frame and then an authoritative repaint). A consumer that defers parsing defers the controls with it. A
  new generation resets the consumer's backlog, render state and input state.
- **Ending.** `Ended` retires the attachment, not the pane. A late result from an older generation (an attach reply,
  a reader) is discarded by the adapter. Input the client typed before a `Lost` is never replayed.
- **Classifying a close.** herdr-core's CLOSE frame carries arbitrary JSON. The adapter maps the reasons it knows
  through a fixture-checked table; an unrecognized payload ends as `Lost` (attaching again may work), never as
  `Closed`, and its text (without secrets) is kept for logs.
- **As built for herdr (M2c).** `Connection::attach(pane, size, options, call)` returns the `Attachment`; the
  `Backend` trait gains `attach` when the herdr `Backend` implementation exists (M2d and M2e). The close table is:
  `exited`, `signaled` and `killed` give `Exited { exit_code, signal }` and then `Ended(Closed)`; `holder_lost`,
  `server_stop` and `stopped_by_restart` give `Ended(Lost)` (a kept terminal may come back); an empty or unreadable
  payload (the line to a remote machine was lost, or the machine was removed) and any other word give `Ended(Lost)`
  with a note of at most 200 characters, read with `Attachment::end_note()`. After the consumer detached, nothing
  but `Ended(Detached)` is handed out, even when output was still queued. herdr never emits `Restore`, and it does
  not emit `InputFailed` either: the one writer queue accepts or refuses an input at once, and a write that fails
  later ends the whole attachment as `Lost`, so the ticket of an accepted input stays valid until then.
  `Resize` items reach only an observer that asked for `resize_notifications` and was confirmed.
- **Adopting a `Restore`.** Building a terminal from a snapshot is a fallible step of the client: a bad snapshot fails
  the attachment and never half-initializes a terminal. It runs on the thread that owns the terminal. Parser state that
  lives outside the terminal library (input-mode watchers, synchronized-update tails, picture filters) must be
  initialized explicitly. Replaying the terminal's history as plain output never stands in for a snapshot.

### 6.2 Snapshot and APC handling (Rex)

- **Snapshot boundary (verified, Ghostty `src/terminal/snapshot/main.zig` and `record.zig` at tag `vt-1.0.2`):**
  a snapshot is a 10-byte envelope (`GHOSTSNP` plus a `u16` version) followed by records
  `[tag u16][payload_len u32][crc32c u32][payload]`, ending with an empty record of tag 6 (`FINISH`); tag 5 is
  `READY`, the point at which the terminal is renderable. The CRC covers the first six header bytes and the
  payload. The adapter finds the end by walking records, without libghostty, checking lengths before allocating
  and verifying each CRC. Everything after `FINISH` is live output.
- **Risk (verified):** the snapshot format is documented as "work in progress ... we intended to continue to
  break until we can promise binary compatibility". A header that walks correctly is not proof that our libghostty
  can restore it. `Restore` carries the snapshot version, the benchmark records it, and an offline restore spike
  (section 14, M3) runs before the Rex adapter is called usable.
- **APC messages:** `ESC _ rex1;<nonce>;<json> ESC \`, where the nonce is the decimal nonce from `WELCOME`.
  **A message whose nonce does not match is skipped (documented: "Skip one whose nonce doesn't match, because a
  program printed it"); an unknown type is skipped.** The filter must handle introducers and terminators split
  across reads and a partial message at the end of the stream.
- **Byte accounting for resume:** the count for `RESUME` covers every raw stream byte after `WELCOME`, including the
  snapshot and the APC bytes that the filter removes, and excludes WebSocket read-ahead that was not consumed. The
  count is taken before filtering.
- A later optimization: the client can paint after `READY` and take history afterwards. That needs a progressive
  `Restore`; the first version delivers the whole snapshot (within the limits of section 7.3).
- **Decode cost (measured 2026-12-08, Rex 1.0.1, local).** Wire-size limits do not bound what decoding allocates or how
  long it runs. The client sets the decoder's own options (continuation size, history compression, image storage
  limit) and checks a per-screen cap before decoding. Measured: a snapshot of about 16 MB (the most Rex kept, about
  96000 history rows) restored in 0.019 s with 78 MiB peak memory for the process (16 MiB of it the input), and
  `COMPRESS_HISTORY` did not lower that; the largest history record was 98906 bytes; a 1 MiB image arrived as one
  record of 1048594 bytes after READY. The decoder's default continuation limit is 65 MiB and a larger continuation
  is refused with `LIMIT_EXCEEDED`, so the adapter sets its own bound. A snapshot's native images bypass any
  picture-store policy of the client; the spike decides whether to import them (still open).
- **Compatibility record.** Every result records the snapshot format version, the Rex server version that produced
  it and the client's libghostty revision. Synthetic fixtures do not replace one real capture from a current Rex
  server, taken under the rule of Q6.

### 6.3 Input

```rust
/// Input a client sends to an attached terminal.
pub enum Input {
    /// Bytes as the terminal would receive them from a keyboard or a mouse. See D11 for Rex.
    Bytes(Vec<u8>),
    /// Pasted text. `bracketed_hint` is the client's own view of whether the program turned on bracketed paste.
    Paste { text: String, bracketed_hint: bool },
}
```

Submission is non-blocking: `send` validates the whole input, queues it on a bounded per-attachment queue and returns
a `Ticket`, or `InputError::Full` or `Unsupported` with nothing sent. **Acceptance is not completion** (D15): the
input is written later by one ordered executor per attachment, and a failure after acceptance arrives as
`StreamItem::InputFailed` with the ticket. Every producer shares that one queue, which is the only ordering the
caller sees. A caller that must press Enter right after a paste today sends one `Bytes` call with the text and the
return; a batch call is a possible later addition.

**As built (M2c).** The calls live on `AttachmentHandle` (`Attachment::handle()`, cheap to clone and usable from any
thread), because the `Attachment` itself is read by one thread and needs `&mut self`. The attach mode is enforced once, in
the handle, for every backend: an observer's `send` and `set_focus` are refused with `Unsupported`, its `send_automatic`
is `Suppressed`, and its `resize` is `ResizeOutcome::Unsupported`; `counters()` shows the queued, suppressed and
refused calls. An input is cut into frames of at most 1 MiB that are queued together or not at all, so a full queue
never leaves half an input behind; an input larger than the whole writer queue is `Unsupported`, a full queue is
`Full`. When the stream is over, a call fails with `Ended(reason)` and the reason is the one the stream ended with.

| Topic | herdr-core | Rex | Unified behavior |
|---|---|---|---|
| Keys and text | The viewer encodes keys to bytes (win32-input-mode when `?9001` is on); the core never encodes. | `com.superlogical.terminal.write` with `data` (a JSON string, so UTF-8 only; escape sequences allowed). Structured key events (`client.key`, W3C key codes) also exist. | `Input::Bytes`. Rex: valid UTF-8 only (D11); otherwise `InputError::Unsupported`. Structured keys are not part of milestone 1. |
| Paste | Bytes. With `bracketed_hint` the adapter first removes any embedded end marker (`ESC [ 201 ~`) from the text, repeating until none is left (removing one can join the pieces around it into a new marker, which the desktop's single pass missed), and then wraps it in the markers; without it, line breaks (CRLF or LF) become CR. This is what the desktop's terminal does today, so behavior stays the same. | `block.event` with a `paste` event (`{"text": ...}`); the server applies the terminal's own modes. | `Input::Paste`. The Rex adapter ignores the hint. To paste and then press Enter without another input landing between them, Rex has a one-call form (the terminal's `input` method with `parts`); the library does not need it for milestone 1. |
| Automatic replies | Separate frame kind 6 (`AUTOMATIC_INPUT`). Both `hello.features` and the attach reply must confirm it; otherwise the bytes go as ordinary DATA (and then count as activity and may take size ownership). | **Unverified** (Q11). The server hosts the terminal and answers queries itself, so replies from the client's own terminal would be duplicates. | A separate call `Attachment::send_automatic(bytes)`, never inferred by looking at bytes. It returns `Queued` or `Suppressed` (or an error), and counts both. herdr: tagged frame when confirmed, DATA otherwise. Rex: `Suppressed` and counted until Q11 is settled. A full queue is an error the caller counts, never a silent loss, and replies are never replayed after a reattach. |
| Focus, mouse | `FOCUS` frame; mouse as bytes. | `block.event` supports `key`, `paste`, `mouse`, `wheel`, `focus`. | `Attachment::set_focus(bool)`. Mouse is `Input::Bytes` in milestone 1. |
| Ordering | Frames on one connection are in order. | `client.key`, `client.action`, `block.event` run in order on one connection; **every block method**, including `terminal.write`, can run concurrently with them and with each other. | The Rex adapter waits for each response before it sends the next dependent input call, or merges adjacent `Bytes` into one call. Documented advice: "wait for the first call's response before you send the second, or send all the text in one call". |

**Rex and non-UTF-8 input (D11).** Each `Input::Bytes` call is validated as a whole. A call that fails validation
sends nothing (`Unsupported`), and the library never holds back half of a UTF-8 sequence, so a client does not split a
character over two calls. The practical case is the legacy X10 mouse report: its coordinate bytes are the value plus
32, so a column or row of 96 or more gives a byte of 0x80 or more, which is not valid UTF-8 on its own (wheel buttons
4 to 7 are affected the same way when a program asks for mouse reporting without an extended format). The UTF-8
format and the extended formats are ASCII or valid UTF-8 and pass. Typed keys, IME text, paste and quick-command text
are valid UTF-8 by construction. The adapter counts rejected inputs (`input_rejected` in the benchmark output) and
never rewrites a program's mouse mode.

**Uncertain outcomes.** A lost connection can lose a response although the server applied the request. The adapter
never replays input, paste or any other non-idempotent request after an ambiguous failure; it reports
`InputError::OutcomeUnknown` and lets the caller decide.

```rust
/// Why an input call failed.
pub enum InputError {
    /// The queue is full; nothing was queued.
    Full,
    /// The backend cannot carry this input (for example non-UTF-8 bytes on Rex); nothing was sent.
    Unsupported(String),
    /// The attachment is over.
    Ended(EndReason),
    /// The request may or may not have been applied; do not blindly repeat it.
    OutcomeUnknown,
}
```

### 6.4 Resize and ownership

| Topic | herdr-core | Rex |
|---|---|---|
| Who sets the size | The last active viewer (attached, typed, resized or focused); `observe` viewers never type or resize. | The block's owner (`session.own_block`, modes `take` and `request`); a viewer that owns nothing does not drive the size. |
| Telling the client | Observers that opt in with `resize_notifications` get an ordered `RESIZE` frame followed by an authoritative repaint; confirmed per attachment. Without it, size is tracked through size events. | An APC `resize` right after the snapshot and on every size change. A change of owner alone sends **no** notification. |
| Unified | `Attachment::resize(cols, rows)` returns `Accepted`, `NotOwner` or `Unsupported`; it does **not** promise an effective-size change. Effective size arrives as `StreamItem::Resize` (and in `Pane.size`). Who controls it is `Pane.size_owner` (`Me`, `Other`, `Nobody`, `Unknown`) in the world, updated from ownership events. `AttachMode::Observe` is enforced in the adapter, not left to the backend. |

The benchmark never waits for an acknowledgment that may not come (section 12).

- **Requested versus effective.** `resize(cols, rows, cell_px)` is a request; the effective grid is only what
  `Resize` items and `Pane.size` say. A client that gets `NotOwner` does not reflow its screen locally; it waits for
  a `Resize` item.
- **Pixel facts.** `Attachment::set_display_facts` carries the cell size in pixels (herdr-core's FACTS frame, also
  sent at attach time). A measured value that does not fit the wire's 16 bits is refused, not truncated.
- **Ownership.** `size_owner` is `Unknown` until the backend shows evidence, and it is relative to this attachment
  (another attachment of the same terminal may own the size). Focus never takes Rex ownership by itself; taking it is
  an explicit call. `AttachMode::Observe` refuses every call that could change the terminal: input, resize, focus and
  ownership. While the owner is `Unknown` the desktop keeps its own time rule for showing that another window sets
  the size.

**As built (M3, 2026-12-08).** `AttachmentHandle::claim_size(SizeClaim)` and `release_size()` (D24) send
`session.own_block` with `mode` `take` or `request`, and `session.disown_block`, for the attachment's block. They go
through the attachment's ordered input queue, so a resize after a claim is not merged with a resize before it, and they
need no ticket: a refused claim changes nothing else on the stream. An observer, and every herdr-core attachment, gets
`OwnershipOutcome::Unsupported` and nothing is sent. `Pane.size_owner` is the block's `owner` in `session.list_blocks`
compared with `RexConnection::client_id()`; the watch reads it again on `block_owner_changed`. Checked on a real Rex
1.0.1 (`tests/rex_live.rs[the_size_owner_follows_the_claims]`):

| Step | The world says |
|---|---|
| A block made by `session.create`, nobody attached | `Nobody` |
| A takes | `Me` (for A's watch) |
| B requests while A owns | `Me`: B waits in line |
| A releases | `Other`: B, first in line, owns it |
| B resizes, then A takes | `Me`; B's resize had applied while B owned it |
| A releases again | `Other`: the owner A pushed out was next in line (observed, not documented) |
| B releases, nobody is in line | `Nobody` |
| B takes, then B's connection closes | `Other`, then `Nobody` |

### 6.5 Flow control and resume

| Topic | herdr-core | Rex |
|---|---|---|
| Flow control | 256 KiB initial credit; the viewer sends `CREDIT` for what it has written out; more than 4 MiB behind gets a fresh repaint instead of the backlog; a stalled stream never blocks channel 0 or other streams. | None at the application level; WebSocket back-pressure. The control connection is closed when more than 8 MiB of events are pending (close 1008). The data stream's own overflow shows up as close code 1013 ("reconnect required"). |
| Resume | None (attach again). | `RESUME` with the latest token and the exact byte count, within 60 s. |
| Unified | Credit is returned when the consumer **acknowledges** bytes (D12): when it takes an item (`AckMode::OnTake`, the default and the benchmark's choice) or after it has processed them (`AckMode::Explicit`, the desktop's choice). One in-flight byte budget (the core's 256 KiB plus the viewer's own extra credit) is the queue bound, so the shared reader never blocks. | The data reader stops reading when its in-flight budget is used, which applies TCP back-pressure; 1013 ends the attachment with `Overrun`. |

**Burst and history policy.** `AttachOptions` carries `history_lines`, `extra_credit` and the in-flight budget, and the
benchmark states what it used. The desktop's profile today is 2000 lines of history and 32 MiB of extra credit: a
program that redraws more than about 10 MiB at once, or a core with more than 4 MiB pending, makes the core send a
fresh repaint in which pictures are lost, so the core's 256 KiB window alone is not equivalent.

**Measured once (D45, 2026-12-10), one point on the curve:** a 16 MiB burst while the caller reads nothing for 2 s.
herdr-core with no extra credit delivered 25.0% of the records (65 619 of 262 144, the same in all six samples): the
first 4 096, which is exactly the 256 KiB window, then a run that looks like the screen, then the live stream again from
record 200 648 (the middle was not delivered and nothing in the stream said so; the end line did arrive). That is the
"more than 4 MiB behind gets a fresh repaint" rule above seen from the caller; the repaint is an inference from where
the numbers jump, not something read from the wire. With the 32 MiB of extra credit that the desktop asks for, the same
stall lost nothing. Rex lost nothing with or without the extra credit, and no close code arrived. **Still
unverified:** Rex with a longer stall or a bigger burst (how much the server keeps before it closes with 1013), and
herdr-core between 256 KiB and 4 MiB behind.

**Measured once (D46, 2026-12-10), many attached terminals:** when every other attached terminal prints 1 MiB and each is read at once, a request typed on one terminal took 35 ms (p95 44 ms) at 8 terminals and 149 ms (p95 303 ms) at 32 on herdr-core, and 0.29 ms and 3.4 ms on Rex (a second 5-sample run gave 10 ms and 132 ms on herdr-core at those counts). Nothing was lost on either. What is verified is the shape of the library: all herdr-core attachments share one connection and one reader (the rule above), while Rex has a connection for each terminal. That the reply queues behind the other terminals' data on the shared connection is a **hypothesis** that fits the numbers, not something read from the wire.
**Measured once (D47, 2026-12-10), a cut connection:** with the connection cut and the outage 0, a terminal is usable again after 1.6 to 6 ms on herdr-core and 4 ms on Rex, and nothing is lost on either, because the gap is shorter than the probe's 10 ms record interval (so this case measures the cost of the steps, not a loss). With an outage of 1 s the caller's own retry (every 50 ms) is back after 1.03 s on both, and the difference is what comes back. **Rex** returned every record generated during the outage, whatever history the caller asked for, because its restore holds the whole scrollback (9.3 KB for about 120 records; `RecordScan` finds the numbers inside the restore bytes, which settles the question D47 left open). **herdr-core** returned the screen only (29 to 30 of 101 to 104 records, the repaint starts at record 92 to 95) when no history was asked for, and everything (100 to 104 of 100 to 104) when the caller asked for 2000 lines, which is what the desktop asks for. When only Rex's data connection is cut (herdr-core has no such case), the library resumes the stream by itself: 0.42 ms after a cut that is over at once, with nothing lost or repeated, and 1.41 s after a cut that lasts a second (the library's back-off, not the outage). The relay closes cleanly; a loss that has to time out is not in these numbers, and neither is the time to rebuild an ssh tunnel.

## 7. Lifecycle, limits and errors

### 7.1 Ownership and threads

| Object | Owns | Ends when |
|---|---|---|
| `Connection` | The transport, one reader thread, one writer thread, the pending-call table, and, for stdio transports, the child process. | `close()` or drop. It shuts the socket down so blocked reads return, kills only the child it started, fails every pending call with `Closed`, and joins its threads with a bounded wait. |
| `WorldWatch` | A slot with the newest `World` and the thread or reader that feeds it. | Dropped, or its connection closes. |
| `Attachment` | Its item queue, its input queue, credit accounting, and for Rex its own data socket and reader thread. | Dropped (detaches), `Ended`, or its connection closes. |
| Documents, machine services | Only calls on the connection. | Not applicable. |

Rules: the shared herdr reader demultiplexes replies and streams and **must never block** on one attachment's queue
(the in-flight byte budget of D12 bounds the queue; channel 0 is never blocked). The UI thread never blocks on the
library: input and world reads are non-blocking, and connecting (handshake, first world) is cancellable and runs off
the UI thread (the desktop does it synchronously at startup today, which the move must fix). Cancelling a call must
not leave a thread waiting on a socket that nobody will close.

- **Connecting.** The handshake has a deadline and so has the whole startup; `close()` while connecting stops it; an
  attach reply that arrives after the caller gave up is disposed of (the attachment is closed), not leaked.
- **Closing.** `close()` is idempotent. Handles share the connection through `Arc`; the last drop closes it. Thread
  joins have a bounded wait, and the outcome (joined or abandoned) is reported.
- **Failure of the writer.** A failed write marks the connection closed, fails every pending call with `Closed` and
  ends every attachment with `Lost`.
- **Status and reconnect (D16).** `Connection::state()` reads `Connecting`, `Ready` or `Closed(reason)`, and a signal
  fires when it ends. The caller reconnects; a new connection has a new `epoch` and new attachment generations.
- **Every queue is bounded:** the writer queue, pending calls, frames for channels not yet known (a frame for a
  channel that never appears is dropped after a byte and time limit), event forwarding, partial event lines, the
  latest-world slot (one value) and the change and document channels. No queue drops terminal bytes silently: when a
  limit is hit the attachment ends with `LimitExceeded`.
- **Polling.** The machine list and documents are refreshed with an explicit cadence and coalesced; dropping a watch
  stops its threads with a bounded join.

### 7.2 Errors

All public calls return one typed error (D14), a sketch of which is:

```rust
/// What a public call returns on failure.
pub struct Error {
    /// The stable kind: Closed, Timeout, Cancelled, Unsupported, NotFound, Conflict, Protocol, LimitExceeded, OutcomeUnknown, Transport.
    pub kind: ErrorKind,
    /// The backend's own numeric code (JSON-RPC code or close code), for logs.
    pub backend_code: Option<i64>,
    /// The backend's own kind text (herdr `data.kind`), kept so a caller can branch on it.
    pub backend_kind: Option<String>,
    /// A text with no secrets in it.
    pub message: String,
    /// What the person can do about it, when the backend says so.
    pub action: Option<ActionRequired>,
}
/// Machine-admin outcomes a person has to act on (herdr's nine kinds map onto these).
pub enum ActionRequired { NameTaken, AlreadyAdded, BackendMissing, Incompatible, InvalidInput, LoginNeeded, AuthFailed, HostKey, Unreachable, Other(String) }
```

A timeout and a dead channel are different kinds (today both read as "no reply"). A mutating request whose reply was
lost fails with `OutcomeUnknown` and is never replayed by the library (a document write is never repeated); a
compare-and-set that loses the race fails with `Conflict`, and retrying it is the caller's decision. Backend codes are
kept for logs, never shown as the only explanation.

### 7.3 Resource limits

Every limit is an explicit field of a `Limits` value with a default chosen when fixtures exist, and each is checked
before memory is allocated, with checked arithmetic. The Rex snapshot limits were decided on 2026-12-08 (D27) and are fields
of `Limits` since the Rex adapter:

| Limit | Applies to |
|---|---|
| Record payload size | A snapshot record (`payload_len` is a `u32`, so a hostile value of 0xFFFF_FFFF must be refused, not allocated). Rex: the image storage limit plus 64 KiB, 16 MiB + 64 KiB (D27); the code has 32 MiB for now (`snapshot_record_bytes`). |
| Total snapshot size and assembly deadline | A whole `Restore`; a truncated or never-finishing snapshot ends the attachment with `LimitExceeded`. Rex: 64 MiB (D27, `snapshot_bytes`); the deadline is 30 s (`snapshot_wait`). |
| APC message size and deadline | One Rex message and an unterminated `ESC _` introducer. |
| Frame payload size | herdr frames (the protocol's own maximum is 16 MiB), checked when a frame is read, before anything is allocated, and when one is written. |
| Queued bytes | Per attachment item queue and input queue. |
| Control message size | A Rex control message, also after WebSocket decompression. |
| Pending calls and call timeout | Per connection. |
| Line size | The hello reply, control replies and event lines (partial lines included). |
| Diagnostic output | A child process's error output, capped where it is read. |
| Decode work | Memory, image bytes and time of turning a `Restore` into a terminal (section 6.2). |
| In-flight bytes | One budget per attachment and one aggregate across attachments (D12). |

Exceeding a limit yields `EndReason::LimitExceeded(kind)` or `LimitExceeded` from a call. The snapshot is delivered
whole in the first version, so memory per attachment is bounded by the snapshot limit, not by the channel size. The
wire limits do not bound decoding; the decode row above does.

## 8. Connections and transports

| Backend | Local | Remote |
|---|---|---|
| herdr-core | Unix socket (named pipe on Windows), endpoint chosen by the rules below | The local core reaches the other machine itself (`machine.add`); the client sees one connection. For a client-managed remote core: `ssh host hc connect` over stdio. |
| Rex | Unix socket (named pipe on Windows) | **SSH, as Rex's own CLI and rexy do (verified):** run `ssh host 'rex server status --json'` (with `~/.local/bin` first on `PATH`) to read the server's socket path, then `ssh -L <local.sock>:<remote.sock> host cat` and connect to the local socket. Direct TLS to a Rex built-in Tailscale address or plain HTTP are possible later. |

**herdr-core endpoint rules (verified, herdr-core `docs/security.md`, "State and endpoints"):** `HC_SOCKET`
overrides the client endpoint; else the `socket` setting in the core's config; else on Unix
`$XDG_RUNTIME_DIR/herdr-core/<session>.sock` when `XDG_RUNTIME_DIR` is set, else `/run/user/<uid>/herdr-core/` when
that directory exists, else the session's state directory (`~/.local/state/herdr-core/<session>/`, moved by
`XDG_STATE_HOME`). On Windows the pipe name includes the account name and the session. Socket paths must be short.
The library implements this precedence (`herdr::endpoint`, D51) and takes the session name as a parameter; it only looks for the socket and never starts a core.

**Starting the core.** The official client connects, and if nobody is listening it takes a lock
(`core.lock` in the state directory) and starts the core. The library never does this by itself: `Connect` takes an
explicit `StartPolicy` (`Never`, or `StartWith(command)`), supplied by the caller. A production desktop passes the
official `hc` program once; the benchmark passes `Never` and always connects to an instance it owns. The protocol on
the socket is the same as through `hc connect` (documented: plain mode "any language or socat works").

- `StartPolicy::Never` means never: no lock is taken, no process is started, and a refused connection is an error.
- `StartWith(CommandSpec { program, args, env })` runs the caller's command; the exact algorithm (lock file,
  readiness wait, retry budget, environment precedence) is written down from the official client's source before M2
  (Q4).
- **Endpoint context (D17).** The endpoint rules read an `EndpointContext`: the session name plus an environment map
  (`HC_SOCKET`, `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`, the home folder). `EndpointContext::from_process_env()` is a
  separate, explicit call, and test helpers build a clean map, so an inherited `HC_SOCKET` can never send an isolated
  test to a real core. The library validates the session name, checks the socket path against the OS length limit,
  and refuses a socket directory that another user can write to.

**SSH and security rules:**

- Options on every `ssh` run: `BatchMode=yes` (never prompt), `ConnectTimeout`, `ServerAliveInterval` and
  `ServerAliveCountMax`, `ControlMaster=no`, `ControlPath=none` (a shared connection from the user's configuration
  would outlive the forward), `ExitOnForwardFailure=yes`. Host-key verification stays on.
- Targets and forward arguments are validated (no option injection through a host name starting with `-`; arguments
  after `--`).
- The local forward socket is created in a directory that only this user can enter, with mode 0600 semantics
  (`StreamLocalBindMask`), and is removed with the tunnel. Local sockets of herdr-core are in a 0700 directory;
  the library refuses to connect to a socket in a directory that others can write to.
- The error text of a child process (ssh or `hc connect`) is drained so a pipe never fills, capped, redacted and
  reported only as an error message, never forwarded verbatim into a log.
- **Secrets never appear in logs, `Debug` output or serialized JSON:** Rex tickets and reconnect tokens, pairing
  material and passwords are held in a type whose `Debug` prints a placeholder and which has no `Serialize`.

**As built (M4, 2026-12-08): Rex over SSH (D25).**

| Part | What it does |
|---|---|
| `ssh::SshTarget` | Parsed from `[user@]host[:port]` or `[v6]:port`, or made from parts. A host or account that starts with `-`, or holds a space, `;` or a control character, and a port of 0 or above 65535 are refused as `Unsupported` with the action `InvalidInput`, so a host name can never become an option. |
| `ssh::SshOptions::args` | The arguments of one run, in this order: `-F` (a configuration file, when given), the fixed `-o` options of the list above (`BatchMode=yes`, `ConnectTimeout`, `ServerAliveInterval`, `ServerAliveCountMax`, `ControlMaster=no`, `ControlPath=none`, `LogLevel=ERROR`), `-i` with `IdentitiesOnly=yes` (when an identity file is given), the caller's own `-o` options, `-p`, `-T`, the caller's extra arguments, `--`, the destination and the remote command. |
| `ssh::failure` | Turns what a failed `ssh` printed and its exit status into an `Error`: `Permission denied` and too many authentication failures give `AuthFailed`; a host key problem gives `HostKey`; refused, unreachable or unresolved gives `Unreachable`; a timeout gives `ErrorKind::Timeout`; status 127 gives `BackendMissing`; anything else is `Transport` with the last line, cleaned and cut to 200 characters. The class messages never repeat the host or the account. |
| `rex::SshTunnel::open` | With `RemoteSocket::Discover`: one `ssh` run of `PATH="$HOME/.local/bin:$PATH" REX_AUTOSTART=0 rex server status --json` with `ClearAllForwardings=yes`; the `endpoint` (`unix:///path`) or else the primary Unix listener gives the remote socket (an absolute path without `:` or a line break; a server that listens on TCP only is `Incompatible`; a "not running" answer is `NotFound` and starts nothing). Then a fresh folder with mode 0700 (`dogr-shell-ssh-<pid>-<n>`, the socket path at most 100 bytes) and a long-lived `ssh -L <local>:<remote> host cat` with `ExitOnForwardFailure=yes`, `StreamLocalBindUnlink=yes` and `StreamLocalBindMask=0177`. The remote command is `cat` with a piped standard input: the remote side ends when this side does, so a killed client leaves no remote process. The wait for the local socket looks at the exit status first, and honours a timeout and the cancel token. |
| `SshTunnel::dialer`, `close`, `is_up` | The dialer connects to the local socket and refuses with `NotConnected` once `ssh` has ended. `close` is idempotent: it kills `ssh`, removes the socket and the folder (also when the value is dropped). |
| `rex::open_over_ssh`, `OverSsh` | The tunnel and a `RexConnection` through it; a failed connection ends the tunnel it opened. `OverSsh::close` closes the connection and then the tunnel. Closing only the connection does not end the tunnel, because the connection cannot know who else holds it. |

Limits: Unix only (the Windows story is not covered); no reconnect (a lost link makes `RexConnection::wait_closed`
return `Lost` and `SshTunnel::is_up` return false; the caller opens a new tunnel); a hard-killed process leaves one
empty tunnel folder behind; the classification reads OpenSSH's English messages. Tests: `tests/ssh_args.rs`
(5, pure), the unit tests of `src/rex/tunnel.rs` (3), `tests/rex_tunnel.rs` (9, a shell script stands in for `ssh`) and
the live `tests/rex_ssh_live.rs` (section 13).

## 9. Extraction boundary (what moves from `dogr-hc`)

Inventory after the second audit round (world model, services and lifecycle, stream and input; 2026-12-07). The
signatures in section 9.1 are sketches that M1 turns into types.

| Part of `dogr-hc` | Decision | Replacement / note |
|---|---|---|
| `hc.rs` framing, JSON-RPC, `Core` (connect, call, subscribe, attach, credit, resize, input, automatic input, detach) | Moves | `herdr::Connection` and `Attachment`; the spawn of `hc connect` becomes one transport among others. |
| `world.rs` mapping of terminals, labels and machines into spaces, tabs, panes | Moves (generic part) | Unified `World`; the float rule becomes `unplaced_label`; agent-name resolution stays in the desktop. |
| `watch.rs` events and refreshes | Moves (done in M2b) | `herdr::Watch`: the first world is ready when `start` returns; `wait_newer`, `next_change`, `status` and `refresh`; document refreshes and `missed` recovery (a `Resync` change); a failed read keeps the old value and marks the source stale (`SourceStatus`); an oversize line or too many records (`Limits::records`) ends the watch with `LimitExceeded`. |
| `layout.rs` transport for the opaque Dogr document (`doc.get`/`doc.set`, version check, persistent core id) | Moves (transport only; done in M2d) | `Documents` (`get`, `compare_set`) and the named documents of the watch; the contents and merge logic of Dogr's document stay private. |
| `machines.rs` add, remove, connect and their errors | Moves (done in M2d) | `MachineAdmin` with typed errors (`ActionRequired`). |
| `exec.rs`, `git.rs`, `agents.rs`, `worktree.rs`, `programs.rs`, `folder.rs` | Stays in `dogr-hc` | They use `machine.exec` through a thin call on the connection (`MachineExec`, done in M2d). |
| `core_bin.rs`, `install.rs`, `update.rs`, `scratch.rs` | Stays | Install, update and test-instance logic of the desktop; `scratch` may be reused for live tests. |
| `dogr_platform::spawn::command` | Replaced | The `Spawner` trait (section 3) with a plain default. |
| Terminal start, close and label calls (`terminal.run`, `terminal.kill`, `terminal.label`) | Moves (done in M2d) | `TerminalAdmin` (D18); the desktop's choice of labels, environment and window rules stays in the desktop. |
| Upload of a file to a terminal's machine (`terminal.put`) | Moves (done in M2d) | `FileTransfer::put_file`; which files, quoting and what is typed afterwards stay in the desktop. |
| Runtime cell-size update (the FACTS frame) and attach options (history, display facts) | Moves | `Attachment::set_display_facts` and `AttachOptions` (sections 6.4 and 6.5). |
| Version floor, the list of methods the desktop uses, launch environment, the add-machine command line, the SSH-host picker | Stays in `dogr-hc` | They are desktop policy. The library only reports `BackendInfo`. |
| `Attached.terminal`, `Core::closed()`, the event-line `take_seen` test aid | Not carried | No production caller; `take_seen` is a herdr-private test extra. |

### 9.1 Service sketches

Sketches only; M1 turns them into types and fixtures.

```rust
/// Per-call options: a deadline and a way to cancel. Defaults come from the service (see below).
pub struct CallOptions { pub timeout: Option<Duration>, pub cancel: Option<CancelToken> }

/// One versioned document. A document that does not exist is `version 0` with a null value, not an error.
pub struct Document { pub version: u64, pub value: serde_json::Value }

pub trait Documents {
    /// Read a named document of a machine. Routed by the machine's persistent id on the herdr side.
    fn get(&self, owner: &ScopedMachineId, name: &str, opts: CallOptions) -> Result<Document, Error>;
    /// Write when the stored version equals `expected`. A lost race fails with `Conflict`; a lost reply with `OutcomeUnknown`.
    fn compare_set(&self, owner: &ScopedMachineId, name: &str, expected: u64, value: &serde_json::Value, opts: CallOptions) -> Result<Document, Error>;
    /// Follow the named documents; each change carries the world's epoch so a client can correlate.
    fn watch(&self, names: &[String]) -> Result<DocumentWatch, Error>;
}

pub trait MachineAdmin {
    /// Defaults: list 3 s, add 90 s, remove 10 s, connect 90 s.
    fn list(&self, opts: CallOptions) -> Result<Vec<Machine>, Error>;
    fn add(&self, spec: AddMachine, opts: CallOptions) -> Result<Machine, Error>;
    fn remove(&self, id: &ScopedMachineId, opts: CallOptions) -> Result<(), Error>;
    fn connect(&self, id: &ScopedMachineId, opts: CallOptions) -> Result<(), Error>;
}

pub trait MachineExec {
    /// Run a command on a machine. `argv` is never joined into a shell line. A program that runs too long is a
    /// result (`timed_out`), not an error; the call is never retried.
    fn exec(&self, target: &ScopedMachineId, argv: &[String], cwd: Option<&str>, program_timeout: Duration, opts: CallOptions) -> Result<ExecReply, Error>;
}

pub trait TerminalAdmin {
    fn run(&self, options: RunOptions) -> Result<PaneId, Error>;
    fn kill(&self, pane: &PaneId) -> Result<(), Error>;
    fn set_labels(&self, pane: &PaneId, labels: &[(String, String)]) -> Result<(), Error>;
}

pub trait FileTransfer {
    /// Put bytes into a file on the terminal's machine and return the path there. Has size limits and a cancel
    /// token; a lost reply is `OutcomeUnknown`.
    fn put_file(&self, pane: &PaneId, name: &str, bytes: &[u8], opts: CallOptions) -> Result<String, Error>;
}
```

`RunOptions` holds the program and arguments (omitted means the machine's shell), working folder, environment,
labels, target machine and the initial size and display facts. The Dogr document merge, its outbox and its schema
stay in the desktop; the library only transports opaque documents.

**As built (M2d, 2026-12-07).** The traits are in `src/services.rs` (no backend detail) and `Connection` implements
all of them in `src/herdr/services.rs`. They differ from the sketches above in these ways:

| Sketch | As built | Reason |
|---|---|---|
| `Documents::watch` returns a `DocumentWatch` | The watch of the world carries the documents: `WatchConfig::documents`, `Watch::documents`, `Watch::wait_documents_newer` (section 5.4) | One worker already follows the events, the machines and the document events; a second one would read every document twice. |
| `MachineAdmin::list(opts)` | `list(connection_id, opts)`; `add(connection_id, &AddMachine, opts)` | A `Connection` does not know the id the caller gave it, and a `Machine` carries a scoped id. `remove` and `connect` take the scoped id, which holds the connection id. |
| `connect` returns `()` | `connect` returns the `Machine` as the core now describes it | The core answers with the machine's record; the caller shows the new link state without another list. |
| `remove` and `connect` take the id | The core takes a name, so the list is read first (a read, whatever the call) and the id is looked up; an id that is not listed is `NotFound`, the machine the core runs on is `Unsupported`; nothing else is called | Names can be edited and reused; an id never points at another machine. |
| `TerminalAdmin` calls have no options | Each takes `CallOptions` | Deadline and cancel like every other call. |
| `AddMachine` | `target` (an ssh address) or `via` (a command that carries the connection), exactly one; `name`, `session`, `temporary` optional | The core refuses both or none, so the library refuses it before sending. A request that is not usable is `Protocol` with `ActionRequired::InvalidInput`. |
| `ExecReply` | exit `code` or `signal`, `stdout` and `stderr` as bytes (base64 on the wire), `truncated`, `timed_out`, `elapsed` | Output is bytes, not text; a program that runs too long is a result. The default wait of the call is the program's limit plus 3 s. |

Rules that hold for all of them:

- A machine other than the one the core runs on is named by its persistent id in the `on` parameter (the core takes a
  name or an id); the core's own machine leaves it out. A terminal call needs no `on`: its address already says where
  it lives.
- A method the core does not list is `Unsupported` before any call is sent (`Connection::has_method`).
- Writes (`doc.set`, `machine.*`, `terminal.run`, `terminal.kill`, `terminal.label`, `terminal.put`, `machine.exec`)
  are never retried; a lost answer is `OutcomeUnknown`. A version that is no longer current is `Conflict`.
- Defaults: add 90 s, connect 90 s, exec the program's limit plus 3 s; the other calls use the connection's call
  timeout (`Limits::call_timeout`).
- A file put is checked before it is sent: a name that is empty or has a `/` is `InvalidInput`, and a file over
  `Limits::upload_bytes` (8 MiB by default, which is also the core's own limit) is `LimitExceeded` and never fills
  the writer queue. Bigger files need the core's chunked methods, which are not part of version 1.
- `terminal.run` takes its optional keys only when set (an empty program list is the machine's own shell and sends
  no `argv`); a later label with the same key wins; an empty label value removes the label on the core.

Tests: `tests/herdr_services.rs` (12 tests, exact parameters against a fake core), the named documents in
`tests/herdr_watch.rs`, and the base64 unit tests in `src/herdr/base64.rs`. A live check on an isolated herdr-core
is part of M2e.

**Strict reading of replies (2026-12-07, after the boundary tests of `tests/herdr_boundaries.rs`).** A reply is read
by the schema of the core's `hc.openrpc.json`, and a field the schema requires is never replaced by a default:

| Where | Rule | Why |
|---|---|---|
| Envelope (`check_envelope` in `src/herdr/connection.rs`) | `jsonrpc` must be the string `2.0`, and exactly one of `result` and `error` must be present; a present `null` result is valid. Anything else is `Protocol`, or `OutcomeUnknown` when the call was a write. | A matching id alone must not turn a damaged message into a successful `null`, nor a contradictory one into an ordinary refusal. A write whose reply cannot be read may have been applied, like a lost one. |
| Documents (`parse_document` in `src/herdr/services.rs`, used by `Documents::get`, the layout read and the named documents of the watch) | `version` must be an unsigned integer and `value` must be present (`null` is a deleted document and keeps its version). Otherwise `Protocol` for the call; the watch lists no document and marks the source stale. | Version 0 means "never written": a missing version taken as 0 would let a later compare-and-set overwrite a real document, and a missing value must not read as a deletion. |
| Program output (`exec`) | `stdout` and `stderr` must be base64 strings; `truncated` and `timed_out` must be booleans and `ms` an unsigned integer. | A default would hide a cut output or a program that ran out of time. |
| Attach size (`Connection::attach`) | A grid with no columns or no rows is refused with `InvalidInput` before anything is sent, in both modes. | The same rule as `AttachmentHandle::resize`; the core's schema allows 0 but a zero grid cannot be drawn. |
| Sending after the end (`ChannelHandle::send_*`) | An empty input, paste or automatic reply is `Closed` once the channel is over, like a non-empty one; it is not counted as queued. | An empty send had nothing to write and so reported success for a stream that no longer exists. |

Tests: `tests/herdr_boundaries.rs` (19 tests on socket-pair fixtures; it never starts a core) and
`a_damaged_document_reply_is_a_failed_read` in `tests/herdr_watch.rs`. The fake core of `tests/herdr_watch.rs` now
answers the layout document with a version, as the real one always does.

### 9.2 Tests that move

About 40 tests exist in `dogr-hc` today. Generic framing, world projection, watch, event and machine-error tests move
with the code and become fixtures. The live tests use private pieces (the desktop's terminal screen type and Dogr's
own documents), so they are split first: the connection parts move, the rest stay. Tests of command execution, git,
worktrees, agent detection, finding the core binary, install, update, SSH-config parsing, the document merge and the
outbox stay in the desktop.

### 9.3 What the desktop must do for itself

Not library work, but a gate for M2:

- The desktop keys machines by display name (empty for its own computer) and panes by their full address in its own
  saved file, decides "remote" by looking for a `/` in an address, and removes a machine's panes by a name prefix.
  Each of these moves to `ScopedMachineId` and `Machine.origin`, with a one-time migration of the saved file
  (a name that no longer resolves is kept, not guessed).
- It keeps agent names and icons, urgency, agent dots, "finished but unseen" memory, notification timing, the owner
  rules of floating windows, groups, git and worktree lines and empty parent cards.

Licensing: the connection code originates from herdr-app (Apache-2.0). It keeps its headers and gets an entry in
this repository's `NOTICE` with the source path and the upstream commit; the `DOGR:` change marks stay. Code from
rexy (MIT) may be adapted with its notice. Nothing is copied from rex-linux (no license).

## 10. Backend facts used by this design

| Fact | Backend | Status | Source |
|---|---|---|---|
| Plain mode is JSON-RPC 2.0, one message per line; framed mode (`hello {framed:true}`) is required for `terminal.attach` and uploads. The same protocol runs on the socket and through `hc connect`. | herdr-core | verified | `schema/README.md` |
| Frame header: channel `u32` LE, kind `u8`, length `u32` LE; payload at most 16 MiB; kinds DATA 0, CREDIT 1, CLOSE 2, RESIZE 3, FOCUS 4, FACTS 5, AUTOMATIC_INPUT 6. | herdr-core | verified | same, and `dogr-hc/src/hc.rs` |
| 256 KiB initial credit; more than 4 MiB behind gives a fresh repaint. `automatic_input` and `resize_notifications` need confirmation in both the hello and the attach reply. | herdr-core | verified | same |
| `hc schema` prints OpenRPC; the schema is compatibility-tested; the API only grows within a generation. | herdr-core | verified | same |
| Endpoint rules and connect-or-start with a lock file. | herdr-core | verified | `docs/security.md`, client source |
| The server publishes its own protocol text (`GET /llms.txt`) and every method with JSON Schemas (`GET /api/help`); it speaks revisions 0 to 31 and translates for older clients. Checked on Rex Server 1.0.1 (build 2275) on 2026-12-08: it described revision 31; this document had been written against revision 19. A control response carries its result under `payload`. | Rex | verified live | `docs/rex-live-research.md` |
| Control socket: `GET /api/control`, subprotocol `rex.control.v1`, one JSON message per text message. **A binary message closes the connection (1003); text that is not valid UTF-8 closes it (1007).** | Rex | verified | API reference, "When the Server Closes the Connection" |
| Data socket: `data.connect` returns a single-use ticket (60 s); `GET /api/data`; HELLO 17 bytes, WELCOME 32 bytes, REJECT 2 bytes, RESUME 25 bytes; then one Ghostty snapshot followed by output with APC messages; close codes 1000, 1001, 1008, 1011, 1013, 4000. | Rex | verified | same |
| `com.superlogical.terminal.write` takes `data` as a string that may hold escape sequences; no other method takes raw bytes: `block.event` takes `{type, payload}` (key, paste, mouse, wheel, focus), `client.key` takes keys. The published schemas of all 82 control methods and the terminal's 20 block methods hold no base64, binary or byte-array field, and the data socket carries bytes from the server to the client only. | Rex | verified live (schemas read from the running server) | `docs/rex-live-research.md`; Q9 |
| Ordered methods on one connection: `block.event`, `client.key`, `client.action` and a list of focus and layout methods. Every block method, such as `terminal.write`, is not ordered with them or with each other. | Rex | verified | API reference, "Order of Requests" |
| Events carry a `seq`; `session.view` carries a `revision` and describes structure only; ids are never reused. After a control reconnect the sequence restarts and a fresh read is required. | Rex | verified | same |
| Terminal block methods include `process`, `pwd`, `ports`, `program_status`, `list_dir`, `upload_begin`, `download_begin`; there is no generic command execution. | Rex | verified | Lua reference |
| `rex server run` documents `--listen`, `--state-dir` and `--config`; `server.version` returns the server's version. | Rex | verified | CLI reference, API reference |
| Rex for macOS and iOS and the Linux, FreeBSD and Windows servers are available to everyone; Rex is closed source; Rex for Windows is alpha. Availability is not a statement about price or license. | Rex | verified | "Installation" page |
| `rexy` (MIT) may be adapted with attribution; `rex-linux` has no license and must not be copied. | Rex clients | verified for rexy's README; the licence files were not re-read | the two repositories |
| An isolated Rex instance (own socket, state and configuration) behaves as isolated in practice: `rex server run --listen unix://PATH --state-dir DIR --config FILE --no-fs` with `HOME`, `XDG_*`, `REX_RUNTIME_DIR` set to scratch folders and `REX_AUTOSTART=0`. Nothing appeared outside the scratch folder. | Rex | verified live (2026-12-08) | `docs/rex-live-research.md`; Q5 |
| The server answers a program's terminal queries itself, with no client attached: DA1, DA2, XTVERSION, DSR 5 and 6, OSC 4, DECRQM, kitty keyboard and kitty graphics queries, XTWINOPS 14, 16 and 18, DECRQSS. OSC 10, 11 and 12 get an answer only after `terminal.set_theme`. | Rex | verified live | Q11, Q13 |
| `server.status` reports `instance_id` (new at every start) and `host_id` (the same across restarts with the same state directory, new for a new one). | Rex | verified live | Q12 |
| Real data-stream snapshots of Rex Server 1.0.1 restore with libghostty-vt 1.0.2 (`ghostty_snapshot_decoder_*`): alternate screen, 300 and about 96000 history rows, wide and styled text, a parser stopped inside a CSI, UTF-8, OSC or kitty command (the server includes the continuation), and a still kitty image (pixels arrive after READY). The end found by walking records (CRC-32C checked) equals the decoder's `SOURCE_OFFSET` on all ten real snapshots. The snapshot is followed at once by the first `resize` message, and snapshot plus live output joined without a gap or repeat. Rex keeps a bounded scrollback, so a snapshot was at most about 16 MB (observed, not documented). A wrong version, a wrong magic, a cut snapshot and 750 randomly damaged snapshots were refused or harmless, with no crash. Not covered: another Rex version, animated or large images. | Rex | verified live | `docs/rex-live-research.md` section 3; Q3 |
| `session.own_block` (`take`: owner at once; `request`: owner only when nobody is, otherwise waits in line) and `session.disown_block`; a block made by `session.create` has no owner; the owner leaving or closing its connection frees the block; `block_owner_changed` is an event of the session. A change of owner alone sends no APC `resize` message. | Rex | verified live (2026-12-08) | `tests/rex_live.rs`; section 6.4 |
| A single `ssh -L` forward of the server socket serves both the control and the data connections. | Rex | verified live (2026-12-08): the whole world, a shell that runs typed input, a resize and the size owner went through one forward and a real `sshd` | `tests/rex_ssh_live.rs`; rexy `src/ssh.rs` |
| `rex server status --json` (with `REX_AUTOSTART=0`) prints one JSON object with `endpoint` (`unix:///path`), `pid`, `instance_id`, `host_id`, `rex_version`, `api_revision` and `listeners` (each with `endpoint`, `addresses`, `transport`, `admission`, `primary`). The default socket is `$REX_RUNTIME_DIR/server.sock`. With no server it exits 1 and says `rex server is not running`, and starts nothing. | Rex | verified live (Rex 1.0.1, 2026-12-08) | `tests/rex_ssh_live.rs`; `src/rex/tunnel.rs` |
| The layout calls `session.new_split`, `session.move_block`, `session.swap_blocks`, `session.resize_pane` and `session.new_window` change the server's layout and come back through the watch as a new `Layout` in the tab; a share outside 0 to 1 and the same block twice are `bad_request`; `session.resize_pane` finds the innermost split of that direction with the first block on its first side and the second block on its second side, and refuses a pair with no such split as `bad_request`; a block moved out of the last place of a window closes the window. | Rex | verified live (2026-12-09, Rex 1.0.1): `tests/rex_live.rs[layout_edits_come_back_through_the_watch]` | Q1 |
| The host list: `hosts.list` returns `{hosts, hash}`, each host `{id (host:<uuid>), label, endpoints (ordered addresses, may be null), host_id, icon, added_from, updated_at, source}`; `hosts.put` takes `{host:{label, endpoints}}` and returns `{host, hash}`; `hosts.remove` takes `{id}`. A label is unique, case-insensitive and at most 64 characters. The server does not connect the hosts it lists. | Rex | verified live (2026-12-09, scratch Rex Server 1.0.1: add, list, remove) | `rex api describe hosts.put`, `hosts.remove`; D35 |

## 11. Command-line tool and JSON output

The tool is `dgr` (D19), in the `cli` crate (package `dogr-shell-cli`). All the commands below exist since milestone M4
(2026-12-09); the benchmark's own decisions are D26.

**Command words (D50).** Everything that talks to a backend stands behind `shell`: `dgr shell info`, `dgr shell ls`,
`dgr shell run -- ...`. The tool's own commands are `use`, `scratch`, `bench` and `version`. The tables below name the
commands of `shell` without the word `shell`, as a person says them; with `--help` every level lists its own commands.

**Output.** Standard output carries data only. On a terminal it is a table; `--json` switches to JSON, and so does a
pipe or a file, so a script always gets JSON (one line per object, indented only on a terminal). `watch` and the
benchmark commands always write JSON Lines. Progress and diagnostics go to standard error. A failure prints
`error: <kind>: <message>` on standard error (the message never repeats the text of a file or a terminal).

| Exit status | Meaning |
|---|---|
| 0 | Done. |
| 1 | A backend, connection or file error (the `<kind>` says which). |
| 2 | A wrong command line, or a request the person must change: a benchmark with no backend chosen, a running backend without `--allow-attach`, a bad grid, two runs that `compare` refuses, a terminal command with no backend chosen or a change that the safety rules refuse (the usage text or the reason is printed). |
| 3 | A terminal command that the backend cannot do (`unsupported`; section 11.1). |
| 4 | A `wait` that ran out of its time (an answer, not a failure: the envelope is `ok: true` with `reason: timeout`). |
| 5 | An `exec` whose program ran and did not end with code 0 (a code other than 0, a signal or its time limit; an answer, not a failure: the envelope is `ok: true` with the code inside, D38). |

**Where the data comes from.** After `shell`, exactly one source is chosen:

| Source | Meaning |
|---|---|
| `--stub herdr\|rex` | A built-in synthetic world; no backend is contacted. Exists today. |
| `--fixture <file>` | A world written by `world --json` (checked by `World::validate`). Exists today. |
| `--herdr[=SESSION]` | The herdr-core of this computer, found by the endpoint rules of section 8 (D51): the session is the value, else `HC_SESSION`, else `default`; its socket is `HC_SOCKET`, else the `socket` line of `config.toml`, else the runtime folder, else the state folder. The `=` is required. Nothing listening is exit status 1; the tool never starts a core. This replaced `--socket <path>` (M2f, removed 2026-12-10): a path is now given as `HC_SOCKET=<path>`. |
| `--rex[=ADDRESS]` | A Rex server. With no value, the server of this computer, asked of the `rex` program (D51). With a value: `unix:///path`, an absolute path, or `ssh://[user@]host[:port]`. The ssh form opens the tunnel of section 8 (`rex::open_over_ssh`) and closes it when the command ends; `--ssh-config` and `--ssh-identity` pass `-F` and `-i` to the system `ssh`. Both live sources go through one small trait in `cli/src/live.rs` (`Live`), so no command needs to know which adapter it holds. |
| `-c NAME` (`--conn NAME`) | A connection saved by `dgr use`, for this one command (D51). It beats `DGR_BACKEND`, which beats the current connection. |

When no source option is given, a command takes the connection named by `DGR_BACKEND` (`-c NAME` is the same choice made for one command and wins), then the one `dgr use` made
current (D30, section 11.1). With none of these it ends with exit status 2 and a sentence that names the ways to choose
one (D50: until 2026-12-10 the showing commands fell back to the herdr stub, which made invented machines look like the
person's own). Sample data is one option away: `--stub herdr|rex` or `--fixture`. The terminal commands have no stub: a
stub has no terminals, so with `--stub` they end with exit status 2 as before.

**Safety (D21).** `info`, `world`, `watch`, `ls` and `get` only read, so they may be pointed at a running session. `bench run`
attaches to terminals, resizes and writes: it creates its own isolated instance and refuses another address unless
`--allow-attach` is given with an explicit `--herdr`, `--rex` or `-c`. The terminal commands that change something (`run`,
`kill`, `rm`, `label`, `keep`, `send`, `keys`, `interrupt`) follow D30 (6) instead: a saved connection must allow changes,
and only a terminal this tool made is touched unless `--force` is given. No command ever starts, stops or restarts an
instance that it did not create; `dgr scratch` manages only the instances it made itself (D31).

| Command | Output |
|---|---|
| `info` | One JSON object: `BackendInfo`. |
| `world` | One JSON object: `World`. Contains the user's own names, folders and titles; `--redact` replaces them with stable placeholders so the output can be shared. |
| `watch` | JSON Lines, one `World` per change (also with `--redact`). |
| `bench run <scenario>` | JSON Lines: the `sample` records of one series, then its `summary` (a series that cannot be measured on this backend is one `skipped` record with the reason). Every line is flushed when written, so a cut-off run keeps what it measured. Starts a scratch instance of `--backend herdr` or `rex`; `--herdr` or `--rex` with `--allow-attach` runs on an instance that is already there. `--samples`, `--warmup`, `--history N[,N...]` (one fresh terminal per size), `--panes N[,N...]` (`scale` only: the counts of attached terminals, 1 to 64, default 1, 8 and 32), `--grid COLSxROWS` (default 100x30). |
| `bench compare <a.jsonl> <b.jsonl>` | A table (or, piped or with `--json`, one `dogr-shell.compare/1` object) with p50, p95, p99 of both runs and the ratio of the medians. It refuses (exit status 2) when a series both runs have was measured with another grid, credit policy, probe protocol, transport or unit, unless `--force` is given; then the differences are listed as warnings. Hop counts, processors and backend versions that differ are always warnings. `--across-transport` accepts a difference of transport and hops only (the same backend over a socket and over `ssh`, D48) and lists it as a warning; a different grid, credit policy, probe protocol or unit is still refused. |
| `ls`, `get`, `run`, `kill`, `rm`, `label`, `keep`, `send`, `keys`, `interrupt` | One envelope per command, `{"schema":"dogr-shell.cmd/1","backend":{...},"command","ok","result"}` (section 11.1); on a terminal, `ls` and `get` are tables, `run` prints the new terminal's address and the others print `done`. |
| `machine ls`, `file read`, `doc get` | The same envelope (`machine_ls`, `file_read`, `doc_get`; D34). On a terminal: one line per machine, the lines of the file as they are, the document's version and its value. `machine ls` works on both backends (on Rex it is the server's host list: address-book entries with their endpoints and no link state, D35); `file read` and `doc get` are herdr-core only, and Rex ends them with exit status 3. `--redact` hides the machine list and refuses the other two. |
| `machine add`, `machine rm`, `machine connect`, `machine rename` | The same envelope (`machine_add`, `machine_connect` and `machine_rename` carry the machine as the backend has it, `machine_rm` an empty result; D36, D37). On a terminal: the machine as one line, or `done`. `machine add` takes `--ssh` or `--via` on herdr-core and `--endpoint` on Rex and refuses the other's fields with exit status 2; `machine rm`, `connect` and `rename NAME` take an id or a name, only for a machine this tool added unless `--force`; `connect` is herdr-core only; `rename` works on both (on Rex it puts the host back with every field it had). |
| `exec` | The same envelope (`exec` carries `code`, `signal`, `stdout`, `stderr`, the exact bytes as `stdout_base64` and `stderr_base64` only when the text lost something, `truncated`, `timed_out` and `elapsed_ms`; D38). On a terminal the exact bytes of the program's output go to standard output, its error bytes to standard error and a `note:` line says how it ended when that was not a plain success; piped, the JSON envelope. `--on MACHINE`, `--cwd`, `--env NAME=VALUE`, `--timeout SECONDS`, `--stdin`, and `--line TEXT` or `-- PROGRAM ARGS...`. A program that ran and did not end with code 0 is exit status 5; `--redact` is refused; herdr-core only. |
| `use` | The saved connection or the list of them (`--list`); the file holds the backend kind and the address, never a password or a key. Takes the address options itself (`--herdr`, `--rex`, `--ssh-config`, `--ssh-identity`); it keeps a herdr-core by session name and a Rex server by address (D51). |
| `version` | One JSON object `{"tool", "library", "tested"}` (D50): the tool's and the library's version and, for each backend, the version and protocol this release was tested with. No backend is contacted. `shell info` of a running backend adds the same information as `tested` with the `relation` of the running version to it. |
| `scratch start`, `list`, `stop` | One JSON object, schema `dgr.scratch/1` (D31). |
| `probe <mode>` | Hidden from `--help`. The program that runs inside the terminal under test (section 12.1); not for people. |

Benchmark records share one envelope so results from different backends compare directly. A `sample` (as written by
`dgr bench run`, one line each):

```json
{
  "schema": "dogr-shell.bench/1",
  "type": "sample",
  "run_id": "20261209T021914Z-ef26",
  "scenario": "first_byte",
  "metric": "first_byte",
  "config": { "history_lines": 0, "grid": "100x30", "credit_policy": "on_take", "hops": 0, "probe": "dgr-probe/1", "settle_ms": 100 },
  "backend": { "kind": "rex", "version": "1.0.1", "revision": 31 },
  "transport": "unix-socket",
  "snapshot_version": 1,
  "env": { "os": "macos", "arch": "aarch64", "cpu": "Apple M3" },
  "index": 0,
  "unit": "us",
  "value": 855,
  "warmup": true,
  "censored": false,
  "outcome": "ok",
  "loss": { "sent": 0, "received": 0, "inputs_rejected": 0, "input_failed": 0, "ended_early": 0 },
  "extra": { "first_item": "restore", "first_item_bytes": 1478 }
}
```

| Field | Meaning |
|---|---|
| `scenario`, `metric` | A scenario can have more than one series: `resize_settle` has `resize_item` and `size_output`. |
| `config` | Everything that changes the result and must match for a comparison: the history the terminal has and the attachments ask for, the grid as `COLSxROWS`, when credit goes back (`on_take`: when the caller takes an item from the stream), the processes between the library and the backend, the probe protocol and the quiet time the harness waits after a first paint. |
| `transport` | `unix-socket` or `ssh-forward`. |
| `value`, `unit` | `us` (microseconds, never 0) or `bytes`. `null` when nothing was measured. |
| `outcome` | `ok`, `timeout`, `ended`, `refused:<reason>`, `wrong:<what>` (the input arrived changed, D44) or `missing:<reason>`. Only `ok` counts toward percentiles; `timeout` is a censored sample and stays in the file. |
| `loss` | What was sent and received for this sample and what was rejected, failed or cut short. Present in every sample and added up in the summary. |
| `extra` | Facts that belong to one scenario (the kind and size of the first item, the walk time of a snapshot, `attach_conflicts` and `attach_conflict_wait_us` when attaching was refused first, see D26; `at_return` on the `_visible` samples of `world_latency`, see D43; `bytes_sent`, `bytes_received`, `first_diff` and `extra_bytes` of `input_integrity`, see D44; the counts and `first_record`, `last_record`, `first_break`, `last_break` of `flood`, see D45; `panes`, `mean_us`, `slowest_us`, `wall_us` and the busy-sample counts of `scale`, and the readings and per-terminal steps of its memory series, see D46; a series of `scale` has the terminal count in its name). |

A `summary` has the same envelope and, instead of `index` and `value`: `count`, `warmup`, `censored`, `refused`,
`wrong`, `failed`, `loss` (summed), `attach_conflicts`, `min`, `p50`, `p95`, `p99`, `max` (nearest rank, warm-up leaves out). A
series that cannot be measured on a backend is one `skipped` record with a `reason` and no numbers. The `schema` string
is bumped when a field changes meaning. **Benchmark records never contain terminal text, paths, host names or user
names**; probe programs print generated data. This guarantee covers `sample`, `summary` and `skipped` records and log
lines, not `world` and `watch`, which show the user's own data on purpose.

`bench compare` reads only `summary` records and matches them by scenario, metric and history size.

### 11.1 Terminal commands (D30; phases 1 and 2, `layout` and the read-only commands of phase 3 are built, the commands of phase 3 that change something are a plan)

The text up to **As built (phase 1)** is the plan of 2026-12-09. Phase 1 is built; the as-built list at the end of this
section says where the code differs from the plan, and it wins where the two disagree.

**Choosing the backend.** `dgr use <name> [source options] [--write]` saves a named connection; `dgr use` alone shows the
current one, `dgr use --list` all of them, `dgr use --forget <name>` removes one. The file holds the backend kind and the
address only (a socket path, a Rex address, the `ssh` option files), never a password or a key. Every result carries the
backend in its envelope, so a script can tell which one answered even when the choice came from the saved file.

**Phases.** Each phase ends with the same command sequence run on a scratch herdr-core and a scratch Rex.

| Phase | Commands | herdr-core method (`hc`) | Rex (the `rex` program) | Library call |
|---|---|---|---|---|
| 1 | `ls`, `get` | `terminal.list`, `terminal.get` | `ls` (`session.list`, `session.view`, `session.list_blocks`) | the watch's world |
| 1 | `run` | `terminal.run` | `new`, `run` (`session.create`) | `Live::start`, `TerminalAdmin::run` |
| 1 | `kill`, `rm` | `terminal.kill`, `terminal.rm` | `kill` (`session.destroy`, `block.close`) | `Live::stop`, `RexLive::close_block` |
| 1 | `label`, `keep` | `terminal.label`, `terminal.keep` | no counterpart: `unsupported` | `TerminalAdmin::set_labels` |
| 1 | `send`, `keys`, `interrupt` | `terminal.send`, `terminal.keys`, `terminal.interrupt` | `send`, `send-key` (`com.superlogical.terminal.write`, `client.key`) | a new small trait; UTF-8 text only on Rex (D11) |
| 2 | `read`, `wait` | `terminal.read`, `terminal.wait` | `format` (and `blob_read` for a long text), `program_status` asked every 250 ms (D32) | the `Terminals` methods `read` and `wait` |
| 3b (built, D34) | `machine ls`, `file read`, `doc get` | `machine.list`, `file.read`, `doc.get` | `machine ls`: `hosts.list`, the server first (D35); `file read`, `doc get`: no counterpart (no file read call, no documents): `unsupported` | `Terminals::machines`, `Terminals::read_file`, `Terminals::document`, which call `Connection::list`, `FileAccess::read_text` and `Documents::get` |
| 3c-1 (built, D36) | `machine add`, `rm`, `connect` | `machine.add`, `machine.rm`, `machine.connect` | `hosts.put` and `hosts.remove` (the host list; no id on an add); `connect`: no counterpart (a client dials by itself): `unsupported` | `Terminals::machine_add`, `machine_rm`, `machine_connect`, which call `MachineAdmin` on herdr-core and the host list calls on Rex |
| 3c-2a (built, D37) | `machine rename` | `machine.rename` | `hosts.put` with the id and every field of the host | `Terminals::machine_rename`, which calls `MachineAdmin::rename` on herdr-core and the host list calls on Rex |
| 3c-2b (built, D38) | `exec` | `machine.exec` | no counterpart: `unsupported` | `Terminals::exec`, which calls `MachineExec::exec_with` on herdr-core |
| 3c-3a (built, D39) | `doc set` | `doc.set` | no counterpart: `unsupported` | `Terminals::document_set`, which calls `Documents::compare_set` on herdr-core |
| 3c-3b (built, D40, D41 and D42) | `put`, `file write`, `file edit` | `terminal.put`, `file.write`, `file.edit` | no counterpart: `unsupported` | `FileTransfer` (`put`), `FileAccess::edit_text` (`file edit`), `FileAccess::write_file` (`file write`) |
| 3a (built, D33) | `layout split`, `move`, `swap`, `resize`, `new-window` | no counterpart (a client document): `unsupported` | `session.new_split`, `session.move_block`, `session.swap_blocks`, `session.resize_pane`, `session.new_window` | `Terminals::layout`, which calls the Rex layout calls of D29 |

**One set of types (D30 (5)).** The phase 1 and 2 commands are methods of one library trait, `Terminals`, and variants
of two enums. The `Command` name is the variant's serde name (snake case), so `"command":"run"` in the JSON is
`Command::Run`. The parameters and answers are the model types that already serialize (`Pane`, `Size`, `Error`), plus
the ones that get serde for this: `Terminal`, `StartOptions`.

| Method of `Terminals` | `Command` variant | `Reply` variant | Needs (plan) |
|---|---|---|---|
| `ls(&self, call)` | `Ls` | `Ls(Vec<TerminalEntry>)` | nothing (the watch's world) |
| `get(&self, &Terminal, call)` | `Get(Terminal)` | `Get(TerminalEntry)` | nothing |
| `run(&self, &StartOptions, call)` | `Run(StartOptions)` | `Run(Terminal)` | `TerminalAdmin` |
| `kill`, `rm` | `Kill(Terminal)`, `Rm(Terminal)` | `Done` | `TerminalAdmin` |
| `label`, `keep` | `Label{terminal, labels}`, `Keep{terminal, on}` | `Done` | a capability for labels, to be named in phase 1: Rex has none |
| `send`, `keys`, `interrupt` | `Send{terminal, text, submit}`, `Keys{terminal, keys}`, `Interrupt(Terminal)` | `Done` | `TerminalAttach`; `Send` of bytes that are not UTF-8 needs `BinaryInput` (D11) |
| `read(&self, &Terminal, ReadScope, call)`, `wait(&self, &Terminal, &WaitSpec, call)` | `Read{terminal, scope}`, `Wait{terminal, spec}` | `Read(ReadOutput)`, `Wait(WaitOutcome)` | `terminal.read`, `terminal.wait` / `format`, `program_status` (D32) |
| `layout(&self, &LayoutAction, call)` | `Layout{action}` | `Layout(LayoutResult)` | Rex layout calls (D29, D33); herdr-core: unsupported |

The parts of the shape that matter:

- The trait's methods are the truth and carry the documentation. `Terminals::execute(Command)` is a provided method:
  one exhaustive `match`, one method call per variant. `Command`, `Reply` and the envelope are `#[non_exhaustive]`, so
  a later backend or command breaks no caller outside the crate (which is why the dispatch lives in the library and
  not in the CLI crate).
- `Terminals::supports(CommandName) -> bool` says what a connection can do (as built; the plan had one static
  `Command::required()` table, but what a backend can do is known only from the connection: a Rex has no labels). The
  list that `dgr info` prints comes from it. A command that is not supported fails with `Unsupported` before anything is
  sent.
- The envelope is `Envelope { schema, backend, command, ok, result | error }` as a Rust type; `error` is the library's
  own `Error` (kind, message, backend code), so a Rust caller and a script read the same fields. The tests: every
  `Command` and `Reply` variant survives serialize then deserialize unchanged, and golden JSON files (as the model
  already has) pin the text.
- Only the command line has an exit status, a table view and `--redact`; none of them is in the enums.
- A command that streams (a later `events`) returns an iterator of `Reply` values, and the CLI prints one envelope per
  line. `wait`, as built, is one call and one answer (D32).
- `Terminals` extends `Live` (D28; as built, the plan moved `start` and `stop` into `Terminals`). `start` and `stop`
  stay on `Live`, and `Terminals::run` calls `Live::start`, so there is one way to start a terminal, which the benchmark
  and the desktop already use.
- `Terminal` gets a text form (`Display` and `FromStr`) for the command line, and `serde` for the JSON; the two convert
  into each other without loss (Q18).

**Output.** The envelope of D30 for every command. `ls` and `get` put the unified model in `result` (terminal address,
labels, status, size); the address is the one that every other command accepts back (Q18). `--redact` and `--json` work
as in section 11. Exit status: 0 done, 1 a backend, connection or file error, 2 a wrong command line or a request the
person must change, 3 the backend cannot do it (`unsupported`), 4 a `wait` that reached its limit (an answer, not a failure: the envelope
is `ok: true` with `reason: timeout`), 5 an `exec` whose program did not end with code 0 (also an answer: `ok: true`, the code is inside, D38). `dgr info` gains the list of commands that the connection
supports (`supports()`), so a script asks before it calls.

**Safety.** D21 stays: the commands that only read may be pointed at a running session. The new ones change things, so
a saved connection is read-only until it is saved with `--write`; a command that changes a terminal refuses one this tool
did not make (the tool records what it made) unless `--force` is given; and `dgr scratch start herdr|rex` makes a scratch
instance that lasts until `dgr scratch stop`, as the benchmark's helper does for one run (Q15; built, D31). No command starts, stops
or restarts an instance that it did not create.

**Adding a backend later.** Implement `Terminals` (and the traits of the phase 3 commands that apply), fill the column
of the table above (a missing counterpart is `unsupported`), and pass the tests the two existing backends have: a
fake-server test that runs every command through `execute` (`commands_herdr`, `commands_rex`) and a live one on a scratch
instance (`commands_herdr_live`, `commands_rex_live`). There is no shared conformance test yet, and the command table in
`README.md` is written by hand.

**As built (phase 1, 2026-12-09).** Phase 1 is on the branch `terminal-commands`: the library module `commands`
(`Terminals`, `Command`, `CommandName`, `Reply`, `TerminalEntry`, `Envelope`, `Key`), `herdr/terminals.rs` and
`rex/terminals.rs`, and in the `cli` crate `term.rs` (choosing, the safety check, exit statuses), `saved.rs` (`dgr use`,
`connections.json`, `made.json`) and `scratch.rs` (D31). Where the code differs from the plan above:

| Plan | As built | Why |
|---|---|---|
| `start` and `stop` move from `Live` into `Terminals` | `Terminals: Live`; `run` calls `Live::start`; `kill` is a `Terminals` method | One route for the benchmark, the desktop and the commands, and no caller had to change. |
| `Command::required()` is the one table | `Terminals::supports(CommandName)`; Rex answers `false` for `label`, `keep` and `interrupt` | What a backend can do is known from the connection, not from a static table. |
| `Ls` and `Get` answer with `Pane` | `TerminalEntry { address, text, pane }`: the typed address, its text form and the unified pane | A script needs an address it can pass back (Q18); the pane alone has none. |
| `Send { terminal, text }` | `Send { terminal, text, submit }`; `--no-enter` is `submit: false`, which herdr-core cannot do | `terminal.send` of herdr-core always presses Enter, so it answers `Unsupported`; `keys` sends single keys. |
| `rm` removes a terminal | On Rex `kill` closes the block and `rm` destroys the session, only when the session holds no terminal | A session may hold other blocks a person made; ending them would end programs nobody asked to end. |
| `info` was not on the trait | `Terminals::info()` gives the backend's kind, version and transport for the envelope | Every result names its backend (D30 (3)). |
| The tool recognises its own terminals | herdr-core terminals get the label `dgr.made`, and `made.json` (per backend address) records every terminal this tool made and when; Rex has no labels, so `made.json` alone | A reused id is not taken for ours (`a_reused_id_is_not_taken_for_ours`). |
| An envelope for every result | No envelope before a connection exists (no backend chosen, a bad name or file): plain text on standard error, exit status 2 | The envelope's `backend` field has nothing to say yet. |
| `use NAME --write` saves a source | `use NAME --write` alone turns writing on for a saved connection | A person should not have to type the address again. |
| `--redact` | Covers `ls` and `get` only | They are the only results with names, folders and titles. |
| `run` on Rex | Only the machine's shell: a program, `--cwd`, `--label` and `--keep` answer `Unsupported` (exit 3); `--size` is not sent, because a Rex terminal takes the size of the first window that attaches | The Rex terminal creator has one flavor and no verified command option. |
| Phase 1 had no scratch command | `dgr scratch start`, `list`, `stop` (D31) | The commands need a backend that is not the person's. |

Known limits: `made.json` is read, changed and written back with an atomic rename but without a lock, so two `dgr`
processes that start terminals at the same moment can lose one entry (the terminal is then refused without `--force`, never
touched by mistake); `send` and `keys` on herdr-core can take about three seconds, because the core holds the text back
until the terminal has been quiet that long (the default deadline of these commands is 30 seconds); phase 3 was not built at that time.

**As built (phase 2, 2026-12-09).** `read` and `wait` are on the branch `terminal-commands` as the library module
`commands/read.rs` and `commands/wait.rs` (`ReadScope`, `ReadOutput`, `ReadKind`, `WaitSpec`, `WaitReason`,
`WaitOutcome`), the two methods of `Terminals`, the two `Command` and `Reply` variants, their parts of `herdr/terminals.rs`
and `rex/terminals.rs`, and `dgr read` and `dgr wait` in the `cli` crate. D32 has the decisions. Where it differs from the
plan:

| Plan | As built | Why |
|---|---|---|
| `read` and `wait` need Rex server methods that were not read (Q17) | `read` uses `format` and `blob_read`, `wait` polls `program_status` | The methods were read in a scratch Rex; no server call waits on Rex (section 5.4). |
| `wait` returns an iterator of replies, one envelope per line | One call, one answer | A wait ends once; a script needs one result. A later `events` command is the stream. |
| One `read` for both backends | `read` with `--lines N` (herdr-core) or `--all` (Rex); the other's way is `Unsupported` | The owner chose to show the difference (D32 (1)). |
| Exit statuses 0 to 3 | Status 4 for a `wait` that ran out of time | A limit is an answer; a script must tell it from a refusal and a failure. |
| A wait could be forever | `--timeout` is 180 seconds by default and at most one day | A script that never ends is a bug in the script; the limit makes it visible. |

Known limits are in the last column of D32. The commands honour D30 (6): `read` and `wait` only look, so a saved
connection that is read-only and a terminal that this tool did not make can both be read and waited for.

**As built (phase 3a, 2026-12-09).** `layout` is on the branch `terminal-commands` as the library module
`commands/layout.rs` (`LayoutAction`, `LayoutPlacement`, `LayoutSide`, `LayoutResult`), the method `Terminals::layout`
(by default `Unsupported`; herdr-core keeps it so, and Rex implements it in `rex/terminals.rs`), the command and reply
variants, and `dgr layout` in the `cli` crate. D33 has the decisions. Where it differs from the plan:

| Plan | As built | Why |
|---|---|---|
| Five commands, `layout split`, `move`, `swap`, `resize`, `new-window` | The same five subcommands, one command name (`layout`) in the library | The list of commands, `info` and the envelope keep their shape (D33 (1)). |
| herdr-core: `unsupported` | `supports(Layout)` is false there, so `dgr info` does not list it, and nothing is sent | A command the backend cannot do is known before it is tried. |
| No rule for several terminals | Every terminal an action names must be ours; terminals of two sessions on Rex are refused before any call | A swap or a move changes both terminals (D33 (3), (4)). |
| The safety check came first | The support check comes first, for every command | A command that cannot work must not ask for `--force` (D33 (5)). |
| A split starts a terminal that `made.json` does not know | The terminal a split or a new window starts is recorded as made | The next command may use it without `--force`. |

Known limits are in the last column of D33. The commands that change the arrangement are the only ones in the tool
that change what a person looking at the window sees at once, so they are the ones to try on a scratch instance first.

**As built (phase 3b, read-only part, 2026-12-09).** `machine ls`, `file read` and `doc get` are on the branch `terminal-commands` as the
library module `commands/machine.rs` (`MachineEntry`), the three `Terminals` methods `machines`, `read_file` and `document` (by default
`Unsupported`; herdr-core implements them in `herdr/terminals.rs`, Rex keeps the default), three command and reply variants
(`MachineLs`, `FileRead`, `DocGet`), and the verbs `machine`, `file` and `doc` in the `cli` crate. D34 has the decisions. Where it
differs from the plan:

| Plan | As built | Why |
|---|---|---|
| One row for `machine`, `exec`, `file`, `put`, `doc` | Only the three that read, as three command names | The owner chose read-only first; the others change a person's machines, files and documents (D34). |
| `machine ls` shows the machines of the world | A `MachineEntry` list with no terminals | A list made by `machine.list` has no workspaces, and an empty list of them would read as "no terminals there" (D34 (1)). |
| A machine is named by id | By name or id, the core resolves it | The core accepts both and answers `machine_unknown` when it is wrong (D34 (2)). |
| A file that is not text is a failure | `Protocol` with `InvalidInput`, exit status 2 | The person can change it by naming another file; a NUL byte alone is still text to the core (D34 (3)). |
| `--redact` applies to every output | The machine list is redacted; `file read` and `doc get` are refused | Their text is the person's own words (D34 (6)). |

Known limits are in the last column of D34.

**Correction (D35, 2026-12-09).** The first build of phase 3b ended `machine ls` on Rex with exit status 3. That rested on a wrong reading of Q2 ("Rex has no machine registry"): Rex has a host list. `machine ls` now works on Rex too. The library's `MachineEntry` gained `endpoints` and an optional `link`, `Origin` gained `AddressBook`, and the Rex adapter gained `src/rex/hosts.rs`. `file read` and `doc get` are unchanged.

**As built (phase 3c-1, 2026-12-10).** `machine add`, `machine rm` and `machine connect` are on the branch `terminal-commands`. The library has the
request `MachineAdd` and the lookup `find_machine` (`commands/machine.rs`), the three `Terminals` methods `machine_add`, `machine_rm` and
`machine_connect` (by default `Unsupported`; herdr-core implements all three in `herdr/terminals.rs`, Rex the first two in `rex/terminals.rs`
over `hosts.put` and `hosts.remove` in `rex/hosts.rs`), three command and reply variants and command names, and the verbs `machine add`,
`machine rm` and `machine connect` in the `cli` crate; `made.json` also keeps the machines the tool added (`Made::machines`). D36 has the decisions. Where it
differs from the plan:

| Plan | As built | Why |
|---|---|---|
| `machine add`, `rm`, `connect`, `rename` in one step | The first three; `rename` waits with the rest of 3c-2 | The library has no `machine.rename` call yet, and a rename needs the id of an existing host on Rex (D36 limits). |
| No counterpart on Rex: `unsupported` | `add` and `rm` work on Rex (the host list); only `connect` is `unsupported` | D35 found that Rex has a host list, so a Rex host can be added and removed (D36 (4)). |
| A machine is named by the core (D34 (2)) | The library finds it in the list, an id before a name, on both backends | Rex has no call that takes a label, and one rule is the only one both can follow (D36 (5)). |
| A change is allowed for what the tool made (D30 (6)) | The same, with the machines the tool added kept for 180 days | A machine lives longer than a terminal (D36 (7)). |

Known limits are in the last column of D36.

**As built (phase 3c-2a, 2026-12-10).** `machine rename` is on the branch `terminal-commands`. The library has `MachineAdmin::rename` (herdr-core, over `machine.rename`), the `Terminals::machine_rename` method (by default `Unsupported`; herdr-core in `herdr/terminals.rs`, Rex in `rex/terminals.rs` over `hosts::rename_params` and `hosts.put`), the variants `Command::MachineRename` and `Reply::MachineRename`, the command name `machine_rename`, and the verb `machine rename MACHINE NAME [--force]` in the `cli` crate. D37 has the decisions. Where it differs from the plan:

| Plan | As built | Why |
|---|---|---|
| `machine rename` is `unsupported` on Rex (no counterpart) | It works on Rex | Rex's `hosts.put` with the id replaces a host, so a rename is possible when every other field is sent back (D37 (4)); the earlier table row assumed a Rex host list did not exist (D35). |
| A rename needs a call that takes an id on both backends | The library finds the machine in the list and passes herdr-core its current name, Rex its id | The same rule as D36 (5). |
| The tool's record of its machines does not change on a rename | It follows the machine when the answer has another id (neither backend has done this so far) | A record that kept the old id would make the machine look foreign (D37 (6)). |

**As built (phase 3c-2b, 2026-12-10).** `exec` is on the branch `terminal-commands`. The library has `ExecRequest` and `MachineExec::exec_with` (herdr-core, over `machine.exec`, with input, variables and a folder), the `Terminals::exec` method (by default `Unsupported`; herdr-core in `herdr/terminals.rs`, Rex in `rex/terminals.rs` answers `Unsupported`), `ExecJob` and `ExecOutcome` in `commands/exec.rs`, the variants `Command::Exec` and `Reply::Exec`, the command name `exec`, `Command::deadline()`, and the verb `exec` in the `cli` crate with the exit status 5. `base64` moved from the herdr module to the crate root because the command layer needs it too. D38 has the decisions. Where it differs from the plan:

| Plan | As built | Why |
|---|---|---|
| `exec` in one step with `put`, `doc set`, `file write` and `file edit` | `exec` alone; the others are 3c-3 | `exec` needs rules the others do not (a program's output and exit code, input, a time limit, a status for a failing program); the file commands need a rule for what may be overwritten. |
| Every call uses the same fixed wait of 20 seconds | A call has its own deadline: the job's limit plus 3 seconds for `exec`, 90 seconds for `machine add` and `connect` | The fixed wait would have cut a program that runs longer and, found while building this, the dial that `machine add` and `connect` already promised to wait for (D38 (6)). |
| A program that fails is an error (exit status 1) | It is an answer with exit status 5 and `ok: true` | A script must tell "the tool failed" from "the program failed" (D38 (9)). |
| Safety is the machine's origin, as for the machine commands | Safety is the connection's write permission, as for `run` and `send` | `exec` changes no machine entry; the person names the machine, and the write flag is the rule they know (D38 (7)). |
| `--redact` hides the output | `--redact` is refused | What a program writes cannot be cleaned by name or address. |

Known limits are in the last column of D38.

**Checked (2026-12-10).** Fake-server tests (`commands_herdr` 16, `commands_rex` 18, `commands_model` 24, `herdr_services` 13) and the tool's own
(`cli_terminals` 8, `cli_scratch` 3, plus the unit tests of the `cli` library: 59) run in the normal test run (the whole workspace with all features:
429 tests, none failing). Live tests (`#[ignore]`, scratch instances only): `commands_herdr_live` (6) and `commands_rex_live` (6), `live_terminals` (6, of which two are
new: `machines_are_added_and_removed_through_the_tool_on_rex` and `machine_commands_are_refused_through_the_tool_on_herdr`; the success path of an add on
herdr-core through the tool is not run, because a machine reached through `sh -c` starts a second session that the tool's scratch instance cannot stop: that path is run against
the library in `commands_herdr_live`, which stops it). All passed. The process list of herdr-core and Rex was compared before and after, and `~/.ssh/known_hosts` and `known_hosts.old`
were read before and after the runs and did not change.

**As built (phase 3c-3a, 2026-12-10).** `doc set` is on the branch `terminal-commands`. The library has the `Terminals::document_set` method (by default `Unsupported`; herdr-core in `herdr/terminals.rs`, which calls `Documents::compare_set`; Rex in `rex/terminals.rs`, listed among the commands it lacks), `CommandName::DocSet`, `Command::DocSet` and `Reply::DocSet`. The tool has `dgr doc set NAME --version N (--value JSON | --stdin) [--on MACHINE]`, treats it as a command that changes something (a read-only saved connection refuses it, `--redact` is refused) and gives it the ordinary deadline. Where the code differs from the plan:

| Plan | As built | Why |
|---|---|---|
| `doc set` in one step with `put`, `file write` and `file edit` | `doc set` alone; the file commands are 3c-3b | A document has a version and a conflict; a file has none, and needs its own rule for what may be overwritten. |
| The version may be left out (the tool reads, then writes) | It is required, with no default | A tool that reads and then writes on its own would hide the very race that the version protects against (D39 (2)). |
| The value may be any text | It must be JSON, and `null` is refused | Plain words would be stored as a different value than the person meant, and `null` would delete the document (D39 (3), (7)). |
| A write needs a machine this tool added, as the machine commands do | It needs only the write permission of the connection | The tool changes no machine entry; the person names the machine and the write flag is the rule they know (D39 (6)). |

Known limits are in the last column of D39.

**Checked (2026-12-10, `doc set`).** Fake-server tests (`commands_herdr` 22, `commands_rex` 19, `commands_model` 27, `herdr_services` 15) and the tool's own (`cli_terminals` 13, `cli_scratch` 3, plus the unit tests of the `cli` library: 65) run in the normal test run (the whole workspace with all features: 453 tests, none failing). Live tests (`#[ignore]`, scratch instances only) passed: `commands_herdr_live` (7), `commands_rex_live` (6) and `live_terminals` (6), which now write, conflict, read back and refuse a document on a real core and through the tool, and check that Rex refuses the write. `cargo fmt`, `cargo clippy --all-targets --all-features -- -D warnings` and `git diff --check` are clean. The process list of herdr-core and Rex was the same before and after, `~/.ssh/known_hosts.old` did not change (`~/.ssh/known_hosts` was read before and after and did not change during the runs), and no scratch folder was left in `/tmp`.

**As built (phase 3c-3b, `put`, 2026-12-10).** `put` is on the branch `terminal-commands`. The library has the `Terminals::put` method (by default `Unsupported`; herdr-core in `herdr/terminals.rs`, which calls `FileTransfer::put_file`; Rex in `rex/terminals.rs`, listed among the commands it lacks), `CommandName::Put`, `Command::Put`, `Command::put`, `Reply::Put` and `FileSaved`. The tool has `dgr put TERMINAL (--file PATH | --stdin --name NAME) [--name NAME] [--force]`, treats it as a command that changes something (a read-only saved connection refuses it, a terminal that this tool did not make needs `--force`, `--redact` is refused) and gives it the longer deadline `FILE_WRITE_TIMEOUT` (60 seconds). Where the code differs from what was first assumed:

| Assumed | As built | Why |
|---|---|---|
| A put has the ordinary deadline | It has 60 seconds | A file takes longer to send than a short command, and a put that the deadline cut off may still have landed (D40 (4)). |
| Killing a terminal removes its put folder | The core removes the folder when it removes the terminal (`rm`), after the program has ended | The live test first waited after `kill` only and found the folder still there; the test now removes the terminal, retrying until the program has ended. |
| `--redact` could clean the path | `--redact` is refused | The path is a folder of the person's own machine, and no name or address in it can be told from the rest (D40 (6)). |

Known limits are in the last column of D40.

**Checked (2026-12-10, `put`).** Fake-server tests (`commands_herdr` 24, `commands_rex` 19, `commands_model` 28, `herdr_services` 15) and the tool's own (`cli_terminals` 17, `cli_scratch` 3, plus the unit tests of the `cli` library: 67) run in the normal test run (the whole workspace with all features: 462 tests, none failing). Live tests (`#[ignore]`, scratch instances only) passed, 45 in the whole workspace: `commands_herdr_live` (8), `commands_rex_live` (6) and `live_terminals` (6), which now save a file of every byte value, a second file of the same name, a piped file and an empty file on a real core and through the tool, check that the saved bytes are unchanged, that the screen of the terminal does not show the name, that a stranger needs `--force`, and that Rex refuses the command. `cargo fmt`, `cargo clippy --all-targets --all-features -- -D warnings` and `git diff --check` are clean. The process list of herdr-core, Rex and `sshd` was the same before and after, `~/.ssh/known_hosts.old` did not change, and no scratch folder of these runs was left in `/tmp`.

**As built (phase 3c-3b, `file edit`, 2026-12-10).** `file edit` is on the branch `terminal-commands`. The library has the `Terminals::edit_file` method (by default `Unsupported`; herdr-core in `herdr/terminals.rs`, which refuses a path with no start (`commands::needs_a_start`) and calls `FileAccess::edit_text`; Rex in `rex/terminals.rs`, listed among the commands it lacks), `CommandName::FileEdit`, `Command::FileEdit`, `Reply::FileEdit`, `EditFile`, `TextEdit`, and the error kind `edit_failed` mapped to `Conflict`. The tool has `dgr file edit PATH --old TEXT --new TEXT ... [--on MACHINE] [--cwd DIR]`, treats it as a command that changes something (a read-only saved connection refuses it; no terminal or machine of ours is needed, as for `exec` and `doc set`; `--redact` is refused) and gives it the deadline `FILE_WRITE_TIMEOUT`. Where the code differs from what was first assumed:

| Assumed | As built | Why |
|---|---|---|
| The tool checks that the old and new lists pair up when it builds the request | It checks it before a backend is looked for, in `run_terminal` (the request builder checks it again) | The first version of the test failed with the message of the missing backend: a line that is wrong in itself should be told so first (`term::check_edit_pairs`). |
| `FileSaved` stays with the commands | It lives in the services and is exported from both | The service call answers with it, and the services must not depend on the commands. |
| `edit_failed` is its own error kind | It is a `Conflict` with the core's words | The other write commands use `Conflict` for "what you read is not what is there" (D39), and the words say which text and how often (D41 (5)). |

Known limits are in the last column of D41.

**Checked (2026-12-10, `file edit`).** Fake-server tests (`commands_herdr` 26, `commands_rex` 19, `commands_model` 29, `herdr_services` 17) and the tool's own (`cli_terminals` 19, `cli_scratch` 3, plus the unit tests of the `cli` library: 68) run in the normal test run (the whole workspace with all features: 470 tests, none failing). Live tests (`#[ignore]`, scratch instances only) passed, 46 in the whole workspace: `commands_herdr_live` (9, the new one edits files in a scratch folder of the isolated core), `commands_rex_live` (6) and `live_terminals` (6, which now edit through the tool, check every refusal against the unchanged file, and check that a read-only saved connection refuses the edit and allows it after `--write`). `cargo fmt`, `cargo clippy --all-targets --all-features -- -D warnings` and `git diff --check` are clean. The process list of herdr-core, Rex and `sshd` was the same before and after and `~/.ssh/known_hosts.old` did not change.

**As built (phase 3c-3b, `file write`, 2026-12-10).** `file write` is on the branch `terminal-commands`. The library has the `Terminals::write_file` method (by default `Unsupported`; herdr-core in `herdr/terminals.rs`, which refuses a path with no start (`commands::needs_a_start`) and calls `FileAccess::write_file`; Rex in `rex/terminals.rs`, listed among the commands it lacks), `CommandName::FileWrite`, `Command::FileWrite`, `Command::file_write`, `Reply::FileWrite`, `WriteFile` and the action word `ActionRequired::FileExists`. The tool has `dgr file write PATH (--from FILE | --stdin) [--replace] [--on MACHINE] [--cwd DIR]`, treats it as a command that changes something (a read-only saved connection refuses it; no terminal or machine of ours is needed, as for `exec`, `doc set` and `file edit`; `--redact` is refused) and gives it the deadline `FILE_WRITE_TIMEOUT`. Where the code differs from what was first assumed:

| Assumed | As built | Why |
|---|---|---|
| The core can be told to make a file only if it is new | The library asks first, with a read of one line, and writes only on "no such file" | The core's `file.write` has no such mode and always replaces (D42 (3)). It follows that a create-only write also needs `file.read` on the core. |
| A replace onto a folder is a request to change (invalid input) | It is the core's own `io` word: `Protocol` with no action | The live run showed the core's words for a folder and for a path below a file; they are failures of the machine, not mistakes in the request (D42 (5)). |
| `--redact` could clean the path | `--redact` is refused | The path is a folder of the person's own machine, as for `put` and `file edit` (D42 (7)). |

Known limits are in the last column of D42.

**Checked (2026-12-10, `file write`).** Fake-server tests (`commands_herdr` 28, `commands_rex` 19, `commands_model` 30, `herdr_services` 20) and the tool's own (`cli_terminals` 23, `cli_scratch` 3, plus the unit tests of the `cli` library: 69) run in the normal test run (the whole workspace with all features: 481 tests, none failing). Live tests (`#[ignore]`, scratch instances only) passed, 47 in the whole workspace: `commands_herdr_live` (10, the new one writes files in a scratch folder of the isolated core), `commands_rex_live` (6) and `live_terminals` (6, which now write through the tool, check every refusal against the unchanged file, and check that a read-only saved connection refuses the write and allows it after `--write`). `cargo fmt`, `cargo clippy --all-targets --all-features -- -D warnings` and `git diff --check` are clean. The process list of herdr-core, Rex and `sshd` was the same before and after and `~/.ssh/known_hosts.old` did not change.

**Checked (2026-12-09).** Fake-server tests (`commands_herdr` 13, `commands_rex` 15, `commands_model` 21, `herdr_services` 13) and the tool's own
(`cli_terminals` 8, `cli_scratch` 3, plus the unit tests of `term`, `render`, `saved`, `instance` and `scratch`: 56) run in the normal
test run (the whole workspace with all features: 413 tests, none failing). Live tests (`#[ignore]`, scratch instances only): `commands_herdr_live` (5) and `commands_rex_live` (6) run every
command (`read`, `wait` and, on Rex, `layout` included: a text, an exit with its code on herdr-core and without one on Rex, and a limit) and the key table on a real core and a real Rex server; on the real core they also read a machine list, lines of a file in a scratch folder (whole, by offset and limit, by relative path, by the machine's name), a file that is not UTF-8, a missing file, an unknown machine and a document that was never written, and on Rex they check that the three are refused; `live_terminals` (4: every command, `read`, `wait`, `layout`, `machine ls`, `file read` and `doc get` included, through the tool on
each backend (`--redact` hides the machine's name; the file and the document are refused), and a saved connection that is read-only until it is saved with `--write`) and `live_scratch` (2: a kept
instance outlives its starter and is stopped by name, its folder and processes gone). The process list of herdr-core and
Rex was compared before and after the `live_scratch` run and after one combined run of all seventeen live tests of these
commands, and was unchanged (the same for the run that added `machine ls`, `file read` and `doc get`: the processes of herdr-core and Rex were the same before and after, and the scratch folders were gone). A manual run of `dgr wait` on a scratch herdr-core and a scratch Rex (2026-12-09) showed that a
plain shell reports no activity on either (the `--idle`, `--done` and `--blocked` waits ran to their 3 second limit with
exit status 4), and that `sleep 1; exit 5` ends the wait after about a second with the exit code 5 on herdr-core and
without a code on Rex.

### 11.2 Command-line preflight regressions (2026-12-10)

**Status: fixed (2026-12-10).** The tests were added first, failing on purpose, and the command line was then changed
to satisfy them without weakening any assertion (the fix is described after the table). `cli/tests/cli_preflight.rs`
runs the real `dgr` executable and checks the public command line, exit status and captured streams. None of its
eleven tests is ignored, and none expects incorrect behavior. They cover requirements already described by D30, D32,
D33 and D38 to D42, rather than adding commands or changing their intended behavior.

| Requirement | Tests | Verified failure before a fix |
|---|---:|---|
| An explicit `--rex` address takes precedence over saved connections (D30). | 1 | After `connections.json` is truncated, `shell ls` reports the address-book error instead of reaching the explicitly selected address; `shell info` already bypasses that unused file. The test also checks that the broken file is not rewritten. |
| A split share must be finite, above zero and below one (D33). | 1 | With an absent backend, `--ratio=0` returns a transport failure (status 1), not the argument diagnostic (status 2). The test vector also includes 1, NaN and infinity. |
| A wait limit must be finite, above zero and no longer than a day (D32). | 1 | `--timeout=0` reaches the missing backend before the local limit check; the vector also includes 86401, NaN and infinity. |
| An execution environment pair must have `NAME=VALUE` with a nonempty name (D38). | 1 | A pair without `=` reaches the missing backend before the local argument check; an empty name is also in the vector. |
| A document value must be valid JSON (D39). | 1 | An incomplete JSON object reaches the missing backend instead of producing the JSON diagnostic. |
| `put --file` and `file write --from` cannot be redacted (D40, D42). | 2 | A missing source file produces `cannot read` before the unconditional `cannot be redacted` refusal. |
| `exec`, `doc set`, `put` and `file write` with `--stdin` cannot be redacted (D38 to D40, D42). | 4 | With an open, empty input pipe, all four wait for data instead of refusing the flag combination. Each test kills and reaps only its own child after three seconds, so the normal test run cannot hang on this regression. |

The older argument tests often checked only status 2 without naming a backend: `no backend chosen` also has status 2,
so that assertion alone did not establish that the intended argument was checked. The new offline cases select a
missing socket explicitly and require the argument's own diagnostic. The redaction cases likewise require its own
refusal, not merely any failure. Keeping the input pipe open is important: closing it would make an unwanted read
finish at EOF and hide the ordering problem.

**The fix.** Three causes, one change each, all in `cli/src`:

| Cause | Change |
|---|---|
| `SourceArgs::saved_choice` always read `connections.json`, even when the command line named a backend. | When a source flag names a backend, the saved connections are not read at all (`term::choose` with an empty address book), as `info` already did. A damaged address book now only matters to commands that use it. |
| The checks of a share, a wait or `exec` limit, `exec --env` pairs and the JSON of `doc set --value` ran inside `term::Request::to_command`, after a backend was opened. | New `term::Request::check_arguments`, called by `run_shell` before any input is read or any backend is looked for. It reuses the same functions (`checked_ratio`, `limit_ms`, `env_map`, and the new `document_value`), so the messages are identical; `to_command` still checks again because the document of `doc set --stdin` and every terminal address can only be checked later. |
| `run_shell` read a standard input or a local file before `run_terminal` refused `--redact`. | The four refusals moved into `refuse_redaction`, called first in `run_shell`. A refused request no longer waits for a pipe or touches a file. |

A unit test, `term::tests::the_arguments_are_checked_before_any_input_is_read`, checks that the early check and
`to_command` give the same message and status for every bad argument, and that a document from standard input is
left for the later check.

**Verification.** Before the fix, the normal workspace run had 560 passing tests, no failures and 58 ignored live
tests. After the fix, a complete `--no-fail-fast` run has 572 passing tests (560, the eleven `cli_preflight` cases and
one new unit test), no failures and the same 58 ignored tests. `cargo fmt --all --check`,
`cargo clippy --locked --workspace --all-targets -- -D warnings` and `git diff --check` pass. Reproduce the new cases
or all results with:

```sh
cargo test --locked -p dogr-shell-cli --test cli_preflight
TMPDIR=/tmp cargo test --locked --workspace --no-fail-fast
```

The short `TMPDIR` in the complete run avoids an unrelated existing environmental limit:
`tests/herdr_wire.rs::unix_socket_paths_are_checked` can fail with `path must be shorter than SUN_LEN` when the
system temporary path plus the process id exceeds the Unix socket path limit. It passes with the short temporary
directory; that existing test and production code were not changed.

**Isolation and cleanup.** Every case owns a separate configuration folder and removes it on success or assertion
failure. Backend addresses name absent sockets, not a default or discovered session. No backend, SSH connection or
coding agent is started, and no live test is enabled. To roll back, revert the fix commit (the tests then fail again,
as they did before it); there is no machine or backend state to restore.

### 11.3 Second-round preflight regressions (2026-12-10)

**Status: fixed (2026-12-11).** The starting commit is `51f6b0d`, whose fix makes all eleven first-round regressions
pass. A fresh complete workspace run before this round had 572 passing tests, no failures and 58 ignored live tests.
The round was added as twelve failing tests (commit `58e018d`, no production change); the fix is described after the
table. No assertion of the first or this round was weakened. All cases are ordinary, active tests in
`cli/tests/cli_preflight.rs`.

| Requirement | New tests | Verified behavior at `51f6b0d` |
|---|---:|---|
| `run --size` must describe a nonzero grid, and `run --label` and `label` must use a nonempty key and `=` (D30). | 3 | Each first invalid value reaches the missing socket and exits 1 instead of giving its existing argument diagnostic with status 2. The vectors also cover zero rows, more than 1000 columns, malformed grid text and empty label keys. |
| Key names and modifiers must be in the shared vocabulary, and `wait --output` cannot be empty (D30, D32). | 2 | An unknown key and an empty output needle likewise produce a transport error. The vectors include repeated modifiers, a missing key after `ctrl+`, and a valid explicit timeout as well as the default. |
| A completed document from standard input must be UTF-8 JSON, just like `--value` (D39). | 2 | After EOF, both an incomplete object and a non-UTF-8 byte still reach the backend before their local content checks. Neither check needs a backend or a terminal address. |
| `exec` must name a program or a shell line; unlike `run`, it has no implicit shell (D38). | 2 | Without input it reports the missing backend; with an open empty input pipe it waits instead of reporting the missing program. |
| `put --stdin --name` needs a nonempty file name (D40). | 1 | An explicit empty name satisfies the flag-presence check, then the command waits for input despite already knowing that it cannot name the upload. |
| Conflicting explicit source flags must be refused before reading input (D30). | 1 | `--fixture` and `--rex` together with `exec --stdin` wait for the producer instead of reporting the conflicting choices. Both paths are private and absent. |
| An explicit empty `-c NAME` is invalid, not permission to use the current connection (D30, D51). | 1 | After a private connection is saved and made current, `-c ""` silently follows it and exits 1 at its missing socket. It should refuse the empty name with status 2; a script with an empty variable must not select an unintended current backend. |

These are not additional backend capabilities. They extend the existing local checks to the command-line boundary,
where a missing backend must not hide a malformed argument. The first fix's `Request::check_arguments` covers only
some request variants: the grid, labels, keys, empty output needle and missing execution program are still checked
later. A piped document cannot be checked before reading it, but it can be checked after EOF and before connecting.
Source conflicts and an explicitly empty connection selector are also knowable without a live connection.

**The fix.** Every case had the same shape as in the first round: the command line knew the answer, but a read or a
connection came first. Each change reuses the function that already gave the message, so early and late checks never
differ.

| Cause | Change (all in `cli/src`) |
|---|---|
| `run --size`, `run --label`, `label`, `keys`, `wait --output`, the program of `exec` and the name of `put` were checked only inside `term::Request::to_command`, after a backend was opened. | `term::Request::check_arguments` now also covers them. The grid, the labels, the keys, the wait text and limit (through `wait_spec`) and the program (through the library's own `ExecJob::to_request`) use the same functions as `to_command`; the pairs of labels, the key list, the job and the upload name moved into small shared functions (`label_pairs`, `label_pairs_needed`, `key_list`, `exec_job`, `put_name`). A `put` name that was not typed is left alone, because it is filled from the file or required by the command line; one that was typed and is empty is refused. |
| A document from standard input was checked as UTF-8 and JSON only inside `to_command`. | New `term::Request::check_input`, called by `run_shell` right after the read and before any backend is looked for; `to_command` uses the same `piped_document`. |
| Two source flags were refused only after the input was read. | `run_shell` asks `named_source` first, before `check_arguments`, so a contradiction never waits for a producer. |
| `-c ""` was read as "no `-c`" and followed the current connection. | `named_source` refuses an explicitly empty name with status 2 ("`-c` needs the name of a saved connection; an empty name is not one"). `DGR_BACKEND=` set and empty keeps meaning "unset", as before: an environment variable that is set and empty is how a shell says unset. |

One older test had to change, and its purpose did not: `cli_terminals::doc_set_reads_its_value_up_to_the_limit` tests
the 1 MiB boundary of a piped document, and filled the pipe with `xxxx...`, which is not JSON. Now that the content
is checked after the read, such a filler stops at the JSON check and never shows the size boundary, so the filler is
one JSON string of the same length. Both of its assertions (`longer than 1 MiB` for one byte over; the missing backend
for exactly 1 MiB) are unchanged.

**Verification.** After the fix the `cli_preflight` target passes all 23 tests. The full workspace has 584 passing
tests (572, and the twelve additions), no failures and the same 58 ignored tests. `term::tests::the_arguments_are_checked_before_any_input_is_read`
was extended to the new requests (good and bad vectors, status 2 and the reason) and to `check_input` (and compares
the early and the late message for a piped document). `cargo fmt --all --check`,
`cargo clippy --locked --workspace --all-targets -- -D warnings` and `git diff --check` pass. Reproduce with the same
commands in section 11.2. The complete run used a short private `TMPDIR` under `/tmp` to avoid the unrelated Unix
socket path-length limit already recorded there.

**Isolation, limits and rollback.** No backend, SSH connection or agent is started, and no ignored live test is
enabled. Every case has its own `DGR_CONFIG_DIR`, clears `DGR_BACKEND` and cleans up its folder. The connection test
uses the public `use` command to save only a private absent socket; its control confirms that an omitted `-c`
reaches that socket before comparing the explicit empty name. Both conflicting source paths are also private and
absent, so neither can discover an owner's session. Completed-input cases send only a tiny document and close the
pipe. The three open-pipe cases keep it empty and open, then kill and reap only their own child at three seconds if
it does not refuse the request. No request was sent to a real current backend: selecting the wrong machine is a
risk implied by the fallback, not an action performed by these tests. To roll back the fix, revert its commit (the
twelve tests then fail again); no machine or backend state needs restoring.

### 11.4 Third-round preflight and CLI regressions (2026-12-11)

**Status: fixed (2026-12-11).** The starting commit is `fa6c1b5`, where all 584 existing tests pass (including all 23
first- and second-round cases in `cli/tests/cli_preflight.rs`) and 58 live tests are ignored. The 26 ordinary,
failing regression tests (25 black-box cases in `cli/tests/cli_preflight.rs` and 1 unit test in `cli/src/term.rs`)
were committed first as `6bb0bab`, with no production changes, and then fixed without weakening any assertion.

| Requirement | New tests | Verified behavior at `fa6c1b5` |
|---|---:|---|
| `--herdr` and bare `--rex` discovery must not hide local argument errors (D30, D51). | 2 | `run_shell` calls `named_source()` before `check_arguments()` (and `check_edit_pairs` lives later in `run_terminal`), so `--herdr=absent` and bare `--rex` exit 1 (`NotFound`) instead of diagnosing invalid `--timeout`, `--size`, `--env` or mismatched `--old`/`--new`. |
| Unusable sources (`--stub`, `--fixture`, no backend, unknown `-c`) must be rejected before reading stdin or local files (D30, D50, D51). | 3 | With an open empty pipe, `exec --stdin` hangs on `--stub`, `--fixture`, no backend and `-c ghost`; `--stub` with `put --file` or `file write --from` reports `cannot read` instead of rejecting sample data. |
| `doc set` cannot write `null` via `--value` or `--stdin` (D39). | 2 | Both reach the missing socket and exit 1 because `document_value` checks only JSON syntax. |
| `file write`, `file edit` and `file read` must validate paths, `--cwd` and empty `--old` before reading input or connecting (D34, D41, D42). | 4 | `file write` hangs on open stdin for relative/empty paths or empty `--cwd`, and tries to open `--from` before rejecting a relative path; `file edit` and `file read ""` exit 1 at the missing socket. |
| `put --name` cannot contain a folder separator `/` (D40). | 2 | `put --stdin --name dir/file.txt` hangs waiting for stdin; `put --file <missing> --name ../x` reports `cannot read` instead of rejecting the folder separator. |
| Empty `--on`, invalid `machine add` combinations and empty machine selectors/new names are locally invalid (D36–D39, D42). | 3 | `--on ""` hangs on open stdin for `exec`, `file write` and `doc set`; empty or mixed `machine add` fields and empty `machine rm/connect/rename` arguments exit 1 at the missing socket. |
| Empty or whitespace-containing terminal addresses are invalid on every backend (D30). | 2 | `put "" --stdin` hangs on open stdin; `get ""` and `wait "has space"` exit 1 at the missing socket. |
| `watch --count 0` must print zero worlds on `--stub` and `--fixture` as it does on live watches. | 1 | `Opened::Data(_)` ignores `count` and prints one world JSON line. |
| `dgr use` must validate its arguments before reading a broken `connections.json`, and reject `--ssh-config`/`--ssh-identity` when not saving an `ssh://` Rex address. | 2 | Invalid `use` flags exit 1 on a truncated `connections.json`; `--list --ssh-config` and `lab --herdr --ssh-config` exit 0 (the latter persisting `ssh_config` on a herdr connection). |
| `dgr bench run` must check `--samples`, `--panes`, `--probe-path`, `--allow-attach`, `--backend` conflicts and `--transport ssh` before probing `--herdr` or connecting. | 2 | Invalid plan options reach the missing socket (exit 1), and invalid target flags with `--herdr=absent` fail at socket discovery (exit 1). |
| `dgr scratch start` must validate `--use` names before requiring a config dir, and reject the other backend's program flag. | 2 | Bad `--use` with unset `HOME`/`XDG_CONFIG_HOME`/`DGR_CONFIG_DIR` exits 1 (`no place for the saved files`); `--rex-program` on `herdr` and `--hc` on `rex` are ignored instead of refused with status 2. |
| A damaged `made.json` must not break read-only commands (`ls`) or `--force` commands (`kill --force`). | 1 | `term::run` unconditionally calls `Made::load(dir)?`, failing read-only and forced commands with a `Protocol` error. |

**The fix.** All changes stay inside `cli/src` (plus updating the six input-limit tests in `cli/tests/cli_terminals.rs`):

| Cause | Change |
|---|---|
| `SourceArgs::named_source` probed `--herdr` sockets and spawned `rex` before `check_arguments`, while sample/missing/unknown sources were only checked after reading stdin or local files. | Split `AddressArgs::check_syntax` and `SourceArgs::check_syntax` / `check_terminal_source` from live discovery. `run_shell` now runs `refuse_redaction`, `check_syntax`, `check_arguments`, and `check_terminal_source` before reading stdin or opening local files, without touching `connections.json` when an explicit backend flag is present. |
| `Request::check_arguments` and `check_input` did not yet cover `null` documents, file start/path rules, empty `--old`, `put --name` containing `/`, `--on ""`, `machine` fields/selectors or empty/whitespace terminal addresses. | Extended `Request::check_arguments` and `Request::check_input` in `cli/src/term.rs` with shared validators matching the library's own `InvalidInput` rules. |
| `Opened::Data(_)` ignored `--count 0` in `show` for `ShellCommand::Watch`. | Return early without writing a world when `count == Some(0)`. |
| `run_use` loaded `connections.json` before validating its flags and never checked stray `--ssh-config`/`--ssh-identity` flags. | Validate the `use` action, connection name, address flags and SSH options (also enforced in `SavedConnection::from_flags`) before loading `connections.json`. |
| `run_bench` probed `--herdr`/`--rex` and connected before validating plan options and target flag combinations. | Added `Plan::check` and `bench::check_target_flags` (checking `--backend` conflicts ahead of `--allow-attach`) and called both plus `AddressArgs::check_syntax` before `AddressArgs::named`. |
| `run_scratch` called `saved::config_dir()?` before checking `--use` name validity, and ignored mismatched `--hc`/`--rex-program` flags. | Added `scratch::check_program_flags` and validated both program flags and `--use` name before resolving the config directory. |
| `term::run` unconditionally loaded `made.json`, and `run_terminal` called `saved::config_dir()?` after opening the connection. | Load `made.json` only when the command actually checks ownership (writable, supported, non-forced mutating command); resolve `saved::config_dir()?` before `live::open`. |

Six older size-boundary tests in `cli/tests/cli_terminals.rs` (`exec_reads_its_input_up_to_the_limit`,
`doc_set_reads_its_value_up_to_the_limit`, `file_write_reads_a_file_up_to_the_limit`,
`file_write_reads_stdin_up_to_the_limit`, `put_reads_a_file_up_to_the_limit` and `put_reads_stdin_up_to_the_limit`)
previously relied on reading stdin/files with no backend chosen; they now pass a private absent `--rex=<missing.sock>`
so they keep testing the 1 MiB / 8 MiB boundary before connecting (exit 2 over the limit, exit 1 at the absent socket
at the exact limit).

**Verification.** After the fix, `TMPDIR=/tmp cargo test --locked --workspace --no-fail-fast` passes all **610** tests
(584 existing + 26 new), with 0 failures and 58 ignored live tests. `cargo fmt --all --check`,
`cargo clippy --locked --workspace --all-targets -- -D warnings` and `git diff --check` all pass.

**Follow-up from the review of that fix (2026-12-11).** The fix worked, but it had copied some of the library's rules
into the command line and written three lists twice. Nothing was wrong yet; each copy was a place where the two
sides could later disagree. They were removed, with no change of any message:

| Copy | Now |
|---|---|
| The rules of a file's start (`needs_a_start`, until now crate-private), of a file read's path, of an upload's name, of an edit's empty old text, of a `null` document and of a usable address text were written once in the library and again in `cli/src/term.rs`. | One new module, `src/commands/check.rs`, holds them as public functions (`needs_a_start`, `check_read_path`, `check_put_name`, `check_old_texts`, `check_document_value`, `address_text_is_usable`). Both adapters and the command line call them. Tests: `tests/commands_check.rs` (6). The only behaviour that grew in the library is that a file read now also refuses an empty `cwd`, as the command line already did and as a change to a file already did. |
| The six commands that need no check of "who made it" were listed in `allow` and again in `run` (to decide whether `made.json` is read). | One function, `ownership_exempt`, asked by both; a unit test pins its list (`the_commands_that_are_let_through_are_the_ones_that_make_something_new`). |
| `SourceArgs::check_terminal_source` repeated how `saved_choice` finds the saved connection (`-c`, `DGR_BACKEND`, the current one). | It asks `saved_choice(None)`, so the early refusal and the later choice cannot differ. It is also a little stricter early: a saved connection whose address cannot be used is refused before any input is read, as it was always refused after. |
| The sixteen `assert_refused_any` checks accepted a list of fragments such as "machine", "path" or "empty", which many unrelated messages contain. | Each is now `assert_refused` with the exact fragment its command prints; the helper is gone. |
| The comment of `scratch::check_program_flags` spoke of flags "supplied" where the parameters are paths. | Corrected. |

After this follow-up the full workspace has 617 passing tests (610, six in `commands_check` and the pinned list), 0
failures and 58 ignored live tests; `cargo clippy` is clean also with `--no-default-features` and with only `rex` or
only `herdr`. To roll back, revert the follow-up commit; the fix above stays.

**Isolation and cleanup.** Every black-box case isolates `DGR_CONFIG_DIR`, `HOME` and `XDG_*`, removes `DGR_BACKEND`,
`HC_SOCKET`, `HC_SESSION`, `DOGR_SHELL_HC` and `DOGR_SHELL_REX` (and sets an empty `PATH` for the bare `--rex` case),
and deletes its folder on drop. Open-pipe tests kill and reap only their own child after three seconds. The unit test
uses an in-memory `FakeTerminals` and removes its temporary folder before asserting. No backend, SSH connection or
agent is started, and no ignored live test is enabled. To roll back the fix, revert its commit (the 26 tests then fail
again as at `6bb0bab`).

## 12. Benchmarks

### 12.1 The probe program

The tool ships a probe, the hidden subcommand `dgr probe`: a tiny deterministic program that runs inside the terminal
under test. The benchmark types `exec '<path of dgr>' probe <mode> --nonce <8 hex>` into a fresh shell of the backend,
using the tool's own path (`std::env::current_exe`), so nothing else has to be installed; for a backend on another
machine `--probe-path` names `dgr` there (the same binary has to exist on that machine). The path may not contain a
quote or a line end.

The probe puts the terminal in raw mode with echo off (so the tty's own echo is not mistaken for a program response)
and has five modes. Three print before they serve requests: `echo` (nothing), `history N` (N numbered lines, so the
terminal has scrollback) and `flood N` (N bytes of numbered 62-byte records, each with its line end 64 bytes, so gaps and repaints can be detected; no
scenario uses it, `burst` replaced it). The fourth, `bytes` (D44), prints nothing first and then reports every byte it is typed, in
order, as one line `dgr-probe/1 B <total so far> <hex>` per read, and the word `quit` is data there. The fifth, `burst` (D45), prints nothing first
either; a request `<nonce> <bytes>\r` makes it print that many bytes of numbered records and then `dgr-probe/1 FLOOD-END <records>`,
with no `R` reply. In the other modes (`echo`, `history`, `flood`) it answers a request `<nonce> <sequence>\r` at once with
`dgr-probe/1 R <nonce> <sequence>`, and in every mode after each size change it prints `dgr-probe/1 SIZE <columns> <rows>`. The
benchmark waits for the line `dgr-probe/1 READY <nonce>` before it measures anything. The protocol is versioned
(`dgr-probe/1`) and the version is part of every record; the full table of lines is in the header of
`cli/src/probe.rs`. A reply counts only when the marker is followed by a line end, so a prefix of a longer number
(`SIZE 100 30` inside `SIZE 100 300`) is never taken for the answer.

### 12.2 Scenarios

| Scenario | Measures | Notes |
|---|---|---|
| `first_byte` | Time from `attach` to the first byte of any item. | Both backends. |
| `live_ready` | Time from `attach` until a nonce typed right after attach is echoed. | The common endpoint: stream order guarantees the whole initial state has arrived before live output, on both backends. Run with an empty terminal, 10 000 and 100 000 lines of history. |
| `ready_offset` | Rex only: when the snapshot's `READY` record completed (renderable prefix), and the snapshot size and boundary-walk time. | Reported as extra, `n/a` for herdr. Not a latency of painting. |
| `echo_latency` | Time from submitting a request to receiving its framed reply at the library boundary: p50, p95, p99. | |
| `input_integrity` | Whether input reaches the program unchanged, one series per kind of input (plain text, UTF-8, a character split over two calls, control keys, a mouse report with high bytes, the bytes 0x80 to 0xff, 32 KiB, a paste). | Built (D44): the probe's `bytes` mode reports every byte it is typed. Counts `refused` and `wrong` apart from the time. Rex refuses what is not valid UTF-8 or is split (`refused:unsupported`, nothing sent); herdr-core passes all eight. |
| `flood` | Bytes per second of the **generated** sequence delivered at the boundary, plus gaps, repaints and queue behavior with a slow consumer. | Built (D45): the probe's `burst` mode; four series (`fast_1mib`, `fast_16mib`, `stalled_16mib`, `stalled_16mib_credit`). Replacement repaints can hide loss, so every record is numbered and the counts say generated, delivered, where the numbers jump. The stalled cases give the time and no rate. |
| `resize_settle` | Time from a resize request to the effective `Resize` item and to output that reflects it. | Uses `Accepted` and the item; a request that changes nothing or is refused is recorded as such, not waited for. |
| `reconnect` | Time to a usable stream after the connection is cut, and whether output was lost. | Built (D47): four series, `link_cut`, `link_cut_1s` (both backends, the caller opens a new connection and attaches again) and `data_cut`, `data_cut_1s` (Rex only: the library resumes the stream; skipped with the reason on herdr-core); a relay cuts the connections, the probe's `tick` mode numbers the output. Unix sockets only. |
| `world_latency` | Time from creating or closing a pane to a `World` that shows it. | Built (D43): four series, `start_call`, `create_visible`, `stop_call`, `close_visible`; no probe, no attach. `extra.at_return` says when the world was ahead of the call's answer. |
| `scale` | Time and memory with N attached panes. | Built (D46): six series for each count in `--panes` (`open`, `attach_all`, `echo_idle`, `echo_busy`, `rss_client`, `rss_server`), the name ending in `_n<count>`. The other terminals run the probe's `burst` mode. Memory comes from `ps`. |
| `transport` | What an SSH hop costs and what a dead tunnel costs. | Built (D48): three series, `tunnel_open`, `open_ready`, `rebuild` (with 0 and 2000 lines of history), on a scratch `sshd` the tool starts; and `--transport ssh` on `bench run`, which runs any other scenario through a loopback forward (`reconnect` is skipped there). Unix sockets and scratch instances only. |

**State (2026-12-10).** `first_byte`, `live_ready`, `ready_offset`, `echo_latency` and `resize_settle` are built (M4,
D26), and so are `world_latency` (M6, D43), `input_integrity` (M6, D44) `flood` (M6, D45) and `scale` (M6, D46) and `reconnect` (M6, D47) and `transport` (M6, D48). Two things differ from
the table: `ready_offset` is written as a `skipped` record on herdr-core, because it never sends a snapshot; and
`resize_settle` has two series, `resize_item` (time to the `Resize` item) and `size_output` (time to the probe's
`SIZE` line). herdr-core sends `Resize` items only to an observer that asked for them, never to the controlling
attachment the benchmark uses, so there `resize_item` is `skipped` with the reason and only `size_output` is measured.
(An earlier version waited for the missing item and recorded 2 s timeouts; a series that cannot exist is now skipped,
not censored.) `scenarios.rs` sets the defaults: 30 samples and 3 warm-up (`echo_latency`: 200 and 20), history
0 and 10 000 lines for `first_byte`, 0, 10 000 and 100 000 for `live_ready` and `ready_offset`, 0 for the others (`world_latency` and `input_integrity` ignore the history). `input_integrity` runs 10 samples and 1 warm-up per case, and `reconnect` runs 5 and 1 with the histories 0 and 2000 (the data cases ignore the history).

Snapshot decode time and paint time are **not** measured here: they need libghostty and belong to the client's own
benchmark. A result named `first_byte`, `live_ready` or `ready_offset` must never be reported as "first paint".

### 12.3 Fairness and validity rules

1. Each backend runs in an isolated instance with scratch state and its own socket. Never the owner's running
   session or app.
2. Hop counts are recorded in `config.hops` and kept equal where possible (D9 exists for this reason).
3. Timestamps come from one local monotonic clock in the benchmark process, taken at the library's submission and
   receipt boundaries. No cross-machine clocks: for remote runs only client-side timestamps are used.
4. The configuration that changes results is recorded and compared: requested and actual history, grid, credit
   policy, queue limits, probe version, transport, versions. The desktop's own attach settings (history request,
   extra credit) are not neutral defaults, so the tool states what it used.
5. Warm-up samples are recorded as warm-up and excluded; each scenario has a minimum sample count; a timeout is
   recorded as a censored sample, never silently dropped.
6. Local runs come before SSH runs; the results of the two are never mixed in one summary.
7. A throughput number without the delivered-versus-generated accounting is invalid.
8. **A refused attach is not part of the time.** Rex allows one data connection per client and terminal and may
   answer `Conflict` when the connection of the previous sample was closed a moment ago. The harness repeats such an
   attach every millisecond for up to two seconds, starts the clock just before the attempt that worked, and writes
   `attach_conflicts` and `attach_conflict_wait_us` into the sample and the total into the summary. A run that never
   sees one says `0`; it is never left out of the record.
9. Numbers that are quoted come from a release build (`cargo run --release`). A debug build is several times slower
   in the library and the tool and says nothing about the backends.

### 12.4 First results (2026-12-09)

Release build of `dgr` (the commit after `a8e9990` that adds the attach retry of rule 8), Apple M3, macOS, local Unix socket (0 extra
processes), scratch instances of herdr-core 0.1.23 (`hc`) and Rex 1.0.1 (revision 31), grid 100x30, credit `on_take`,
30 samples after 3 warm-up (echo: 200 after 20), one run of each. The computer was not dedicated to the run (other programs were open), so read the tails (p99) as upper bounds of one machine on one afternoon, not as properties of
the backends. Times are p50 with p99 in brackets.

| Series | History | herdr-core | Rex | Rex / herdr |
|---|---|---|---|---|
| `echo_latency` | 0 | 39 us (88 us) | 111 us (2.4 ms) | 2.9 |
| `first_byte` | 0 | 819 us (4.1 ms) | 920 us (2.2 ms) | 1.1 |
| `first_byte` | 10 000 lines | 9.9 ms (23 ms) | 3.0 ms (3.6 ms) | 0.3 |
| `live_ready` | 0 | 917 us (2.9 ms) | 888 us (2.4 ms) | 1.0 |
| `live_ready` | 10 000 lines | 10.6 ms (18 ms) | 3.0 ms (4.1 ms) | 0.3 |
| `live_ready` | 100 000 lines | 11.4 ms (15 ms) | 16.6 ms (19.5 ms) | 1.5 |
| `resize_settle` / `size_output` | 0 | 540 us (818 us) | 333 us (596 us) | 0.6 |
| `resize_settle` / `resize_item` | 0 | skipped (no capability) | 318 us (565 us) | - |
| `ready_offset` | 0 / 10 000 / 100 000 | skipped (no snapshot) | 1 452 / 2 744 / 15 119 bytes | - |
| `world_latency` / `start_call` (2026-12-10) | - | 6.1 ms (8.1 ms) | 11.8 ms (13.6 ms) | 1.9 |
| `world_latency` / `create_visible` (2026-12-10) | - | 6.1 ms (8.1 ms), world ahead of the answer in every sample | 12.9 ms (14.7 ms), had to wait | 2.1 |
| `world_latency` / `stop_call` (2026-12-10) | - | 9.6 ms (14.1 ms) | 391 us (515 us) | 0.04 |
| `world_latency` / `close_visible` (2026-12-10) | - | 9.6 ms (14.1 ms), ahead in every sample | 392 us (517 us), ahead in 28 of 30 | 0.04 |
| `input_integrity` / `ascii` (2026-12-10, 10 samples) | - | 267 us (431 us) | 211 us (304 us) | 0.8 |
| `input_integrity` / `utf8` (2026-12-10, 10 samples) | - | 255 us (377 us) | 203 us (276 us) | 0.8 |
| `input_integrity` / `controls` (2026-12-10, 10 samples) | - | 311 us (369 us) | 207 us (319 us) | 0.7 |
| `input_integrity` / `paste_line` (2026-12-10, 10 samples) | - | 311 us (454 us) | 159 us (492 us) | 0.5 |
| `input_integrity` / `large_ascii` (32 KiB, 2026-12-10, 10 samples) | - | 10.2 ms (12.5 ms) | 2.8 ms (3.9 ms) | 0.3 |
| `input_integrity` / `split_utf8`, `mouse_x10`, `high_bytes` (2026-12-10, 10 samples) | - | intact: 333 us, 259 us, 324 us (p99 383, 374, 422 us) | refused:unsupported, 10 of 10 each, nothing sent | - |
| `flood` / `fast_1mib` (2026-12-10, 5 samples) | - | 28.5 ms (p95 31 ms), 36.7 MB/s, all 16 384 records | 6.4 ms (p95 6.5 ms), 164 MB/s, all | 0.22 |
| `flood` / `fast_16mib` (2026-12-10, 5 samples) | - | 211 ms (p95 213 ms), 79.6 MB/s, all 262 144 records | 86.7 ms (p95 87.0 ms), 193 MB/s, all | 0.41 |
| `flood` / `stalled_16mib`, 2 s stall, no extra credit (2026-12-10, 5 samples) | - | 2.03 s, **25.0% of the records** (65 619 of 262 144 in every sample) | 2.06 s, all | - |
| `flood` / `stalled_16mib_credit`, 2 s stall, 32 MiB extra credit (2026-12-10, 5 samples) | - | 2.02 s, all | 2.02 s, all | - |
| `scale` / `open`, N = 1, 8, 32 (2026-12-10, one sample each) | - | 151 ms, 128 ms, 451 ms | 75 ms, 486 ms, 1.83 s | 0.5, 3.8, 4.1 |
| `scale` / `attach_all`, sum over N, p50 | - | 116 us, 938 us, 3.70 ms | 456 us, 3.05 ms, 12.6 ms (p95 28.8 ms) | 3.9, 3.3, 3.4 |
| `scale` / `echo_idle`, others quiet | - | 119, 103, 102 us | 111, 122, 127 us | 0.9, 1.2, 1.2 |
| `scale` / `echo_busy`, others print 1 MiB each | - | -, 35.3 ms (p95 44 ms), 149 ms (p95 303 ms) | -, 286 us (p95 3.6 ms), 3.45 ms (p95 64 ms) | -, 0.008, 0.023 |
| `scale` / `rss_client` (MiB) | - | 6.9, 7.0, 8.0 | 8.2, 11.2, 27.6 | 1.2, 1.6, 3.5 |
| `scale` / `rss_server` (MiB) | - | 47.9, 54.6, 110.5 | 48.5, 59.5, 82.1 | 1.0, 1.1, 0.74 |

What can and cannot be read from this:

- Both backends take about a millisecond from `attach` to something usable on an empty terminal, and the echo round
  trip is well under a millisecond on both. Rex's echo is about three times herdr-core's (the reason was not investigated);
  neither is slow compared with what a person can feel.
- `input_integrity` (10 samples a case, one run, 2026-12-10): herdr-core carried all eight kinds of input unchanged,
  including NUL, the bytes 0x80 to 0xff and a character cut between two calls. Rex carried what is valid UTF-8 in one
  call (plain text, UTF-8, the control keys, the paste, 32 KiB) and refused the other three before sending anything.
  Nothing was altered, doubled or timed out on either. This confirms D11 with a measurement, it is not a new
  finding. The times run to the probe's complete report: Rex is quicker on every case it carries, and about 3.6 times
  quicker on 32 KiB (2.8 against 10.2 ms), the one case where the gap is large; the reason was not investigated. With
  ten samples the p99 is the maximum.
- `flood` (5 samples a case, one run, 2026-12-10, release build; the counter costs about 7 ms of the 16 MiB cases):
  when the caller reads at once, both backends deliver every record, and Rex is 2.4 to 4.4 times quicker (6.4 against
  28.5 ms for 1 MiB, 87 against 211 ms for 16 MiB). The items are different in size: herdr-core's are about 1.3 KB
  (about 12 400 items for 16 MiB), Rex's about 32 KB (about 520), which is a cost a client pays per item; the reason was
  not investigated. When the caller falls behind for 2 s, the backends differ in what they do, not only in how fast.
  Without extra credit herdr-core delivered a quarter of the records: records 0 to 4 095 (its 256 KiB window), then a
  jump to 200 619, a run of 27 records that looks like the screen, a second jump to 200 648 and the stream to the end,
  the same shape in all six samples. The end line came, so only the numbers say that anything is missing. With the 32 MiB of extra credit that the desktop asks for, herdr-core lost nothing, which is
  the measurement behind that choice. Rex lost nothing in either case. A 2 s stall and 16 MiB are one point; Rex's own
  limit (close 1013) was not reached.
- `scale` (10 samples a series after 2 warm-up, one run per backend, counts 1, 8 and 32, release build, 2026-12-10): every flood of every busy sample arrived whole on both backends (0 breaks), so the differences are in time and memory. Attaching to every terminal costs Rex 3.3 to 3.9 times herdr-core's sum at every count, and starting the terminals costs Rex 3.8 to 4.1 times at 8 and 32 (but half at one: 75 against 151 ms, a count that includes the fixed cost of the first terminal). An idle echo does not depend on the count on either backend (about 0.1 ms). With the other terminals printing, the typed request on herdr-core got slower with the count (35 ms at 8, 149 ms at 32; a second 5-sample run gave 10 and 132 ms), and on Rex stayed at 0.3 ms and 3.4 ms, with a p95 of 64 ms at 32; the reason on herdr-core is a hypothesis (section 6). In memory, the client of Rex grew with the count from 8.2 to 27.6 MiB (about 340 to 430 KiB for each attached terminal at 8 and 32) and the client of herdr-core from 6.9 to 8.0 MiB (8 to 12 KiB each), which is the cost of Rex's connection and buffers for each terminal. The backend's own processes were about the same size at one terminal (48 MiB, mostly fixed) and at 32 terminals were smaller on Rex (82 against 110 MiB). Starting a terminal cost the backend about 0.5 MiB on both; attaching to it added about 0.4 MiB on herdr-core and 0.04 to 0.6 MiB on Rex. After the busy samples (12 MiB printed by each other terminal) the Rex server held 508 MiB at 8 terminals and 1168 MiB at 32, and herdr-core 117 and 299 MiB; what a limit of scrollback does on each was not checked, so this is what the instance held, not a measure of need. The desktop's choice is therefore not one-sided: herdr-core starts and attaches many terminals faster and costs the client less memory, while Rex keeps a typed request quick when other terminals print and its own processes are smaller at 32 terminals, but they held much more after heavy output.
- `reconnect` (10 samples a series after 1 warm-up, one run per backend, release build, 2026-12-10, grid 100x30, ticks of 10 ms, probe records numbered): usable again, p50, and the records the caller got back of the ones generated after its last one before the cut.

  | Series | History | herdr-core | Rex |
  |---|---|---|---|
  | `link_cut` (outage 0) | 0 | 1.7 ms, nothing generated in the gap | 4.2 ms, nothing generated in the gap |
  | `link_cut` | 2000 | 5.8 ms | 3.9 ms |
  | `link_cut_1s` | 0 | 1.026 s, **29 to 30 of 101 to 104** records back (the screen only) | 1.028 s, **101 to 103 of 101 to 103** |
  | `link_cut_1s` | 2000 | 1.028 s, 100 to 104 of 100 to 104 | 1.028 s, 102 to 103 of 102 to 103 |
  | `data_cut` (Rex only) | - | skipped, one connection carries everything | 0.42 ms, 20 of 20, not attached again |
  | `data_cut_1s` (Rex only) | - | skipped | 1.41 s, 161 of 161, not attached again |

  Seen in the extras: the caller sees the end of a herdr-core connection after 0.04 ms and of a Rex one after 1.3 ms (the control and the data connection both end, and the second is read later); a new Rex attachment's restore is 2.7 KB with no outage and 9.3 KB after one second of output. Nothing was repeated in any sample, and none was censored or failed. Earlier runs on herdr-core gave 8 ms (a debug build, 10 samples) and 32 to 67 ms (three samples) for the immediate `link_cut`; the cause of the spread was not found (the computer was shared), so read it as "a few milliseconds, up to some tens when the computer is busy". In plain words: after a cut of a second the two are back at the same time, and what differs is what is back: Rex gives every line, herdr-core gives every line only to a caller that asks for history and the screen alone to one that does not. The library's own resume on Rex is 0.4 s slower than the caller's 50 ms retry after a one-second outage, because of its back-off.
- `transport` (10 samples a series after 1 warm-up, one run per backend, release build, 2026-12-10, grid 100x30, ticks of 10 ms, a loopback `ssh` to the scratch `sshd` of D48, one ed25519 key, no connection sharing: every forward is a new `ssh` process with a full login): p50, with the parts of a sample as the median of its `extra`.

  | Series | History | herdr-core | Rex |
  |---|---|---|---|
  | `tunnel_open` | - | 57.1 ms | 57.2 ms |
  | `open_ready` | - | 62.2 ms (tunnel 59.7, connection 1.6, attachment 0.6) | 62.4 ms (tunnel 58.1, connection 3.3, attachment 1.0) |
  | `rebuild` | 0 | 63.2 ms (p95 71.9) | 62.1 ms (p95 67.8) |
  | `rebuild` | 2000 | 65.2 ms (p95 67.3) | 63.5 ms (p95 83.4) |

  Seen in the extras of `rebuild` (median over both histories): the caller sees the dead forward after 0.8 ms on herdr-core and 1.3 ms on Rex; the new forward and connection take 62.6 and 60.8 ms (of which the forward is 59.9 and 56.5); the connection 2.3 and 3.2 ms; the attachment 0.5 and 1.0 ms. Every record generated while the forward was being rebuilt (5 to 8 records, the gap is about 65 ms of 10 ms ticks) came back in all 40 samples, nothing was repeated, 21 older records came again with the restore, and none was censored or failed. That is true because the gap is short enough to stay on the 30-row screen; `link_cut_1s` above is what a gap that scrolls off the screen costs herdr-core.

  What this says. A new `ssh` forward costs about 57 ms on this Mac whatever runs behind it, which is 90 to 95 percent of every series here; what belongs to the backend (its connection and its attachment) is 1 to 5 ms, and Rex's is about 2.7 ms more than herdr-core's. The two backends are therefore the same on a forward within the spread of 10 samples: the p50 of every series is within 2 ms of the other's, and the p95 of the last row (83 ms) is one slow sample of ten. The cost of a hop is a fixed tax per new tunnel, and the desktop decides how often it pays it (one tunnel kept for the whole session, or one for each terminal). These are the numbers of `ssh` itself on a loopback link: no delay, no jitter, no loss, one Mac's OpenSSH on both ends, so a real network adds its own time on top, equally for both.
- With history the two do different work, so the numbers are not "the same job". The harness asks both for the
  terminal's whole history (`history_lines` = the lines the probe printed). herdr-core's first byte costs 0.8 ms with
  none and about 10 ms with 10 000 lines, and does not grow further at 100 000 (`live_ready` 10.6 and 11.4 ms; whether
  a limit of herdr-core's own scrollback explains this was not checked). Rex sends one snapshot whose renderable
  prefix (`ready_offset`) is 2.7 KB for 10 000 lines and 15 KB for 100 000: 3 ms at 10 000 lines and 16.6 ms at
  100 000, so it grows with the scrollback, and the harness cannot limit it (`history_lines` does not apply to Rex,
  section 6.2). The desktop's choice of history to request is therefore a cost lever on herdr-core and none on Rex.
- These are the library's numbers at the point where an item reaches the caller. Decoding the snapshot and painting are
  not included and are the client's own (section 12.2).
- One run, one machine, one afternoon: no confidence intervals. The three runs of `first_byte` on Rex that were made
  while the retry was added gave p50 within 7 percent of each other at history 10 000 (2.8 to 3.0 ms).
- **Not measured**: `ssh` over a real network (delay, jitter, loss, another server's OpenSSH; the `transport` numbers are the cost of `ssh` itself), a forward that is lost silently (the kill of `rebuild` closes the connection cleanly, so the time to notice is not the library's `ServerAliveInterval` of 15 s with 3 misses), the other ways herdr-core reaches another computer (its own `machine.add`, `ssh host hc connect` over standard input and output), `scale`, `flood` and `echo_latency` through a forward (`--transport ssh` runs them, but no run is recorded here), a cut that is a silent loss (the time to notice it is a timeout, the same for both backends), a cut that lasts longer than a second, more than 64 terminals, a stall longer than 2 s or a burst larger than 16 MiB, a flood of another size on many terminals, the memory the programs and the drawing need.

An earlier release run stopped with `Conflict: this client already has a connection to the terminal's data stream`
on Rex, in the first scenario of the run. It was seen once and could not be reproduced in about 100 later runs; the
harness attached right after closing the previous attachment, so the likely cause is the server releasing the old
data connection a moment after our close (rule 8). That is a hypothesis, not a verified cause. What is verified is that
the harness now retries and counts such an answer, and that no run of the later set needed a retry.

## 13. Testing and safety

- **Fixtures before live tests.** Each backend gets synthetic transcripts (herdr frames; Rex control messages, a data
  stream with a snapshot of synthetic content, APC messages, resume and reject cases) and golden unified JSON.
  Transcripts contain no real terminal history, credentials or tokens. Whether recorded Rex traffic may be kept in a
  public repository is open (Q6); until then fixtures are hand-built from the documented formats.
- **Cross-backend model fixtures before M1 is accepted:** repeated machine-local ids, tab ids that repeat in
  different workspaces, a core that appears on two connections, floating and detached panes, an empty-valued
  unplaced label, explicit names versus derived labels, the implicit workspace, `origin` and `route`, the metadata the
  desktop needs, per-attachment capabilities, and a Working-to-Done change delivered through the change channel.
- **Parser and protocol tests:** split reads, a partial APC introducer and terminator, mismatched nonce, unknown
  message type, adjacent genuine output, CRC mismatch, unknown record tags, a record length of 0xFFFF_FFFF, a
  missing `FINISH`, an oversized history or image record, interruption inside a snapshot or APC, cancellation during
  assembly, non-UTF-8 input on Rex, input split inside a Unicode character, owner-only changes, no-op resizes,
  control bootstrap races, event resync and exact resume counters, an X10 mouse report with a high byte, a UTF-8
  character split over two calls, an acknowledgment-gated burst of 32 MiB, an unknown CLOSE payload, an attach reply
  that arrives after a cancel, a frame header with a length of 16 MiB plus one, a writer failure with pending calls,
  and a lost connection with queued input (which is never replayed).
- **Live tests** are `#[ignore]` and start their own isolated instance, then stop only what they started (by
  process id, never an unqualified `rex server stop` or a `pkill` pattern):
  - herdr-core: scratch session name, scratch `XDG_*` and `HOME`, an owned socket directory (mode 0700), and an
    `EndpointContext` built from a clean map (no inherited `HC_SOCKET`).
  - Rex: its own `--listen` socket, `--state-dir` **and** `--config`, scratch `HOME` and `XDG_*`, an owned socket
    directory; the process identity is checked before it is signalled. **As built (M3):** `tests/rexcommon/isolated.rs`
    builds the server's environment from a clean map under `/tmp/dsr-<pid>`, takes the program from `DOGR_SHELL_REX`
    (there is no default, so a `rex` found on `PATH` can never be the owner's), signals only the child it started, and
    reports every process below it that is still alive after the stop (the terminals' `login` and shells) and every new
    Rex server. Run: `DOGR_SHELL_REX="<path>/Rex Server.rex/Contents/MacOS/rex" cargo test --test rex_live --
    --ignored --test-threads=1`. Three checks pass in about 2 seconds (first world, echo and resize, size owner).
    **Checked with the standalone program (2026-12-11).** Rex's release list (`blob.superlogical.com/api/releases/rex/stable`,
    version 1.0.1, commit `fd6318a2`) offers the `rex` program as a zip of its own. The macOS arm64 zip was downloaded to a
    scratch folder (its SHA-256 matched the list) and used as `DOGR_SHELL_REX`. It is the same build as the program inside
    `Rex Server.rex` (same version, commit and build time) but not the same file: it is thin (arm64 only) and ad-hoc signed,
    where the bundle's is universal and signed with the vendor's Developer ID. `rex_live` (4 checks) and `commands_rex_live`
    (6 checks) passed against it on a scratch server, and no Rex process was left. Not run with it: `rex_ssh_live`, the
    benchmark, the Intel zip, Linux and Windows. The scratch folder was removed.
  - SSH: a scratch `sshd` on a spare port with a scratch host key, and a **controlled client**: scratch ssh
    configuration (`-F`), explicit identity (`-i`, `IdentitiesOnly=yes`) and scratch `UserKnownHostsFile`, because
    `ssh` ignores `$HOME` and would otherwise read the owner's real keys and known hosts.
    **As built (M4, 2026-12-08):** `tests/rexcommon/sshd.rs` starts `/usr/sbin/sshd -D -e` as the ordinary user on a
    spare loopback port under `/tmp/dss-<pid>` (own host key, own `authorized_keys`, `PasswordAuthentication no`,
    `UsePAM no`). Every login runs a `ForceCommand` wrapper that throws the inherited environment away
    (`env -i`) and runs the asked command in the scratch environment of the Rex test folder, and
    `~/.local/bin/rex` of the scratch home is the `rex` the other computer "has", so the owner's `rex` and the owner's
    login shell setup never decide anything. The client uses `-F <scratch ssh_config>` (which replaces the user's and
    the system's files: scratch `UserKnownHostsFile`, `GlobalKnownHostsFile /dev/null`, `IdentityAgent none`) and
    `-i <scratch key>`. The helper signals only the `sshd` child it started, reports every process below it that is
    still alive after the stop and every process that names the scratch folder, and removes the folder by a checked
    prefix. The owner's `known_hosts` and `known_hosts.old` were compared by checksum before and after the runs: unchanged.
    Run: `DOGR_SHELL_REX="<path>/Rex Server.rex/Contents/MacOS/rex" cargo test --test rex_ssh_live -- --ignored
    --test-threads=1`. Five checks pass in about 5 seconds, and five runs in a row passed (`the_world_through_a_forward`,
    `discovery_finds_the_scratch_socket`, `no_server_is_not_found`, `a_refused_login_has_a_typed_answer`,
    `a_lost_link_is_seen_and_a_new_one_works`). `tests/rexcommon/live.rs` holds the helpers that `rex_live` and
    `rex_ssh_live` share, so both paths are checked with the same steps.
- **The command-line tool** (M2f and M4). `cli/tests/cli.rs` runs the real binary on stubs and files (bad sources,
  `bench` asking for a backend, `bench compare` with a refusal and `--force`, exit statuses). `cli/tests/live_cli.rs`
  and `cli/tests/live_bench.rs` are `#[ignore]` live tests that need `DOGR_SHELL_HC` and `DOGR_SHELL_REX`: they start
  scratch instances (a folder under `/tmp/dgr-`, a clean environment), check the records of every scenario on both
  backends (counts, no censoring, no loss, `skipped` where a series cannot exist, one warm-up marked), that a running
  backend needs `--allow-attach`, and that no `/tmp/dgr-` folder is left. Run:
  `cargo test -p dogr-shell-cli --test live_cli --test live_bench -- --ignored --test-threads=1`. The unit tests of
  `cli/src/bench/` cover percentiles, the record layout, `compare`, the marker scanner and the grid parser. The pump
  that reads an attachment cannot be built without a real adapter, so it is tested through the live runs.
- **The terminal commands and `dgr scratch`** (M7 phases 1 to 3b, the read-only part). The library tests run each command through
  `Terminals::execute` against a fake server (`tests/commands_herdr.rs`, `tests/commands_rex.rs`: every command, an
  unsupported command sends nothing, foreign and missing terminals, a Rex `rm` that refuses a session that still holds
  terminals; `layout` changes on Rex and none sent on herdr-core; the machine list, a file read and a document read on herdr-core and refused on Rex with nothing sent; a document write only with its version, and a core without `doc.set` refused for that command alone) and check the data types (`tests/commands_model.rs`: every command and reply survives a JSON round trip,
  the command names match the variants, key parsing, the text and JSON forms of an address, redaction, the envelope).
  The tool's own tests (`cli/tests/cli_terminals.rs`, `cli_scratch.rs`) run the real binary without a backend: no
  connection refused with exit status 2, a saved connection saved, chosen and forgotten, `scratch` asking for the program
  it needs and refusing a source option. `cli/tests/live_terminals.rs`, `live_scratch.rs` and the library's
  `commands_herdr_live.rs` and `commands_rex_live.rs` are `#[ignore]` and make their own instances (`DOGR_SHELL_HC`,
  `DOGR_SHELL_REX`, `--test-threads=1`); a kept instance is stopped by name at the end of each test, and the test checks
  that its folder and processes are gone. A fake that answered every `events.subscribe` with the same channel number made
  `every_command_is_answered_by_the_fake_core` fail in most runs; the fix was in the fake (it now hands out a new number
  for each subscription, as the core does), not a retry, because the library's own channel handling was correct.
- No live test ever connects to a running user session, and none touches the owner's Rex or herdr. (The tool's
  read-only commands may look at a running session; that is D21, not a test.)
- Continuous checks (M2g) run the commands of the next bullet on every push, without the `#[ignore]` live tests.
- Before a commit: `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  `cargo test --locked`, each with `--workspace`, and `git diff --check`.

## 14. Milestones

| Step | Content | Gate before it counts as done |
|---|---|---|
| M0 | This document. | Reviewed by the owner. |
| M1 (done 2026-12-07) | Workspace skeleton, model types with serde, fixture harness, `info` and `world` commands with a stub backend. M1 also holds the typed `Error`, the `Backend` trait (info and world only), `World::validate`, `World::redacted` and the change queue; the service traits of section 9.1 and the stream types are left to M2. | The cross-backend model fixtures of section 13 pass (25 tests, golden files in `tests/golden`). The field-by-field audit of `dogr-hc` is done; its findings are in sections 5 and 9, and `ScopedMachineId`, `TabId` and `label` versus `name` are in the types. |
| M2 (M2a done 2026-12-07: wire layer with frames, connection, channels and the D12 burst test; M2b done 2026-12-07: event lines, world mapping and `Watch`; M2c done 2026-12-07: attachments, input, observer rule, close table; M2d done 2026-12-07: the services and the named documents of the watch; M2e done 2026-12-08: the desktop runs on the library's types directly, with no facade; M2 is closed without the endpoint context and the start policy, see the note below the table) | herdr adapter: move the connection code out of `dogr-hc`; `dogr-hc` uses it. Documents and machine services included. | The inventory of section 9 is complete; `NOTICE` is in place; no private dependency remains; the desktop behaves as before; moved tests pass; a live test on an isolated core passes; the sketches of section 9.1 are types; every queue is bounded and the acknowledgment rule (D12) passes the 32 MiB burst test; connecting and calls are cancellable; the desktop's saved-file migration (section 9.3) is done; the live tests are split. |
| M2f (done 2026-12-09; command line, after M2, no desktop dependency) | Rename `bench/` to `cli/`, package `dogr-shell-cli`, binary `dgr` (D19). Add `watch` and the source `--socket`. Move `run` and `compare` under `bench`; the hidden `probe` subcommand comes with the first scenario. | `dgr info`, `dgr world` and `dgr watch` work against an isolated core (and against a fixture) with the output rules of section 11; the tests of the crate run the real binary; `README.md` shows the new name. Land it after the desktop's M2e work has merged, so the two do not edit the same files. |
| M2g (open-source readiness; `#[non_exhaustive]`, the Rust version, the feature sets, the documentation build and the workflow written 2026-12-10, D49) | What is left: the first tag (D20). The workflow has run on GitHub and is green on macOS and Linux (D49 (4)). | The workflow passes on a clean clone without the desktop; the library builds with `--no-default-features`; the first tag can be cut (D20). Before it is cut, the numbers of `src/tested.rs` are checked against the backends of the day (D50 (5)). |
| M3 (done except the snapshot restore spike, 2026-12-08: wire link and control connection, snapshot walker, APC filter and stream decoder, attachments with input and resume, world mapping and `Watch`, ownership calls, live tests on an isolated Rex) | Rex adapter, local: control and data sockets, APC filter, snapshot boundary, world mapping, input with D11, resize and ownership. | The parser and protocol fixtures pass; an **offline snapshot restore spike** in the desktop's test tree restores a synthetic snapshot (alternate screen, Unicode, scrollback, a non-ground parser continuation) with libghostty 1.0.2; a live test on an isolated Rex attaches, types and resizes. The spike includes a kitty image, a bounded decode and a peak-memory reading (the same cases were run by hand on 2026-12-08 against real captures, see `docs/rex-live-research.md` section 3; the automated spike has to reproduce them with fixtures that hold no Rex bytes until Q6 is answered); the D11 fixtures pass; resize evidence arrives in order; the automatic-reply policy (Q11) is decided. |
| M4 (done 2026-12-09: Rex over SSH (`ssh` module, `rex::tunnel`, scratch `sshd` live tests), the live sources `--socket` and `--rex`, the five scenarios, `bench run` and `bench compare`, D26) | Rex over SSH, and the scenarios `first_byte`, `live_ready`, `ready_offset`, `echo_latency`, `resize_settle` on both backends. | The probe protocol is published (`cli/src/probe.rs`, `dgr-probe/1`); loss accounting is in every record; `compare` rejects incompatible configurations. All three hold (tests `cli`, `live_cli`, `live_bench` and the unit tests of `cli/src/bench/`); the first numbers are in section 12.4. Not measured through SSH yet: the `transport` scenario is M6. |
| M5 | Desktop integration: backend choice when a machine is created; the client reads `Restore`. | One machine of each backend works in the same UI. |
| M6 (`world_latency` D43, `input_integrity` D44, `flood` D45, `scale` D46, `reconnect` D47 and `transport` D48 done 2026-12-10: all six scenarios) | Nothing of the scenarios is left; what the numbers do not cover is listed in section 12.4 ("Not measured"). | Delivered-versus-generated accounting exists (D45); the slow-consumer behavior of Rex is recorded for one point (16 MiB, 2 s: nothing lost, section 6), and still to be recorded for a longer stall. |
| M7 (phases 1 and 2, `layout`, the read-only commands, `machine add`, `rm`, `connect`, `rename`, `exec`, `doc set`, `put`, `file edit` and `file write` of phase 3 done 2026-12-10; D30 to D42) | Terminal commands of `dgr`, in three phases (section 11.1), with the `Terminals` trait and the `Command` and `Reply` enums behind them (D30 (5)). | Phase 1: the same command sequence runs on a scratch herdr-core and a scratch Rex and gives envelopes of the same shape (`live_terminals`, `commands_herdr_live`, `commands_rex_live`); a command that one backend lacks fails with `unsupported` (exit status 3); the safety rules of D30 have tests (a saved connection is read-only until it is saved with `--write`, the tool touches only its own terminals, a reused id is not taken for ours); every `Command` and `Reply` variant survives a JSON round trip and the command names match the variants (`commands_model`). Phase 2: `read` gives the text and refuses the other backend's way with `unsupported`; `wait` ends on an exit, an activity, a text and a limit, and the limit is exit status 4 with a normal envelope (`commands_herdr`, `commands_rex`, `commands_model`, the two live files and `live_terminals`). Phase 3a: `layout` splits, moves, swaps and resizes on Rex and ends with `unsupported` (exit status 3, before the safety check) on herdr-core, every terminal it names has to be ours, and a terminal it starts is ours (`commands_rex`, `commands_herdr`, `commands_model`, `commands_rex_live`, `live_terminals`). Phase 3b (read-only): `machine ls`, `file read` and `doc get` answer on herdr-core and end with `unsupported` (exit status 3, nothing sent) on Rex; `--redact` hides the machine list and refuses the other two (`commands_herdr`, `herdr_services`, `commands_model`, `commands_rex`, `cli_terminals`, `commands_herdr_live`, `commands_rex_live`, `live_terminals`). Phase 3c-1: `machine add`, `rm` and `connect` work on a scratch herdr-core (a machine added, connected by name and by id, removed; a target nothing listens on refused) and a scratch Rex (a host added, a taken label refused ignoring case, removed; `connect` is `unsupported`); a field of the other backend is refused before anything is sent; the tool changes only machines it added unless `--force` (`commands_model`, `commands_herdr`, `commands_rex`, `rex_hosts`, `term`, `saved`, `cli_terminals`, `commands_herdr_live`, `commands_rex_live`, `live_terminals`). Phase 3c-2: `machine rename` works on both backends and keeps the machine's id (D37); `exec` runs a program on a scratch herdr-core (output, code, exact bytes, input, variables, folder, a limit that ends the program, a missing program and an unknown machine refused) and is `unsupported` on a scratch Rex; a program that did not end with code 0 is exit status 5; a saved read-only connection refuses it (`commands_model`, `commands_herdr`, `commands_rex`, `herdr_services`, `term`, `render`, `cli_terminals`, `commands_herdr_live`, `live_terminals`). Phase 3c-3a: `doc set` writes a document on a scratch herdr-core only with the version that was read (first write version 0, a stale version is a conflict that changes nothing, a value from the standard input, `null` and plain words refused, an unknown machine refused) and is `unsupported` on a scratch Rex; a saved read-only connection refuses it (`commands_model`, `commands_herdr`, `commands_rex`, `herdr_services`, `term`, `cli_terminals`, `commands_herdr_live`, `commands_rex_live`, `live_terminals`). Phase 3c-3b: `put` saves a file beside a terminal this tool made and gives back its path (D40); `file edit` replaces exact texts in a text file on a scratch herdr-core, all or none, keeps its permissions, refuses a relative path with no `--cwd` and leaves the file as it was after every refusal, `file write` writes a whole file on a scratch herdr-core and by default only makes a file that is not there (a file in the way is a `conflict` with the action `file_exists` and stays as it was; `--replace` replaces it and keeps its permissions); and the three are `unsupported` on a scratch Rex (`commands_model`, `commands_herdr`, `commands_rex`, `herdr_services`, `herdr_wire`, `term`, `cli_terminals`, `commands_herdr_live`, `commands_rex_live`, `live_terminals`). Not built: a golden JSON file per command, a generated command table for `README.md` (it is written by hand), a shared conformance test for a third backend, and the rest of phase 3 (`attach`, `resize` and a command that shows the arrangement). |

M3 and M4 together are the owner's "local plus SSH" first milestone for Rex.

**How M2 was closed (owner's decision, 2026-12-08).** The desktop reaches the core through `hc connect` (a transport the caller starts), so the direct-socket endpoint rules, `EndpointContext` (D17) and `StartPolicy` of section 8 had no user in M2 and were left out of it rather than built without a caller. They stay in the design for the first user that connects to a socket itself (the benchmark tool or a Rex-style transport); Q4 stays open until then. The desktop's side of M2e (measured speed and memory before and after, the saved-file migration, the split of the live tests) is recorded in the desktop repository's `docs/design.md`, "Shared terminal backend library".

## 15. Open questions

| # | Question | Why it matters | Plan |
|---|---|---|---|
| Q1 | Who edits layout when the backend owns it (Rex) and when the client owns it (herdr-core)? | Splits, tab moves and swaps differ per backend. | **Answered 2026-12-09 (D29).** Rex: the server owns it; the client calls `RexLive::split_block`, `move_block`, `swap_blocks`, `resize_split` and `new_window` and reads the result from the watch. herdr-core: the client keeps its own layout document. Still open: floating layers, zoom and window order on Rex. |
| Q2 | Does a Rex home server proxy a remote host's terminals, or does the client connect to each host? | Changes what a "machine" is on Rex and whether one connection serves several machines. | **Answered 2026-12-08.** No proxying: a Rex server keeps only a list of other servers (label and endpoints); the client connects to each itself. With two scratch servers the home server's session list stayed empty and `-S LABEL` reached the other server directly. A machine on Rex is one server endpoint. The host list is shown by `machine ls` as address-book entries (D35). |
| Q3 | Will snapshots from newer Rex versions stay readable by libghostty 1.0.2? | The format is declared unstable. | **Answered for Rex 1.0.1 on 2026-12-08** (section 10 and `docs/rex-live-research.md` section 3): real snapshots restore with the continuation, images and long history, the end is found by the record walk, and damaged input is refused. Still open: another Rex version (format is unstable; record the snapshot version per run), animated or very large images. |
| Q4 | Does a direct herdr socket behave exactly like `hc connect` for endpoint discovery and a restarted core? | Local hop count and startup. | **Mostly answered 2026-12-10.** The session lookup is built (D51: `--herdr[=SESSION]` and `herdr::endpoint` follow `hc`'s own rules and were checked against a real scratch core, `the_endpoint_rules_find_the_scratch_core`). The socket it finds is the one `hc` would use, and `info`, `world`, `watch` and the benchmark's attachments work over it against a scratch core (`cli/tests/live_cli.rs`, `live_bench.rs`; 0 extra processes in the benchmark's `hops`). A saved connection keeps the session name, so it finds a core that restarted in the same place. Still open: what a restarted core does to a connection that is already open (the tool opens one per command, so it has not been needed). |
| Q5 | Does a Rex instance with its own `--listen`, `--state-dir` and `--config` stay fully isolated from the owner's? | Safe live tests. | **Answered 2026-12-08: yes.** Recipe in section 10 and `docs/rex-live-research.md`. A test must also pass `-S` explicitly, set `REX_AUTOSTART=0` and never run `rex server install`. |
| Q6 | May recorded Rex traffic be kept in this public repository? | Rex is closed source. | Hand-built fixtures only; check Rex's terms before publishing transcripts. |
| Q7 | Mouse and wheel as structured Rex events? | Rex has `mouse` and `wheel` events with schemas the server publishes. | Out of scope until the desktop needs it; also the likely answer for Rex mouse input beyond ASCII. |
| Q8 | Windows named pipes for both backends. | The desktop targets Windows later. | One `transport` module per OS; test on Windows. |
| Q9 | Does the server's own method schema (`GET /api/help`) show any binary-safe input route beyond `terminal.write`? | D11 limits Rex input to UTF-8. Rex is not installed on this machine, so only the published documentation was searched. | **Answered 2026-12-08: no binary-safe route.** D11 stands: Rex input is UTF-8 text through `terminal.write` or structured events; `BinaryInput` is not offered on Rex. |
| Q10 | Which Rex events or calls give cwd, foreground process, title and program status changes, and is "waiting" the same as `Blocked`? | The desktop's pane rows need them. | **Answered 2026-12-08.** Title, working directory and program status (OSC 0 or 2, OSC 7, OSC 7501) arrive inside the terminal stream as the program prints them; `title`, `pwd`, `process`, `program_status` and `ports` are pull methods that agree with them. No event announces a change. "Waiting" is the OSC 7501 state `blocked` (states: idle, working, blocked, done, failed). Parse the stream; use the pull methods for the first value. **As built (D23):** the world does not parse streams; the watch asks the pull methods on a slow tick. |
| Q11 | Should the client's automatic terminal replies reach a Rex program? | The Rex server hosts the terminal and answers queries itself. Dropping the client's replies is right only if the server answers every query class; a duplicate reply can confuse a program. | **Answered 2026-12-08.** The server answers every query class itself, so the client's automatic replies must not reach a Rex program (they would be duplicates). Dropped and counted stays the rule. |
| Q12 | What is a Rex server's stable identity for `MachineId`? | Ids must survive an endpoint change. | **Answered 2026-12-08.** Use `host_id` from `server.status` (also on every block of `session.list_blocks`). It stays the same while the state directory stays and changes with a new one; Rex says it means nothing beyond "same files". `instance_id` changes at every start and must not be used. |
| Q13 | Who answers a program's color queries, and when does a `Theme` update replace the client's own theme? | A Rex snapshot and `theme` messages carry colors; the client has its own theme. Two authorities would disagree. | **Answered 2026-12-08.** The server answers colour queries, from the colours set by `terminal.set_theme`, which applies at once only when the caller owns the block or no client does. Before a theme is set it does not answer OSC 10, 11 and 12. The client therefore sends its theme with `set_theme` when it owns the pane, keeps its own reply path off, and applies the `theme` APC message to its screen. |
| Q14 | Does the client need a call that sends a paste and the Enter key as one unit? | Today the quick-command text and its return go as one `Bytes` call, which works, but a paste with Enter differs on Rex (native paste event). | Add a batch input only if the desktop needs it. |
| Q15 | Where does the helper that creates an isolated instance live: in the `cli` crate, or in the library behind a feature? | D21 needs it for `bench run`; the desktop has its own copy in `dogr-hc`. | **Answered 2026-12-09: the `cli` crate.** `cli/src/instance.rs` (`Scratch::start_herdr`, `start_rex`, `shutdown`, `resolve_program`; Unix only, a folder under `/tmp/dgr-`, a clean environment, only its own processes stopped). **Since D31 the same helper also keeps an instance** for `dgr scratch` (`Life::Kept`, `Scratch::keep`, `Kept::{list, find, stop}`). The library keeps its test helpers in `tests/`; nothing asked for a shared feature, so it stays out of the public API until the desktop wants it. |
| Q16 | Can `rust-version` be lower than the newest compiler? | The value is the newest compiler, which forces every outside user onto it. | **Answered 2026-12-10 by the owner: no, stay on the newest** (1.100.1, the desktop's pin too, D49). What was measured: the library compiles on 1.94.1 and 1.98.1, and not on 1.85.0. Reopen it if an outside user needs an older compiler. |
| Q17 | Which Rex server methods give a block's screen as text and wait for a block to stop? | `dgr read` and `dgr wait` (D30) need them: the library never parses terminal text, so without a server method the commands are `unsupported` on Rex. herdr-core has `terminal.read` and `terminal.wait`; the `rex` program has `capture` and `wait`, but their server methods were not read. | **Answered 2026-12-09 (phase 2, D32).** `read` on Rex is `com.superlogical.terminal.format` (`format: text`, `trim: true`, `max_bytes`), with `blob_read` for the parts of a long answer; it always starts at the oldest line, so `--lines` is `unsupported` on Rex. `wait` on Rex has no server call (section 5.4), so it asks `com.superlogical.terminal.program_status` every 250 ms; a terminal that is gone is the ending and no exit code is known. Both were checked on a scratch Rex 1.0.1 and in the fake-server tests. |
| Q18 | What is a terminal's address in the output of the new commands, and what does `run` do on Rex? | `ls` must print an address that every other command accepts back. herdr-core names a terminal `t7` (or `machine/t7`); a Rex terminal is a block of a session, and a call needs both. | **Answered 2026-12-09 (phase 1).** `ls` and `get` print `address` (the typed form, for herdr-core `{"herdr":{"machine":{...},"native":"t1"}}`), `text` (the form for a command line) and `pane`. The text form is `herdr:<id>` (a bare `t7` is accepted too) and `rex:<session>/<block>` (the prefix may be left off, because only a Rex address holds a slash); both convert to the typed form and back without loss (`a_terminal_has_a_text_form_and_a_json_form`) and were checked against the real names of a scratch core and a scratch Rex. `run` on Rex always makes a new session with one window and one shell block; it has no `--session` option and takes no program, folder, label or keep (section 11.1, as built). |
| Q19 | What is the common key vocabulary of `keys`? | `Command::Keys` has to mean the same on both backends. `hc keys` takes names such as `enter`, `esc`, `tab`, `up`, `ctrl+c`, `alt+x`, `f5` (checked with `hc keys --help` on 2026-12-09). `rex send-key` takes Rex's key binding syntax with modifiers joined by `+` (`ctrl+c`, `shift+left`), can name a physical key (`[Slash]`), can send only a press or only a release, and reads printable keys as a US layout (checked with `rex send-key --help` on 2026-12-09). Both use the `modifier+name` form, so a common subset is plausible, but the two name lists were not compared. | **Answered 2026-12-09 (phase 1).** The common subset (`src/commands/key.rs`): lower-case letters and digits, `space`, `enter`, `esc`, `tab`, `backspace`, `delete`, `insert`, `home`, `end`, `pageup`, `pagedown`, the four arrows and `f1` to `f12`, with `ctrl+`, `alt+` and `shift+` in front. Parsing is lenient about case and the canonical form lists the modifiers in the order ctrl, alt, shift. herdr-core gets the canonical text, Rex gets a `block.event` key event. A live test on each backend (`named_keys_reach_the_program_as_the_bytes_a_terminal_sends`) presses 20 keys into `cat -v` and compares the bytes. A physical key (`[Slash]`), a lone release, a name like `f13` or `meta+c` and a combination that is not in the subset are refused before anything is sent (`keys_outside_the_subset_are_refused`). |

## 16. Sources

- herdr-core: `schema/README.md`, `docs/security.md` ("State and endpoints"), `schema/hc.openrpc.json`, and the
  client's connect-or-start code.
- Rex: the API reference and the documentation published by the server (`/llms.txt`, `/api/help`), the Lua
  reference for terminal block methods, the CLI reference (`rex server run`, `rex send`), "Remote access" and
  "Installation".
- Ghostty snapshot format: `src/terminal/snapshot/main.zig`, `record.zig`, `envelope.zig` and the guide
  `snapshots.md` (libghostty-vt tag `vt-1.0.2`).
- Third-party Rex clients: rexy (MIT, read for SSH tunnelling) and rex-linux (no license, read for design only,
  nothing copied).
- Second-round source audits of the desktop's current code (world model, services and lifecycle, terminal stream and
  input), 2026-12-07. Their findings are merged into sections 2, 5, 6, 7, 8, 9, 13, 14 and 15. The reports are
  working notes outside this repository.
