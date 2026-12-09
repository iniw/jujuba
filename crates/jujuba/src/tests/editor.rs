use repo_fixture::TestRepo;

use super::TestApp;

use super::support::*;

#[tokio::test(flavor = "multi_thread")]
async fn o_opens_the_selected_line_of_the_working_copy_in_the_editor() {
    let repo = two_hunks();
    let mut app = TestApp::launch(repo.root()).await;
    let file = repo.root().join("f");

    // The file opens at its first line, and a hunk at its first line on the new side, the context line 15.
    app.keys(["ljo"]).await;
    app.keys(["lj"]).await;
    app.keys(["o"]).await;
    assert_eq!(app.opened(), [(file.clone(), 1), (file.clone(), 15)]);

    // The hunk's fourth row is the removed line 18, which isn't in the file, and its fifth the added line 18.
    app.keys(["ljjj"]).await;
    app.keys(["o"]).await;
    let screen = app.screen();
    assert!(screen.contains("Removed lines aren't in the file"), "{screen}");
    app.keys(["jo"]).await;
    assert_eq!(app.opened(), [(file.clone(), 1), (file.clone(), 15), (file, 18)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn o_opens_a_file_of_an_earlier_commit_only_while_the_working_copy_has_the_same_version() {
    let mut repo = TestRepo::init();
    let trunk = repo.commit(&[&repo.root_commit()], "trunk", &[("f", Some("1\n"))]);
    repo.set_trunk(&trunk);
    let first = repo.commit(&[&trunk], "first", &[("f", Some("2\n")), ("g", Some("1\n"))]);
    let second = repo.commit(&[&first], "second", &[("f", Some("3\n"))]);
    repo.edit(&second);
    let mut app = TestApp::launch(repo.root()).await;

    // The first commit's `g` is the working copy's, but its `f` isn't.
    app.keys(["jljj"]).await;
    app.keys(["o"]).await;
    assert_eq!(app.opened(), [(repo.root().join("g"), 1)]);
    app.keys(["ko"]).await;
    let screen = app.screen();
    assert!(screen.contains("This file differs from the working copy"), "{screen}");
}

/// Ctrl-z stops the process as it does in a shell, from the panes and from a text input alike, and the app goes on
/// where it was once the shell continues it.
#[tokio::test(flavor = "multi_thread")]
async fn ctrl_z_suspends_from_the_panes_and_from_the_comment_editor() {
    let (repo, _) = three_commits();
    let mut app = TestApp::launch(repo.root()).await;
    app.keys(["j"]).await;
    let selected = focus_path(&mut app);

    app.ctrl('z').await;
    assert_eq!(app.suspensions(), 1);
    assert_eq!(focus_path(&mut app), selected, "{}", app.screen());

    app.keys(["cc"]).await;
    app.type_text("Draft").await;
    app.ctrl('z').await;
    assert_eq!(app.suspensions(), 2);
    assert!(app.screen().contains("Draft"), "{}", app.screen());
}
