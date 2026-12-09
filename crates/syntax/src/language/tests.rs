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
#[case::bazel_build("layer-tests/BUILD.bazel", Some(Language::Starlark))]
#[case::bazel_extension("rules.bzl", Some(Language::Starlark))]
#[case::bazel_config(".bazelrc", Some(Language::Bash))]
#[case::bazel_lock("MODULE.bazel.lock", Some(Language::Json))]
#[case::c_fixture("fixtures/main.c", Some(Language::C))]
#[case::cpp_fixture("fixtures/main.cpp", Some(Language::Cpp))]
#[case::codeowners(".github/CODEOWNERS", Some(Language::GitIgnore))]
#[case::dockerfile_prefix("Dockerfile.dev", Some(Language::Dockerfile))]
#[case::dockerfile_suffix("xtask/docker/gke-auth.Dockerfile", Some(Language::Dockerfile))]
#[case::dockerignore(".dockerignore", Some(Language::GitIgnore))]
#[case::eclipse_classpath(".classpath", Some(Language::Xml))]
#[case::git_attributes(".gitattributes", Some(Language::GitAttributes))]
#[case::go_module("apps/go.mod", Some(Language::GoMod))]
#[case::go_checksum("apps/go.sum", Some(Language::GoSum))]
#[case::go_workspace("go_apps.work", Some(Language::GoWork))]
#[case::gradle_template("mirrord-pitm-init.gradle.template", Some(Language::Groovy))]
#[case::helm_helper("charts/operator/templates/_helpers.tpl", Some(Language::GoTemplate))]
#[case::helm_manifest("charts/operator/templates/deployment.yaml", Some(Language::Helm))]
#[case::helm_notes("templates/NOTES.txt", Some(Language::GoTemplate))]
#[case::kotlin_script("build.gradle.kts", Some(Language::Kotlin))]
#[case::makefile("Makefile", Some(Language::Make))]
#[case::typescript_config("tsconfig.build.json", Some(Language::Json5))]
#[case::diagram("flow.mmd", Some(Language::Mermaid))]
#[case::ndjson("dashboard.ndjson", Some(Language::Json))]
#[case::protobuf("api/service.proto", Some(Language::Protobuf))]
#[case::prettier_config(".prettierrc", Some(Language::Yaml))]
#[case::requirements("test-utils/requirements.in", Some(Language::Requirements))]
#[case::ruby_gemfile("rails/Gemfile", Some(Language::Ruby))]
#[case::svg("assets/icon.svg", Some(Language::Xml))]
#[case::terraform_lock("infra/.terraform.lock.hcl", Some(Language::Hcl))]
#[case::terraform_variables("infra/staging.tfvars", Some(Language::Hcl))]
#[case::yarn_lock("yarn.lock", Some(Language::Yaml))]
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
#[case::python("#!/usr/bin/env python3\n", Some(Language::Python))]
#[case::ruby("#!/usr/bin/ruby\n", Some(Language::Ruby))]
#[case::unknown_interpreter("#!/usr/bin/env perl\n", None)]
#[case::shebang_not_on_the_first_line("\n#!/bin/sh\n", None)]
#[case::no_shebang("echo hi\n", None)]
fn detects_the_language_from_the_shebang(#[case] text: &str, #[case] expected: Option<Language>) {
    assert_eq!(Language::detect("bin/script", text), expected);
}

#[test]
fn the_path_wins_over_the_shebang() {
    assert_eq!(Language::detect("build.rs", "#!/bin/sh\n"), Some(Language::Rust));
}

#[rstest]
#[case::chart_template("templates/deployment.yaml", "name: {{ .Release.Name }}", Language::Helm)]
#[case::plain_template("templates/deployment.yaml", "name: service", Language::Yaml)]
#[case::workflow(".github/workflows/ci.yml", "run: ${{ inputs.command }}", Language::Yaml)]
fn detects_helm_from_the_path_and_template_actions(#[case] path: &str, #[case] text: &str, #[case] expected: Language) {
    assert_eq!(Language::detect(path, text), Some(expected));
}
