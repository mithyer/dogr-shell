//! The rules of a request that need no backend (`dogr_shell::commands::check`). The adapters and the `dgrs` tool apply
//! these very functions, so what they say here is what both say: the refusal, the kind of error and the words.
#![cfg(any(feature = "herdr", feature = "rex"))]
use dogr_shell::commands::{
    address_text_is_usable, check_document_value, check_old_texts, check_put_name, check_read_path,
    needs_a_start,
};
use dogr_shell::{ActionRequired, Error, ErrorKind};
use serde_json::{Value, json};

/// Asserts that a result is a refusal the person must fix, and that its message names the reason.
///
/// * `result` - what the rule answered.
/// * `reason` - a text the message must contain.
fn assert_invalid(result: Result<(), Error>, reason: &str) {
    let error = result.expect_err("the request must be refused");
    assert_eq!(error.kind, ErrorKind::Protocol, "{error}");
    assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{error}");
    assert!(error.message.contains(reason), "{error}");
}

/// A change to a file says where it lands: an absolute path, or a relative one with the folder it starts from.
// TEST:commands_check[a_file_needs_a_sure_start]
#[test]
fn a_file_needs_a_sure_start() {
    needs_a_start("/etc/hosts", None).unwrap();
    needs_a_start("/etc/hosts", Some("/tmp")).unwrap();
    needs_a_start("notes.txt", Some("/home/ray")).unwrap();

    assert_invalid(needs_a_start("notes.txt", None), "--cwd");
    // The core does not expand `~`, so it is no start either.
    assert_invalid(needs_a_start("~/notes.txt", None), "not an absolute path");
    assert_invalid(needs_a_start("", None), "needs a path");
    assert_invalid(needs_a_start("", Some("/tmp")), "needs a path");
    assert_invalid(needs_a_start("/etc/hosts", Some("")), "cannot be empty");
    assert_invalid(needs_a_start("notes.txt", Some("")), "cannot be empty");
}

/// A read names a file, and a folder given to start from is not empty; unlike a change it may go without a start.
// TEST:commands_check[a_file_read_needs_a_path]
#[test]
fn a_file_read_needs_a_path() {
    check_read_path("/etc/hosts", None).unwrap();
    check_read_path("notes.txt", None).unwrap();
    check_read_path("notes.txt", Some("/home/ray")).unwrap();

    assert_invalid(check_read_path("", None), "needs a path");
    assert_invalid(check_read_path("", Some("/tmp")), "needs a path");
    assert_invalid(check_read_path("notes.txt", Some("")), "cannot be empty");
}

/// An uploaded file's name is one plain name: not empty, no folder in it.
// TEST:commands_check[a_put_name_is_a_plain_name]
#[test]
fn a_put_name_is_a_plain_name() {
    check_put_name("a.bin").unwrap();
    check_put_name("with space.txt").unwrap();
    check_put_name(".hidden").unwrap();

    assert_invalid(check_put_name(""), "without a folder");
    assert_invalid(check_put_name("dir/a.bin"), "without a folder");
    assert_invalid(check_put_name("/a.bin"), "without a folder");
    assert_invalid(check_put_name("a/"), "without a folder");
}

/// The text to find of every replacement is there; the first empty one is named, counted from 1.
// TEST:commands_check[an_edit_needs_a_text_to_find]
#[test]
fn an_edit_needs_a_text_to_find() {
    check_old_texts(["a", "b c"]).unwrap();
    // No replacement at all is not this rule's business (the callers say it in their own words).
    check_old_texts(std::iter::empty::<&str>()).unwrap();
    // A blank is a text; only nothing is empty.
    check_old_texts([" "]).unwrap();

    assert_invalid(check_old_texts([""]), "replacement 1 has an empty old text");
    assert_invalid(
        check_old_texts(["a", "", ""]),
        "replacement 2 has an empty old text",
    );
}

/// A document is written with a value; `null` would delete it, and every other JSON value is a value.
// TEST:commands_check[a_document_is_never_null]
#[test]
fn a_document_is_never_null() {
    for value in [
        json!(0),
        json!(false),
        json!(""),
        json!([]),
        json!({}),
        json!({"a": null}),
        json!([null]),
    ] {
        check_document_value(&value).unwrap();
    }
    assert_invalid(check_document_value(&Value::Null), "would delete");
}

/// A terminal address is not empty and has no blank in it, whatever the backend.
// TEST:commands_check[an_address_text_has_no_blank]
#[test]
fn an_address_text_has_no_blank() {
    for good in ["t1", "herdr:t1", "box/t1", "rex:s/b", "a:b"] {
        assert!(address_text_is_usable(good), "{good}");
    }
    for bad in ["", " ", "t 1", "t1 ", " t1", "t\t1", "t1\n", "a\u{a0}b"] {
        assert!(!address_text_is_usable(bad), "{bad:?}");
    }
}
