# Dogr Shell

**The backend adapter for ADEs (agentic development environments).** One model of machines, workspaces, tabs and panes,
and one set of terminal commands, over whichever terminal backend sits underneath. Change the backend; what stands above
it stays the same.

Dogr Shell is a Rust library plus a command-line tool, `dgrs`. It is not an ADE, a user interface or a terminal emulator:
it is the layer an ADE stands on, and it depends on no UI toolkit. Today it speaks to
[herdr-core](https://github.com/herdrdev/herdr-core), its fork [dogr-backend](https://github.com/mithyer/dogr-backend) (which keeps every terminal's history on disk) and [Rex](https://www.superlogical.com/rex/docs/reference/api).

## What it is for

| Use | What you get | State |
|---|---|---|
| Build your own ADE | One session model (machines, workspaces, tabs, panes), terminal attachments with live output, input and resize, and the same calls on every backend. Pick a backend for each machine, change it later, and the interface above does not change. [Dogr Desktop](#used-by) is built this way. | Built. Dogr Desktop runs on both backends. |
| Measure the backends against each other | `dgrs bench run` runs the same eleven scenarios on each backend (first byte, echo latency, resize, floods of output, many terminals, reconnection, the cost of SSH, and more), and every record counts what was lost. `dgrs bench compare` refuses to compare runs whose setups differ. | Built. The first numbers are in `docs/design.md`, section 12.4; a real network is not measured yet. |
| Bring your own backend | Implement the library's traits (`Terminals`, `Live` and the services) for a new backend, and say what it cannot do (`unsupported`). The interface above and the `dgrs shell` commands then work on it, and a better backend can be set beside the existing ones. | Designed for it: the steps are in `docs/design.md`, section 11.1 ("Adding a backend later"). There is no third backend yet and no shared conformance test, and `dgrs` needs a source flag for the new backend. |
| Drive terminals without a screen | `dgrs shell run`, `send`, `keys`, `read` and `wait` start, type into, read and wait for terminals on either backend, and `--json` prints a structured envelope, so an agent, a script or a CI job can operate a workspace. | Built. |
| Develop an interface without a live backend | Built-in synthetic worlds (`--stub`), saved world files (`--fixture`) and golden files give an interface something to draw before any backend runs. | Built. |
| Try a backend safely | `dgrs scratch` starts an isolated herdr-core or Rex of its own and removes it afterwards, so a test never touches the session you work in. | Built. |

## Backends

| Backend | How it is reached | What only it has here |
|---|---|---|
| [herdr-core](https://github.com/herdrdev/herdr-core) | The core of this computer, by session name or socket. Its other machines are reached by the core itself. | Files, named documents, running a program on a machine, saving a file beside a terminal, labels and keep-alive. No `layout` commands: the layout is a document the client edits. |
| [dogr-backend](https://github.com/mithyer/dogr-backend) | A fork of herdr-core 0.1.23 (command `dgrn`, builds `0.1.23-d<N>`) that runs beside a herdr-core with its own names: `--dogr-backend[=SESSION]`, the variables `DGRN_SOCKET` and `DGRN_SESSION`, the folder `dogr-backend`. It speaks herdr-core's wire, so the herdr adapter serves it. | Everything herdr-core has, and a terminal's stored history read as pages of rows at a width, counted, copied and searched (`history-info`, `history`, `history-copy` and `history-search`), so a viewer need not keep the whole scrollback in memory. |
| [Rex](https://www.superlogical.com/rex/docs/reference/api) | The Rex server, on this computer or by `ssh://` (the system `ssh` forwards the server's Unix socket). The library speaks the server's socket API. The `rex` command-line program is used only to find the socket (`rex server status`), to start a local server when a caller asks (`rex server start`) and to run scratch servers for tests; how the server was started does not matter, and the Rex app is not required. | `layout` (split, move, swap, resize, new window) and a screen snapshot on attach. No files, documents, program running, labels or keep-alive. |
| Yours | Implement the traits; see "Bring your own backend" above. | Whatever it offers; the rest is `unsupported`. |

Where a backend has no counterpart, a command ends with exit status 3 and sends nothing. The tables under
"The `dgrs` tool" list every call each backend is asked.

## Used by

**[Dogr Desktop](https://dogr.dev/desktop)** is a native desktop app (macOS, Windows and Linux) for terminals and
coding agents, on this computer and on machines reached over SSH. It is built on this
library: when you add a machine you choose herdr-core or Rex, and every screen above is the same for both. Its source
is open (Apache-2.0): [mithyer/dogr-desktop](https://github.com/mithyer/dogr-desktop) holds this library as the
`dogr-shell/` submodule, so it is also the largest example of using it.

## Scope

- Normalize session discovery, terminal layout, and the operations each backend supports.
- Keep initial terminal state, live output, keyboard input, resize rules, and reconnection behind backend adapters.
- Keep rendering, desktop UI, and machine configuration outside this library. This project is not a shell or terminal emulator.

## Three ways to use it

| Use | How | State |
|---|---|---|
| Inside Dogr Desktop | A path dependency on the `dogr-shell/` submodule. | Built; Dogr Desktop runs on the library's types and offers herdr-core or Rex when a machine is added. |
| As a library in your own program | A git dependency with a release tag, `dogr-shell = { git = "https://github.com/mithyer/dogr-shell", tag = "v0.2.0" }`. Not on crates.io yet (`publish = false`; see the design, D20). | The newest tag is `v0.2.0` (2026-12-14). |
| As a command-line tool | One program, `dgrs`. What talks to a backend stands behind `shell`: look at its world (`dgrs shell info`, `world`, `watch`) and work on its terminals (`dgrs shell ls`, `run`, `send`, `keys` and so on). Beside it: `bench` measures backends against each other, `use` and `scratch` manage connections and scratch backends, and `version` says what this release was tested with. | Built (`cargo run -p dogr-shell-cli -- ...`). Sources: built-in synthetic worlds (only when asked for with `--stub`), a saved world file, a running herdr-core or a running Rex (also over SSH), or a connection saved with `dgrs use`. |

Cargo features: `herdr` (the herdr-core adapter) and `rex` (the Rex adapter; it brings in `tungstenite` for the WebSocket framing), both on by default.

**Rust version.** The crate follows the newest stable compiler (`rust-version` and `rust-toolchain.toml` say which: 1.100.1 on 2026-12-10), the same one Dogr Desktop uses, and promises no older minimum. It happens to compile on 1.98.1 and 1.94.1 today; do not depend on that. **Growing enums.** Most public enums (errors, capabilities, states, outcomes, input kinds) are `#[non_exhaustive]`: keep a catch-all arm in a `match`. The list and the rule are in `docs/design.md`, D49.

## Status

Early stage. The first tag is `v0.1.0` and the newest is `v0.2.0` (both 2026-12-14; `v0.2.0` renames the tool from `dgr` to `dgrs`, design D57). Before 1.0 there is no stable API: a minor version (`0.3.0`) may break it and a patch version (`0.2.1`) does not (design D20).

| Part | State |
|---|---|
| Unified model, typed error, fixture backend | Done. |
| herdr-core adapter | Done: connection, world watch, terminal attachments with input and resize, and the services a desktop needs (documents, machine administration, running a program, starting and killing terminals, file transfer). |
| Rex adapter | Done, for a server on this computer and over SSH: control connection, world watch, terminal attachments with snapshot restore, input, resize and size ownership. Checked against a real Rex on an isolated socket, and over SSH against a scratch `sshd`. |
| Calls Dogr Desktop uses | Done: the small `live::Live` trait (show the world, start a terminal, attach, stop, close; implemented by `herdr::HerdrLive` and `rex::RexLive`), closing one Rex block without ending its session, and the Rex layout calls (split, move, swap, resize a border, new window). |
| dogr-backend and its history | Done in the library (`BackendKind::DogrBackend`, the `TerminalHistory` service, the capabilities `PagedHistory` and `HistorySearch`) and in the tool (`--dogr-backend`, four history commands). Checked against dogr-backend's published OpenRPC schema, a scripted fake core, and a real scratch dogr-backend on 2026-12-16 (every command; not yet a history of millions of lines, the `building` state, or a terminal of another machine). |
| dogr-backend's folder questions | Done in the library (`Capability::FolderAccess`, `Terminals::folder_access`, the types `FolderAccess`, `FolderQuestion` and `ProtectedFolder`): reads which folders macOS is asking the person about, for a dogr-backend run from its Mac app. Checked against the published schema and a scripted fake core; not yet against a real macOS question. Not a `dgrs` command. |
| dogr-backend's resume arguments | Done in the library (`Capability::ResumeArgs`, `Terminals::resume_args`, the type `ResumeArgs`): reads single arguments, by name, of the command that starts a terminal's program again, so a viewer knows which session of an agent a terminal shows. Needs dogr-backend 0.1.23-d5. The command `dgrs shell resume-args` reads the same (design D61). Checked against a scripted fake core; the command also on a scratch dogr-backend 0.1.23-d5. |
| `dgrs shell` terminal commands | Done, through one library trait (`terminals::Terminals`): `ls`, `get`, `run`, `kill`, `rm`, `label`, `keep`, `send`, `keys`, `interrupt`, `read`, `wait`, `layout`, `machine ls`, `machine add`, `machine rm`, `machine connect`, `machine rename`, `exec`, `doc get`, `doc set`, `put`, `file read`, `file edit` and `file write`. Not commands yet: `attach`, the size of a terminal and a view of the arrangement (see "What `dgrs` does not do yet"). |
| `dgrs use` and `dgrs scratch` | Done: saved connections, and scratch backends to try commands on. |
| Benchmark | Done: `dgrs bench run` (eleven scenarios, both backends) and `dgrs bench compare`. |
| Shared conformance test for a new backend | Not built. A backend today passes the tests the two existing ones have. |
| Release | Tag `v0.2.0`, by git address only: `cargo install --git https://github.com/mithyer/dogr-shell --tag v0.2.0 dogr-shell-cli --locked` installs `dgrs` (it needs Rust 1.100.1 or newer, see "Rust version" above; an older compiler stops with a clear message). The first tag, `v0.1.0`, installs the same tool under its old name `dgr`. No prebuilt binaries and no crates.io (D20). The workflow is green on macOS and Linux (design D49). |

## The `dgrs` tool: commands and the backend calls behind them

`dgrs` goes through the library, so one command runs on either backend. The tables say what each command does and which
calls of herdr-core and of Rex it makes. The facts are from the code (`src/herdr/`, `src/rex/`) and the design page
(sections 10 and 11).

### Commands

Everything that talks to a backend is typed behind `shell`: `dgrs shell ls`, `dgrs shell run -- sh`. The commands of the
tool itself (`use`, `scratch`, `bench`, `version`) stand at the top. `--json` and `--redact` work anywhere; the source
options (`--herdr`, `--rex`, `-c`, `--stub`, `--fixture`) go with the command that uses them. A backend command typed without
`shell` (`dgrs ls`) is refused with a tip that names the right line.

| Command | What it does | Changes anything on the backend? |
|---|---|---|
| `dgrs version` | The version of the tool and of the library, and the backend versions this release was tested with (herdr-core 0.1.23, protocol generation 1; Rex 1.0.1, API revision 31). `dgrs shell info` of a running backend adds a `tested` entry that says whether the running version is the same, newer or older than the tested one. It is information: a backend is never refused because of its version. | No (contacts no backend) |
| `dgrs shell info` | Which backend, its version, and what it can do (the capabilities a client decides by). | No |
| `dgrs shell world` | One snapshot of the world: machines, workspaces, tabs, panes. A table on a terminal, JSON when piped. | No |
| `dgrs shell watch` | The world again at every change, one JSON object per line, until the backend goes away. | No |
| `dgrs shell ls` | The terminals of the backend, one per line, each with the address every other command accepts. | No |
| `dgrs shell get <address>` | One terminal: its address, title, folder, program and state. | No |
| `dgrs shell run [-- program args]` | Starts a terminal (a program, or the machine's own shell) and prints its address. `--cwd`, `--label key=value`, `--keep` and `--size COLSxROWS` are accepted where the backend can do them. | Yes: one new terminal. Needs a connection that allows changes. |
| `dgrs shell kill <address>` / `dgrs shell rm <address>` | Ends the program of a terminal this tool made / removes what is left of it. | Yes, only terminals this tool made |
| `dgrs shell label <address> key=value...` / `dgrs shell keep <address> [--off]` | Sets labels (`key=` removes one) / chooses whether a terminal whose program is lost gets a shell instead of closing. | Yes, only terminals this tool made |
| `dgrs shell send <address> <text>` / `dgrs shell keys <address> <key>...` / `dgrs shell interrupt <address>` | Pastes text and presses Enter after it (`--no-enter` leaves it out, on Rex only: herdr-core pastes and presses Enter in one call) / presses keys such as `ctrl+c` or `up enter` / presses `ctrl+c`. | Yes, only terminals this tool made |
| `dgrs shell read <address> [--lines N \| --all]` | Prints the text of a terminal. herdr-core gives the screen, and with `--lines N` also N lines of history above it; Rex gives the whole scrollback and the screen (`--all`, also the default). The other backend's option ends with exit status 3. `--redact` is refused: a screen cannot be made safe to share. | No (only reads) |
| `dgrs shell history-info <address> [--grid COLSxROWS]` | Counts what the stored history of a terminal holds at a width: the state (`ok`, `gap`, `disabled`, or `building` with its progress), the first readable line, the first line that is still live, and the number of rows once they are counted. dogr-backend only; the others end with exit status 3. | No (only reads) |
| `dgrs shell history <address> [--grid COLSxROWS] [--limit N] [--up ROWS \| --before PLACE \| --after PLACE \| --around PLACE \| --row ROW]` | Prints a page of rows of the stored history, at most 512, cut at the width (the newest rows without a place). A place is `SEQ` or `SEQ.SUB`, as the page prints it; the last lines of the page say how to ask for the older and the newer one. dogr-backend only. `--redact` is refused. | No (only reads) |
| `dgrs shell history-copy <address> --from SEQ[.SUB]:COL --to SEQ[.SUB]:COL [--cols COLS]` | Prints the text between two cells of the stored history; the rows of a line are joined and a line ends with a newline. dogr-backend only. `--redact` is refused. | No (only reads) |
| `dgrs shell history-search <address> <text> [--regex] [--before SEQ:BYTE] [--cols COLS] [--limit N] [--scan-lines LINES]` | Searches the stored history for a text (a letter matches in either case; with `--regex` the text is a regular expression matched per line, which needs a dogr-backend that announces `regex_search`), newest match first, in a window of lines; the last line says where to go on (`--before`) or that the oldest line was reached. `--limit 0` only counts. dogr-backend only. `--redact` is refused. | No (only reads) |
| `dgrs shell resume-args <address> --name ARG [--name ARG ...]` | Says how the program in a terminal would be started again, as the program itself reported it: its name, its folder and the value of each asked argument, for example `--name --session` for the session a coding agent is in. `no resume command` while the program reported none. Only dogr-backend 0.1.23-d5 or newer keeps it; other backends end with exit status 3. `--redact` is refused. | No |
| `dgrs shell wait <address> [--idle] [--done] [--blocked] [--output TEXT] [--timeout SECONDS]` | Holds until the program ends (always), reaches an activity, prints the text after the wait began, or the limit passes (default 180 seconds). The JSON has `reason` (`exit`, `state`, `output`, `timeout`), `exit_code` and `signal` on herdr-core (Rex does not say how a program ended) and `waited_ms`; a limit is exit status 4. The activities end a wait only for a program that reports one (a coding agent), not for a plain shell. | No (only reads) |
| `dgrs shell layout split <address> [--place right\|left\|below\|above] [--ratio SHARE]` | Starts a shell beside a terminal and prints the new terminal's address. `--ratio` is the share the left or upper part gets, above 0 and below 1 (an even split without it). Rex only; on herdr-core it ends with exit status 3. | Yes: one new terminal and a new arrangement. Only beside a terminal this tool made. |
| `dgrs shell layout move <address> <beside> [--place ...] [--ratio SHARE]` / `dgrs shell layout swap <a> <b>` | Moves a terminal into a new split beside another / swaps the places of two terminals. All the terminals of one command must be in one Rex session. | Yes, only terminals this tool made (every one named) |
| `dgrs shell layout resize <before> <after> --along horizontal\|vertical --ratio SHARE` | Moves the border between two terminals; name the left (or upper) one first and say how the two sit. | Yes, only terminals this tool made (both) |
| `dgrs shell layout new-window <address>` | Adds a window with one shell to the session of a terminal, without taking the view of anyone who looks at the session, and prints the window and the new terminal. | Yes: one new terminal. Only in a session of a terminal this tool made. |
| `dgrs shell machine ls` | Lists the machines the backend reaches: its own host first, then the ones added to it, each with the name and id that `--on` takes. On herdr-core every entry has a link state. On Rex the rest are the server's host list: `address book` entries with their `endpoints` and no link state, because Rex only keeps the addresses and a client connects to each itself. `--redact` hides the names, hosts, routes and endpoints. | No |
| `dgrs shell machine add [NAME] (--ssh DESTINATION \| --via COMMAND [--session NAME] [--temporary] \| --endpoint ADDRESS...)` | Adds a machine. On herdr-core give `--ssh` (a destination such as `user@host`, or a name from your ssh configuration) or `--via` (a command that runs a shell line given as its last argument; it needs a NAME), and the core connects the machine before it answers, which can take a while or end with words that say what to do (a login, a host key). On Rex give a NAME and one or more `--endpoint` addresses; Rex only stores them. A field of the other backend, both or neither way, an empty text or a name over 64 characters (Rex) is refused with exit status 2 before anything is sent; a name that is already used is `conflict`. The answer is the machine as the backend saved it. | Yes: a new machine, which the tool then counts as its own for 180 days |
| `dgrs shell machine rm MACHINE [--force]` | Removes an added machine (the name or id that `machine ls` shows; an id wins over a name). Its terminals there keep running; only this backend forgets the machine. The backend's own machine is refused (exit status 3). A machine that this tool did not add needs `--force`. | Yes, only machines this tool added (unless `--force`) |
| `dgrs shell machine connect MACHINE [--force]` | Dials an added machine again now and waits for the answer (herdr-core only; a Rex client dials a host itself, so there it ends with exit status 3). Prints the machine with its link state after the attempt. | Yes, only machines this tool added (unless `--force`) |
| `dgrs shell machine rename MACHINE NAME [--force]` | Gives an added machine a new name (the old one is the name or id that `machine ls` shows; an id wins over a name). The machine keeps its id, its link and its terminals; addresses that use the old name stop working. herdr-core refuses a name another machine has; Rex compares names without case, allows 64 characters and puts the host back with every field it had (a host declared in the server's configuration file is refused: edit the file). The backend's own machine is refused (exit status 3), a blank name is exit status 2. Prints the machine as saved. | Yes, only machines this tool added (unless `--force`) |
| `dgrs shell exec [--on MACHINE] [--cwd DIR] [--env NAME=VALUE]... [--timeout SECONDS] [--stdin] (--line TEXT \| -- PROGRAM [ARGS...])` | Runs a program (or one line for the machine's shell) on a machine of the connection and waits for it to end. On a terminal the exact bytes of its output go to standard output, its error bytes to standard error, and a `note:` line on standard error says how it ended when that was not a plain success (exit code, signal, time limit, output cut). Piped, the JSON envelope: `code`, `signal`, `stdout`, `stderr`, `truncated`, `timed_out`, `elapsed_ms`, and the exact bytes as `stdout_base64` and `stderr_base64` when the text lost something. `--stdin` passes the tool's own standard input (at most 8 MiB, read before any connection); a program with no limit gets 60 seconds. A program that ran and did not end with code 0 is exit status 5 (the JSON is still `ok: true`); a program that cannot be started is exit status 1. `--redact` is refused. | Yes, on a connection saved with `--write` |
| `dgrs shell file read <path> [--on MACHINE] [--cwd DIR] [--offset LINE] [--limit N]` | Prints lines of a text file as they are, line ends kept; the JSON also has the first and last line given and the number of lines in the file. A file that is not UTF-8 text ends with exit status 2. `--redact` is refused. | No |
| `dgrs shell doc get <name> [--on MACHINE]` | Prints a named document of the backend with its version; a document that was never written has version 0 and no value. `--redact` is refused. | No |
| `dgrs shell doc set <name> --version N (--value JSON \| --stdin) [--on MACHINE]` | Writes a named document, only if its version is still `N`, the version `doc get` gave (0 for a document that was never written; there is no default, so a write is never blind). The value is JSON text (a string needs its quotes: `'"text"'`), at most 1 MiB, and cannot be `null` (that would delete the document); `--stdin` reads it from the tool's standard input before any connection. A newer version is a conflict: exit status 1, kind `conflict`, nothing changes, read again and retry. Prints `version M`, the version to name in the next write; the JSON has the whole document. herdr-core only (Rex: exit status 3). `--redact` is refused. | Yes, on a connection saved with `--write` |
| `dgrs shell put <terminal> (--file PATH \| --stdin --name NAME) [--name NAME] [--force]` | Saves a file in a folder of the core's own beside the terminal, on the machine the terminal runs on, and prints its path, which a program in the terminal can then be told to read (a picture, a patch). Nothing is typed into the terminal; the folder goes away when the core removes the terminal, a taken name lands under another name, and an empty file is allowed. `--file` is a regular file of this computer (named by its own file name unless `--name` is given); `--stdin` needs `--name`. At most 8 MiB, checked before any connection; a name with a `/` is refused. The JSON has `result.path` and `result.bytes`. herdr-core only (Rex: exit status 3). `--redact` is refused. | Yes, on a connection saved with `--write`, and on a terminal this tool made or with `--force` |
| `dgrs shell file edit <path> --old TEXT --new TEXT [--old TEXT --new TEXT]... [--on MACHINE] [--cwd DIR]` | Replaces exact texts in a text file of a machine, all or none. Each `--old` text must be in the file exactly once as it was before the edit and no two may overlap; a text that is missing, found twice or overlapping another is a `conflict` (exit status 1) and the file is as it was, so read it again and retry. An empty `--new` deletes the text. The file keeps its permissions and is swapped in one step; a link stays a link. The path must be absolute, or `--cwd` must say where it starts (exit status 2 otherwise, before anything is sent). Needs a connection saved with `--write`; `--redact` is refused. Prints the path and the new size. herdr-core only; Rex ends with exit status 3. |
| `dgrs shell file write <path> (--from FILE \| --stdin) [--replace] [--on MACHINE] [--cwd DIR]` | Writes a whole file on a machine from a file of this computer or from the standard input: any bytes, at most 8 MiB. Without `--replace` it only makes a file that is not there: a file, a folder or anything else in the way is a `conflict` (exit status 1, the action `file_exists`) and nothing is written. With `--replace` the file is swapped in one step and keeps its permissions. Missing folders on the way are made. The path must be absolute, or `--cwd` must say where it starts (exit status 2 otherwise, before anything is sent). Needs a connection saved with `--write`; `--redact` is refused. Prints the path and the size. herdr-core only; Rex ends with exit status 3. |
| `dgrs use <name>` | Saves a connection under a name (with `--herdr[=SESSION]`, `--dogr-backend[=SESSION]` or `--rex[=ADDRESS]`), makes it current, lists (`--list`) or forgets (`--forget`) them. `--write` allows the commands that change terminals. | No backend contact; writes `connections.json` in the tool's own folder |
| `dgrs scratch start herdr\|rex` / `list` / `stop [id]` | Starts a backend of its own in `/tmp/dgr-s...` that keeps running after the command ends, lists those, and stops one with its folder. `--use NAME` saves a connection to it and makes it current. | Only its own instances |
| `dgrs bench run <scenario>` | Measures one scenario and prints JSON Lines (a short summary goes to standard error). | Yes: starts and ends one terminal. It does so on a scratch instance it makes itself, unless `--allow-attach` is given. |
| `dgrs bench compare a.jsonl b.jsonl` | Compares two record files; exit status 2 when they were measured differently (`--force` compares anyway). | No (reads files) |

Options of every command: `--json` (also the default when the output is not a terminal) and `--redact` (replaces names,
folders, titles, hosts and ids with placeholders, so the output can be shared; for the terminal commands it covers `ls`
and `get`).

**Terminal commands, safety.** A command that changes a terminal acts only on a terminal this tool made (it keeps a list in
`made.json`, next to `connections.json`, under `$DGRS_CONFIG_DIR`, `$XDG_CONFIG_HOME/dgrs` or `$HOME/.config/dgrs`); `--force`
on the command allows one that it did not make. A connection saved with `dgrs use` is read-only until it was saved with
`--write`; a source given with `--herdr`, `--rex` or `-c` on the command line is the person's explicit choice and needs no
`--write`. The result of every terminal command is one JSON object that names the backend, so the output reads the same
on herdr-core and on Rex. Exit status: 0 done, 1 the backend or the connection failed, 2 the request is wrong (including a
refused change), 3 the backend does not support it, 4 a `wait` ran out of its time (an answer, not a failure: the JSON
is `ok: true` with `reason: timeout`), 5 an `exec` whose program ran and did not end with code 0 (also an answer: `ok: true`, the
code is inside).

A first try on a backend that is not yours (the programs come from `--hc` / `--rex-program` or from `DOGR_SHELL_HC` /
`DOGR_SHELL_REX`):

```text
dgrs scratch start herdr --use lab          # a herdr-core of its own in /tmp/dgr-s..., saved as the current connection `lab`
dgrs shell run                              # starts its shell and prints the new terminal (its address is, for example, herdr:t1)
dgrs shell send herdr:t1 'echo hello'
dgrs shell ls                               # one line per terminal
dgrs scratch stop                           # stops it, removes its folder and forgets `lab`
```

### Choosing the backend (the source)

| Option | Source | Contacts a backend? |
|---|---|---|
| `--stub herdr` or `--stub rex` | A built-in synthetic world. Never chosen by itself: with no source at all a command ends with exit status 2, so invented machines are never mistaken for yours. | No |
| `--fixture <file>` | A world file written earlier by `world --json`. | No |
| `--herdr[=SESSION]` | The herdr-core of this computer, found the way `hc` finds it: the session is the value, else `HC_SESSION`, else `default`; its socket is `HC_SOCKET`, else the `socket` line of `config.toml`, else the runtime folder (`$XDG_RUNTIME_DIR`, or `/run/user/<uid>` on Linux), else the state folder (a Mac). Nothing listening is exit status 1 with the session and the way to start one; the tool never starts a core. The `=` is required. | Yes |
| `--dogr-backend[=SESSION]` | The dogr-backend of this computer, found by the same rules as `--herdr` with its own names: the session is the value, else `DGRN_SESSION`, else `default`; its socket is `DGRN_SOCKET`, else the rules of the design under the folder `dogr-backend`. | Yes |
| `--rex[=ADDRESS]` | A running Rex server. With no value: the server of this computer, asked of the `rex` program (`rex server status --json` with autostart off; the program is `DOGR_SHELL_REX`, else `rex` on `PATH` or in `~/.local/bin`). With a value: `unix:///path`, an absolute path, or `ssh://[user@]host[:port]` (with `--ssh-config` and `--ssh-identity`); the system `ssh` forwards the server's socket. The tool never starts a Rex server. | Yes |
| `-c NAME` (`--conn NAME`) | A connection saved with `dgrs use`, for this one command. It beats `DGRS_BACKEND` and the current connection. | Yes |
| `--backend herdr` or `--backend rex` (only `bench run`) | A scratch instance that `dgrs` starts and removes itself. The programs come from `--hc` and `--rex-program`, or from `DOGR_SHELL_HC` and `DOGR_SHELL_REX`. | Only its own |
| `DGRS_BACKEND=<name>`, or the connection `dgrs use <name>` made current | A saved connection. Used by every command when no source flag is given; `-c` wins over the environment variable, which wins over the current one. A saved herdr-core connection keeps the session name, not the socket, so it follows the core when it restarts. | Yes |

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

The terminal commands (`dgrs shell ls` and the ones after it) ask the backends for this:

| Command | herdr-core | Rex |
|---|---|---|
| `ls`, `get` | The world read as above (the terminals of every machine) | The world read as above (the terminal blocks of every session, also a block no window shows) |
| `run` | `terminal.run`, then a `dgr.made` label on the new terminal | `session.create` (one window, the shell flavor); only a program-less shell |
| `kill` | `terminal.kill` | `block.close` (the session stays, empty) |
| `rm` | `terminal.rm` | `session.destroy`, only when the session has no terminal left |
| `label`, `keep`, `interrupt` | `terminal.label`, `terminal.keep`, `terminal.interrupt` | Not supported (exit status 3) |
| `send` | `terminal.send` (the core holds the text back until the terminal has been quiet for about three seconds, so the answer can take that long) | `block.event`: a paste, then Enter |
| `keys` | `terminal.keys` | `block.event`: key presses |
| `read` | `terminal.read` (the screen, or `lines` of history above it) | `com.superlogical.terminal.format` as trimmed text, with `blob_read` for the parts of a long answer; always the whole scrollback |
| `layout` | Not supported (exit status 3, nothing is sent: the layout is a document the client edits) | `session.new_split`, `session.move_block`, `session.swap_blocks`, `session.resize_pane`, `session.new_window`; all terminals of one command must be in one session |
| `machine ls` | `machine.list` | `hosts.list`: the server itself (its `host_id`, connected) and then the host list (origin `address_book`, endpoints, no link); an entry that is this server is shown once |
| `machine add` | `machine.add` (`target` or `via`, `name`, `session`, `temporary`) | `hosts.put` with the label and the endpoints, never an id (an id would replace a host); a taken label is a conflict, compared without case |
| `machine rm` | `machine.rm`, by the id the list gave | `hosts.remove`, by the id the list gave; `removed: false` (the host went in between) is `not_found` |
| `machine connect` | `machine.connect` | Not supported (exit status 3, nothing is sent) |
| `machine rename` | `machine.rename`, by the name the machine has now (the library turns an id into it) | `hosts.put` with the id and every field of the host, only the label changed; a taken label (any case) is a conflict; a host that went in between is `not_found` and the host the server made by mistake is removed again |
| `exec` | `machine.exec` (`argv` or `line`, `timeout`, `on`, `cwd`, `env`, `input` in base64; the answer has the code, the signal, both streams in base64, `truncated`, `timed_out` and `ms`) | Not supported (exit status 3, nothing is sent) |
| `file read`, `doc get` | `file.read`, `doc.get` (the machine by name or id in `on`) | Not supported (exit status 3, nothing is sent) |
| `doc set` | `doc.set` (`name`, `value`, `version`, and the machine by name or id in `on`); a stale version is a `conflict` | Not supported (exit status 3, nothing is sent) |
| `put` | `terminal.put` (`terminal`, `name`, `data` in base64; the answer is the saved path) | Not supported (exit status 3, nothing is sent) |
| `file edit` | `file.edit` (`path`, `edits` as pairs of `old` and `new`, `cwd`, and the machine by name or id in `on`); a text that is not found exactly once is a `conflict` | Not supported (exit status 3, nothing is sent) |
| `file write` | `file.write` (`path`, `data` in base64, `cwd`, `on`), after a `file.read` of one line unless `--replace` is given, because the core's write always replaces; a file in the way is a `conflict` with the action `file_exists` | Not supported (exit status 3, nothing is sent) |
| `wait` | A look at the terminal as `get` does it (an activity that already holds ends the wait at once), then `terminal.wait` for the time left | `com.superlogical.terminal.program_status` asked every 250 ms; the terminal going away is the ending; `--output` counts a text in the whole scrollback, with reads 0.25 to 2 s apart |

dogr-backend takes every call of the herdr-core column and adds four, which only the history commands use. Each is refused before
anything is sent when the hello reply does not list the method and the feature (`PagedHistory`, `HistorySearch`; a search with `--regex` also needs `RegexSearch`):

| Command | dogr-backend |
|---|---|
| `history-info` | `terminal.history.metrics` (`terminal`, `cols`, `rows`): `base_seq`, `live_start_seq`, `state`, `progress`, `total_visual_rows`; a width that is still being counted says `building` |
| `history` | `terminal.history.fetch` (`terminal`, `cols`, `rows`, `limit`, `target` as `tail`, `before`, `after` or `around`): the rows with their runs, a style table and links |
| `history-copy` | `terminal.history.copy` (`terminal`, `cols`, the start and the end as anchor and column) |
| `history-search` | `terminal.history.search` (`terminal`, `query`, `regex`, `before`, `cols`, `limit`, `scan_lines`): one window of lines, newest match first |


The library also has calls that `dgrs` does not use. They are for Dogr Desktop. One of them is `Terminals::folder_access`: a dogr-backend that
runs from its Mac app lists the feature `folder_access` and reports, in `server.status`, the folders macOS is asking the person about, so a
viewer can say "the core waits for a click" instead of looking stuck (design D59). Another is `Terminals::resume_args`: a program such as a coding
agent can report the command that starts it again, and a viewer asks for single arguments of it (`terminal.resume_args`, design D60).

### The benchmark scenarios

| Scenario | What it measures | herdr-core | Rex |
|---|---|---|---|
| `first_byte` | Time from attach to the first byte of any item | yes | yes |
| `live_ready` | Time from attach until a request typed right after attach is answered (the whole initial state has arrived by then) | yes | yes |
| `ready_offset` | The size of the drawable part of the restore snapshot | skipped (no snapshot) | yes |
| `echo_latency` | The round trip of one typed request on a steady attachment (p50, p95, p99) | yes | yes |
| `resize_settle` | Time for a size change to arrive: the effective size, and output that shows it | yes, as `size_output` (the time to output that shows the new size); `resize_item` is skipped because the controlling attachment gets no `Resize` item | yes, both `size_output` and `resize_item` |
| `world_latency` | Time for a started or an ended terminal to show in the world of one steady watch (four series: `start_call`, `create_visible`, `stop_call`, `close_visible`; `extra.at_return` says when the world was already ahead of the call's answer, as herdr-core's always is) | yes | yes |
| `input_integrity` | Whether input reaches the program unchanged, one series per kind of input: plain text, UTF-8, a character split over two calls, control keys, a mouse report with high bytes, the bytes 0x80 to 0xff, 32 KiB, a paste. A refused input is counted as `refused`, a changed one as `wrong`, apart from the time | yes, all eight kinds | yes for what is valid UTF-8 in one call; the split character, the mouse report and the high bytes are `refused:unsupported` and nothing is sent |
| `flood` | How much of a burst of numbered output reaches the caller and how fast: 1 MiB and 16 MiB for a caller that reads at once, and 16 MiB for a caller that reads nothing for 2 s, with and without the desktop's 32 MiB of extra credit. Every record is numbered, so the counts say what was generated, what came and where the numbers jump | yes; a caller that falls behind with no extra credit gets a quarter of the records (a repaint replaces the middle), with the extra credit all of them | yes; all records in every case, and about 2.4 to 4.4 times quicker when the caller keeps up |
| `scale` | What many attached terminals cost: for each count in `--panes` (default 1, 8 and 32; 1 to 64) the time to start them, the sum of the times to attach to all of them, a typed request answered on one terminal while the others are quiet and while each of the others prints 1 MiB, and the resident memory of the client and of the backend's own processes. Series names end in the count (`echo_busy_n32`) | yes | yes; on a backend that was already running there is no `rss_server` series, because its processes cannot be told from other people's |
| `reconnect` | What a cut connection costs the caller: the time until a terminal is usable again, and which of the output generated meanwhile is back (probe records are numbered, so lost, repeated and older ones are counted). A relay between the library and the backend's Unix socket cuts the connections, for an outage of 0 or 1 s. `link_cut` and `link_cut_1s`: every connection is cut and the caller opens a new one and attaches again, once with no history and once with 2000 lines; `data_cut` and `data_cut_1s`: only the data connections are cut and the library resumes the stream by itself | yes, the link cases; the data cases are skipped (one connection carries everything) | yes, all four |
| `transport` | What the system `ssh` adds, on a scratch `sshd` the tool starts itself and a forward of the backend's Unix socket: `tunnel_open` (the forward until its local socket answers), `open_ready` (a new forward, a connection, an attachment and a typed request answered; the parts are in `extra`) and `rebuild` (the forward's logins are killed while the terminal prints; the time from the kill to the reply on a new forward, a new connection and a new attachment, with 0 and 2000 lines of history; lost, repeated and older records are counted as in `reconnect`) | yes | yes, about the same: the login of `ssh` is 90 to 95 percent of every series |

Every record says how many bytes were sent and received and how many inputs the backend refused, so a number never hides a
loss. The first numbers are in `docs/design.md`, section 12.4.

### What `dgrs` does not do yet

| Gap | Why, and what is planned |
|---|---|
| The scenarios do not cover a real network or the slow cases | `transport` runs `ssh` over loopback, so it measures the cost of `ssh` itself and not delay, jitter or loss, and its kill closes the connection cleanly, so the time to notice a link that is lost silently is not measured. Also not measured: a cut longer than a second, a stall longer than 2 s, a burst larger than 16 MiB, more than 64 terminals, and herdr-core's own routes to another computer. The first numbers are one run each on one computer. Memory is a resident size read from `ps`, so it includes what a backend keeps back. |
| `wait` on Rex has no exit code, and `--idle`, `--done` and `--blocked` do nothing for a plain shell | Rex does not say how a program ended, and a shell reports no activity on either backend (checked on scratch instances: the wait runs to its limit). `wait --output` on Rex reads the whole scrollback every 0.25 to 2 s, so its cost grows with the scrollback, and a text that appears in the moment an older one leaves a full buffer is missed. See D32. |
| `attach`, `resize` (of a terminal's size) and a command that shows the arrangement are not commands | The rest of phase 3 of D30. A command that changes something needs its own safety rules. There is no `layout show`: the arrangement is in the tabs of `dgrs shell world` and `dgrs shell watch`. |
| `file read` has no streaming and no size of its own | What the core does with a file larger than its size limit was not tried. A machine that was added to the core needs a core with `file.read` there. See D34. |
| `layout` works only inside one Rex session, and every `dgrs shell run` on Rex makes a session of its own | Two terminals made by two `run` commands cannot be swapped or moved next to each other; `layout split` puts a new terminal beside the first, and then they can. herdr-core has no `layout` at all (D33). |
| On Rex: `run` starts only the machine's shell, and `label`, `keep` and `interrupt` do nothing | Rex has no labels, no keep-alive setting and no stop-key call, and its terminal creator has one flavor with no verified command option. A program, `--cwd`, `--label` and `--keep` on `run`, and the three commands, end with exit status 3 and say why (`keys <address> ctrl+c` does what `interrupt` does). `--size` is not sent: a Rex terminal takes the size of the first window that attaches. |
| herdr-core is reached only by an absolute socket path, and only on this computer | Finding the socket from a session name needs the endpoint rules of the design (Q4). Rex has `ssh://`; for herdr-core the core reaches its other machines itself. |
| No prebuilt binaries, and not on crates.io | The tag `v0.2.0` is installed from its git address (`cargo install --git https://github.com/mithyer/dogr-shell --tag v0.2.0 dogr-shell-cli --locked`), or build from a clone with `cargo build --release -p dogr-shell-cli` (D20). |

## Design

The design draft, decisions, unified model, output format, packaging and benchmark plan are in [docs/design.md](docs/design.md).
Section 3.1 says how each of the three uses depends on the library, and section 11 fixes the command-line output.

## Development

The pinned Rust toolchain (the newest stable, see D49) is declared in `rust-toolchain.toml`; `rustup` installs it on the first `cargo` call. The library builds on its own; it does not require a Dogr Desktop checkout.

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
`/tmp`). They need the `rex` program (the one inside the Rex app's `Rex Server.rex`, or the standalone one from Rex's release list; both have been run, see the design, section 13), and there is deliberately no default for it:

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
HC_SOCKET=/path/to/herdr.sock cargo run -p dogr-shell-cli -- world --herdr
cargo run -p dogr-shell-cli -- watch --count 3 --rex=ssh://me@host
```

Work on terminals. The commands that change a terminal are meant for a backend that is not yours, so first make one with
`dgrs scratch` (see the example under "Commands"); `--use lab` saves it as the current connection, and `dgrs scratch stop`
removes it. The live tests of these commands (`tests/commands_herdr_live.rs`, `tests/commands_rex_live.rs`,
`cli/tests/live_terminals.rs`, `cli/tests/live_scratch.rs`) start scratch instances of their own:

```sh
export DOGR_SHELL_HC=$(command -v hc)
export DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex"
cargo test -p dogr-shell --test commands_herdr_live --test commands_rex_live -- --ignored --test-threads=1
cargo test -p dogr-shell-cli --test live_terminals --test live_scratch -- --ignored --test-threads=1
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

The scenarios are `first-byte`, `live-ready`, `ready-offset`, `echo-latency`, `resize-settle`, `world-latency` (it needs no probe and ignores `--history`), `input-integrity`, `flood`, `scale`, `reconnect` (Unix sockets only: it puts a relay in front of the backend's socket, so an `ssh://` address, or a run made with `--transport ssh`, is skipped with the reason) and `transport` (Unix sockets and scratch instances only: it starts its own scratch `sshd`, so on a backend that was already running it is skipped with the reason); `--samples`, `--warmup`,
`--history N[,N...]`, `--panes N[,N...]` (only `scale`: how many terminals are attached at once), `--grid COLSxROWS` and `--transport ssh` (a scratch instance only: the run reaches the backend through one `ssh` forward to a scratch server on this computer, and its records say `ssh-forward`; not together with the scenario `transport`, which makes its own forwards) change them. Running on a backend that is already running (`--herdr`, `--rex`, `-c`)
adds and removes one terminal there and therefore needs `--allow-attach`. `compare` exits with status 2 and says why when
the two files were measured differently (grid, credit policy, probe, transport); `--force` compares anyway and lists the
differences as warnings; `--across-transport` accepts a difference of transport only (the same backend over a socket and over `ssh`, to see what the forward costs) and lists it as a warning. Use a release build for numbers you want to quote: a debug build is several times slower.

The benchmark's live tests start scratch instances too and need both programs:

```sh
cargo test -p dogr-shell-cli --test live_cli --test live_bench -- --ignored --test-threads=1
```

To keep build output off the internal disk, set `CARGO_TARGET_DIR`, or put `[build] target-dir = "<path>"` in a
`.cargo/config.toml` that you do not commit. Never commit a machine's own path.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
