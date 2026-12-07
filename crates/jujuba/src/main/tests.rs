use std::path::Path;

use rstest::rstest;

use crate::Editor;

#[rstest]
#[case::vi("vi", &["+7", "/w/f.rs"])]
#[case::an_editor_with_arguments("nvim -u NONE", &["+7", "/w/f.rs"])]
#[case::code("/usr/local/bin/code --wait", &["-g", "/w/f.rs:7"])]
#[case::a_quoted_path("'/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl' -w", &["/w/f.rs:7"])]
#[case::zed("zed", &["/w/f.rs:7"])]
fn the_line_is_an_argument_or_a_suffix_of_the_path_as_the_editor_takes_it(
    #[case] editor: &str,
    #[case] expected: &[&str],
) {
    assert_eq!(
        Editor(editor.to_owned()).location_arguments(Path::new("/w/f.rs"), 7),
        expected
    );
}
