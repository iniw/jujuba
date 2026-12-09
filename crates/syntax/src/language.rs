use std::{borrow::Cow, path::Path, sync::OnceLock};

use strum::{EnumCount, IntoEnumIterator};
use tree_house::{InjectionLanguageMarker, LanguageConfig, LanguageLoader};
use tree_house_bindings::Grammar as TreeSitterGrammar;

use crate::Kind;

#[cfg(test)]
mod tests;

/// A language whose files the crate parses and highlights. It displays as its name in lowercase, such as
/// `typescript`, which also works as the language of a Markdown code fence.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, strum::Display, strum::EnumCount, strum::EnumIter, strum::FromRepr,
)]
#[strum(serialize_all = "lowercase")]
#[repr(u8)]
pub enum Language {
    Bash,
    JavaScript,
    Json,

    /// JavaScript with JSX elements.
    Jsx,

    Markdown,
    Nix,

    /// jj's revset language, such as `trunk()..@`, which selects revisions. No file has it, so [`Language::detect`]
    /// never returns it.
    Revset,

    Rust,
    Toml,

    /// TypeScript with JSX elements.
    Tsx,

    TypeScript,
    Yaml,

    Batch,
    C,
    Cpp,
    Css,
    Diff,
    Dockerfile,
    GitIgnore,
    Go,
    GoMod,
    GoSum,
    GoTemplate,
    GoWork,
    Groovy,
    Hcl,
    Helm,
    Html,
    Ini,
    Java,
    Jinja,
    Kotlin,
    PowerShell,
    Properties,
    Protobuf,
    Python,
    Requirements,
    Ruby,
    Scss,
    Sql,
    Starlark,
    Xml,
    GitAttributes,
    Make,
    Json5,
    Mermaid,
}

impl Language {
    /// Detects the language of a file from its `/`-separated path or its shebang. YAML files in a `templates`
    /// directory can also use template actions to identify them as Helm manifests.
    pub fn detect(path: &str, text: &str) -> Option<Self> {
        match Self::from_path(path) {
            Some(Self::Yaml) if Self::in_templates_directory(path) && text.contains("{{") => Some(Self::Helm),
            Some(language) => Some(language),
            None => Self::from_shebang(text),
        }
    }

    /// Prepares this language's parser and queries before the caller starts the parse deadline.
    pub fn load(self) {
        Grammar::Language(self).config();
        if self == Self::Markdown {
            Grammar::MarkdownInline.config();
        }
    }

    /// Compiles every grammar's queries ahead of time for tests and benchmarks.
    pub fn load_all() {
        for language in Self::iter() {
            language.load();
        }
    }

    fn from_path(path: &str) -> Option<Self> {
        let file_path = Path::new(path);
        let name = file_path.file_name()?.to_str()?;
        let by_name = match name {
            ".bash_aliases" | ".bash_login" | ".bash_logout" | ".bash_profile" | ".bashrc" | ".bazelrc" | ".envrc"
            | ".profile" | ".zlogin" | ".zlogout" | ".zprofile" | ".zshenv" | ".zshrc" | "APKBUILD" | "PKGBUILD" => {
                Some(Self::Bash)
            }
            "composer.lock" | "deno.lock" | "flake.lock" | "MODULE.bazel.lock" => Some(Self::Json),
            ".babelrc" | "jsconfig.json" | "tsconfig.json" => Some(Self::Json5),
            "Cargo.lock" | "pdm.lock" | "poetry.lock" | "uv.lock" => Some(Self::Toml),
            ".clang-format" | ".clang-tidy" | ".clangd" | ".prettierrc" | "yarn.lock" => Some(Self::Yaml),
            ".classpath" | ".project" => Some(Self::Xml),
            ".dockerignore" | ".eslintignore" | ".gitignore" | ".helmignore" | ".prettierignore" | ".vscodeignore"
            | "CODEOWNERS" => Some(Self::GitIgnore),
            ".editorconfig" => Some(Self::Ini),
            ".gitattributes" => Some(Self::GitAttributes),
            "BUILD" | "WORKSPACE" | "WORKSPACE.bzlmod" => Some(Self::Starlark),
            "Dockerfile" | "Containerfile" => Some(Self::Dockerfile),
            "Gemfile" | "Rakefile" => Some(Self::Ruby),
            "go.mod" => Some(Self::GoMod),
            "go.sum" | "go.work.sum" => Some(Self::GoSum),
            "GNUmakefile" | "Makefile" | "makefile" => Some(Self::Make),
            "NOTES.txt" if Self::in_templates_directory(path) => Some(Self::GoTemplate),
            "requirements.in" | "requirements.txt" => Some(Self::Requirements),
            _ if name.starts_with("Dockerfile.") || name.starts_with("Containerfile.") => Some(Self::Dockerfile),
            _ if name.ends_with(".gradle.template") => Some(Self::Groovy),
            _ if name.starts_with("tsconfig.") && name.ends_with(".json") => Some(Self::Json5),
            _ => None,
        };
        by_name.or_else(|| {
            let extension = file_path.extension()?.to_str()?;

            match extension.to_ascii_lowercase().as_str() {
                "ash" | "bash" | "bazelrc" | "dash" | "ebuild" | "eclass" | "ksh" | "mksh" | "sh" | "zsh" => {
                    Some(Self::Bash)
                }
                "bat" | "cmd" => Some(Self::Batch),
                "bazel" | "bzl" | "star" => Some(Self::Starlark),
                "c" | "h" => Some(Self::C),
                "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Some(Self::Cpp),
                "cjs" | "js" | "mjs" | "pac" => Some(Self::JavaScript),
                "css" => Some(Self::Css),
                "diff" | "patch" | "rej" => Some(Self::Diff),
                "containerfile" | "dockerfile" => Some(Self::Dockerfile),
                "geojson" | "json" | "jsonl" | "ndjson" | "webmanifest" => Some(Self::Json),
                "go" => Some(Self::Go),
                "gotmpl" | "tmpl" | "tpl" => Some(Self::GoTemplate),
                "gradle" | "groovy" => Some(Self::Groovy),
                "hcl" | "tf" | "tfvars" | "tofu" => Some(Self::Hcl),
                "htm" | "html" | "shtml" => Some(Self::Html),
                "iml" | "svg" | "wxs" | "xml" | "xsd" | "xsl" => Some(Self::Xml),
                "ini" => Some(Self::Ini),
                "java" => Some(Self::Java),
                "j2" | "jinja" | "jinja2" => Some(Self::Jinja),
                "code-workspace" | "json5" | "jsonc" => Some(Self::Json5),
                "jsx" => Some(Self::Jsx),
                "kt" | "kts" => Some(Self::Kotlin),
                "mak" | "make" | "mk" => Some(Self::Make),
                "markdown" | "md" | "mdown" | "mdwn" | "mkd" | "mkdn" => Some(Self::Markdown),
                "mermaid" | "mmd" => Some(Self::Mermaid),
                "nix" => Some(Self::Nix),
                "properties" => Some(Self::Properties),
                "proto" => Some(Self::Protobuf),
                "ps1" | "psd1" | "psm1" => Some(Self::PowerShell),
                "py" | "pyi" | "pyw" => Some(Self::Python),
                "gemspec" | "rake" | "rb" | "ru" => Some(Self::Ruby),
                "rs" => Some(Self::Rust),
                "scss" => Some(Self::Scss),
                "sql" => Some(Self::Sql),
                "toml" => Some(Self::Toml),
                "tsx" => Some(Self::Tsx),
                "cts" | "mts" | "ts" => Some(Self::TypeScript),
                "work" => Some(Self::GoWork),
                "yaml" | "yml"
                    if Self::in_templates_directory(path) && path.split('/').any(|part| part == "charts") =>
                {
                    Some(Self::Helm)
                }
                "yaml" | "yml" => Some(Self::Yaml),
                _ => None,
            }
        })
    }

    fn in_templates_directory(path: &str) -> bool {
        path.rsplit('/').skip(1).any(|directory| directory == "templates")
    }

    /// Detects the language from a shebang such as `#!/bin/sh` or `#!/usr/bin/env -S deno run`.
    fn from_shebang(text: &str) -> Option<Self> {
        let mut lines = text.trim_start_matches('\u{feff}').lines();
        let mut words = lines.next()?.strip_prefix("#!")?.split_whitespace();
        let mut program = words.next()?;

        if program.rsplit('/').next() == Some("env") {
            // `env` takes options, some with an argument, and variable assignments before the program. The argument
            // of `-S` is the command line, which starts with the program.
            program = loop {
                let word = words.next()?;
                if let Some(command) = word
                    .strip_prefix("--split-string=")
                    .or_else(|| word.strip_prefix("-S").filter(|command| !command.is_empty()))
                {
                    break command;
                }

                if matches!(word, "-u" | "--unset" | "-C" | "--chdir") {
                    words.next()?;
                } else if !word.starts_with('-') && !word.contains('=') {
                    break word;
                }
            };
        }

        let program = program.rsplit('/').next()?;
        if program == "nix-shell" {
            // nix-shell reads the interpreter from the `-i` option of the `#! nix-shell` lines that follow. In
            // injected code, they can be indented, or start with the markers of a block quote.
            let mut options = lines
                .map_while(|line| {
                    line.trim_start_matches(|c: char| c == '>' || c.is_whitespace())
                        .strip_prefix("#!")
                })
                .flat_map(str::split_whitespace);
            options.find(|&word| word == "-i")?;
            return Self::from_interpreter(options.next()?);
        }

        Self::from_interpreter(program)
    }

    /// Detects the language from the name of the program that runs a script, such as `bash` or `zsh5.9`.
    fn from_interpreter(program: &str) -> Option<Self> {
        match program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.') {
            "ash" | "bash" | "dash" | "ksh" | "sh" | "zsh" => Some(Self::Bash),
            "node" => Some(Self::JavaScript),
            "bun" | "deno" | "ts-node" => Some(Self::TypeScript),
            "cargo" | "rust-script" => Some(Self::Rust),
            "groovy" => Some(Self::Groovy),
            "kotlin" => Some(Self::Kotlin),
            "gmake" | "make" => Some(Self::Make),
            "powershell" | "pwsh" => Some(Self::PowerShell),
            "pypy" | "python" => Some(Self::Python),
            "jruby" | "ruby" => Some(Self::Ruby),
            _ => None,
        }
    }
}

/// A grammar with its highlighting and injection queries. Markdown also injects a separate grammar for inline elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grammar {
    Language(Language),
    MarkdownInline,
}

impl Grammar {
    const COUNT: usize = Language::COUNT + 1;

    /// The grammar's configuration, which is loaded on first use, because compiling the queries of a language takes
    /// tens of milliseconds.
    ///
    /// # Panics
    ///
    /// If the grammar's ABI is incompatible with the tree-sitter library, or if the queries don't compile.
    /// The grammars and the queries are compiled into the crate, and a test loads every grammar, so neither happens in
    /// a build whose tests pass.
    pub(crate) fn config(self) -> &'static LanguageConfig {
        static CONFIGS: [OnceLock<LanguageConfig>; Grammar::COUNT] = [const { OnceLock::new() }; Grammar::COUNT];

        CONFIGS[self.index()].get_or_init(|| {
            // The directory of the grammar's queries in `queries`.
            let (language_fn, directory) = match self {
                Self::Language(Language::Bash) => (tree_sitter_bash::LANGUAGE, "bash"),
                Self::Language(Language::JavaScript) => (tree_sitter_javascript::LANGUAGE, "javascript"),
                Self::Language(Language::Json) => (tree_sitter_json::LANGUAGE, "json"),
                Self::Language(Language::Jsx) => (tree_sitter_javascript::LANGUAGE, "jsx"),
                Self::Language(Language::Markdown) => (tree_sitter_md::LANGUAGE, "markdown"),
                Self::Language(Language::Nix) => (tree_sitter_nix::LANGUAGE, "nix"),
                Self::Language(Language::Revset) => (tree_sitter_jjrevset::LANGUAGE, "jjrevset"),
                Self::Language(Language::Rust) => (tree_sitter_rust::LANGUAGE, "rust"),
                Self::Language(Language::Toml) => (tree_sitter_toml_ng::LANGUAGE, "toml"),
                Self::Language(Language::Tsx) => (tree_sitter_typescript::LANGUAGE_TSX, "tsx"),
                Self::Language(Language::TypeScript) => (tree_sitter_typescript::LANGUAGE_TYPESCRIPT, "typescript"),
                Self::Language(Language::Yaml) => (tree_sitter_yaml::LANGUAGE, "yaml"),
                Self::Language(Language::Batch) => (tree_sitter_batch::LANGUAGE, "batch"),
                Self::Language(Language::C) => (tree_sitter_c::LANGUAGE, "c"),
                Self::Language(Language::Cpp) => (tree_sitter_cpp::LANGUAGE, "cpp"),
                Self::Language(Language::Css) => (tree_sitter_css::LANGUAGE, "css"),
                Self::Language(Language::Diff) => (tree_sitter_diff::LANGUAGE, "diff"),
                Self::Language(Language::Dockerfile) => (tree_sitter_containerfile::LANGUAGE, "dockerfile"),
                Self::Language(Language::GitIgnore) => (konomanoasa_tree_sitter_gitignore::LANGUAGE, "git-ignore"),
                Self::Language(Language::Go) => (tree_sitter_go::LANGUAGE, "go"),
                Self::Language(Language::GoMod) => (tree_sitter_gomod::LANGUAGE, "gomod"),
                Self::Language(Language::GoSum) => (tree_sitter_gosum::LANGUAGE, "gosum"),
                Self::Language(Language::GoTemplate) => (tree_sitter_go_template::LANGUAGE, "gotmpl"),
                Self::Language(Language::GoWork) => (tree_sitter_gowork::LANGUAGE, "gowork"),
                Self::Language(Language::Groovy) => (dekobon_tree_sitter_groovy::LANGUAGE, "groovy"),
                Self::Language(Language::Hcl) => (tree_sitter_hcl::LANGUAGE, "hcl"),
                Self::Language(Language::Helm) => (tree_sitter_go_template::LANGUAGE, "helm"),
                Self::Language(Language::Html) => (tree_sitter_html::LANGUAGE, "html"),
                Self::Language(Language::Ini) => (tree_sitter_ini::LANGUAGE, "ini"),
                Self::Language(Language::Java) => (tree_sitter_java::LANGUAGE, "java"),
                Self::Language(Language::Jinja) => (tree_sitter_jinja2::LANGUAGE, "jinja"),
                Self::Language(Language::Kotlin) => (tree_sitter_kotlin::LANGUAGE, "kotlin"),
                Self::Language(Language::PowerShell) => (tree_sitter_powershell::LANGUAGE, "powershell"),
                Self::Language(Language::Properties) => (tree_sitter_properties::LANGUAGE, "properties"),
                Self::Language(Language::Protobuf) => (tree_sitter_proto::LANGUAGE, "protobuf"),
                Self::Language(Language::Python) => (tree_sitter_python::LANGUAGE, "python"),
                Self::Language(Language::Requirements) => (tree_sitter_requirements::LANGUAGE, "pip-requirements"),
                Self::Language(Language::Ruby) => (tree_sitter_ruby::LANGUAGE, "ruby"),
                Self::Language(Language::Scss) => (tree_sitter_scss_modern::LANGUAGE, "scss"),
                Self::Language(Language::Sql) => (tree_sitter_sequel::LANGUAGE, "sql"),
                Self::Language(Language::Starlark) => (tree_sitter_starlark::LANGUAGE, "starlark"),
                Self::Language(Language::Xml) => (tree_sitter_xml::LANGUAGE_XML, "xml"),
                Self::Language(Language::GitAttributes) => (tree_sitter_gitattributes::LANGUAGE, "git-attributes"),
                Self::Language(Language::Make) => (tree_sitter_make::LANGUAGE, "make"),
                Self::Language(Language::Json5) => (tree_sitter_json5_orchard::LANGUAGE, "json5"),
                Self::Language(Language::Mermaid) => (tree_sitter_mermaid::LANGUAGE, "mermaid"),
                Self::MarkdownInline => (tree_sitter_md::INLINE_LANGUAGE, "markdown.inline"),
            };
            let tree_sitter_grammar = TreeSitterGrammar::try_from(language_fn)
                .unwrap_or_else(|error| panic!("the grammar of {self:?} doesn't load: {error}"));
            // A directory that a query inherits from can lack a query of the kind, such as `_typescript`, which has no
            // injections.
            let query = |kind: &str| {
                tree_house::read_query(directory, |directory| {
                    vendored_query(directory, kind).unwrap_or_default().to_owned()
                })
            };
            // The locals queries take a fifth of the time of a parse, and only change the kind of a few variables, so
            // they are left out.
            let config = LanguageConfig::new(tree_sitter_grammar, &query("highlights"), &query("injections"), "")
                .unwrap_or_else(|error| panic!("the queries of {self:?} don't compile: {error}"));
            config.configure(|scope| Kind::from_scope(scope).map(Kind::highlight));

            config
        })
    }

    /// Finds the grammar that a name in a query or the language of a Markdown code fence refers to, such as `rust`,
    /// `rs` or `rust,ignore`.
    fn from_name(name: &str) -> Option<Self> {
        let name = name.split(',').next().unwrap_or(name).trim().to_ascii_lowercase();
        let language = match name.as_str() {
            "markdown.inline" => return Some(Self::MarkdownInline),
            "bash" | "sh" | "shell" | "zsh" => Language::Bash,
            "bat" | "batch" | "cmd" => Language::Batch,
            "c" => Language::C,
            "c++" | "cc" | "cpp" => Language::Cpp,
            "css" => Language::Css,
            "diff" | "patch" => Language::Diff,
            "containerfile" | "dockerfile" => Language::Dockerfile,
            "git-attributes" | "gitattributes" => Language::GitAttributes,
            "codeowners" | "git-ignore" | "gitignore" => Language::GitIgnore,
            "go" | "golang" => Language::Go,
            "go.mod" | "gomod" => Language::GoMod,
            "go.sum" | "gosum" => Language::GoSum,
            "gotmpl" | "gotemplate" => Language::GoTemplate,
            "go.work" | "gowork" => Language::GoWork,
            "gradle" | "groovy" => Language::Groovy,
            "hcl" | "terraform" | "tf" | "tfvars" => Language::Hcl,
            "helm" => Language::Helm,
            "html" => Language::Html,
            "ini" => Language::Ini,
            "java" => Language::Java,
            "cjs" | "javascript" | "js" | "mjs" => Language::JavaScript,
            "j2" | "jinja" | "jinja2" => Language::Jinja,
            "json" => Language::Json,
            "json5" | "jsonc" => Language::Json5,
            "jsx" => Language::Jsx,
            "kotlin" | "kt" | "kts" => Language::Kotlin,
            "make" | "makefile" | "mk" => Language::Make,
            "markdown" | "md" => Language::Markdown,
            "mermaid" | "mmd" => Language::Mermaid,
            "nix" => Language::Nix,
            "powershell" | "ps1" | "pwsh" => Language::PowerShell,
            "properties" => Language::Properties,
            "proto" | "protobuf" => Language::Protobuf,
            "py" | "python" | "python3" => Language::Python,
            "pip-requirements" | "requirements" => Language::Requirements,
            "jjrevset" | "revset" => Language::Revset,
            "rb" | "ruby" => Language::Ruby,
            "rs" | "rust" => Language::Rust,
            "scss" => Language::Scss,
            "sql" => Language::Sql,
            "bazel" | "bzl" | "starlark" => Language::Starlark,
            "toml" => Language::Toml,
            "tsx" => Language::Tsx,
            "ts" | "typescript" => Language::TypeScript,
            "svg" | "xml" => Language::Xml,
            "yaml" | "yml" => Language::Yaml,
            _ => return None,
        };
        Some(Self::Language(language))
    }

    fn index(self) -> usize {
        match self {
            Self::Language(language) => language as usize,
            Self::MarkdownInline => Language::COUNT,
        }
    }
}

impl From<Grammar> for tree_house::Language {
    fn from(grammar: Grammar) -> Self {
        let index = u32::try_from(grammar.index()).expect("there are fewer grammars than `u32::MAX`");

        Self::new(index)
    }
}

impl From<tree_house::Language> for Grammar {
    /// Finds the grammar of a language that [`Loader`] returned to tree-house.
    fn from(language: tree_house::Language) -> Self {
        let index = language.idx();
        if index == Language::COUNT {
            return Self::MarkdownInline;
        }

        let language = u8::try_from(index)
            .ok()
            .and_then(Language::from_repr)
            .expect("tree-house only has the languages that `Loader` gave it");

        Self::Language(language)
    }
}

/// Gives tree-house the configurations of the grammars, and the grammars of injected languages.
pub(crate) struct Loader;

impl LanguageLoader for Loader {
    fn language_for_marker(&self, marker: InjectionLanguageMarker) -> Option<tree_house::Language> {
        let grammar = match marker {
            InjectionLanguageMarker::Name(name) => Grammar::from_name(name),
            InjectionLanguageMarker::Match(name) => Grammar::from_name(&Cow::from(name)),
            InjectionLanguageMarker::Filename(path) => Language::from_path(&Cow::from(path)).map(Grammar::Language),
            InjectionLanguageMarker::Shebang(text) => Language::from_shebang(&Cow::from(text)).map(Grammar::Language),
        };
        grammar.map(Into::into)
    }

    fn get_config(&self, language: tree_house::Language) -> Option<&LanguageConfig> {
        Some(Grammar::from(language).config())
    }
}

include!(concat!(env!("OUT_DIR"), "/queries.rs"));
