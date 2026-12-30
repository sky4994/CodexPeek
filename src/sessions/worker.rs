use super::{history::History, panel, Language, SessionOptions, SessionPanel};
use std::{
    path::PathBuf,
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type Cache = Arc<Mutex<Arc<SessionPanel>>>;

struct Request {
    options: SessionOptions,
    language: Language,
    cache: Cache,
}

#[derive(Default)]
pub(crate) struct SessionMonitor {
    worker: Option<(Sender<Option<Request>>, JoinHandle<()>)>,
    cache: Option<Cache>,
}

impl SessionMonitor {
    pub(crate) fn new(options: SessionOptions, language: Language) -> Self {
        let mut monitor = Self::default();
        monitor.configure(options, language);
        monitor
    }

    /// 최초 활성화 전에는 스레드를 만들지 않습니다. 설정별 캐시를 분리하여 이름 숨김을 즉시 반영합니다.
    pub(crate) fn configure(&mut self, options: SessionOptions, language: Language) {
        self.cache = None;
        if !options.enabled {
            if let Some((sender, _)) = &self.worker {
                let _ = sender.send(None);
            }
            return;
        }
        let cache = Arc::new(Mutex::new(Arc::new(SessionPanel::pending(language, true))));
        self.cache = Some(cache.clone());
        if self.worker.is_none() {
            let (sender, receiver) = mpsc::channel();
            if let Ok(handle) = thread::Builder::new()
                .name("peek-sessions".into())
                .spawn(move || run(receiver, codex_home()))
            {
                self.worker = Some((sender, handle));
            }
        }
        let request = Request {
            options,
            language,
            cache: cache.clone(),
        };
        if self
            .worker
            .as_ref()
            .is_none_or(|(sender, _)| sender.send(Some(request)).is_err())
        {
            publish(&cache, SessionPanel::pending(language, false));
        }
    }

    /// UI에서는 마지막으로 완성된 메모리 값의 참조만 복사합니다.
    pub(crate) fn snapshot(&self) -> Option<Arc<SessionPanel>> {
        self.cache
            .as_ref()
            .map(|cache| cache.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    pub(crate) fn stop(&mut self) {
        self.cache = None;
        if let Some((sender, handle)) = self.worker.take() {
            drop(sender);
            let _ = handle.join();
        }
    }
}

impl Drop for SessionMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn publish(cache: &Cache, next: SessionPanel) {
    let mut ready = cache.lock().unwrap_or_else(|e| e.into_inner());
    if **ready != next {
        *ready = Arc::new(next);
    }
}

fn codex_home() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME").filter(|value| !value.is_empty()) {
        Some(value) => Some(PathBuf::from(value)).filter(|path| path.is_absolute()),
        None => dirs::home_dir().map(|path| path.join(".codex")),
    }
}

/// 두 DB를 워커에서만 소유합니다. 비활성화되면 연결을 닫고 타이머 없이 다음 설정을 기다립니다.
fn run(receiver: Receiver<Option<Request>>, home: Option<PathBuf>) {
    let mut next = receiver.recv();
    while let Ok(command) = next {
        let Some(request) = receiver.try_iter().last().unwrap_or(command) else {
            next = receiver.recv();
            continue;
        };
        let mut history = None;
        loop {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let ready = refresh(&mut history, &request, now, home.as_deref());
            let seconds = if ready { 2 } else { 15 };
            match receiver.recv_timeout(Duration::from_secs(seconds)) {
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
                Ok(command) => {
                    next = Ok(command);
                    break;
                }
            }
        }
    }
}

fn refresh(
    history: &mut Option<History>,
    request: &Request,
    now: i64,
    home: Option<&std::path::Path>,
) -> bool {
    if history.is_none() {
        *history = home.and_then(|path| History::open(path).ok());
    }
    if let Some(db) = history.as_mut() {
        if db.update(request.options, now).is_ok() {
            publish(
                &request.cache,
                panel(&db.entries, request.options, request.language, now),
            );
            return true;
        }
    }
    *history = None;
    publish(
        &request.cache,
        SessionPanel::pending(request.language, false),
    );
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_start_does_not_create_a_worker_or_open_a_db() {
        let monitor = SessionMonitor::new(SessionOptions::default(), Language::Korean);
        assert!(monitor.snapshot().is_none());
        assert!(monitor.worker.is_none());
    }

    #[test]
    fn missing_databases_clear_activity_and_disable_clears_cache_immediately() {
        let lang = Language::English;
        let mut old = SessionPanel::pending(lang, true);
        old.badge = Some("1 active".into());
        let cache = Arc::new(Mutex::new(Arc::new(old)));
        let options = SessionOptions {
            enabled: true,
            ..Default::default()
        };
        let request = Request {
            options,
            language: lang,
            cache: cache.clone(),
        };
        let mut history = None;
        assert!(!refresh(&mut history, &request, 10000, None));
        let mut monitor = SessionMonitor {
            cache: Some(cache),
            worker: None,
        };
        assert_eq!(
            *monitor.snapshot().unwrap(),
            SessionPanel::pending(lang, false)
        );
        monitor.configure(SessionOptions::default(), lang);
        publish(&request.cache, SessionPanel::pending(lang, true));
        assert!(monitor.snapshot().is_none());
    }
}
