# Rex live research (2026-12-08)

This page records what was checked against a running Rex server, and what was not. It answers
questions of section 15 of `design.md` and backs the matching rows of section 10. It holds no recorded
traffic, no credentials and no code for the library.

## 1. What was run

| Item | Value |
|---|---|
| Server | Rex Server 1.0.1 (bundle 1.0.0, build 2275), macOS, from the official stable DMG |
| Protocol | API revision 31 (the server accepts revisions 0 to 31) |
| How it was obtained | The DMG was mounted read-only. Only `Rex Server.rex` was copied out, its signature was checked, and the DMG was removed. Nothing was installed. |
| How it was run | `rex server run --listen unix://PATH --state-dir DIR --config FILE --no-fs`, with `HOME`, `XDG_*`, `REX_RUNTIME_DIR` and `TMPDIR` in a scratch folder and `REX_AUTOSTART=0` |
| Clients | The `rex` command line, and a small throw-away Python client of the two WebSocket endpoints (control and data) over the Unix socket |
| Screen restore | A C program linked with the libghostty-vt 1.0.2 that the desktop app uses |
| Cleanup | Every scratch server was stopped. No Rex process, launch agent or file was left outside the scratch folder. |

Isolation holds in practice. The one trap: every `rex` command starts a server on the default socket
unless `REX_AUTOSTART=0` or `--autostart=false` is given, and `rex server install` would start a server
at boot. A test must pass the socket explicitly (`-S`) and never run `install`.

## 2. Answers

| Question | Result | Evidence | Effect on the plan |
|---|---|---|---|
| Q2 Does a home server proxy other servers? | No. It keeps a list of other servers (label and endpoints). The client connects to each one itself. | With two scratch servers, the home server's session list stayed empty and `-S LABEL` reached the other server directly. | A Rex machine is one server endpoint. The host list can later be an import source. |
| Q3 Do real snapshots restore with libghostty-vt 1.0.2? | Yes, for two real snapshots. Not yet for the hard cases. | The stream starts with the text `GHOSTSNP`. A snapshot of an alternate screen, and one of a primary screen with 300 scrollback lines, wide and emoji text and styled text, decoded with `ghostty_snapshot_decoder_decode`. Size, active screen and text were correct. | The risk of M3 is smaller. The restore spike in M3 still has to cover a valid kitty image, a non-ground parser state, large scrollback and the exact end of the snapshot. |
| Q5 Can a test instance be isolated? | Yes | Section 1 | Tests may start scratch Rex servers. |
| Q9 Is there a binary-safe input route? | No | The published schemas of all 82 control methods and 20 terminal block methods contain no base64, binary or byte-array field. `terminal.write` takes a string, `block.event` takes structured events, and the data socket carries bytes from the server only. | D11 stands: Rex input is UTF-8 text or structured events, and `BinaryInput` is not offered on Rex. |
| Q10 How do title, cwd and agent status arrive? | In the terminal stream, as the program prints them (OSC 0 or 2, OSC 7, OSC 7501). The pull methods `title`, `pwd`, `process`, `program_status`, `ports` return the same values. No event announces a change. | Each OSC sequence was printed after the attach and was found in the stream; each pull method returned the value. | Parse the stream for changes, use the pull methods for the first value. "Waiting" is the OSC 7501 state `blocked`; the other states are idle, working, done, failed. |
| Q11 Should automatic replies reach a Rex program? | No | With no client attached, the server answered DA1, DA2, XTVERSION, DSR 5 and 6, OSC 4, DECRQM, kitty keyboard and kitty graphics queries, XTWINOPS 14, 16 and 18, and DECRQSS. | The client's own replies would be duplicates, so dropping and counting them stays the rule. |
| Q12 What is a server's stable identity? | `host_id` from `server.status` (also on each block). It stays the same while the state directory stays and changes with a new one. `instance_id` changes at every start. | Two restarts with one state directory, and one new state directory. | Use `host_id` for `MachineId`. Rex says it means nothing beyond "same files". |
| Q13 Who answers colour queries? | The server, once `com.superlogical.terminal.set_theme` has set the colours. Before that it does not answer OSC 10, 11 and 12. The call applies at once only when the caller owns the block or no client does. | Queries before and after `set_theme`. | Send the theme with `set_theme` when the client owns the pane, keep the client's own reply path off, and apply the `theme` message to the client's screen. |

## 3. Differences from the first design text

| Earlier text | What the server shows |
|---|---|
| Server protocol "API revision 19" | The server speaks revision 31 and translates for older clients. The client declares its revision in the hello message. |
| Control response has a `result` field | The result is under `payload`, next to `seq`. |
| `data.connect` ticket | It returns `ticket` and `expires_in_ms`. The ticket is the first (binary) message on the data socket, preceded by one byte `0x01`. |
| First data message | A 32-byte welcome, then the snapshot, then at once the first `resize` message in an APC sequence `ESC _ rex1;NONCE;{...} ESC \`. |

## 4. Not covered

| Item | Why it matters |
|---|---|
| Q1 layout ownership, Q4, Q6 (Rex terms), Q7, Q8, Q14 | Not researched in this pass. Q6 needs the owner's reading of the Rex terms before any recorded traffic is kept in a public repository. |
| A valid kitty image in a snapshot | The test image was malformed (the server answered `EINVAL`), so no image data was restored. |
| A non-ground parser state, large scrollback, memory, other Rex versions | Only small snapshots from one version were decoded. Record the snapshot version on each run. |
| Where the snapshot ends and the live stream begins | The decoder over the whole buffer stopped at the end of the snapshot without complaint about the trailing message, but the exact end offset was not obtained from the API. M3 must settle it. |
| Linux servers, remote servers, TLS, tokens | Only a local Unix socket on macOS was used. |

## 5. Rules for later checks

| Rule | Reason |
|---|---|
| Use a scratch folder for `HOME`, `XDG_*`, `REX_RUNTIME_DIR`, `TMPDIR` and the state directory | The owner's Rex data must never be read or written. |
| Pass the socket explicitly and set `REX_AUTOSTART=0` | A bare `rex` command starts a server. |
| Never run `rex server install` or a command that touches the owner's server | It would start a server at boot or change the owner's setup. |
| Keep recorded streams out of this repository until Q6 is answered | They hold the server's own bytes. |
| Stop every server you started and check that no process is left | The research must leave no trace. |
