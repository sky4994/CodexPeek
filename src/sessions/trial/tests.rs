use super::*;
use crate::sessions::recheck::Key;

fn setup(n: usize) -> (PathBuf, Trial) {
    let dir = std::env::temp_dir().join(format!(
        "peek-trial-{}-{}-{}",
        std::process::id(),
        n,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    let trial = Trial::load(dir.clone(), 100).unwrap();
    (dir, trial)
}
fn entry(ordinal: i64, start: i64, end: i64, kind: SessionKind) -> Entry {
    Entry {
        name: "not-exported".into(),
        project: None,
        at: end,
        kind,
        lookup: None,
        signal: signal(
            "test-owner",
            true,
            Some(ordinal),
            Some(start),
            Some(10000 + ordinal),
        ),
    }
}
fn cleanup(dir: PathBuf) {
    fs::remove_file(dir.join(FILE)).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn trial_requires_explicit_unexpired_marker_and_stops_at_cutoff() {
    let (dir, trial) = setup(5);
    drop(trial);
    fs::remove_file(dir.join(FILE)).unwrap();
    assert!(Trial::open_in(dir.clone(), 100).is_none());
    let marker = dir.join(MARKER);
    for invalid in ["", "enabled", "until 100", "until 0", "until 5000 extra"] {
        fs::write(&marker, invalid).unwrap();
        assert!(Trial::open_in(dir.clone(), 100).is_none());
        assert!(!dir.join(FILE).exists());
    }
    fs::write(&marker, "until 120\n").unwrap();
    let mut trial = Trial::open_in(dir.clone(), 100).unwrap();
    assert_eq!(trial.start_if_active(119), Some(100));
    assert_eq!(trial.start_if_active(120), None);
    let rows = [entry(1, 101, 105, SessionKind::Completed)];
    trial.observe(Some(&rows), 120, true, 0);
    assert_eq!(trial.totals.turns, 0);
    drop(trial);
    fs::write(dir.join(FILE), b"invalid").unwrap();
    assert!(Trial::open_in(dir.clone(), 100).is_none());
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), b"invalid");
    fs::remove_file(marker).unwrap();
    cleanup(dir);
}

#[test]
fn range_overflow_is_reported_even_when_the_extra_row_has_no_start() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "
        CREATE TABLE thread_turns(thread_id,rollout_ordinal,status,started_at,completed_at);
        CREATE INDEX idx_thread_turns_page ON thread_turns(thread_id,rollout_ordinal);
    ",
    )
    .unwrap();
    for i in 1..=67 {
        db.execute(
            "INSERT INTO thread_turns VALUES('a',?1,'completed',?2,101)",
            (i, (i != 2).then_some(101)),
        )
        .unwrap();
    }
    let mut sample = signal("a", false, Some(67), Some(101), None);
    sample.collect(&db, "a", 100..=102, None, 67, false);
    assert_eq!(sample.earlier.len(), RANGE_LIMIT);
    assert!(sample.limited);
}

#[test]
fn unique_only_real_turns_expire_and_preserve_counts() {
    let (dir, mut t) = setup(1);
    let mut rows = [
        entry(1, 51, 110, SessionKind::Running),
        entry(2, 101, 110, SessionKind::Running),
    ];
    for now in 110..140 {
        t.observe(Some(&rows), now, true, 0);
    }
    assert_eq!(
        (
            t.totals.carried,
            t.totals.turns,
            t.totals.running,
            t.totals.peak
        ),
        (1, 1, 1, 2)
    );
    rows[1].signal.activity = Some(17);
    t.observe(Some(&rows), 140, true, 0);
    rows[1].kind = SessionKind::Completed;
    rows[1].at = 150;
    for now in 150..200 {
        t.observe(Some(&rows), now, true, 0);
    }
    assert_eq!(
        (
            t.totals.captured,
            t.totals.transitions,
            t.totals.completed,
            t.totals.eligible
        ),
        (1, 1, 1, 1)
    );
    let other = [
        entry(3, 196, 200, SessionKind::Interrupted),
        entry(4, 160, 200, SessionKind::Failed),
    ];
    t.observe(Some(&other), 201, false, 0);
    assert_eq!(t.totals.terminal_only, 0);
    t.observe(Some(&other), 202, true, 0);
    assert_eq!(
        (
            t.totals.turns,
            t.totals.terminal_only,
            t.totals.eligible,
            t.totals.captured
        ),
        (3, 2, 2, 1)
    );
    let final_counts = t.totals;
    t.observe(None, END, true, 4);
    t.observe(Some(&other), END + 50, true, 2);
    assert_eq!(t.totals, final_counts);
    assert!(t.seen.is_empty() && t.gaps.is_empty() && !t.active);
    drop(t);
    assert!(Trial::load(dir.clone(), END).is_none());
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join(FILE)).unwrap()).unwrap();
    assert!(value
        .as_object()
        .unwrap()
        .values()
        .all(|v| v.as_u64().is_some()));
    assert!(
        !value.to_string().contains("not-exported") && !value.to_string().contains("test-owner")
    );
    let mut t = Trial::load(dir.clone(), 300).unwrap();
    t.observe(Some(&other), 310, true, 0);
    assert_eq!((t.totals.periods, t.totals.turns), (2, 3));
    drop(t);
    cleanup(dir);
}
#[test]
fn gaps_are_not_previous_turns_or_cli_successes() {
    let (dir, mut t) = setup(2);
    let mut rows = [entry(1, 101, 103, SessionKind::Checking)];
    rows[0].lookup = Some(Key {
        id: "never-persist".into(),
        activity_ms: 103000,
        segment: None,
        same_second: false,
    });
    t.observe(Some(&rows), 103, true, 1);
    t.observe(Some(&rows), 113, true, 0);
    t.observe(Some(&rows), 114, true, 0);
    assert_eq!(
        (t.totals.turns, t.totals.uncertain, t.totals.prolonged),
        (0, 1, 1)
    );
    rows[0].kind = SessionKind::Running;
    t.observe(Some(&rows), 115, true, 0);
    assert_eq!((t.totals.resolved, t.totals.turns), (1, 0));
    rows[0].lookup = None;
    t.observe(Some(&rows), 116, true, 0);
    for i in 117..120 {
        t.observe(None, i, true, 0);
    }
    assert_eq!(
        (
            t.totals.resolved,
            t.totals.turns,
            t.totals.errors,
            t.totals.batches,
            t.totals.requests
        ),
        (1, 1, 1, 1, 1)
    );
    drop(t);
    cleanup(dir);
}
#[test]
fn pending_recovers_only_by_evidence_on_the_same_turn() {
    let (dir, mut t) = setup(3);
    let observe = |t: &mut Trial, turn: i64, activity: i64, now: i64, kind: SessionKind| {
        let mut row = entry(turn, 101, now, kind);
        row.signal = signal("owner", false, Some(turn), Some(101), Some(activity));
        row.signal.open = matches!(kind, SessionKind::Running | SessionKind::Checking);
        row.signal.delayed = activity == 108000 && kind == SessionKind::Running;
        if kind == SessionKind::Checking {
            row.lookup = Some(Key {
                id: "owner".into(),
                activity_ms: activity,
                segment: None,
                same_second: false,
            });
        }
        t.observe(Some(&[row]), now, true, 0);
    };
    use SessionKind::{Checking, Completed, Running};
    observe(&mut t, 1, 101000, 101, Running);
    observe(&mut t, 1, 103000, 104, Checking);
    observe(&mut t, 1, 105000, 106, Checking);
    observe(&mut t, 2, 107000, 107, Running);
    assert_eq!(t.totals.pending, 2);
    observe(&mut t, 1, 108000, 110, Running);
    observe(&mut t, 1, 108000, 111, Running);
    assert_eq!(
        (t.totals.later_input, t.totals.delayed, t.totals.pending),
        (2, 1, 0)
    );
    observe(&mut t, 1, 112000, 112, Checking);
    observe(&mut t, 1, 113000, 114, Completed);
    observe(&mut t, 1, 113000, 115, Completed);
    observe(&mut t, 2, 107000, 116, Completed);
    assert_eq!(
        (t.totals.at_end, t.totals.resolved, t.totals.pending),
        (1, 0, 0)
    );
    // Turn 2 was absent from the intervening snapshots, so neither is uninterrupted.
    assert_eq!((t.totals.transitions, t.totals.unbroken), (2, 0));
    observe(&mut t, 3, 117000, 117, Checking);
    observe(&mut t, 3, 117000, 120, Running);
    observe(&mut t, 3, 117000, 121, Completed);
    assert_eq!(
        (t.totals.resolved, t.totals.at_end, t.totals.pending),
        (1, 1, 0)
    );
    observe(&mut t, 4, 122000, 122, Checking);
    observe(&mut t, 4, 122000, 124, Completed);
    assert_eq!(
        (t.totals.resolved, t.totals.at_end, t.totals.uncertain),
        (1, 2, 5)
    );
    observe(&mut t, 5, 125000, 125, Checking);
    observe(&mut t, 6, 126000, 126, Completed);
    assert_eq!(t.totals.pending, 1);
    t.observe(None, END, true, 0);
    assert!(t.by_turn.is_empty() && t.delayed.is_empty());
    drop(t);
    let reload = Trial::load(dir.clone(), 130).unwrap();
    let v = reload.totals;
    assert_eq!(
        v.uncertain,
        v.resolved + v.later_input + v.at_end + v.pending
    );
    assert_eq!(v.pending, 1);
    drop(reload);
    cleanup(dir);
}
#[test]
fn lost_coverage_and_restart_are_separate() {
    for mode in 0..4 {
        let (dir, mut t) = setup(40 + mode);
        let mut rows = [entry(11, 101, 104, SessionKind::Running)];
        t.observe(Some(&rows), 104, true, 0);
        match mode {
            0 => {
                t.observe(None, 106, true, 0);
                t.observe(None, 108, true, 0);
            }
            1 => t.observe(Some(&[]), 106, true, 0),
            2 => t.observe(Some(&rows), 1905, true, 0),
            _ => {
                drop(t);
                t = Trial::load(dir.clone(), 106).unwrap();
                t.observe(Some(&rows), 107, true, 0);
            }
        }
        let end = if mode == 2 { 1907 } else { 115 };
        rows[0].at = end;
        rows[0].kind = SessionKind::Completed;
        t.observe(Some(&rows), end, true, 0);
        t.observe(Some(&rows), end + 2, true, 0);
        let v = t.totals;
        assert_eq!((v.turns, v.unbroken, v.current_running), (1, 0, 0));
        assert_eq!(v.errors, u64::from(mode == 0));
        assert_eq!(v.stale, u64::from(mode == 2));
        if mode == 3 {
            assert_eq!(
                (v.boundary, v.carried, v.carry_ended, v.completed),
                (1, 1, 1, 0)
            );
        } else {
            assert_eq!((v.transitions, v.coverage_gaps, v.completed), (1, 1, 1));
        }
        drop(t);
        cleanup(dir);
    }
}
