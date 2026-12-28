use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use std::fs;

fn replacement_view(kind: &str) {
    let repo = TestRepo::new();
    repo.filename("source.txt")
        .set_contents(crate::lines!["canonical line".ai(), "second"]);
    repo.stage_all_and_commit("canonical").unwrap();
    let rev = |spec: &str| repo.git(&["rev-parse", spec]).unwrap().trim().to_owned();
    let head = rev("HEAD");
    let note = repo.read_authorship_note(&head).unwrap();
    let blame = || repo.git_ai(&["blame", "source.txt"]).unwrap();
    assert!(blame().lines().next().unwrap().contains("mock_ai"));
    let path = repo.path().join("source.txt");
    let old = fs::read(&path).unwrap();
    fs::write(&path, "replacement line\nsecond\n").unwrap();
    repo.git(&["add", "source.txt"]).unwrap();
    let tree = repo.git(&["write-tree"]).unwrap();
    let other = repo
        .git(&["commit-tree", tree.trim(), "-m", "replacement"])
        .unwrap();
    let suffix = match kind {
        "commit" => "",
        "tree" => "^{tree}",
        _ => ":source.txt",
    };
    let original = rev(&format!("HEAD{suffix}"));
    let target = rev(&format!("{}{suffix}", other.trim()));
    repo.git(&["replace", &original, &target]).unwrap();
    if kind == "tree" {
        repo.git(&["pack-refs", "--all", "--prune"]).unwrap();
    }
    let native = repo.git(&["blame", "source.txt"]).unwrap();
    assert!(
        native.lines().next().unwrap().contains("replacement line"),
        "{native}"
    );
    let viewed = blame();
    let json: serde_json::Value =
        serde_json::from_str(&repo.git_ai(&["blame", "--json", "source.txt"]).unwrap()).unwrap();
    assert_eq!(json["lines"], serde_json::json!({}));
    assert_eq!(json["prompts"], serde_json::json!({}));
    assert!(
        viewed.lines().next().unwrap().contains("replacement line"),
        "{viewed}"
    );
    assert!(
        !viewed.contains("mock_ai"),
        "canonical evidence was applied to new text: {viewed}"
    );
    assert_eq!(repo.read_authorship_note(&head).unwrap(), note);
    fs::write(&path, old).unwrap();
    repo.git(&["--no-replace-objects", "add", "source.txt"])
        .unwrap();
    let raw = repo
        .git_ai_with_env(&["blame", "source.txt"], &[("GIT_NO_REPLACE_OBJECTS", "1")])
        .unwrap();
    assert!(raw.lines().next().unwrap().contains("mock_ai"), "{raw}");
    repo.git(&["replace", "-d", &original]).unwrap();
    assert!(blame().lines().next().unwrap().contains("mock_ai"));
    assert_eq!(repo.read_authorship_note(&head).unwrap(), note);
}

#[test]
fn commit_replacement_does_not_relabel_different_text() {
    replacement_view("commit");
}

#[test]
fn tree_replacement_does_not_relabel_different_text() {
    replacement_view("tree");
}

#[test]
fn blob_replacement_does_not_relabel_different_text() {
    replacement_view("blob");
}

#[test]
fn raw_note_blob_cannot_be_substituted_by_a_replacement() {
    let repo = TestRepo::new();
    repo.filename("data")
        .set_contents(crate::lines!["owned".ai()]);
    repo.stage_all_and_commit("canonical note").unwrap();
    let note = repo.git(&["notes", "--ref=ai", "list", "HEAD"]).unwrap();
    let fake = repo.git(&["rev-parse", "HEAD:data"]).unwrap();
    repo.git(&["replace", note.trim(), fake.trim()]).unwrap();
    assert_eq!(
        repo.git(&["notes", "--ref=ai", "show", "HEAD"])
            .unwrap()
            .trim(),
        "owned"
    );
    let output = repo.git_ai(&["blame", "data"]).unwrap();
    assert!(output.contains("mock_ai"), "{output}");
    repo.git(&["replace", "-d", note.trim()]).unwrap();
    assert_eq!(
        repo.git(&["notes", "--ref=ai", "list", "HEAD"]).unwrap(),
        note
    );
}

#[test]
fn graft_protects_unchanged_lines_and_cannot_manufacture_new_credit() {
    let repo = TestRepo::new();
    let mut file = repo.filename("data");
    file.set_contents(crate::lines!["original".ai(), "footer"]);
    repo.stage_all_and_commit("parent").unwrap();
    file.set_contents(crate::lines!["original".ai(), "survivor".ai(), "footer"]);
    repo.stage_all_and_commit("child").unwrap();
    let before = repo.read_authorship_note("HEAD").unwrap();
    repo.git(&["replace", "--graft", "HEAD"]).unwrap();
    let parent = repo
        .git(&["--no-replace-objects", "rev-parse", "HEAD^"])
        .unwrap();
    let raw = repo
        .git(&["--no-replace-objects", "blame", "--line-porcelain", "data"])
        .unwrap();
    assert!(raw.starts_with(parent.trim()), "{raw}");
    let output = repo.git_ai(&["blame", "data"]).unwrap();
    assert!(
        output.lines().nth(1).unwrap().contains("mock_ai"),
        "{output}"
    );
    assert!(
        !output.lines().next().unwrap().contains("mock_ai"),
        "{output}"
    );
    repo.git(&["replace", "-d", "HEAD"]).unwrap();
    assert_eq!(before, repo.read_authorship_note("HEAD").unwrap());
}

#[test]
fn both_blame_views_honor_explicit_ignore_file_selection() {
    let repo = TestRepo::new();
    let mut file = repo.filename("data");
    file.set_contents(crate::lines!["line"]);
    repo.stage_all_and_commit("parent").unwrap();
    file.set_contents(crate::lines!["changed line".ai()]);
    repo.stage_all_and_commit("owned change").unwrap();
    let head = repo.git(&["rev-parse", "HEAD"]).unwrap();
    let other = repo
        .git(&["commit-tree", "HEAD^{tree}", "-p", "HEAD^", "-m", "reword"])
        .unwrap();
    repo.git(&["replace", head.trim(), other.trim()]).unwrap();

    fs::write(repo.path().join("ignored"), &head).unwrap();
    fs::write(repo.path().join("empty"), "").unwrap();
    repo.git(&["config", "blame.ignoreRevsFile", "ignored"])
        .unwrap();
    assert!(!repo.git_ai(&["blame", "data"]).unwrap().contains("mock_ai"));
    for args in [
        &["blame", "--no-ignore-revs-file", "data"][..],
        &["blame", "--ignore-revs-file", "empty", "data"],
    ] {
        let output = repo.git_ai(args).unwrap();
        assert!(output.contains("mock_ai"), "{args:?} {output}");
    }
}

#[test]
fn edited_replacement_checks_each_coordinate_without_per_line_git_calls() {
    let repo = TestRepo::new();
    repo.filename("data")
        .set_contents(crate::lines!["changed".ai(), "survivor".ai()]);
    repo.stage_all_and_commit("two owned lines").unwrap();
    let oid = repo.git(&["rev-parse", "HEAD:data"]).unwrap();
    repo.git_with_env(
        &["replace", "--edit", oid.trim()],
        &[(
            "GIT_EDITOR",
            r#"sh -c 'printf "other\\nsurvivor" > "$1"' fixture"#,
        )],
        None,
    )
    .unwrap();
    fs::write(repo.path().join("data"), "other\nsurvivor").unwrap();
    let raw = repo
        .git(&["--no-replace-objects", "blame", "--line-porcelain", "data"])
        .unwrap();
    let head = repo.git(&["rev-parse", "HEAD"]).unwrap();
    assert!(
        raw.lines()
            .any(|row| row.starts_with(&format!("{} 2 2", head.trim()))),
        "{raw}"
    );
    let log = repo.test_home_path().join("replace-spawns");
    let output = repo
        .git_ai_with_env(
            &["blame", "data"],
            &[("GIT_AI_SPAWN_LOG", log.to_str().unwrap())],
        )
        .unwrap();
    assert!(
        !output.lines().next().unwrap().contains("mock_ai"),
        "{output}"
    );
    assert!(
        output.lines().nth(1).unwrap().contains("mock_ai"),
        "{output}"
    );
    assert!(
        fs::read_to_string(log)
            .unwrap()
            .lines()
            .filter(|c| *c == "blame")
            .count()
            <= 2
    );
    let json: serde_json::Value =
        serde_json::from_str(&repo.git_ai(&["blame", "--json", "data"]).unwrap()).unwrap();
    assert_eq!(
        json["lines"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["2"]
    );
    let args = ["blame", "--line-porcelain", "data"];
    assert_eq!(repo.git_ai(&args).unwrap(), repo.git(&args).unwrap());
    repo.git(&["replace", "-f", oid.trim(), "HEAD"]).unwrap();
    let unsafe_view = repo.git_ai(&["blame", "data"]);
    assert!(unsafe_view.is_err() || !unsafe_view.unwrap().contains("mock_ai"));
}
