//! Launches the user's external editor (`$VISUAL`, `$EDITOR`, or `vi`) at a requested file, line and cursor column.

use std::{
    env,
    ffi::OsString,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use itertools::Itertools as _;
use jujuba_core::{EditorError, TextEditRequest};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthChar as _;

#[cfg(test)]
mod tests;

/// The user's editor, as a command line that may have arguments.
pub struct Editor(String);

impl Editor {
    /// `$VISUAL`, or else `$EDITOR`, or else `vi`.
    pub fn from_environment() -> Self {
        let command = ["VISUAL", "EDITOR"]
            .into_iter()
            .find_map(|name| env::var(name).ok().filter(|editor| !editor.trim().is_empty()))
            .unwrap_or_else(|| "vi".to_owned());

        Self(command)
    }

    pub async fn edit(&self, edit: TextEditRequest) -> Result<String, EditorError> {
        let mut file = tempfile::Builder::new()
            .prefix("jujuba-")
            .suffix(edit.suffix)
            .tempfile()?;
        // Terminate the last line so that an empty last line in the input also exists in the editor.
        writeln!(file, "{}", edit.text)?;
        file.flush()?;

        let prefix = edit
            .text
            .split('\n')
            .nth(edit.cursor.line.index() as usize)
            .and_then(|line| line.get(..edit.cursor.byte));
        self.open(file.path(), edit.cursor.line.get(), prefix).await?;

        let edited = tokio::fs::read_to_string(file.path()).await?;

        Ok(edited.lines().join("\n"))
    }

    /// Opens `path` and waits for the editor to exit. For a temporary file, `prefix` is the part of its cursor line
    /// before the cursor.
    pub async fn open(&self, path: &Path, line: u32, prefix: Option<&str>) -> Result<(), EditorError> {
        // The shell splits the configured command line, as Git does.
        let status = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{} \"$@\"", self.0))
            .arg("jjb")
            .args(self.location_arguments(path, line, prefix))
            .status()
            .await?;

        if !status.success() {
            return Err(EditorError::Failed(status));
        }

        Ok(())
    }

    /// Editors take a column in different units, so count it from the text before the cursor.
    fn location_arguments(&self, path: &Path, line: u32, prefix: Option<&str>) -> Vec<OsString> {
        const TAB_SIZE: usize = 8;

        let words = shlex::split(&self.0).unwrap_or_default();

        if words.last().is_some_and(|word| word == "--") {
            return vec![path.into()];
        }

        let program = words.first().map(Path::new).unwrap_or_else(|| Path::new(""));
        let name = program.file_name().and_then(|name| name.to_str());
        let resolved = match name {
            Some("vi" | "view" | "nano") if prefix.is_some() => resolved_program(program),
            _ => None,
        };
        let name = match (
            name,
            resolved
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str()),
        ) {
            (Some("vi" | "view"), Some("vim.tiny")) => Some("vim.tiny"),
            (Some("vi" | "view"), Some(resolved)) if resolved.starts_with("vim.") => Some("vim"),
            (Some("vi" | "view"), Some("vim" | "nvim")) => Some("vim"),
            (Some("nano"), Some("pico")) => Some("pico"),
            _ => name,
        };

        let located = |column: Option<usize>| {
            let mut located = path.as_os_str().to_os_string();
            located.push(format!(":{line}"));

            if let Some(column) = column {
                located.push(format!(":{column}"));
            }

            located
        };
        let display_column = |prefix: &str| {
            prefix.chars().fold(0, |width, character| {
                width
                    + if character == '\t' {
                        TAB_SIZE - width % TAB_SIZE
                    } else {
                        character.width().unwrap_or(0)
                    }
            }) + 1
        };

        let wait_for_file = |mut arguments: Vec<OsString>| {
            if prefix.is_some() && !words.iter().any(|word| matches!(word.as_str(), "-w" | "--wait")) {
                // The temporary file must stay available until the user closes it.
                arguments.insert(0, "--wait".into());
            }

            arguments
        };

        match (name, prefix) {
            (Some("code" | "code-insiders" | "codium"), prefix) => wait_for_file(vec![
                "-g".into(),
                located(prefix.map(|text| text.encode_utf16().count() + 1)),
            ]),
            (Some("zed" | "subl"), prefix) => wait_for_file(vec![located(prefix.map(|text| text.chars().count() + 1))]),
            (Some("hx" | "helix" | "ms"), Some(text)) => vec![located(Some(text.graphemes(true).count() + 1))],
            (Some("vim.tiny"), Some(text)) => {
                // Vim Tiny can move in Normal mode but has no Vimscript functions.
                let columns = text.graphemes(true).count();
                let right = if columns > 0 {
                    format!("{columns}l")
                } else {
                    String::new()
                };

                vec![
                    format!("+setlocal virtualedit+=onemore|normal! {line}G0{right}").into(),
                    path.into(),
                ]
            }
            (Some("vim" | "nvim" | "gvim" | "mvim" | "vim.basic"), Some(text)) => {
                let column = text.len() + 1;
                // Normal mode needs `onemore` to place the cursor just after the final character.
                let mut arguments = vec![
                    format!("+setlocal virtualedit+=onemore|call cursor({line},{column})").into(),
                    path.into(),
                ];

                if matches!(name, Some("gvim" | "mvim")) || words.iter().any(|word| word == "-g") {
                    // Vim's GUI normally forks, which would let the launcher remove the temporary file too early.
                    arguments.insert(0, "-f".into());
                }

                arguments
            }
            (Some("kak"), Some(text)) => vec![format!("+{line}:{}", text.len() + 1).into(), path.into()],
            (Some("emacs"), Some(text)) => {
                vec![
                    format!("+{line}").into(),
                    path.into(),
                    "--eval".into(),
                    format!("(forward-char {})", text.chars().count()).into(),
                ]
            }
            (Some("emacsclient"), Some(text)) => {
                vec![format!("+{line}:{}", display_column(text)).into(), path.into()]
            }
            (Some("nano" | "rnano"), Some(text)) => {
                let mut arguments = vec![format!("+{line},{}", display_column(text)).into(), path.into()];

                if text.contains('\t') {
                    // Nano measures the column in screen cells using its configured tab size.
                    arguments.insert(0, format!("--tabsize={TAB_SIZE}").into());
                }

                arguments
            }
            (Some("vi" | "view" | "pico"), _) | (_, None) => vec![format!("+{line}").into(), path.into()],
            // A custom editor command may only accept a filename. Preserve that invocation for temporary files.
            (_, Some(_)) => vec![path.into()],
        }
    }
}

/// Resolves an executable alias, such as macOS's `vi` and `nano`.
fn resolved_program(program: &Path) -> Option<PathBuf> {
    if program.file_name()? != program.as_os_str() {
        return program.canonicalize().ok();
    }

    let path = env::var_os("PATH")?;

    env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        })?
        .canonicalize()
        .ok()
}
