use super::*;
use crate::sessions::{panel, recheck::Rechecks};
use SessionKind::{Completed, Running};

const ID: &str = "00000000-0000-4000-8000-000000000001";

/// 임시 DB 한 쌍에 한 대화만 두고 각 표본의 화면과 마지막 누계를 확인합니다.
fn collect(
    run: impl FnOnce(&Connection, &Connection, &mut dyn FnMut(i64, SessionKind)),
) -> serde_json::Value {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    state.execute_batch("DELETE FROM threads").unwrap();
    turns.execute_batch("DELETE FROM thread_turns").unwrap();
    state
        .execute(
            "INSERT INTO threads(id,updated_at_ms,recency_at_ms) VALUES(?1,10000000,9999000)",
            [ID],
        )
        .unwrap();
    let mut trial = Trial::load(home.0.clone(), 9900).unwrap();
    let mut history = History::open(&home.0).unwrap();
    history.trial_since = trial.start_if_active(10000);
    let mut checks = Rechecks::default();
    let opts = SessionOptions {
        recent: true,
        names: false,
        ..options()
    };
    run(&state, &turns, &mut |now, expected| {
        history.update(opts, now).unwrap();
        assert!(checks.prepare(&mut history.entries, now).is_empty());
        trial.observe(Some(&history.entries), now, true, 0);
        let view = panel(&history.entries, opts, Language::Korean, now);
        assert_eq!(view.lines.len(), 1);
        assert_eq!(view.lines[0].kind, Some(expected), "sample {now}");
        assert_eq!(
            view.badge,
            (expected == Running).then(|| "진행 1".to_string())
        );
    });
    drop(trial);
    let v: serde_json::Value =
        serde_json::from_slice(&fs::read(home.0.join(TOTALS_FILE)).unwrap()).unwrap();
    assert_eq!(v["CLI 재확인 대상 누계"], 0);
    assert_eq!(v["미확인 활동 건수"], 0);
    v
}

fn start(state: &Connection, turns: &Connection, ordinal: i64, at: i64) {
    turns
        .execute(
            "INSERT INTO thread_turns VALUES(?1,?2,'inProgress',?3,NULL)",
            (ID, ordinal, at),
        )
        .unwrap();
    state
        .execute(
            "UPDATE threads SET updated_at_ms=?1,recency_at_ms=?1",
            [at * 1000],
        )
        .unwrap();
}

fn finish(turns: &Connection, ordinal: i64, status: &str, at: i64) {
    // 최신 대화 메타데이터가 바뀌지 않아도 이력 DB의 변경만으로 복구해야 합니다.
    assert_eq!(
        turns
            .execute(
                "UPDATE thread_turns SET status=?1,completed_at=?2 WHERE rollout_ordinal=?3",
                (status, at, ordinal),
            )
            .unwrap(),
        1
    );
}

#[test]
fn previous_finish_before_during_or_after_next_turn_is_counted_once() {
    for (written, ended) in [(10002, 10000), (10004, 10000), (10008, 10007)] {
        let v = collect(|state, turns, sample| {
            start(state, turns, 1, 9999);
            sample(10000, Running);
            start(state, turns, 2, 10001);
            for now in [10002, 10004, 10006, 10008, 10010, 10012] {
                if now == written {
                    finish(turns, 1, "completed", ended);
                }
                if now == 10006 {
                    finish(turns, 2, "completed", 10005);
                }
                if now == 10012 {
                    state
                        .execute_batch("UPDATE threads SET updated_at_ms=10011000")
                        .unwrap();
                }
                sample(now, if now < 10006 { Running } else { Completed });
            }
        });
        for (key, count) in [
            ("새로 관측한 작업", 2),
            ("진행 중으로 관측", 2),
            ("완료로 관측", 2),
            ("진행부터 종료까지 모두 관측", 2),
            ("그중 진행 중 미확인 없이 종료", 1),
            ("직전 작업 종료 사후 확인", 1),
            ("중간 종료 사후 확인", 0),
            ("종료만 관측", 0),
            ("진행 중 관측 공백 발생 작업", i64::from(written > 10002)),
        ] {
            assert_eq!(v[key], count, "{key}, written={written}");
        }
    }
}

#[test]
fn rapid_turns_distinguish_a_recovered_end_from_a_running_gap() {
    // 2초 작업 세 개를 1초 간격으로 이어서 실행합니다. 조회 시점에 따라
    // 첫 번째 또는 두 번째 종료만 다음 작업의 진행에 가려집니다.
    for phase in [0, 1] {
        let v = collect(|state, turns, sample| {
            for offset in 0..=10 {
                let now = 10000 + offset;
                if offset < 9 {
                    let ordinal = offset / 3 + 1;
                    match offset % 3 {
                        0 => start(state, turns, ordinal, now),
                        2 => finish(turns, ordinal, "completed", now),
                        _ => {}
                    }
                }
                if offset % 2 == phase {
                    let running = offset < 8 && offset % 3 != 2;
                    sample(now, if running { Running } else { Completed });
                }
            }
        });
        for (key, count) in [
            ("새로 관측한 작업", 3),
            ("진행 중으로 관측", 3),
            ("완료로 관측", 3),
            ("진행부터 종료까지 모두 관측", 3),
            ("그중 진행 중 미확인 없이 종료", 2),
            ("직전 작업 종료 사후 확인", 1),
            ("진행 중 관측 공백 발생 작업", 0),
        ] {
            assert_eq!(v[key], count, "{key}, phase={phase}");
        }
    }
}

#[test]
fn two_previous_turns_finish_out_of_order() {
    let v = collect(|state, turns, sample| {
        for (ordinal, now) in [(1, 10000), (9, 10002), (17, 10004)] {
            start(state, turns, ordinal, now - 1);
            sample(now, Running);
        }
        finish(turns, 9, "failed", 10005);
        sample(10006, Running);
        state
            .execute_batch("UPDATE threads SET name='renamed'")
            .unwrap();
        sample(10008, Running);
        finish(turns, 17, "completed", 10009);
        sample(10010, Completed);
        finish(turns, 1, "interrupted", 10011);
        sample(10012, Completed);
        sample(10014, Completed);
    });
    assert_eq!(v["새로 관측한 작업"], 3);
    assert_eq!(v["진행부터 종료까지 모두 관측"], 3);
    assert_eq!(v["직전 작업 종료 사후 확인"], 2);
    assert_eq!(v["중간 종료 사후 확인"], 0);
    assert_eq!(v["진행 중 관측 공백 발생 작업"], 2);
    assert_eq!(v["완료로 관측"], 1);
    assert_eq!(v["실패로 관측"], 1);
    assert_eq!(v["중단으로 관측"], 1);
}

#[test]
fn pending_end_survives_state_only_updates_and_clears_after_recovery() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    state.execute_batch("DELETE FROM threads").unwrap();
    turns.execute_batch("DELETE FROM thread_turns").unwrap();
    let mut db = History::open(&home.0).unwrap();
    db.trial_since = Some(9900);
    let opts = SessionOptions {
        recent: true,
        names: false,
        ..options()
    };
    for n in 0..64 {
        let id = format!("test-{n}");
        state
            .execute(
                "INSERT INTO threads(id,updated_at_ms) VALUES(?1,10000000)",
                [&id],
            )
            .unwrap();
        turns
            .execute(
                "INSERT INTO thread_turns VALUES(?1,1,'inProgress',9999,NULL)",
                [&id],
            )
            .unwrap();
    }
    db.update(opts, 10000).unwrap();
    turns
        .execute_batch(
            "INSERT INTO thread_turns SELECT thread_id,9,'inProgress',10001,NULL FROM thread_turns",
        )
        .unwrap();
    db.update(opts, 10002).unwrap();
    assert_eq!(db.observed.len(), 64);
    assert!(db.observed.values().all(|v| v.pending_end == Some(1)));
    state
        .execute_batch("UPDATE threads SET name='test'")
        .unwrap();
    db.update(opts, 10004).unwrap();
    assert!(db.observed.values().all(|v| v.pending_end == Some(1)));
    for phase in ["cached", "pending", "closed"] {
        if phase == "closed" {
            turns.execute_batch("UPDATE thread_turns SET completed_at=10002,status='completed' WHERE rollout_ordinal=1").unwrap();
            db.update(opts, 10006).unwrap();
            assert!(db.observed.values().all(|v| v.pending_end.is_none()));
        }
        let mut costs = Vec::new();
        for _ in 0..80 {
            if phase != "cached" {
                turns.execute_batch("INSERT INTO thread_turns VALUES('unrelated',100,'completed',9999,9999); DELETE FROM thread_turns WHERE thread_id='unrelated';").unwrap();
            }
            let start = std::time::Instant::now();
            db.update(opts, 10008).unwrap();
            costs.push(start.elapsed());
            assert_eq!(db.entries.len(), 64);
        }
        costs.sort();
        eprintln!(
            "64 threads {phase}: median {:?}, p95 {:?}",
            costs[39], costs[75]
        );
    }
}

#[test]
fn range_limit_detects_overflow_even_if_extra_start_is_null() {
    for (total, null) in [(65, false), (67, false), (67, true)] {
        let v = collect(|_, turns, sample| {
            turns
                .execute(
                    "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<?1)
                 INSERT INTO thread_turns SELECT ?2,x,'completed',10001,10001 FROM n",
                    (total, ID),
                )
                .unwrap();
            if null {
                // 최신 67번을 제외하고 66..3을 읽으면 65번째 행은 2번입니다.
                turns
                    .execute_batch(
                        "UPDATE thread_turns SET started_at=NULL WHERE rollout_ordinal=2",
                    )
                    .unwrap();
            }
            sample(10002, Completed);
            sample(10004, Completed);
        });
        assert_eq!(v["완료로 관측"], 65);
        assert_eq!(v["중간 종료 사후 확인"], 64);
        assert_eq!(v["진행 중 관측 공백 발생 작업"], 0);
        assert_eq!(
            v["중간 기록 조회 한도 도달 여부"],
            i64::from(total > 65),
            "total={total}, null={null}"
        );
    }
}
