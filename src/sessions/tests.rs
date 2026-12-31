use super::*;

fn row(kind: SessionKind, time: i64, label: &str, project: Option<(&str, &str)>) -> Entry {
    Entry {
        #[cfg(feature = "session-trial")]
        signal: Default::default(),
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
    assert_eq!(p.lines[0].label, "Team 2개");
    assert_eq!(p.more, "3개 더 있음");
    assert!(p.plain_text().contains("이 PC의 세션 6개 · 3개 더 있음"));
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
fn uncertain_rows_show_activity_age_without_inflating_the_badge() {
    let rows = [row(SessionKind::Checking, 1000, "Task", None)];
    for (age, status, elapsed) in [
        (-1, "최근 활동", "방금"),
        (4, "최근 활동", "방금"),
        (5, "최근 활동", "5초 전"),
        (59, "최근 활동", "59초 전"),
        (60, "최근 활동", "1분 전"),
        (299, "최근 활동", "4분 전"),
        (300, "상태 미확인", "5분 전"),
        (1800, "상태 미확인", "30분 전"),
        (3600, "상태 미확인", "60분 전"),
    ] {
        let view = panel(&rows, named(), Language::Korean, 1000 + age);
        assert_eq!(view.lines[0].status, status);
        assert_eq!(view.lines[0].elapsed, elapsed);
        assert!(view.badge.is_none());
        assert!(view
            .plain_text()
            .ends_with(&format!("{status} · {elapsed}")));
    }
    assert!(panel(&rows, named(), Language::Korean, 4601)
        .lines
        .is_empty());
    assert!(panel(&rows, named(), Language::English, 1059)
        .plain_text()
        .ends_with("Updated · 59s ago"));
    assert!(panel(&rows, named(), Language::English, 1300)
        .plain_text()
        .ends_with("Unknown · 5m ago"));
}

#[test]
fn cached_running_rows_age_to_unknown_before_expiry_and_resume_on_update() {
    use SessionKind::*;
    let options = SessionOptions {
        recent: false,
        ..named()
    };
    let mut rows = [row(Running, 1000, "Task", None)];
    let view = panel(&rows, options, Language::Korean, 2800);
    assert_eq!(view.badge.as_deref(), Some("진행 1"));
    assert_eq!(view.lines[0].kind, Some(Running));
    for (now, elapsed) in [(2801, "30분 전"), (4600, "60분 전")] {
        let view = panel(&rows, options, Language::Korean, now);
        assert!(view.badge.is_none());
        assert_eq!(view.lines[0].kind, Some(Checking));
        assert_eq!(view.lines[0].status, "상태 미확인");
        assert_eq!(view.lines[0].elapsed, elapsed);
    }
    assert_eq!(rows[0].kind, Running);
    assert!(panel(&rows, options, Language::Korean, 4601)
        .lines
        .is_empty());
    rows[0].at = 4602;
    let resumed = panel(&rows, options, Language::Korean, 4602);
    assert_eq!(resumed.badge.as_deref(), Some("진행 1"));
    assert_eq!(resumed.lines[0].kind, Some(Running));
}

#[test]
fn old_unconfirmed_work_does_not_displace_fresh_results() {
    use SessionKind::*;
    let now = 5000;
    let rows = [
        row(Running, now - 80, "run", None),
        row(Checking, now - 400, "unknown", None),
        row(Completed, now - 1, "done", None),
        row(Checking, now - 59, "recent", None),
        row(Running, now - ACTIVE_TTL - 1, "stale", None),
    ];
    let view = panel(&rows, named(), Language::Korean, now);
    assert_eq!(view.badge.as_deref(), Some("진행 1"));
    assert_eq!(
        view.lines
            .iter()
            .map(|line| line.status.as_str())
            .collect::<Vec<_>>(),
        ["진행 중", "최근 활동", "완료"]
    );
    assert_eq!(view.lines[0].elapsed, "1분 전");
    assert_eq!(view.lines[2].elapsed, "방금");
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
    assert_eq!(private.lines.len(), 3);
    assert_eq!(private.lines[0].label, "Session 1");
    assert_eq!(private.lines[2].label, "Session 3");
    assert_eq!(private.lines[2].status, "Unknown");
    let named = panel(&items, named(), Language::English, now);
    assert_eq!(named.lines[1].label, "ungrouped");
    assert!(!format!("{named:?}").contains("Sensitive"));
    let empty = panel(
        &items,
        SessionOptions::default(),
        Language::English,
        now + STALE_TTL + 1,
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
