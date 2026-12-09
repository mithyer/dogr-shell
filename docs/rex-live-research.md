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
| Q3 Do real snapshots restore with libghostty-vt 1.0.2? | **Yes, including the hard cases** (section 3). 750 damaged snapshots were all refused without a crash. | See section 3. | The restore risk of M3 is much smaller. What is left is the build of the adapter itself and a second Rex version. |
| Q5 Can a test instance be isolated? | Yes | Section 1 | Tests may start scratch Rex servers. |
| Q9 Is there a binary-safe input route? | No | The published schemas of all 82 control methods and 20 terminal block methods contain no base64, binary or byte-array field. `terminal.write` takes a string, `block.event` takes structured events, and the data socket carries bytes from the server only. | D11 stands: Rex input is UTF-8 text or structured events, and `BinaryInput` is not offered on Rex. |
| Q10 How do title, cwd and agent status arrive? | In the terminal stream, as the program prints them (OSC 0 or 2, OSC 7, OSC 7501). The pull methods `title`, `pwd`, `process`, `program_status`, `ports` return the same values. No event announces a change. | Each OSC sequence was printed after the attach and was found in the stream; each pull method returned the value. | Parse the stream for changes, use the pull methods for the first value. "Waiting" is the OSC 7501 state `blocked`; the other states are idle, working, done, failed. |
| Q11 Should automatic replies reach a Rex program? | No | With no client attached, the server answered DA1, DA2, XTVERSION, DSR 5 and 6, OSC 4, DECRQM, kitty keyboard and kitty graphics queries, XTWINOPS 14, 16 and 18, and DECRQSS. | The client's own replies would be duplicates, so dropping and counting them stays the rule. |
| Q12 What is a server's stable identity? | `host_id` from `server.status` (also on each block). It stays the same while the state directory stays and changes with a new one. `instance_id` changes at every start. | Two restarts with one state directory, and one new state directory. | Use `host_id` for `MachineId`. Rex says it means nothing beyond "same files". |
| Q13 Who answers colour queries? | The server, once `com.superlogical.terminal.set_theme` has set the colours. Before that it does not answer OSC 10, 11 and 12. The call applies at once only when the caller owns the block or no client does. | Queries before and after `set_theme`. | Send the theme with `set_theme` when the client owns the pane, keep the client's own reply path off, and apply the `theme` message to the client's screen. |

## 3. Snapshot restore: the hard cases (second pass, same day)

Method: a scratch server ran one program per case; a client attached over the data socket, recorded the stream (the
snapshot, then the first `resize` message) and a C program restored it with the libghostty-vt 1.0.2 snapshot decoder of
the desktop's build (`ghostty_snapshot_decoder_*`, with `RETAIN_CONTINUATION` on). Every result below is from that run.

| Case | What was done | Result |
|---|---|---|
| Where the snapshot ends | Ten real snapshots (alternate screen, scrollback, styled text, images, a mid-sequence parser, 16 MB of history). The decoder's `SOURCE_OFFSET` was compared with a walk over the records written in Python (envelope, then `[tag u16][len u32][crc32c u32][payload]` until tag 6, CRC-32C checked). | **Identical on all ten** (for example 1530, 8818, 16076273), with no CRC mismatch. The walk that `design.md` 6.2 describes finds the end without libghostty. Trailing bytes are not consumed; the first 118 bytes after the snapshot are the `resize` message. |
| Program stopped inside a CSI sequence | The program printed `ESC [ 38 ; 2 ; 1` and waited. | The snapshot carries the unfinished sequence. After the restore the parser is not at ground and `continuation_write` returns exactly `ESC [ 38 ; 2 ; 1`. Writing `0;20;30mZ` afterwards gives `Z` on the screen, as if the stream had never been cut. |
| Inside a UTF-8 character | The program printed the first two bytes of a three-byte character. | Continuation `e4 b8`. Writing the last byte gives the character. |
| Inside an OSC sequence | The program printed `ESC ] 0 ; partial-ti`. | Continuation of 14 bytes. Finishing it with a bell gives no stray text. |
| Inside a kitty graphics (APC) command | The program printed an unfinished image command. | Continuation of 32 bytes. Finishing it with a string terminator gives no stray text. |
| Continuation larger than the decoder's limit | `MAX_CONTINUATION_BYTES` set to 0 and to 16 against that 32-byte case. | The restore is refused at once (`GHOSTTY_LIMIT_EXCEEDED`, a clean error). With 64 it is restored. The decoder's default is 65 MiB, so the adapter must set its own bound. |
| Kitty images | A 64 x 64 and a 512 x 512 RGBA image, sent in 4096-character chunks, quiet mode. | The image is declared at READY (one image, one placement) and its pixels arrive in a later `next` step: 16384 and 1048576 bytes, exactly as sent. The pixel record is 1048594 bytes. Screen text around the image is intact. |
| Long history | 300000 and 1000000 lines printed to one terminal. | Rex keeps a bounded scrollback: 96186 and 96106 history rows (about 48000 wrapped lines at 80 columns), and the snapshot is about 16 MB in both cases (16076390 and 16063030 bytes). Restore takes 0.019 s and peak memory is 78 MiB for the process (82 MiB with `COMPRESS_HISTORY`, so it did not help here), of which 16 MiB is the input buffer. The largest history record is 98906 bytes, 163 of them. Local transfer of the 16 MB took 0.31 s. The limit itself is not in Rex's published text; it was only observed. |
| Snapshot and live output join | A program printed about 4000 numbered lines a second. The client attached four times, restored each snapshot and then fed it the live bytes that followed. | The numbered lines were one unbroken run each time (10525, 29213, 33326 and 37429 lines): no gap, no repeat. |
| Wrong version, wrong magic, cut short | Version byte changed, first byte changed, input cut in the middle and one byte early. | All refused (`GHOSTTY_INVALID_VALUE`); a cut one byte early passes READY and fails at the end, where the end offset is then not available. No crash. |
| Damaged snapshots | One random byte changed, 250 times in each of three snapshots (text with history, an image, a parser stopped inside a sequence). | 750 runs: 745 refused, 5 restored (the change did not matter), 0 crashes, 0 hangs. |

What this means for M3:

| Point | Consequence |
|---|---|
| The end of the snapshot can be found by walking records, and libghostty agrees | The adapter needs no libghostty to cut the stream, so the byte count for `RESUME` can be taken before any restore. |
| The server includes parser continuation | `Restore` must be fed to the decoder with `RETAIN_CONTINUATION` on, and the adapter must choose `MAX_CONTINUATION_BYTES` (a refused restore is a typed error, not a crash). |
| Images arrive after READY | A synchronous `Restore` must wait for FINISH; the progressive paint after READY stays a later optimization. |
| A snapshot can be about 16 MB, with a 1 MiB record when an image is present | The defaults of section 7.3 should allow at least 16 MB in total and a record as large as the biggest image allowed; the record limit must follow the image storage limit. Choosing the numbers is a decision for the owner (it changes the library limits). |
| Decode memory is about four times the input for text history | The decode-work limit needs a memory figure, not only a byte figure. |

## 4. Differences from the first design text

| Earlier text | What the server shows |
|---|---|
| Server protocol "API revision 19" | The server speaks revision 31 and translates for older clients. The client declares its revision in the hello message. |
| Control response has a `result` field | The result is under `payload`, next to `seq`. |
| `data.connect` ticket | It returns `ticket` and `expires_in_ms`. The ticket is the first (binary) message on the data socket, preceded by one byte `0x01`. |
| First data message | A 32-byte welcome, then the snapshot, then at once the first `resize` message in an APC sequence `ESC _ rex1;NONCE;{...} ESC \`. |

## 5. Not covered

| Item | Why it matters |
|---|---|
| Q1 layout ownership, Q4, Q6 (Rex terms), Q7, Q8, Q14 | Not researched in this pass. Q6 needs the owner's reading of the Rex terms before any recorded traffic is kept in a public repository. |
| Another Rex version | Only Rex 1.0.1 was available. The snapshot format is documented as unstable; a different version is refused cleanly, but a newer valid one has not been seen. |
| Animated kitty images, images on the alternate screen, very large images | One still image per snapshot, at most 1 MiB, was tried. |
| A snapshot taken while the screen is being redrawn by a full-screen program | Only the join with plain output was tested (section 3). |
| Linux servers, remote servers, TLS, tokens | Only a local Unix socket on macOS was used. |

## 6. Rules for later checks

| Rule | Reason |
|---|---|
| Use a scratch folder for `HOME`, `XDG_*`, `REX_RUNTIME_DIR`, `TMPDIR` and the state directory | The owner's Rex data must never be read or written. |
| Pass the socket explicitly and set `REX_AUTOSTART=0` | A bare `rex` command starts a server. |
| Never run `rex server install` or a command that touches the owner's server | It would start a server at boot or change the owner's setup. |
| Keep recorded streams out of this repository until Q6 is answered | They hold the server's own bytes. |
| Stop every server you started and check that no process is left | The research must leave no trace. |

These rules are now built into `tests/rexcommon/isolated.rs`, which the live tests of `tests/rex_live.rs` use
(`design.md` section 13). The scratch server there is started with a clean environment and stopped by process id; a
test fails when a process below it is still alive after the stop.

## 7. Layout calls (2026-12-09)

Question Q1 asked who edits the layout when the backend owns it. The five calls below were tried one by one against a
scratch Rex 1.0.1 (API revision 31) in a scratch folder (clean environment, socket in the folder, server stopped
afterwards, no process left). Every payload carries `session_id`; every answer carries the new `revision`.

| Call | Payload (besides `session_id`) | Answer | Seen |
|---|---|---|---|
| `session.new_split` | `anchor_id` (a block or a split), `direction` (`horizontal` or `vertical`), `side` (`before` or `after`), `layout` (`{"block": {"flavor": "com.superlogical.terminal.shell"}}`), optional `ratio` (0 to 1, default 0.5), optional `focus` (default false) | `block_ids`, `split_ids` | A shell appears beside the anchor; `horizontal` puts the two side by side. |
| `session.move_block` | `block_id`, `anchor_block_id`, optional `direction`, `side`, `ratio` | `created_split_id`, optional `removed_split_id` | The block leaves its split (which collapses) and goes beside the anchor; a block moved out of a window's last place closes that window. |
| `session.swap_blocks` | `block_id`, `other_block_id` | `revision` | Only the two blocks trade places; splits and sizes stay; it works across windows and layers; the same block twice is `bad_request`. |
| `session.resize_pane` | `direction`, `before_block_id`, `after_block_id`, `ratio` | `revision` | The server takes the innermost split of that direction with the first block on its first side and the second block on its second side; any block below each side names it. No such split: `bad_request` ("no vertical split has block X before it and block Y after it"). |
| `session.new_window` | `layout`, optional `window_label`, optional `focus` (default true) | `window_id`, `block_ids` | A new tab with one shell; `focus: false` keeps the window other clients are in. |

What the library does with this (design D29): it wraps the five calls as methods of `RexLive`, refuses a share outside 0
to 1 and the same block twice itself (in the shape of the server's `bad_request`), and sends the share rounded to four
decimals. A change is read back through the watch: the tab's `Layout` shows the new splits, so `tests/rex_live.rs`
compares compact text such as `H700(V500(b1,b3),b2)` (a split is its axis, the first part's share in thousandths and its
two children). Not wrapped: floating layers (`session.float_block`, `session.new_layer` and the others), zoom and the
order of windows; they exist on the server and are not needed by the desktop, which floats panes itself.
