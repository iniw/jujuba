//! Generates `vendored_query`, which returns the text of each query in the `queries` directory, so that the directory
//! is the only list of the queries.

use std::{env, fmt::Write, fs, path::Path};

fn main() {
    let queries =
        Path::new(&env::var("CARGO_MANIFEST_DIR").expect("Cargo sets the manifest directory")).join("queries");
    println!("cargo::rerun-if-changed={}", queries.display());

    let mut files = Vec::new();
    for directory in fs::read_dir(&queries).expect("the queries directory is readable") {
        let directory = directory.expect("the queries directory is readable").path();
        if !directory.is_dir() {
            continue;
        }

        for file in fs::read_dir(&directory).expect("a directory of queries is readable") {
            let path = file.expect("a directory of queries is readable").path();

            if path.extension().is_some_and(|extension| extension == "scm") {
                files.push(path);
            }
        }
    }

    files.sort();

    let mut arms = String::new();
    for path in files {
        let directory = path.parent().and_then(Path::file_name).and_then(|name| name.to_str());
        let kind = path.file_stem().and_then(|name| name.to_str());
        let (Some(directory), Some(kind)) = (directory, kind) else {
            panic!("the path of the query {} isn't UTF-8", path.display());
        };

        writeln!(
            arms,
            "        ({directory:?}, {kind:?}) => Some(include_str!({:?})),",
            path.display().to_string()
        )
        .expect("writing to a `String` succeeds");
    }

    let code = format!(
        "/// The text of the query of `kind`, such as `highlights`, in `directory` of the queries, if it exists.
fn vendored_query(directory: &str, kind: &str) -> Option<&'static str> {{
    match (directory, kind) {{
{arms}        _ => None,
    }}
}}
"
    );
    let out = Path::new(&env::var("OUT_DIR").expect("Cargo sets the output directory")).join("queries.rs");
    fs::write(out, code).expect("the output directory is writable");
}
