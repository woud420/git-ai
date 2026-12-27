use super::*;
#[test]
fn credentials_and_redirect_targets_are_not_configuration_defaults() {
    assert!(collector("https://user:secret@example.org/v1/logs").is_none());
    assert!(collector("https://example.org/v1/logs?token=a").is_none());
    assert!(collector("http://example.org/v1/logs").is_none());
    assert!(collector("https://example.org/tenant/v1/logs").is_some());
}

use crate::model::authorship_log::SessionRecord;
use crate::model::authorship_log_serialization::generate_session_id;
use crate::model::repository::commit_links::Delivery;
use crate::model::repository::sqlite::open_with_memory_limits;
use serde_json::Value;

fn agent(tool: &str, id: &str) -> AgentId {
    AgentId {
        tool: tool.into(),
        id: id.into(),
        model: "not-a-field".into(),
    }
}

#[test]
fn relationships_are_session_associations_even_when_a_note_has_no_remaining_lines() {
    let mut log = AuthorshipLog::new();
    for (index, (tool, id)) in [
        ("codex", "native-one"),
        ("claude", "native-two"),
        ("devin", "native-three"),
        ("mock_ai", "invented"),
        ("codex", "unknown"),
        ("devin", "DEVIN_SESSION123"),
        ("codex", ""),
        ("claude", "https://credential.invalid"),
        ("codex", "00000000-0000-0000-0000-000000000000"),
    ]
    .into_iter()
    .enumerate()
    {
        let record = SessionRecord {
            agent_id: agent(tool, id),
            human_author: Some("never-export".into()),
            custom_attributes: Some(std::collections::HashMap::from([(
                "arbitrary".into(),
                "private".into(),
            )])),
        };
        if index == 0 {
            log.metadata
                .prompts
                .insert("0123456789abcdef".into(), record.to_prompt_record());
        } else {
            log.metadata
                .sessions
                .insert(format!("s_{index:014}"), record);
        }
    }
    let note = log.serialize_to_string().unwrap();
    let links = extract(&"a".repeat(40), &note);
    let mut names: Vec<_> = links
        .iter()
        .map(|l| (l.agent.as_str(), l.session.as_str()))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            ("claude-code", "native-two"),
            ("codex", "native-one"),
            ("devin", "native-three")
        ]
    );
    for invalid in ["HEAD", "abc123", &"0".repeat(40), "refs/heads/main"] {
        assert!(extract(invalid, &note).is_empty());
    }
    assert!(extract(&"a".repeat(40), "ordinary git note").is_empty());
}

#[test]
fn native_parent_requires_an_exact_child_and_repository_match() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("streams");
    let conn = open_with_memory_limits(&path).unwrap();
    conn.execute_batch("CREATE TABLE tracked_streams(session_id,stream_kind,tool,external_session_id,external_parent_session_id,repo_work_dir)").unwrap();
    let mut links = vec![
        session_link(&"f".repeat(40), &agent("codex", "child-id")).unwrap(),
        session_link(&"f".repeat(40), &agent("codex", "parent-id")).unwrap(),
    ];
    let id = generate_session_id("child-id", "codex");
    let insert = |parent: &str, dir: &str| {
        conn.execute(
            "INSERT INTO tracked_streams VALUES(?1,'transcript','codex','child-id',?2,?3)",
            [id.as_str(), parent, dir],
        )
        .unwrap()
    };
    insert("other-id", "different");
    event::attach_parents(&path, "repo", &mut links);
    assert!(links[0].parent.is_none());
    insert("parent-id", "repo");
    event::attach_parents(&path, "repo", &mut links);
    assert_eq!(links[0].parent.as_deref(), Some("parent-id"));
    assert!(links[1].parent.is_none());
    insert("other-id", "repo");
    links[0].parent = None;
    event::attach_parents(&path, "repo", &mut links);
    assert!(links[0].parent.is_none());
}

#[test]
fn replay_is_deduplicated_per_destination_but_rewritten_shas_survive() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("outbox");
    let mut db = Outbox::open(&path).unwrap();
    let one = session_link(&"a".repeat(40), &agent("codex", "one")).unwrap();
    let mut two = one.clone();
    two.sha = "b".repeat(40);
    let mut second_session = one.clone();
    second_session.session = "another".into();
    let links = vec![one.clone(), one, two, second_session];
    for endpoint in ["a", "b"] {
        db.capture(endpoint, "remote:abc", "root", "456", &links)
            .unwrap();
        db.capture(endpoint, "remote:abc", "root", "789", &links)
            .unwrap();
    }
    let mut batch = db.next("a", "first", 1).unwrap().unwrap();
    assert_eq!(batch.rows.len(), 3);
    let patch = "c".repeat(40);
    for row in &mut batch.rows {
        assert_eq!(row.event_time, "456");
        row.payload = Some(event::record(row, "remote:abc", Some(&patch)));
    }
    let body = event::body(&batch.rows).unwrap();
    assert_eq!(body.matches(&patch).count(), 3);
    let object: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        object["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    db.prepare(&batch.rows).unwrap();
    db.record(&batch.rows, Delivery::Retry, 10).unwrap();
    drop(db);
    let mut db = Outbox::open(&path).unwrap();
    assert!(db.next("a", "first", 11).unwrap().is_none());
    let recovered = db.next("a", "first", 12).unwrap().unwrap();
    assert_eq!(body, event::body(&recovered.rows).unwrap());
    db.record(&recovered.rows, Delivery::Blocked("first"), 12)
        .unwrap();
    assert!(db.next("a", "first", 999).unwrap().is_none());
    let status = db.status("a").unwrap();
    assert_eq!(
        (status.remaining, status.credential_blocked, status.inactive),
        (3, 3, 3)
    );
    let repaired = db.next("a", "replacement", 13).unwrap().unwrap();
    assert_eq!(body, event::body(&repaired.rows).unwrap());
    db.record(&repaired.rows, Delivery::Sent, 13).unwrap();
    db.capture("a", "remote:abc", "root", "789", &links)
        .unwrap();
    assert!(db.status("a").unwrap().complete());
    assert_eq!(db.status("b").unwrap().remaining, 3);
    assert_eq!(db.next("b", "first", 13).unwrap().unwrap().worktree, "root");
}

#[test]
fn rejected_credentials_pause_all_repositories_and_future_captures_at_that_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = Outbox::open(&tmp.path().join("outbox")).unwrap();
    let links = [session_link(&"a".repeat(40), &agent("codex", "one")).unwrap()];
    for repository in ["one", "two"] {
        db.capture("a", repository, "root", "456", &links).unwrap();
    }
    let first = db.next("a", "key", 1).unwrap().unwrap();
    db.record(&first.rows, Delivery::Blocked("key"), 1).unwrap();
    db.capture("a", "three", "root", "456", &links).unwrap();
    db.capture("b", "one", "root", "456", &links).unwrap();
    assert!(db.next("a", "key", 2).unwrap().is_none());
    assert_eq!(db.status("a").unwrap().credential_blocked, 3);
    assert!(db.next("b", "key", 2).unwrap().is_some());
    assert!(db.next("a", "changed", 2).unwrap().is_some());
    assert_eq!(db.status("a").unwrap().credential_blocked, 0);
}
