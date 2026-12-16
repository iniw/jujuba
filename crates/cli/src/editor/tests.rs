use std::{fs, os::unix::fs::symlink, path::Path};

use jujuba_core::TextEditRequest;
use jujuba_model::{LineNumber, TextPosition};
use rstest::rstest;
use tempfile::TempDir;

use super::Editor;

#[tokio::test]
async fn an_unchanged_temporary_file_keeps_the_inputs_last_blank_line() {
    let text = "first\n";
    let edited = Editor("true".to_owned())
        .edit(TextEditRequest {
            id: 0,
            text: text.to_owned(),
            cursor: TextPosition::line_start(LineNumber::new(2)),
            suffix: ".txt",
        })
        .await
        .unwrap();

    assert_eq!(edited, text);
}

#[rstest]
#[case::vi("vi", None, &["+7", "/w/f.rs"])]
#[case::an_editor_with_arguments("nvim -u NONE", None, &["+7", "/w/f.rs"])]
#[case::code("/usr/local/bin/code --wait", None, &["-g", "/w/f.rs:7"])]
#[case::a_quoted_path("'/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl' -w", None, &["/w/f.rs:7"])]
#[case::zed("zed", None, &["/w/f.rs:7"])]
#[case::vim_column("nvim -u NONE", Some("é🙂"), &["+setlocal virtualedit+=onemore|call cursor(7,7)", "/w/f.rs"])]
#[case::gvim_waits("gvim", Some("é"), &["-f", "+setlocal virtualedit+=onemore|call cursor(7,3)", "/w/f.rs"])]
#[case::vim_gui_waits("vim -g", Some(""), &["-f", "+setlocal virtualedit+=onemore|call cursor(7,1)", "/w/f.rs"])]
#[case::code_column("code --wait", Some("é🙂"), &["-g", "/w/f.rs:7:4"])]
#[case::code_waits_for_a_temporary_file("code", Some(""), &["--wait", "-g", "/w/f.rs:7:1"])]
#[case::zed_column("zed --wait", Some("aé"), &["/w/f.rs:7:3"])]
#[case::sublime_waits_for_a_temporary_file("subl", Some("é"), &["--wait", "/w/f.rs:7:2"])]
#[case::helix_column("hx", Some("e\u{301}"), &["/w/f.rs:7:2"])]
#[case::mitos_column("ms", Some("e\u{301}"), &["/w/f.rs:7:2"])]
#[case::kak_column("kak", Some("é"), &["+7:3", "/w/f.rs"])]
#[case::emacs_column("emacs -nw", Some("a\t"), &["+7", "/w/f.rs", "--eval", "(forward-char 2)"])]
#[case::emacsclient_column("emacsclient -t", Some("a"), &["+7:2", "/w/f.rs"])]
#[case::nano_column("/w/nano -T 4", Some("a\té"), &["--tabsize=8", "+7,10", "/w/f.rs"])]
#[case::end_of_options("vim --", Some("é"), &["/w/f.rs"])]
#[case::unknown_editor("my-editor", Some("é"), &["/w/f.rs"])]
fn the_editor_receives_its_location_arguments(
    #[case] editor: &str,
    #[case] prefix: Option<&str>,
    #[case] expected: &[&str],
) {
    assert_eq!(
        Editor(editor.to_owned()).location_arguments(Path::new("/w/f.rs"), 7, prefix),
        expected
    );
}

#[rstest]
#[case::vim("vi", "vim", "+setlocal virtualedit+=onemore|call cursor(7,3)")]
#[case::vim_tiny("vi", "vim.tiny", "+setlocal virtualedit+=onemore|normal! 7G01l")]
#[case::nvi("vi", "nvi", "+7")]
#[case::pico("nano", "pico", "+7")]
fn editor_aliases_use_the_syntax_of_the_link_target(#[case] alias: &str, #[case] target: &str, #[case] location: &str) {
    let directory = TempDir::new().unwrap();
    let target = directory.path().join(target);
    let alias = directory.path().join(alias);
    fs::File::create(&target).unwrap();
    symlink(target, &alias).unwrap();
    let editor = Editor(format!("'{}'", alias.display()));

    assert_eq!(
        editor.location_arguments(Path::new("/w/f.rs"), 7, Some("é")),
        [location, "/w/f.rs"]
    );
}
