use super::*;
use crate::model::repository::commit_links::Link;

fn deliver_to_mock(status: usize, sessions: &[&str], expected_requests: usize) -> LinkStatus {
    let mut collector = mockito::Server::new();
    let target = format!("{}/v1/logs", collector.url());
    let mock = collector
        .mock("POST", "/v1/logs")
        .match_header("authorization", "Bearer test-key")
        .match_header("content-type", "application/json")
        .match_body(mockito::Matcher::Regex(
            "git_ai.session.linked_commit".into(),
        ))
        .with_status(status)
        .expect(expected_requests)
        .create();
    let tmp = tempfile::tempdir().unwrap();
    let mut db = Outbox::open(&tmp.path().join("links")).unwrap();
    let links: Vec<_> = sessions
        .iter()
        .map(|session| Link {
            sha: "a".repeat(40),
            agent: "codex".into(),
            session: session.to_string(),
            parent: None,
        })
        .collect();
    db.capture(&target, "local:private", "private", "1234", &links)
        .unwrap();
    let mut batch = db.next(&target, "key", 1).unwrap().unwrap();
    for row in &mut batch.rows {
        row.payload = Some(event::record(row, "local:private", None));
    }
    db.prepare(&batch.rows).unwrap();
    deliver(&mut db, &target, "test-key", "key", &batch.rows).unwrap();
    mock.assert();
    db.status(&target).unwrap()
}

#[test]
fn credentials_terminal_transient_and_success_remain_distinct() {
    for code in [429, 500, 503] {
        let retried = deliver_to_mock(code, &["first"], 1);
        assert_eq!(
            (
                retried.remaining,
                retried.failed,
                retried.credential_blocked
            ),
            (1, 0, 0)
        );
    }
    let blocked = deliver_to_mock(401, &["first"], 1);
    assert_eq!(
        (
            blocked.remaining,
            blocked.failed,
            blocked.credential_blocked
        ),
        (1, 0, 1)
    );
    for code in [302, 400, 403, 413] {
        let failed = deliver_to_mock(code, &["first"], 1);
        assert_eq!(
            (failed.remaining, failed.failed, failed.credential_blocked),
            (1, 1, 0)
        );
    }
    assert!(deliver_to_mock(200, &["first"], 1).complete());
    assert!(accepted(r#"{"partialSuccess":{"rejectedLogRecords":"0"}}"#));
    assert!(!accepted(
        r#"{"partialSuccess":{"rejectedLogRecords":"1"}}"#
    ));
}

#[test]
fn rejected_or_malformed_collector_acknowledgements_are_not_success() {
    assert!(accepted("{}"));
    assert!(accepted(r#"{"partialSuccess":{}}"#));
    assert!(accepted(r#"{"partialSuccess":{"rejectedLogRecords":0}}"#));
    for body in [
        r#"{"partialSuccess":"invalid"}"#,
        r#"{"partial_success":{"rejected_log_records":"1"}}"#,
        r#"{"partialSuccess":{"rejectedLogRecords":null}}"#,
        r#"{"error":"unavailable"}"#,
    ] {
        assert!(!accepted(body), "{body}");
    }
}

#[test]
fn oversized_batch_splits_until_only_the_rejected_rows_are_parked() {
    let status = deliver_to_mock(413, &["first", "second", "third"], 5);
    assert_eq!((status.remaining, status.failed), (3, 3));
}

#[test]
fn canonical_windows_roots_keep_the_drive_or_network_share_for_git() {
    for (saved, expected) in [
        (r"\\?\C:\checkout", r"C:\checkout"),
        (r"\\?\UNC\host\share\checkout", r"\\host\share\checkout"),
        (r"D:\checkout", r"D:\checkout"),
    ] {
        assert_eq!(windows_git_root(saved), Path::new(expected));
    }
}
