use rstest::rstest;

use crate::Language;

/// Loading a grammar compiles its queries, which fails when they name a node type or a field that the grammar's
/// revision lacks.
#[test]
fn every_grammar_loads_with_its_queries() {
    Language::load_all();
}

#[rstest]
#[case::extension("src/main.rs", Some(Language::Rust))]
#[case::extension_in_upper_case("README.MD", Some(Language::Markdown))]
#[case::file_name("Cargo.lock", Some(Language::Toml))]
#[case::file_name_in_a_directory("nix/flake.lock", Some(Language::Json))]
#[case::dotfile(".bashrc", Some(Language::Bash))]
#[case::last_extension("types.d.ts", Some(Language::TypeScript))]
#[case::tsx("app/page.tsx", Some(Language::Tsx))]
#[case::unknown_extension("notes.txt", None)]
#[case::no_extension("LICENSE", None)]
fn detects_the_language_from_the_path(#[case] path: &str, #[case] expected: Option<Language>) {
    assert_eq!(Language::detect(path, ""), expected);
}

#[rstest]
#[case::absolute_path("#!/bin/sh\necho hi\n", Some(Language::Bash))]
#[case::env("#!/usr/bin/env bash\n", Some(Language::Bash))]
#[case::env_with_options("#!/usr/bin/env -S deno run --allow-read\n", Some(Language::TypeScript))]
#[case::env_with_a_variable("#!/usr/bin/env NODE_ENV=test node\n", Some(Language::JavaScript))]
#[case::env_with_an_option_that_takes_an_argument("#!/usr/bin/env -u FOO bash\n", Some(Language::Bash))]
#[case::env_with_a_directory("#!/usr/bin/env -C /tmp node\n", Some(Language::JavaScript))]
#[case::version_suffix("#!/usr/bin/zsh5.9\n", Some(Language::Bash))]
#[case::byte_order_mark("\u{feff}#!/bin/sh\n", Some(Language::Bash))]
#[case::env_with_a_path("#!/usr/bin/env /usr/local/bin/bash\n", Some(Language::Bash))]
#[case::env_with_an_attached_command_line("#!/usr/bin/env -Sbash -e\n", Some(Language::Bash))]
#[case::env_with_a_long_command_line("#!/usr/bin/env --split-string=bash -e\n", Some(Language::Bash))]
#[case::nix_shell("#!/usr/bin/env nix-shell\n#! nix-shell -i bash -p jq\n", Some(Language::Bash))]
#[case::nix_shell_without_an_interpreter("#!/usr/bin/env nix-shell\necho\n", None)]
#[case::unknown_interpreter("#!/usr/bin/env python3\n", None)]
#[case::shebang_not_on_the_first_line("\n#!/bin/sh\n", None)]
#[case::no_shebang("echo hi\n", None)]
fn detects_the_language_from_the_shebang(#[case] text: &str, #[case] expected: Option<Language>) {
    assert_eq!(Language::detect("bin/script", text), expected);
}

#[test]
fn the_path_wins_over_the_shebang() {
    assert_eq!(Language::detect("build.rs", "#!/bin/sh\n"), Some(Language::Rust));
}
