use jujuba_model::RepoPath;
use jujuba_repo::FileKind;
use jujuba_syntax::Language;
use rstest::rstest;

use super::content::content_of;
use crate::content::{PreparedDiff, SizeLimits, Version};

#[rstest]
#[case::python("script", "#!/usr/bin/env python3\nprint('hello')\n", Language::Python)]
#[case::helm("templates/deployment.yaml", "name: {{ .Release.Name }}\n", Language::Helm)]
fn the_text_of_a_deleted_file_can_determine_its_language(
    #[case] path: &str,
    #[case] text: &str,
    #[case] language: Language,
) {
    let limits = SizeLimits::default();
    let content = content_of(text.as_bytes(), limits);
    let old = Version {
        content: &content,
        kind: FileKind::File { executable: false },
    };
    let diff = PreparedDiff::new(Some(old), None, limits);

    assert_eq!(diff.language(&RepoPath::new(path), limits.syntax), Ok(language));
}
