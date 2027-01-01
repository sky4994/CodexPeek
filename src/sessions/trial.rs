//! 명시적으로 참여한 검증 빌드에서만 작동하는 로컬 세션 집계입니다.
//! 파일에는 합계만 남기며 프로세스별 임시 키와 세션 정보는 직렬화하지 않습니다.
#[cfg(test)]
mod tests;
use super::{visible_kind, Entry, SessionKind};
use serde::{Deserialize, Serialize};
use std::{
    collections::{hash_map::RandomState, HashMap, HashSet},
    fs::{self, OpenOptions},
    hash::BuildHasher,
    io::{self, Write},
    path::PathBuf,
    sync::OnceLock,
};

const MARKER: &str = "LOCAL-TRIAL.enabled";
#[cfg(test)]
const END: i64 = 50_000;
const MAX: usize = 16384;
pub(super) const FILE: &str = "세션-집계-v3.json";
const RANGE_LIMIT: usize = 64;

#[derive(Default, Clone)]
pub(super) struct Signal {
    turn: Option<(u64, i64)>,
    activity: Option<u64>,
    activity_ms: Option<i64>,
    pub(super) open: bool,
    pub(super) delayed: bool,
    earlier: Vec<Finished>,
    limited: bool,
    pub(super) retry: bool,
    /// 대화별로 종료를 확인하지 못한 가장 이른 순번만 메모리에 둡니다.
    pub(super) pending_end: Option<i64>,
    reverted: bool,
}

/// 두 필드 모두 프로세스마다 새로 생성한 키로 메모리 안에서만 구별합니다.
pub(super) fn signal(
    history_id: &str,
    reverted: bool,
    ordinal: Option<i64>,
    start: Option<i64>,
    activity: Option<i64>,
) -> Signal {
    static RANDOM: OnceLock<RandomState> = OnceLock::new();
    let random = RANDOM.get_or_init(RandomState::new);
    Signal {
        turn: ordinal
            .zip(start)
            .map(|(o, t)| (random.hash_one((history_id, o, t)), t)),
        activity: activity.map(|t| random.hash_one((history_id, t))),
        activity_ms: activity,
        open: false,
        delayed: false,
        reverted,
        ..Signal::default()
    }
}

#[derive(Clone, Copy)]
struct Finished {
    turn: (u64, i64),
    kind: SessionKind,
    at: i64,
}

impl Signal {
    /// 새 순번이 있거나 이전 종료가 미확정인 대화를 보완합니다. 처음 나타난 대화도 현재 구간의 종료만 셉니다.
    /// 최신 행은 일반 감지에 맡기고, 새 입력 대조 중 직전 종료가 가려진 경우만 포함합니다.
    pub(super) fn collect(
        &mut self,
        db: &rusqlite::Connection,
        id: &str,
        window: std::ops::RangeInclusive<i64>,
        old: Option<(i64, bool)>,
        ordinal: i64,
        hidden_end: bool,
    ) {
        let (since, now) = window.into_inner();
        if old.is_none() && self.turn.is_some_and(|(_, t)| t <= since) {
            return;
        }
        let first = match old {
            Some((o, ended)) if o == ordinal && (ended || !hidden_end) => return,
            Some((o, ended)) if o <= ordinal => {
                if ended {
                    o.saturating_add(1)
                } else {
                    o
                }
            }
            _ => 0,
        };
        let last = if hidden_end {
            ordinal
        } else {
            ordinal.saturating_sub(1)
        };
        if first > last {
            return;
        }
        self.retry = self
            .scan(db, id, now, since, first..=last, old.map(|p| p.0))
            .is_err();
    }

    /// 순번은 연속이라는 보장이 없습니다. 색인으로 구간을 제한한 뒤 확정된 행만 읽습니다.
    /// 추가 한 행으로 초과 여부를 확인하고, 제한에 걸린 경우 집계의 불완전성을 표시합니다.
    fn scan(
        &mut self,
        db: &rusqlite::Connection,
        id: &str,
        now: i64,
        since: i64,
        bounds: std::ops::RangeInclusive<i64>,
        prior: Option<i64>,
    ) -> rusqlite::Result<()> {
        let mut stmt = db.prepare(
            "SELECT rollout_ordinal,status,started_at,completed_at
             FROM thread_turns INDEXED BY idx_thread_turns_page
             WHERE thread_id=?1 AND rollout_ordinal BETWEEN ?2 AND ?3
             ORDER BY rollout_ordinal DESC LIMIT ?4",
        )?;
        let mut rows =
            stmt.query((id, *bounds.start(), *bounds.end(), (RANGE_LIMIT + 1) as i64))?;
        for scanned in 0..=RANGE_LIMIT {
            let Some(row) = rows.next()? else {
                break;
            };
            let ordinal = row.get::<_, i64>(0)?;
            let start = row.get::<_, Option<i64>>(2)?;
            if start.is_some_and(|t| t <= since) && Some(ordinal) != prior {
                break;
            }
            if scanned == RANGE_LIMIT {
                self.limited = true;
                break;
            }
            // 내림차순으로 읽으므로 마지막에 남은 순번이 가장 오래된 미확정 행입니다.
            let (Some(start), Some(at)) = (start, row.get::<_, Option<i64>>(3)?) else {
                self.pending_end = Some(ordinal);
                continue;
            };
            if start <= 0 || at < start || at > now {
                continue;
            }
            let kind = match row.get_ref(1)?.as_str().ok() {
                Some("completed") => SessionKind::Completed,
                Some("failed") => SessionKind::Failed,
                Some("interrupted") => SessionKind::Interrupted,
                _ => continue,
            };
            if let Some(turn) = signal(id, self.reverted, Some(ordinal), Some(start), None).turn {
                self.earlier.push(Finished { turn, kind, at });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Totals {
    #[serde(rename = "관찰 구간 수")]
    periods: u64,
    #[serde(rename = "구간 시작 전부터 진행 중이던 사례")]
    carried: u64,
    #[serde(rename = "이전 구간 마지막 진행 수 누계")]
    boundary: u64,
    #[serde(rename = "최근 관측 진행 수")]
    current_running: u64,
    #[serde(rename = "이월 작업 종료 확인")]
    carry_ended: u64,
    #[serde(rename = "직전 작업 종료 사후 확인")]
    recovered: u64,
    #[serde(default, rename = "중간 종료 사후 확인")]
    backfilled: u64,
    #[serde(default, rename = "중간 기록 조회 한도 도달 여부")]
    range_limited: u64,
    #[serde(rename = "진행 중 관측 공백 발생 작업")]
    coverage_gaps: u64,
    #[serde(rename = "30분 초과 미확인 전환 작업")]
    stale: u64,
    #[serde(rename = "새로 관측한 작업")]
    turns: u64,
    #[serde(rename = "새 작업 중 되돌린 대화의 작업")]
    reverted: u64,
    #[serde(rename = "진행 중으로 관측")]
    running: u64,
    #[serde(rename = "완료로 관측")]
    completed: u64,
    #[serde(rename = "실패로 관측")]
    failed: u64,
    #[serde(rename = "중단으로 관측")]
    interrupted: u64,
    #[serde(rename = "진행부터 종료까지 모두 관측")]
    transitions: u64,
    #[serde(rename = "그중 진행 중 미확인 없이 종료")]
    unbroken: u64,
    #[serde(rename = "1초 초과 지연 입력 연결")]
    delayed: u64,
    #[serde(rename = "종료만 관측")]
    terminal_only: u64,
    #[serde(rename = "10초 이상 지속 후 종료 관측")]
    eligible: u64,
    #[serde(rename = "그중 진행 중에도 관측")]
    captured: u64,
    #[serde(rename = "미확인 활동 건수")]
    uncertain: u64,
    #[serde(rename = "10초 간격으로 다시 미확인")]
    prolonged: u64,
    #[serde(rename = "같은 입력에서 진행 확인")]
    resolved: u64,
    #[serde(rename = "같은 작업의 다음 입력으로 진행 확인")]
    later_input: u64,
    #[serde(rename = "종료 상태 확인으로 해소")]
    at_end: u64,
    #[serde(rename = "해소를 관측하지 못한 활동")]
    pending: u64,
    #[serde(rename = "CLI 재확인 시도 묶음")]
    batches: u64,
    #[serde(rename = "CLI 재확인 대상 누계")]
    requests: u64,
    #[serde(rename = "DB 읽기 실패 구간")]
    errors: u64,
    #[serde(rename = "동시 진행 최대 건수")]
    peak: u64,
    #[serde(rename = "집계 한도 도달 여부")]
    capped: u64,
}

#[derive(Default)]
struct Gap {
    first: i64,
    activity_ms: i64,
    prolonged: bool,
    resolved: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    Carry,
    Open,
    Gapped,
    Closed,
}

pub(super) struct Trial {
    path: PathBuf,
    since: i64,
    until: i64,
    totals: Totals,
    saved: Totals,
    seen: HashMap<u64, Seen>,
    gaps: HashMap<u64, Gap>,
    by_turn: HashMap<u64, Vec<u64>>,
    delayed: HashSet<u64>,
    tracked: HashSet<u64>,
    current: HashSet<u64>,
    stale: HashSet<u64>,
    db_down: bool,
    flush_at: i64,
    active: bool,
}

impl Trial {
    /// 실행 파일 옆에 사용자가 지정한 종료 시각이 있는 경우에만 워커가 집계를 시작합니다.
    pub(super) fn open(now: i64) -> Option<Self> {
        Self::open_in(std::env::current_exe().ok()?.parent()?.to_path_buf(), now)
    }

    fn open_in(dir: PathBuf, now: i64) -> Option<Self> {
        let marker = dir.join(MARKER);
        let info = fs::symlink_metadata(&marker).ok()?;
        if !info.is_file() || info.len() > 64 {
            return None;
        }
        let value = fs::read_to_string(marker).ok()?;
        let until = value.trim().strip_prefix("until ")?.parse::<i64>().ok()?;
        Self::begin(dir, now, until)
    }

    /// 만료 후에는 추가 조회를 요청하지 않습니다.
    pub(super) fn start_if_active(&self, now: i64) -> Option<i64> {
        (self.active && now < self.until).then_some(self.since)
    }

    #[cfg(test)]
    pub(super) fn load(dir: PathBuf, now: i64) -> Option<Self> {
        Self::begin(dir, now, END)
    }

    fn begin(dir: PathBuf, now: i64, until: i64) -> Option<Self> {
        if now >= until {
            return None;
        }
        let path = dir.join(FILE);
        let saved = match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() && m.len() <= 8192 => {
                serde_json::from_slice::<Totals>(&fs::read(&path).ok()?).ok()?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Totals::default(),
            _ => return None,
        };
        let mut totals = saved;
        totals.periods = totals.periods.saturating_add(1);
        totals.boundary = totals.boundary.saturating_add(totals.current_running);
        totals.current_running = 0;
        Some(Self {
            path,
            since: now,
            until,
            totals,
            saved,
            seen: HashMap::new(),
            gaps: HashMap::new(),
            by_turn: HashMap::new(),
            delayed: HashSet::new(),
            tracked: HashSet::new(),
            current: HashSet::new(),
            stale: HashSet::new(),
            db_down: false,
            flush_at: now,
            active: true,
        })
    }
    /// 현재 활동을 한 번만 세고, 실제로 열려 있던 작업에만 미확인을 연결합니다.
    /// 이전 작업의 종료 행이나 CLI의 추정으로 다른 입력의 미확인을 해소하지 않습니다.
    fn record_activity(&mut self, entry: &Entry, now: i64) {
        let sig = &entry.signal;
        let running = entry.kind == SessionKind::Running;
        if let Some(key) = sig.activity {
            if sig.delayed && running && entry.lookup.is_none() {
                if self.delayed.len() < MAX {
                    self.totals.delayed += u64::from(self.delayed.insert(key));
                } else if !self.delayed.contains(&key) {
                    self.totals.capped = 1;
                }
            }
            if entry.lookup.is_some() && entry.kind == SessionKind::Checking {
                if self.gaps.len() >= MAX && !self.gaps.contains_key(&key) {
                    self.totals.capped = 1;
                    return;
                }
                let gap = self.gaps.entry(key).or_insert_with(|| {
                    self.totals.uncertain += 1;
                    self.totals.pending += 1;
                    if let Some((turn, _)) = sig.turn.filter(|_| sig.open) {
                        self.by_turn.entry(turn).or_default().push(key);
                    }
                    Gap {
                        first: now,
                        activity_ms: sig.activity_ms.unwrap_or_default(),
                        ..Gap::default()
                    }
                });
                if !gap.resolved && !gap.prolonged && now.saturating_sub(gap.first) >= 10 {
                    self.totals.prolonged += 1;
                    gap.prolonged = true;
                }
            } else if let Some(gap) = self.gaps.get_mut(&key) {
                if !gap.resolved && entry.kind != SessionKind::Checking {
                    gap.resolved = true;
                    self.totals.pending -= 1;
                    if running {
                        self.totals.resolved += 1;
                    } else {
                        self.totals.at_end += 1;
                    }
                }
            }
        }
        if entry.lookup.is_some() || entry.kind == SessionKind::Checking {
            return;
        }
        let Some((turn, started)) = sig.turn else {
            return;
        };
        if started <= 0 || started > now || (!running && entry.at < started) {
            return;
        }
        // 같은 작업에서 더 늦은 입력이나 종료가 확인된 경우만 처리합니다.
        if let Some(keys) = self.by_turn.get_mut(&turn) {
            keys.retain(|k| {
                let Some(gap) = self.gaps.get_mut(k) else {
                    return false;
                };
                if gap.resolved {
                    return false;
                }
                if running {
                    if sig.activity_ms.is_none_or(|ms| ms <= gap.activity_ms) {
                        return true;
                    }
                    self.totals.later_input += 1;
                } else {
                    if entry.at < gap.activity_ms / 1000 {
                        return true;
                    }
                    self.totals.at_end += 1;
                }
                gap.resolved = true;
                self.totals.pending -= 1;
                false
            });
            if keys.is_empty() {
                self.by_turn.remove(&turn);
            }
        }
    }
    fn record(&mut self, entry: &Entry, now: i64, recovered: bool) {
        self.record_activity(entry, now);
        let sig = &entry.signal;
        // CLI 대조 중인 행이 가리키는 이전 작업에 새 입력을 귀속시키지 않습니다.
        if entry.lookup.is_some() || entry.kind == SessionKind::Checking {
            return;
        }
        let Some((key, started)) = sig.turn else {
            return;
        };
        if started <= 0
            || started > now
            || !matches!(entry.kind, SessionKind::Running) && entry.at < started
        {
            return;
        }
        let prior = self.seen.get(&key).copied();
        if prior == Some(Seen::Closed) {
            return;
        }
        if prior == Some(Seen::Carry) {
            if entry.kind != SessionKind::Running {
                self.seen.insert(key, Seen::Closed);
                self.totals.carry_ended += 1;
            }
            return;
        }
        if prior.is_none() && self.seen.len() >= MAX {
            self.totals.capped = 1;
            return;
        }
        if started <= self.since {
            if entry.kind == SessionKind::Running && prior.is_none() {
                self.seen.insert(key, Seen::Carry);
                self.totals.carried += 1;
            }
            return;
        }
        if prior.is_none() {
            self.totals.turns += 1;
            self.totals.reverted += u64::from(sig.reverted);
        }
        match entry.kind {
            SessionKind::Running => {
                if prior.is_none() {
                    self.seen.insert(key, Seen::Open);
                    self.totals.running += 1;
                }
                return;
            }
            SessionKind::Completed => self.totals.completed += 1,
            SessionKind::Interrupted => self.totals.interrupted += 1,
            SessionKind::Failed => self.totals.failed += 1,
            SessionKind::Checking => return,
        }
        self.seen.insert(key, Seen::Closed);
        let both = matches!(prior, Some(Seen::Open | Seen::Gapped));
        self.totals.recovered += u64::from(recovered && both);
        self.totals.backfilled += u64::from(recovered && !both);
        self.totals.unbroken += u64::from(!recovered && prior == Some(Seen::Open));
        self.totals.transitions += u64::from(both);
        self.totals.terminal_only += u64::from(!both);
        if entry.at.saturating_sub(started) >= 10 {
            self.totals.eligible += 1;
            self.totals.captured += u64::from(both);
        }
    }
    /// 이미 확인한 종료는 무시합니다. 진행을 보지 못한 중간 작업은 종료만 관측으로 분리합니다.
    fn recover(&mut self, end: Finished, now: i64, reverted: bool) {
        if self.seen.get(&end.turn.0) == Some(&Seen::Closed) {
            return;
        }
        let previous = Entry {
            signal: Signal {
                turn: Some(end.turn),
                reverted,
                ..Signal::default()
            },
            lookup: None,
            kind: end.kind,
            at: end.at,
            name: String::new(),
            project: None,
        };
        self.record(&previous, now, true);
    }
    /// 기존 워커가 처리한 스냅숏만 관측합니다. 별도 타이머나 CLI 호출은 없습니다.
    pub(super) fn observe(
        &mut self,
        rows: Option<&[Entry]>,
        now: i64,
        recent: bool,
        attempts: usize,
    ) {
        if !self.active {
            return;
        }
        if now >= self.until {
            self.finish();
            return;
        }
        if attempts > 0 {
            self.totals.batches += 1;
            self.totals.requests += attempts as u64;
        }
        self.current.clear();
        if let Some(entries) = rows {
            let retry = recent && entries.iter().any(|e| e.signal.retry);
            if retry && !self.db_down {
                self.totals.errors += 1;
            }
            self.db_down = retry;
            let mut running = 0;
            for entry in entries {
                if recent {
                    if entry.signal.limited {
                        self.totals.range_limited = 1;
                    }
                    for end in entry.signal.earlier.iter().rev() {
                        self.recover(*end, now, entry.signal.reverted);
                    }
                }
                let age = now.saturating_sub(entry.at);
                let Some(kind) = visible_kind(entry.kind, age, recent) else {
                    continue;
                };
                if kind != entry.kind {
                    if let Some((key, _)) = entry.signal.turn {
                        if self.stale.len() < MAX {
                            self.totals.stale += u64::from(self.stale.insert(key));
                        } else {
                            self.totals.capped = 1;
                        }
                    }
                    continue;
                }
                if kind == SessionKind::Running {
                    running += 1;
                    if let Some((key, _)) = entry.signal.turn.filter(|_| entry.lookup.is_none()) {
                        self.current.insert(key);
                    }
                }
                self.record(entry, now, false);
            }
            self.totals.current_running = running;
            self.totals.peak = self.totals.peak.max(running);
        } else if !self.db_down {
            self.db_down = true;
            self.totals.errors += 1;
        }
        // 정상 종료가 확인되지 않은 채 사라진 행과 DB 오류 구간은 연속 관측으로 인정하지 않습니다.
        for key in self.tracked.difference(&self.current) {
            if let Some(seen) = self.seen.get_mut(key) {
                if *seen == Seen::Open {
                    *seen = Seen::Gapped;
                    self.totals.coverage_gaps += 1;
                }
            }
        }
        std::mem::swap(&mut self.tracked, &mut self.current);
        if self.totals != self.saved && now >= self.flush_at {
            self.flush_at = now.saturating_add(15);
            self.flush();
        }
    }
    /// 같은 폴더의 임시 파일을 교체하며 저장 실패 시 다음 주기에 재시도합니다.
    fn persist(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.totals)?;
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        let mut f = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        let result = f.write_all(&bytes);
        drop(f);
        let result = result.and_then(|_| fs::rename(&tmp, &self.path));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
    fn flush(&mut self) {
        if self.totals != self.saved && self.persist().is_ok() {
            self.saved = self.totals;
        }
    }
    fn finish(&mut self) {
        self.flush();
        self.active = false;
        self.seen = HashMap::new();
        self.gaps = HashMap::new();
        self.by_turn = HashMap::new();
        self.delayed = HashSet::new();
        self.tracked = HashSet::new();
        self.current = HashSet::new();
        self.stale = HashSet::new();
    }
}
impl Drop for Trial {
    fn drop(&mut self) {
        self.flush();
    }
}
