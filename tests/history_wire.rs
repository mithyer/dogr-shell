//! The paged history calls of dogr-backend against a fake backend (design D58).
//!
//! The fake backend checks the exact parameters of every call and answers with canned results shaped like the ones
//! the backend's own schema documents. Nothing here starts a real backend, and every name, id and text is made up.
#![cfg(unix)]

mod common;

use std::time::Duration;

use dogr_shell::herdr::Connection;
use dogr_shell::{
    ActionRequired, BackendKind, CallOptions, Capability, ConnectionId, ErrorKind, HistoryAnchor,
    HistoryAround, HistoryColor, HistoryCursor, HistoryFetch, HistoryPage, HistoryRange,
    HistorySearch, HistoryState, HistoryStyle, HistoryTarget, MachineId, PaneId, ScopedMachineId,
    Size, TerminalHistory, Underline,
};
use serde_json::{Value, json};

/// The pane every test asks about: terminal `t7` of the made-up core.
fn pane() -> PaneId {
    PaneId::new(
        ScopedMachineId::new(ConnectionId::new("c1"), MachineId::new("core-1")),
        "t7",
    )
}

/// A grid of 80 columns by 24 rows.
fn grid() -> Size {
    Size { cols: 80, rows: 24 }
}

/// Calls that fail fast when the fake backend stays silent.
fn quick() -> CallOptions {
    CallOptions::with_timeout(Duration::from_secs(5))
}

/// Opens a connection to a fake dogr-backend that runs `script` after its hello.
///
/// * `script` - what the fake backend does once the handshake is done.
fn backend(
    script: impl FnOnce(&mut common::FakeCore) + Send + 'static,
) -> (Connection, std::thread::JoinHandle<()>) {
    common::connect_as(BackendKind::DogrBackend, move |core| {
        core.handshake_with(common::dogr_hello());
        script(core);
        core.drain();
    })
}

/// Ends a test: closes the connection and waits for the fake backend's script.
///
/// * `conn` - the connection.
/// * `core` - the thread of the fake backend.
fn finish(conn: Connection, core: std::thread::JoinHandle<()>) {
    conn.close();
    core.join().unwrap();
}

/// A page of two rows that wrap one line, with a coloured run and a link, the way the backend writes it.
fn page() -> Value {
    json!({
        "rows": [
            {"seq": 40, "sub_wrap": 0, "wrapped_next": true, "cells": 80,
             "runs": [{"text": "error: ", "s": 0}, {"text": "see ", "s": 1}, {"text": "docs", "s": 1, "l": 0}]},
            {"seq": 40, "sub_wrap": 1, "wrapped_next": false, "cells": 5, "runs": [{"text": "end", "s": 1}]}
        ],
        "styles": [
            {"fg": {"ansi": 1}, "flags": 1},
            {"fg": "default", "flags": 0},
            {"fg": {"rgb": [152, 195, 121]}, "bg": {"ansi": 9}, "uc": {"ansi": 1}, "flags": 768}
        ],
        "links": ["http://x.test/a"],
        "clamped": false,
        "has_more_before": true,
        "has_more_after": false,
        "head_anchor": {"seq": 40, "sub_wrap": 0},
        "tail_anchor": {"seq": 40, "sub_wrap": 1},
        "first_visual_row": 118,
        "total_visual_rows": 120,
        "live_start_seq": 41
    })
}

/// The counts of a width are read, and a width that is not counted yet says it is being built.
// TEST:history_wire[the_counts_are_read_and_a_width_not_counted_yet_says_building]
#[test]
fn the_counts_are_read_and_a_width_not_counted_yet_says_building() {
    let (conn, core) = backend(|core| {
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.history.metrics");
        assert_eq!(params, json!({"terminal": "t7", "cols": 80, "rows": 24}));
        core.reply(
            id,
            json!({"alt_screen": false, "base_seq": 3, "live_start_seq": 41, "state": "ok", "total_visual_rows": 120}),
        );
        let (id, _, _) = core.request();
        core.reply(
            id,
            json!({"alt_screen": false, "base_seq": 3, "live_start_seq": 41, "state": "building", "progress": 0.5}),
        );
        let (id, _, _) = core.request();
        // A state this library does not know must not fail the call.
        core.reply(
            id,
            json!({"alt_screen": true, "base_seq": 0, "live_start_seq": 0, "state": "from_the_future"}),
        );
        let (id, _, _) = core.request();
        core.reply(
            id,
            json!({"alt_screen": false, "base_seq": 0, "live_start_seq": 9, "state": "disabled"}),
        );
    });
    let counted = conn.history_metrics(&pane(), grid(), quick()).unwrap();
    assert_eq!(counted.state, HistoryState::Ok);
    assert_eq!(counted.total_visual_rows, Some(120));
    assert!(counted.counted());

    let building = conn.history_metrics(&pane(), grid(), quick()).unwrap();
    assert_eq!(building.state, HistoryState::Building);
    assert_eq!(building.progress, Some(0.5));
    assert!(!building.counted(), "a width being counted is not usable");

    let unknown = conn.history_metrics(&pane(), grid(), quick()).unwrap();
    assert_eq!(unknown.state, HistoryState::Unknown);
    assert!(unknown.alt_screen && !unknown.counted());

    let disabled = conn.history_metrics(&pane(), grid(), quick()).unwrap();
    assert_eq!(disabled.state, HistoryState::Disabled);
    assert!(!disabled.counted());
    finish(conn, core);
}

/// A width of 0 columns is refused here, before anything is sent.
// TEST:history_wire[a_width_of_zero_is_refused_before_anything_is_sent]
#[test]
fn a_width_of_zero_is_refused_before_anything_is_sent() {
    // The script reads no request: any frame sent would still be waiting when the connection closes.
    let (conn, core) = backend(|_| {});
    let zero = Size { cols: 0, rows: 24 };
    let error = conn.history_metrics(&pane(), zero, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert_eq!(error.action, Some(ActionRequired::InvalidInput));
    let fetch = HistoryFetch::new(HistoryTarget::newest());
    assert!(conn.history_fetch(&pane(), zero, &fetch, quick()).is_err());
    let range = HistoryRange {
        start: HistoryAnchor::line(1),
        start_col: 0,
        end: HistoryAnchor::line(2),
        end_col: 3,
    };
    assert!(conn.history_copy(&pane(), 0, &range, quick()).is_err());
    let mut search = HistorySearch::new("x");
    search.cols = Some(0);
    assert!(conn.history_search(&pane(), &search, quick()).is_err());
    let mut search = HistorySearch::new("x");
    search.scan_lines = Some(0);
    assert!(conn.history_search(&pane(), &search, quick()).is_err());
    let tail = HistoryFetch::new(HistoryTarget::Tail {
        scroll_up: Some(5),
        scroll_cols: Some(0),
    });
    assert!(conn.history_fetch(&pane(), grid(), &tail, quick()).is_err());
    finish(conn, core);
}

/// Every kind of target is written the way the backend's schema names it.
// TEST:history_wire[a_fetch_names_its_target_as_the_backend_writes_it]
#[test]
fn a_fetch_names_its_target_as_the_backend_writes_it() {
    let empty = json!({
        "rows": [], "styles": [], "links": [], "clamped": true,
        "has_more_before": false, "has_more_after": false, "live_start_seq": 0
    });
    let wanted = [
        json!({"tail": true}),
        json!({"tail": true, "scroll_up": 30, "scroll_cols": 100}),
        json!({"before": {"seq": 40, "sub_wrap": 1}}),
        json!({"after": {"seq": 40, "sub_wrap": 0}}),
        json!({"around": {"anchor": {"seq": 7, "sub_wrap": 2}}}),
        json!({"around": {"visual_row": 500}}),
    ];
    let expected = wanted.clone();
    let reply = empty.clone();
    let (conn, core) = backend(move |core| {
        for (index, target) in expected.iter().enumerate() {
            let (id, method, params) = core.request();
            assert_eq!(method, "terminal.history.fetch");
            assert_eq!(params["terminal"], "t7");
            assert_eq!(params["cols"], 80);
            assert_eq!(params["rows"], 24);
            assert_eq!(&params["target"], target);
            // Only the first request names no limit; the rest ask for 50 rows.
            if index == 0 {
                assert!(params.get("limit").is_none(), "{params}");
            } else {
                assert_eq!(params["limit"], 50, "{params}");
            }
            core.reply(id, reply.clone());
        }
    });
    let targets = [
        HistoryTarget::newest(),
        HistoryTarget::Tail {
            scroll_up: Some(30),
            scroll_cols: Some(100),
        },
        HistoryTarget::Before(HistoryAnchor {
            seq: 40,
            sub_wrap: 1,
        }),
        HistoryTarget::After(HistoryAnchor::line(40)),
        HistoryTarget::Around(HistoryAround::Anchor(HistoryAnchor {
            seq: 7,
            sub_wrap: 2,
        })),
        HistoryTarget::Around(HistoryAround::VisualRow(500)),
    ];
    for (index, target) in targets.into_iter().enumerate() {
        let mut request = HistoryFetch::new(target);
        if index > 0 {
            request.limit = Some(50);
        }
        let page = conn
            .history_fetch(&pane(), grid(), &request, quick())
            .unwrap();
        assert!(page.rows.is_empty() && page.clamped);
        assert_eq!(page.head_anchor, None);
        assert_eq!(page.first_visual_row, None);
    }
    finish(conn, core);
}

/// A page keeps its rows, the styles and links the runs point into, and the anchors and numbers around it.
// TEST:history_wire[a_page_is_read_with_its_styles_and_links]
#[test]
fn a_page_is_read_with_its_styles_and_links() {
    let (conn, core) = backend(|core| {
        let (id, _, _) = core.request();
        core.reply(id, page());
    });
    let got = conn
        .history_fetch(
            &pane(),
            grid(),
            &HistoryFetch::new(HistoryTarget::newest()),
            quick(),
        )
        .unwrap();
    assert_eq!(got.rows.len(), 2);
    assert_eq!(got.rows[0].text(), "error: see docs");
    assert_eq!(got.rows[0].anchor(), HistoryAnchor::line(40));
    assert!(got.rows[0].wrapped_next && !got.rows[1].wrapped_next);
    assert_eq!(got.rows[1].anchor().sub_wrap, 1);
    assert_eq!(got.rows[0].cells, 80);
    // The third run of the first row points to link 0 and to style 1.
    let run = &got.rows[0].runs[2];
    assert_eq!((run.style, run.link), (1, Some(0)));
    assert_eq!(got.rows[0].runs[0].link, None);
    assert_eq!(got.links, ["http://x.test/a"]);
    assert_eq!(got.styles[0].fg, HistoryColor::Ansi(1));
    assert_eq!(got.styles[1].fg, HistoryColor::Default);
    assert_eq!(got.styles[2].fg, HistoryColor::Rgb([152, 195, 121]));
    assert_eq!(got.styles[2].bg, Some(HistoryColor::Ansi(9)));
    assert_eq!(got.styles[2].uc, Some(HistoryColor::Ansi(1)));
    assert_eq!(got.styles[1].bg, None);
    assert!(got.has_more_before && !got.has_more_after && !got.clamped);
    assert_eq!(got.head_anchor, Some(HistoryAnchor::line(40)));
    assert_eq!(
        got.tail_anchor,
        Some(HistoryAnchor {
            seq: 40,
            sub_wrap: 1
        })
    );
    assert_eq!(
        (
            got.first_visual_row,
            got.total_visual_rows,
            got.live_start_seq
        ),
        (Some(118), Some(120), 41)
    );
    finish(conn, core);
}

/// The flag bits of a style tell their meaning, and the underline comes from bits 8 to 10.
// TEST:history_wire[a_style_tells_its_flags]
#[test]
fn a_style_tells_its_flags() {
    let style = |flags| HistoryStyle {
        fg: HistoryColor::Default,
        bg: None,
        uc: None,
        flags,
    };
    let bold_italic = style(HistoryStyle::BOLD | HistoryStyle::ITALIC);
    assert!(bold_italic.has(HistoryStyle::BOLD) && bold_italic.has(HistoryStyle::ITALIC));
    assert!(!bold_italic.has(HistoryStyle::FAINT));
    assert!(bold_italic.has(HistoryStyle::BOLD | HistoryStyle::ITALIC));
    assert!(!bold_italic.has(HistoryStyle::BOLD | HistoryStyle::INVERSE));
    assert_eq!(bold_italic.underline(), Underline::None);
    for (bits, want) in [
        (1, Underline::Single),
        (2, Underline::Double),
        (3, Underline::Curly),
        (4, Underline::Dotted),
        (5, Underline::Dashed),
        (6, Underline::Other(6)),
    ] {
        assert_eq!(style(bits << 8).underline(), want);
    }
    // The underline bits do not leak into the plain flags.
    assert!(!style(3 << 8).has(HistoryStyle::BOLD));
    let all = HistoryStyle::BOLD
        | HistoryStyle::ITALIC
        | HistoryStyle::FAINT
        | HistoryStyle::BLINK
        | HistoryStyle::INVERSE
        | HistoryStyle::INVISIBLE
        | HistoryStyle::STRIKETHROUGH
        | HistoryStyle::OVERLINE;
    assert_eq!(all, 255);
}

/// A selection is sent with both ends and comes back as text.
// TEST:history_wire[a_selection_is_copied_as_text]
#[test]
fn a_selection_is_copied_as_text() {
    let (conn, core) = backend(|core| {
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.history.copy");
        assert_eq!(
            params,
            json!({
                "terminal": "t7", "cols": 80,
                "start_anchor": {"seq": 40, "sub_wrap": 1}, "start_col": 2,
                "end_anchor": {"seq": 41, "sub_wrap": 0}, "end_col": 9
            })
        );
        core.reply(id, json!({"text": "ror\nsecond"}));
        let (id, _, _) = core.request();
        // A reply with no text is a broken reply, not an empty selection.
        core.reply(id, json!({}));
    });
    let range = HistoryRange {
        start: HistoryAnchor {
            seq: 40,
            sub_wrap: 1,
        },
        start_col: 2,
        end: HistoryAnchor::line(41),
        end_col: 9,
    };
    assert_eq!(
        conn.history_copy(&pane(), 80, &range, quick()).unwrap(),
        "ror\nsecond"
    );
    let error = conn.history_copy(&pane(), 80, &range, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    finish(conn, core);
}

/// A search names its window, and the cursor of one answer is the start of the next. A literal search sends no `regex`.
// TEST:history_wire[a_search_goes_on_from_its_cursor]
#[test]
fn a_search_goes_on_from_its_cursor() {
    let (conn, core) = backend(|core| {
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.history.search");
        // Only the query: nothing else is sent.
        assert_eq!(params, json!({"terminal": "t7", "query": "needle"}));
        core.reply(
            id,
            json!({
                "items": [
                    {"seq": 900, "byte_start": 4, "byte_end": 10, "preview": "a needle here",
                     "preview_start": 2, "preview_end": 8, "sub_wrap": 0, "visual_row": 1500},
                    {"seq": 880, "byte_start": 0, "byte_end": 6, "preview": "needle",
                     "preview_start": 0, "preview_end": 6}
                ],
                "done": false,
                "next_before": {"seq": 880, "byte_offset": 0},
                "found": 2,
                "scanned_lines": 4000
            }),
        );
        let (id, _, params) = core.request();
        assert_eq!(
            params,
            json!({
                "terminal": "t7", "query": "needle",
                "before": {"seq": 880, "byte_offset": 0},
                "cols": 80, "limit": 20, "scan_lines": 10000
            })
        );
        core.reply(id, json!({"items": [], "done": true, "scanned_lines": 880}));
    });
    let first = conn
        .history_search(&pane(), &HistorySearch::new("needle"), quick())
        .unwrap();
    assert_eq!(first.items.len(), 2);
    assert!(!first.done);
    assert_eq!(first.found, Some(2));
    assert_eq!(first.scanned_lines, 4000);
    // A hit that was placed at a width has an anchor; one that was not has none.
    assert_eq!(first.items[0].anchor(), Some(HistoryAnchor::line(900)));
    assert_eq!(first.items[0].visual_row, Some(1500));
    assert_eq!(first.items[1].anchor(), None);
    assert_eq!(first.items[1].preview, "needle");
    let cursor = first.next_before.expect("a cursor to go on from");
    assert_eq!(
        cursor,
        HistoryCursor {
            seq: 880,
            byte_offset: 0
        }
    );

    let mut next = HistorySearch::new("needle");
    next.before = Some(cursor);
    next.cols = Some(80);
    next.limit = Some(20);
    next.scan_lines = Some(10_000);
    let last = conn.history_search(&pane(), &next, quick()).unwrap();
    assert!(last.done && last.items.is_empty() && last.next_before.is_none());
    finish(conn, core);
}

/// A search by regular expression sends `regex`, and a backend that does not announce it is refused before anything is
/// sent: it would search for the pattern as a literal and answer with the wrong list.
// TEST:history_wire[a_regular_expression_needs_a_backend_that_announces_it]
#[test]
fn a_regular_expression_needs_a_backend_that_announces_it() {
    let (conn, core) = backend(|core| {
        let (id, method, params) = core.request();
        assert_eq!(method, "terminal.history.search");
        assert_eq!(
            params,
            json!({"terminal": "t7", "query": r"err\d+", "regex": true, "limit": 20})
        );
        core.reply(id, json!({"items": [], "done": true, "scanned_lines": 3}));
    });
    assert!(conn.info().supports(Capability::RegexSearch));
    let mut search = HistorySearch::new(r"err\d+");
    search.regex = true;
    search.limit = Some(20);
    assert!(conn.history_search(&pane(), &search, quick()).unwrap().done);
    finish(conn, core);

    // An older dogr-backend has the search and not the feature: the literal search works, the pattern is refused.
    let (conn, core) = common::connect_as(BackendKind::DogrBackend, |core| {
        let mut hello = common::dogr_hello();
        hello["features"] = json!(["paged_history", "disk_search"]);
        core.handshake_with(hello);
        core.drain();
    });
    assert!(conn.info().supports(Capability::HistorySearch));
    assert!(!conn.info().supports(Capability::RegexSearch));
    // Refused at once: the script reads no request, so a call that was sent would wait for its answer.
    let started = std::time::Instant::now();
    let error = conn.history_search(&pane(), &search, quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(started.elapsed() < Duration::from_secs(2));
    finish(conn, core);
}

/// "Unavailable" is read as a missing ability for now, and the text of a reply that does not fit is not kept.
// TEST:history_wire[a_reply_that_does_not_fit_is_a_protocol_error_without_its_text]
#[test]
fn a_reply_that_does_not_fit_is_a_protocol_error_without_its_text() {
    let (conn, core) = backend(|core| {
        let (id, _, _) = core.request();
        core.reply_error(
            id,
            json!({"code": -32000, "message": "no stored history", "data": {"kind": "unavailable"}}),
        );
        let (id, _, _) = core.request();
        // A field with the wrong kind of value: serde would quote the value, which can be terminal content.
        core.reply(
            id,
            json!({"alt_screen": "SECRET-SCREEN-TEXT", "base_seq": 0, "live_start_seq": 0, "state": "ok"}),
        );
        let (id, _, _) = core.request();
        // A missing field is named, because that text quotes nothing.
        core.reply(
            id,
            json!({"alt_screen": false, "base_seq": 0, "state": "ok"}),
        );
    });
    let error = conn.history_metrics(&pane(), grid(), quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert_eq!(error.backend_kind.as_deref(), Some("unavailable"));

    let error = conn.history_metrics(&pane(), grid(), quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(
        !error.message.contains("SECRET-SCREEN-TEXT"),
        "{}",
        error.message
    );

    let error = conn.history_metrics(&pane(), grid(), quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(
        error.message.contains("live_start_seq"),
        "{}",
        error.message
    );
    finish(conn, core);
}

/// A backend that does not list the history methods answers `Unsupported` before anything is sent.
// TEST:history_wire[the_capabilities_follow_the_hello]
#[test]
fn the_capabilities_follow_the_hello() {
    // herdr-core itself: no history methods in its hello.
    let (conn, core) = common::connect(|core| {
        core.handshake();
        core.drain();
    });
    let error = conn.history_metrics(&pane(), grid(), quick()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    let error = conn
        .history_search(&pane(), &HistorySearch::new("x"), quick())
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    finish(conn, core);

    // dogr-backend with the stored history off: it lists the methods but not the features.
    let (conn, core) = common::connect_as(BackendKind::DogrBackend, |core| {
        let mut hello = common::dogr_hello();
        hello["features"] = json!(["automatic_input"]);
        core.handshake_with(hello);
        core.drain();
    });
    // Refused at once: the script reads no request, so a call that was sent would wait for its answer until the
    // deadline.
    let started = std::time::Instant::now();
    let error = conn
        .history_fetch(
            &pane(),
            grid(),
            &HistoryFetch::new(HistoryTarget::newest()),
            quick(),
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unsupported);
    assert!(started.elapsed() < Duration::from_secs(2));
    finish(conn, core);
}

/// A page says what it costs and whether it may be kept: a page of stored lines may, one that reaches into the live
/// screen may not, and a longer page costs more.
// TEST:history_wire[a_page_tells_its_cost_and_whether_it_may_be_kept]
#[test]
fn a_page_tells_its_cost_and_whether_it_may_be_kept() {
    // Lines 40 and below are stored (the live screen starts at 41), so the page of the example is stable.
    let stored: HistoryPage = serde_json::from_value(page()).unwrap();
    assert!(stored.is_stable());
    assert!(
        stored
            .rows
            .iter()
            .all(|row| row.is_stored(stored.live_start_seq))
    );

    // A page whose last row is a live line is not.
    let mut live = stored.clone();
    live.live_start_seq = 40;
    assert!(!live.is_stable());
    assert!(!live.rows[0].is_stored(live.live_start_seq));

    // An empty page has nothing that could change.
    let mut empty = stored.clone();
    empty.rows.clear();
    assert!(empty.is_stable());

    // The cost grows with the text and the tables, and is the same for the same page.
    let cost = stored.approx_bytes();
    assert_eq!(cost, stored.clone().approx_bytes());
    let text: usize = stored.rows.iter().map(|row| row.text().len()).sum();
    assert!(
        cost > text,
        "the rows, runs and tables count as well as the text"
    );
    let mut longer = stored.clone();
    longer.rows[0].runs[0].text.push_str(&"x".repeat(1000));
    assert_eq!(longer.approx_bytes(), cost + 1000);
    assert!(empty.approx_bytes() < cost);
    assert_eq!(dogr_shell::HISTORY_PAGE_MAX_ROWS, 512);
}
