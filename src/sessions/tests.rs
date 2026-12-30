use super::*;

fn row(kind: SessionKind, time: i64, label: &str, project: Option<(&str, &str)>) -> Entry {
    Entry {
        lookup: None,
        kind,
        at: time,
        name: label.into(),
        project: project.map(|(key, label)| Project {
            key: key.into(),
            label: label.into(),
        }),
    }
}

fn named() -> SessionOptions {
    SessionOptions {
        enabled: true,
        names: true,
        ..Default::default()
    }
}

#[test]
fn select_before_grouping_and_do_not_merge_same_named_projects() {
    use SessionKind::*;
    let items = vec![
        row(Completed, 98, "recent", Some(("first", "Team"))),
        row(Running, 95, "remote", Some(("other", "Team"))),
        row(Running, 97, "edit", Some(("first", "Team"))),
        row(Running, 94, "hidden", None),
        row(Running, 92, "more", None),
        row(Running, 96, "build", Some(("first", "Team"))),
    ];
    let p = panel(&items, named(), Language::Korean, 100);
    assert_eq!(p.badge.as_deref(), Some("진행 5"));
    assert_eq!(p.lines.len(), 4);
    assert_eq!(p.lines[0].kind, None);
    assert_eq!(p.lines[0].label, "Team");
    assert!(p.lines[1].nested && p.lines[2].nested);
    assert_eq!(p.lines[3].label, "Team · remote");
    let options = SessionOptions {
        latest_first: true,
        max_rows: 2,
        projects: ProjectDisplay::Flat,
        ..named()
    };
    let p = panel(&items, options, Language::English, 100);
    assert_eq!(p.lines[0].label, "Team · recent");
    assert_eq!(p.lines[1].label, "Team · edit");
}

#[test]
fn privacy_and_recency_apply_before_display() {
    let now = 5000;
    let items = vec![
        row(
            SessionKind::Running,
            now,
            "Sensitive",
            Some(("k", "Private")),
        ),
        row(SessionKind::Running, now - ACTIVE_TTL - 1, "stale", None),
        row(SessionKind::Failed, now - RECENT_TTL - 1, "old", None),
        row(SessionKind::Interrupted, now - 5, "ungrouped", None),
    ];
    let private = panel(&items, SessionOptions::default(), Language::English, now);
    assert_eq!(private.badge.as_deref(), Some("1 active"));
    assert_eq!(private.lines.len(), 2);
    assert_eq!(private.lines[0].label, "Session 1");
    let named = panel(&items, named(), Language::English, now);
    assert_eq!(named.lines[1].label, "ungrouped");
    assert!(!format!("{named:?}").contains("Sensitive"));
    let empty = panel(
        &items,
        SessionOptions::default(),
        Language::English,
        now + ACTIVE_TTL + 1,
    );
    assert!(empty.lines.is_empty() && empty.badge.is_none());
}

#[test]
fn project_matching_requires_a_boundary_and_uses_the_deepest_root() {
    let roots = vec![
        (
            normalize_root(r"C:\Code"),
            Project {
                key: "1".into(),
                label: "One".into(),
            },
        ),
        (
            normalize_root(r"C:\Code\App"),
            Project {
                key: "2".into(),
                label: "Two".into(),
            },
        ),
    ];
    assert_eq!(match_root(&roots, r"\\?\c:\Code\App\src").unwrap().key, "2");
    assert_eq!(match_root(&roots, r"C:\Code\Apple").unwrap().key, "1");
    assert!(match_root(&roots, r"C:\Code2").is_none());
}
