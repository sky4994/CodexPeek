use super::*;
use crate::Language;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "peek-session-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn databases(home: &Path) -> (Connection, Connection) {
    let state = Connection::open(home.join("state_5.sqlite")).unwrap();
    let turns = Connection::open(home.join("thread_history_1.sqlite")).unwrap();
    // Deliberately omit title, preview, messages, auth, and every other content field.
    state.execute_batch(r"
        PRAGMA journal_mode=WAL;
        CREATE TABLE threads(id TEXT PRIMARY KEY,updated_at_ms INTEGER,archived INTEGER DEFAULT 0,
            source TEXT DEFAULT 'vscode',thread_source TEXT DEFAULT 'user', agent_path TEXT,attached_thread_parent_id TEXT,
            project_id TEXT,cwd TEXT,name TEXT);
        CREATE INDEX idx_threads_updated_at_ms ON threads(updated_at_ms DESC,id DESC);
        CREATE TABLE project_roots(project_id TEXT,path TEXT);
        CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT);
        INSERT INTO projects VALUES('A','Studio');
        INSERT INTO project_roots VALUES('A','C:\Design');
        INSERT INTO threads(id,updated_at_ms,project_id,cwd,name) VALUES
            ('a',10000000,'A',NULL,'Setup'),
            ('b',9999000,NULL,'\\?\C:\Design\Child','Check'),
            ('c',9998000,NULL,NULL,NULL),
            ('d',9997000,NULL,NULL,'Export'),
            ('e',9996000,NULL,NULL,'Other'),
            ('f',9995000,NULL,NULL,'Agent'),
            ('g',9994000,NULL,NULL,'Never'),
            ('h',9993000,NULL,NULL,'Broken'),
            ('i',9992000,NULL,NULL,'Unknown');
        UPDATE threads SET archived=1 WHERE id='e';
        UPDATE threads SET agent_path='worker' WHERE id='f';
        UPDATE threads SET source='cli' WHERE id='g';
    ").unwrap();
    turns.execute_batch("
        PRAGMA journal_mode=WAL;
        CREATE TABLE thread_turns(thread_id TEXT,rollout_ordinal INTEGER,status TEXT,started_at INTEGER,completed_at INTEGER);
        CREATE UNIQUE INDEX idx_thread_turns_page ON thread_turns(thread_id,rollout_ordinal);
        INSERT INTO thread_turns VALUES
          ('a',1,'completed',9910,9920),('a',2,'inProgress',9990,NULL),
          ('b',1,'completed',9915,9999),('c',1,'interrupted',9950,9998),
          ('d',1,'failed',9950,9997),('e',1,'inProgress',9996,NULL),
          ('f',1,'inProgress',9995,NULL),('g',1,'inProgress',9994,NULL),
          ('h',1,'completed',9993,NULL),('i',1,'unknown',9993,9999);
    ").unwrap();
    (state, turns)
}

fn options() -> SessionOptions {
    SessionOptions {
        enabled: true,
        names: true,
        max_rows: 5,
        ..SessionOptions::default()
    }
}

#[test]
fn follows_wal_filters_sessions_and_never_writes() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    let mut db = History::open(&home.0).unwrap();
    let options = options();
    db.update(options, 10000).unwrap();
    assert_eq!(db.entries.len(), 4);
    assert_eq!(
        db.entries.iter().map(|e| e.kind).collect::<Vec<_>>(),
        vec![
            SessionKind::Running,
            SessionKind::Completed,
            SessionKind::Interrupted,
            SessionKind::Failed
        ]
    );
    let view = super::super::panel(&db.entries, options, Language::Korean, 10000);
    assert_eq!(view.lines[0].label, "Studio");
    assert_eq!(view.lines[2].label, "Check");
    assert!(view.lines[2].nested);
    assert!(db.state.execute("DELETE FROM threads", []).is_err());
    assert!(db.turns.execute("DELETE FROM thread_turns", []).is_err());
    let before = db.entries.as_ptr();
    db.update(options, 10001).unwrap();
    assert_eq!(db.entries.as_ptr(), before);
    turns.execute("UPDATE thread_turns SET completed_at=10001,status='completed' WHERE thread_id='a' AND rollout_ordinal=2",[]).unwrap();
    db.update(options, 10002).unwrap();
    assert_eq!(db.entries[0].kind, SessionKind::Completed);
    state
        .execute("UPDATE threads SET name=?1 WHERE id='a'", ["A\nB\u{202e}C"])
        .unwrap();
    db.update(options, 10003).unwrap();
    assert_eq!(db.entries[0].name, "ABC");
    assert!(
        super::super::panel(&db.entries, options, Language::Korean, 11000)
            .lines
            .is_empty()
    );
}

#[test]
fn private_mode_uses_no_names_or_root_tables() {
    let home = Folder::new();
    let (state, _) = databases(&home.0);
    state
        .execute_batch(
            "DROP TABLE project_roots; DROP TABLE projects;
        ALTER TABLE threads DROP COLUMN name; ALTER TABLE threads DROP COLUMN cwd;",
        )
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    db.update(
        SessionOptions {
            names: false,
            recent: false,
            ..options()
        },
        10000,
    )
    .unwrap();
    assert_eq!(db.entries.len(), 1);
    assert!(db.entries[0].project.is_none() && db.entries[0].name.is_empty());
}

#[test]
fn unsupported_schema_and_missing_db_fail_closed() {
    let home = Folder::new();
    assert!(History::open(&home.0).is_err());
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 0);
    let (_state, turns) = databases(&home.0);
    turns
        .execute_batch("DROP INDEX idx_thread_turns_page")
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    assert!(db.update(options(), 10000).is_err());
    assert!(db.entries.is_empty());
}

#[test]
fn bounded_sessions_reuse_the_cache_and_expire_with_no_further_writes() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    state.execute_batch("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<80)
        INSERT INTO threads(id,updated_at_ms,name,project_id) SELECT 'work'||x,10001000,'Title','A' FROM n;").unwrap();
    turns
        .execute_batch(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<80)
        INSERT INTO thread_turns SELECT 'work'||x,1,'inProgress',10001,NULL FROM n;",
        )
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    let now = 10002;
    let started = Instant::now();
    db.update(options(), now).unwrap();
    let first = started.elapsed();
    assert_eq!(db.entries.len(), MAX_CANDIDATES);
    let mut cache_hits = Vec::new();
    for _ in 0..100 {
        let before = Instant::now();
        db.update(options(), now).unwrap();
        let view = super::super::panel(&db.entries, options(), Language::Korean, now);
        cache_hits.push(before.elapsed());
        assert_eq!(view.lines.len(), 6);
        assert_eq!(view.badge.as_deref(), Some("진행 64"));
    }
    cache_hits.sort();
    eprintln!("64 candidates (synthetic), first read {first:?}, unchanged poll including panel median {:?}, p95 {:?}", cache_hits[49],cache_hits[94]);
    let stale = super::super::panel(&db.entries, options(), Language::Korean, now + ACTIVE_TTL);
    assert!(stale.lines.is_empty() && stale.badge.is_none());
}
