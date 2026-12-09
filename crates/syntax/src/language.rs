use std::{borrow::Cow, sync::OnceLock};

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
}

impl Language {
    /// Detects the language of the file at `path`, a `/`-separated path, from its name or extension, or else from the
    /// shebang on the first line of `text`.
    pub fn detect(path: &str, text: &str) -> Option<Self> {
        Self::from_path(path).or_else(|| Self::from_shebang(text))
    }

    /// Compiles the queries of every language, which a parse otherwise does within its deadline when it first meets a
    /// language, as the file's language or as an injected one. This takes about 230 ms, so the app should call it on a
    /// worker at startup.
    pub fn load_all() {
        for language in Self::iter() {
            Grammar::Language(language).config();
        }

        Grammar::MarkdownInline.config();
    }

    fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let by_name = match name {
            ".bash_aliases" | ".bash_login" | ".bash_logout" | ".bash_profile" | ".bashrc" | ".envrc" | ".profile"
            | ".zlogin" | ".zlogout" | ".zprofile" | ".zshenv" | ".zshrc" | "APKBUILD" | "PKGBUILD" => Some(Self::Bash),
            ".babelrc" | "composer.lock" | "deno.lock" | "flake.lock" => Some(Self::Json),
            "Cargo.lock" | "pdm.lock" | "poetry.lock" | "uv.lock" => Some(Self::Toml),
            ".clang-format" | ".clang-tidy" | ".clangd" => Some(Self::Yaml),
            _ => None,
        };
        by_name.or_else(|| {
            let (_, extension) = name.rsplit_once('.')?;

            match extension.to_ascii_lowercase().as_str() {
                "ash" | "bash" | "dash" | "ebuild" | "eclass" | "ksh" | "mksh" | "sh" | "zsh" => Some(Self::Bash),
                "cjs" | "js" | "mjs" => Some(Self::JavaScript),
                "geojson" | "json" | "jsonl" | "webmanifest" => Some(Self::Json),
                "jsx" => Some(Self::Jsx),
                "markdown" | "md" | "mdown" | "mdwn" | "mkd" | "mkdn" => Some(Self::Markdown),
                "nix" => Some(Self::Nix),
                "rs" => Some(Self::Rust),
                "toml" => Some(Self::Toml),
                "tsx" => Some(Self::Tsx),
                "cts" | "mts" | "ts" => Some(Self::TypeScript),
                "yaml" | "yml" => Some(Self::Yaml),
                _ => None,
            }
        })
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
            _ => None,
        }
    }
}

/// A grammar together with mitos's queries for it. Besides the languages, Markdown's inline elements have a grammar of
/// their own, which only Markdown injects.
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
    /// If the grammar's ABI is too new for the tree-sitter library, or if the queries don't compile for the grammar.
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
            "cjs" | "javascript" | "js" | "mjs" => Language::JavaScript,
            "json" => Language::Json,
            "jsx" => Language::Jsx,
            "markdown" | "md" => Language::Markdown,
            "nix" => Language::Nix,
            "jjrevset" | "revset" => Language::Revset,
            "rs" | "rust" => Language::Rust,
            "toml" => Language::Toml,
            "tsx" => Language::Tsx,
            "ts" | "typescript" => Language::TypeScript,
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
