use super::*;
use crate::sessions::trial::{Trial, FILE as TOTALS_FILE};
mod late;

#[test]
fn older_counters_resume_without_backfill_fields() {
    let home = Folder::new();
    let file = home.0.join(TOTALS_FILE);
    let mut initial = Trial::load(home.0.clone(), 9900).unwrap();
    initial.observe(Some(&[]), 9901, true, 0);
    drop(initial);
    let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for key in ["중간 종료 사후 확인", "중간 기록 조회 한도 도달 여부"] {
        old.as_object_mut().unwrap().remove(key);
    }
    old["새로 관측한 작업"] = serde_json::json!(12);
    old["완료로 관측"] = serde_json::json!(11);
    fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
    drop(Trial::load(home.0.clone(), 10000).unwrap());
    let new: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(new["관찰 구간 수"], 2);
    assert_eq!(new["새로 관측한 작업"], 12);
    assert_eq!(new["완료로 관측"], 11);
    assert_eq!(new["중간 종료 사후 확인"], 0);
    assert_eq!(new["중간 기록 조회 한도 도달 여부"], 0);
}

#[test]
fn two_second_samples() {
    use crate::sessions::{panel, recheck::Rechecks};
    for (seen, between, next, first_read) in [
        (false, 1_i64, false, false),
        (false, 2, false, false),
        (false, 3, false, false),
        (true, 0, true, false),
        (true, 1, true, false),
        (true, 2, false, false),
        (false, 3, false, true),
        (false, 2, true, true),
    ] {
        let home = Folder::new();
        let (state, turns) = databases(&home.0);
        state.execute_batch("DELETE FROM threads").unwrap();
        turns.execute_batch("DELETE FROM thread_turns").unwrap();
        let k = "00000000-0000-4000-8000-000000000001";
        let mut trial = Trial::load(home.0.clone(), 9900).unwrap();
        let mut history = History::open(&home.0).unwrap();
        history.trial_since = trial.start_if_active(10000);
        let mut checks = Rechecks::default();
        let opts = SessionOptions {
            enabled: true,
            recent: true,
            max_rows: 3,
            ..Default::default()
        };
        let mut sample = |now: i64, running: bool, total: usize| {
            history.update(opts, now).unwrap();
            assert!(checks.prepare(&mut history.entries, now).is_empty());
            trial.observe(Some(&history.entries), now, true, 0);
            let view = panel(&history.entries, opts, Language::Korean, now);
            assert_eq!(view.badge, running.then(|| "진행 1".into()));
            assert_eq!(view.lines.len(), total);
            if total != 0 {
                assert_eq!(
                    view.lines[0].kind,
                    Some(if running {
                        SessionKind::Running
                    } else {
                        SessionKind::Completed
                    })
                );
            }
        };
        if seen {
            state.execute("INSERT INTO threads(id,updated_at_ms,recency_at_ms) VALUES(?1,10000000,9998000)",[k]).unwrap();
            turns
                .execute(
                    "INSERT INTO thread_turns VALUES(?1,1,'inProgress',9998,NULL)",
                    [k],
                )
                .unwrap();
        }
        if !first_read {
            sample(10000, seen, seen as usize);
        }
        if seen {
            turns
                .execute_batch("UPDATE thread_turns SET status='completed', completed_at=10000")
                .unwrap();
        } else {
            state
                .execute("INSERT INTO threads(id) VALUES(?1)", [k])
                .unwrap();
        }
        for i in 0..between {
            turns
                .execute(
                    "INSERT INTO thread_turns VALUES(?1,?2,'completed',10001,10001)",
                    (k, i + 2),
                )
                .unwrap();
        }
        if next {
            turns
                .execute(
                    "INSERT INTO thread_turns VALUES(?1,?2,'inProgress',10001,NULL)",
                    (k, between + 2),
                )
                .unwrap();
        }
        state
            .execute_batch("UPDATE threads SET updated_at_ms=10001900,recency_at_ms=10001500")
            .unwrap();
        sample(10002, next, 1);
        if next {
            turns.execute_batch("UPDATE thread_turns SET status='completed',completed_at=10003 WHERE completed_at IS NULL").unwrap();
            state
                .execute_batch("UPDATE threads SET updated_at_ms=10003000")
                .unwrap();
        }
        sample(10004, false, 1);
        sample(10006, false, 1);
        drop(trial);
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(home.0.join(TOTALS_FILE)).unwrap()).unwrap();
        let actual = turns
            .query_row(
                "SELECT count(*) FROM thread_turns WHERE status='completed'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        let both = i64::from(seen) + i64::from(next);
        let extra = between - i64::from(!next);
        assert_eq!(actual, between + both);
        for (label, n) in [
            ("새로 관측한 작업", actual),
            ("완료로 관측", actual),
            ("진행 중으로 관측", both),
            ("진행부터 종료까지 모두 관측", both),
            ("직전 작업 종료 사후 확인", i64::from(seen)),
            ("종료만 관측", between),
            ("그중 진행 중 미확인 없이 종료", i64::from(next)),
            ("중간 종료 사후 확인", extra),
            ("실패로 관측", 0),
            ("중단으로 관측", 0),
            ("진행 중 관측 공백 발생 작업", 0),
            ("미확인 활동 건수", 0),
        ] {
            assert_eq!(
                v[label], n,
                "{label} prior={seen} between={between} next={next} first={first_read}"
            );
        }
    }
}

#[test]
fn sparse_mixed_after_terminal() {
    use crate::sessions::{panel, recheck::Rechecks};
    use SessionKind::{Completed, Interrupted, Running};
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    state.execute_batch("DELETE FROM threads").unwrap();
    turns.execute_batch("DELETE FROM thread_turns").unwrap();
    let k = "00000000-0000-4000-8000-000000000002";
    let mut trial = Trial::load(home.0.clone(), 9990).unwrap();
    let mut history = History::open(&home.0).unwrap();
    history.trial_since = trial.start_if_active(10000);
    let mut checks = Rechecks::default();
    let opts = SessionOptions {
        enabled: true,
        recent: true,
        max_rows: 3,
        ..Default::default()
    };
    let mut sample = |now: i64, expected: SessionKind| {
        history.update(opts, now).unwrap();
        assert!(checks.prepare(&mut history.entries, now).is_empty());
        trial.observe(Some(&history.entries), now, true, 0);
        let view = panel(&history.entries, opts, Language::Korean, now);
        assert_eq!(
            view.badge,
            (expected == Running).then(|| "진행 1".to_string())
        );
        assert_eq!(view.lines.len(), 1);
        assert_eq!(view.lines[0].kind, Some(expected));
        assert!(view.more.is_empty());
    };
    let close = |ordinal: i64, status: &str, at: i64| {
        turns
            .execute(
                "INSERT INTO thread_turns VALUES(?1,?2,?3,?4,?4)",
                (k, ordinal, status, at),
            )
            .unwrap();
    };
    state
        .execute(
            "INSERT INTO threads(id,updated_at_ms,recency_at_ms) VALUES(?1,9999900,9999100)",
            [k],
        )
        .unwrap();
    close(1, "failed", 9980); // Before collection began.
    close(101, "completed", 9999);
    sample(10000, Completed);
    for (o, s) in [
        (137, "failed"),
        (202, "interrupted"),
        (999, "completed"),
        (2003, "interrupted"),
    ] {
        close(o, s, 10001);
    }
    state
        .execute_batch("UPDATE threads SET updated_at_ms=10001900,recency_at_ms=10001800")
        .unwrap();
    sample(10002, Interrupted);
    sample(10004, Interrupted); // Cached repeated snapshot.
    close(4050, "completed", 10005);
    close(5500, "failed", 10005);
    turns
        .execute(
            "INSERT INTO thread_turns VALUES(?1,8700,'inProgress',10005,NULL)",
            [k],
        )
        .unwrap();
    state
        .execute_batch("UPDATE threads SET updated_at_ms=10005900,recency_at_ms=10005800")
        .unwrap();
    sample(10006, Running);
    sample(10008, Running);
    turns.execute_batch("UPDATE thread_turns SET status='completed',completed_at=10009 WHERE rollout_ordinal=8700").unwrap();
    state
        .execute_batch("UPDATE threads SET updated_at_ms=10009000")
        .unwrap();
    sample(10010, Completed);
    sample(10012, Completed);
    state
        .execute_batch("UPDATE threads SET updated_at_ms=10013000")
        .unwrap();
    sample(10014, Completed); // Fresh DB read of identical history.
    drop(trial);
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(home.0.join(TOTALS_FILE)).unwrap()).unwrap();
    for (label, n) in [
        ("새로 관측한 작업", 8),
        ("완료로 관측", 4),
        ("실패로 관측", 2),
        ("중단으로 관측", 2),
        ("중간 종료 사후 확인", 5),
        ("직전 작업 종료 사후 확인", 0),
        ("종료만 관측", 7),
        ("진행 중으로 관측", 1),
        ("진행부터 종료까지 모두 관측", 1),
        ("그중 진행 중 미확인 없이 종료", 1),
        ("진행 중 관측 공백 발생 작업", 0),
        ("미확인 활동 건수", 0),
        ("CLI 재확인 대상 누계", 0),
    ] {
        assert_eq!(v[label], n, "{label}");
    }
}

#[test]
fn simultaneous_3_rows() {
    use crate::sessions::{panel, recheck::Rechecks};
    for n in [4i64, 5, 8, 65] {
        let home = Folder::new();
        let (state, turns) = databases(&home.0);
        state.execute_batch("DELETE FROM threads").unwrap();
        turns.execute_batch("DELETE FROM thread_turns").unwrap();
        for i in 1..=n {
            let key = format!("00000000-0000-4000-8000-{i:012}");
            state.execute("INSERT INTO threads(id,updated_at_ms,recency_at_ms) VALUES(?1,9999900,9999000)",[&key]).unwrap();
            turns
                .execute(
                    "INSERT INTO thread_turns VALUES(?1,1,'inProgress',9999,NULL)",
                    [&key],
                )
                .unwrap();
        }
        let mut trial = Trial::load(home.0.clone(), 9900).unwrap();
        let mut history = History::open(&home.0).unwrap();
        history.trial_since = trial.start_if_active(10000);
        let mut checks = Rechecks::default();
        let opts = SessionOptions {
            enabled: true,
            recent: true,
            max_rows: 3,
            ..Default::default()
        };
        let m = n.min(64);
        for now in [10000, 10002, 10004] {
            if now == 10002 {
                turns
                    .execute_batch("UPDATE thread_turns SET status='completed',completed_at=10001")
                    .unwrap();
                state
                    .execute_batch("UPDATE threads SET updated_at_ms=10001000")
                    .unwrap();
            }
            history.update(opts, now).unwrap();
            assert!(checks.prepare(&mut history.entries, now).is_empty());
            trial.observe(Some(&history.entries), now, true, 0);
            let view = panel(&history.entries, opts, Language::Korean, now);
            assert_eq!(view.badge, (now == 10000).then(|| format!("진행 {m}")));
            assert_eq!(view.lines.len(), 3);
            assert_eq!(view.more, format!("{}개 더 있음", m - 3));
        }
        drop(trial);
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(home.0.join(TOTALS_FILE)).unwrap()).unwrap();
        for label in [
            "새로 관측한 작업",
            "동시 진행 최대 건수",
            "진행부터 종료까지 모두 관측",
            "완료로 관측",
        ] {
            assert_eq!(v[label], m, "{label}");
        }
        assert_eq!(v["중간 종료 사후 확인"], 0);
    }
}
