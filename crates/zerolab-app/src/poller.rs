// SPDX-License-Identifier: MIT
//! One thread per widget: each fetches its widget through the bounded HTTP client at its own interval and stores the
//! latest state in the vector the screen reads under a short lock. Stopping wakes every thread at once.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use zerolab_core::http::Http;
use zerolab_core::widget::{Widget, WidgetState};

/// A widget action asked by the app and executed by the thread that owns the widget.
struct Command {
    index: usize,
    id: String,
    reply: Sender<Result<String, String>>,
}

/// What an action answered, kept until the widget has been fetched again.
struct Outcome {
    reply: Sender<Result<String, String>>,
    result: Result<String, String>,
}

#[derive(Default)]
struct Control {
    stop: bool,
    /// Bumped by [`Poller::refresh`] so that sleeping threads fetch again at once.
    refresh: u64,
    /// Actions waiting for their widget's thread.
    actions: Vec<Command>,
}

/// A widget to poll: its slot in the shared vector, the widget and its interval in seconds.
pub struct Task {
    pub index: usize,
    pub widget: Box<dyn Widget>,
    pub interval_s: u64,
}

pub struct Poller {
    states: Arc<Mutex<Vec<WidgetState>>>,
    generation: Arc<AtomicU64>,
    control: Arc<(Mutex<Control>, Condvar)>,
    indices: Vec<usize>,
    threads: Vec<JoinHandle<()>>,
}

impl Poller {
    /// Spawns one thread per task. `initial` is the vector the screen shows until the first answers arrive.
    pub fn start(tasks: Vec<Task>, initial: Vec<WidgetState>, http: &Arc<dyn Http>) -> Self {
        let states = Arc::new(Mutex::new(initial));
        let generation = Arc::new(AtomicU64::new(0));
        let control = Arc::new((Mutex::new(Control::default()), Condvar::new()));
        let mut threads = Vec::with_capacity(tasks.len());
        let mut indices = Vec::with_capacity(tasks.len());
        for task in tasks {
            let states = Arc::clone(&states);
            let generation = Arc::clone(&generation);
            let control = Arc::clone(&control);
            let http = Arc::clone(http);
            let index = task.index;
            indices.push(index);
            let interval = Duration::from_secs(task.interval_s.max(1));
            let mut widget = task.widget;
            threads.push(std::thread::spawn(move || {
                let (lock, cvar) = &*control;
                let mut seen_refresh = lock.lock().unwrap_or_else(|e| e.into_inner()).refresh;
                loop {
                    // Actions queued for this widget run on its own thread, before the next fetch.
                    let pending: Vec<Command> = {
                        let mut ctrl = lock.lock().unwrap_or_else(|e| e.into_inner());
                        let mut mine = Vec::new();
                        let mut i = 0;
                        while i < ctrl.actions.len() {
                            if ctrl.actions[i].index == index {
                                mine.push(ctrl.actions.remove(i));
                            } else {
                                i += 1;
                            }
                        }
                        mine
                    };
                    let outcomes: Vec<Outcome> = pending
                        .into_iter()
                        .map(|cmd| Outcome { reply: cmd.reply, result: widget.perform(&cmd.id, http.as_ref()) })
                        .collect();
                    let state = widget.fetch(http.as_ref());
                    if let Some(slot) = states.lock().unwrap_or_else(|e| e.into_inner()).get_mut(index) {
                        *slot = state;
                    }
                    generation.fetch_add(1, Ordering::Release);
                    for outcome in outcomes {
                        let _ = outcome.reply.send(outcome.result);
                    }
                    let mut ctrl = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if ctrl.stop {
                        break;
                    }
                    if ctrl.refresh == seen_refresh {
                        let (next, _) = cvar
                            .wait_timeout_while(ctrl, interval, |c| {
                                !c.stop && c.refresh == seen_refresh && !c.actions.iter().any(|cmd| cmd.index == index)
                            })
                            .unwrap_or_else(|e| e.into_inner());
                        ctrl = next;
                    }
                    seen_refresh = ctrl.refresh;
                    if ctrl.stop {
                        break;
                    }
                }
            }));
        }
        Self { states, generation, control, indices, threads }
    }

    /// The states shared with the poll threads.
    pub fn states(&self) -> Arc<Mutex<Vec<WidgetState>>> {
        Arc::clone(&self.states)
    }

    /// Counts state updates, so that the screen knows when to redraw.
    pub fn generation(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.generation)
    }

    /// Runs a widget action on the thread that owns the widget and returns the channel carrying its result.
    /// The widget is fetched again immediately after the action, before the result arrives.
    pub fn perform(&self, index: usize, id: &str) -> Receiver<Result<String, String>> {
        let (tx, rx) = mpsc::channel();
        if !self.indices.contains(&index) {
            let _ = tx.send(Err("no widget in this slot".to_string()));
            return rx;
        }
        let (lock, cvar) = &*self.control;
        let mut ctrl = lock.lock().unwrap_or_else(|e| e.into_inner());
        ctrl.actions.push(Command { index, id: id.to_string(), reply: tx });
        cvar.notify_all();
        rx
    }

    /// Wakes every thread to fetch now instead of waiting for its interval.
    pub fn refresh(&self) {
        let (lock, cvar) = &*self.control;
        let mut ctrl = lock.lock().unwrap_or_else(|e| e.into_inner());
        ctrl.refresh = ctrl.refresh.wrapping_add(1);
        cvar.notify_all();
    }

    /// Stops every thread and waits for them to leave.
    pub fn stop(self) {
        let (lock, cvar) = &*self.control;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        cvar.notify_all();
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::time::Instant;
    use zerolab_core::http::{Request, Response};
    use zerolab_core::widget::Health;

    struct FakeHttp;

    impl Http for FakeHttp {
        fn send(&self, _req: &Request) -> Result<Response, String> {
            Ok(Response { status: 200, body: "ok".into(), ..Default::default() })
        }
    }

    struct FailHttp;

    impl Http for FailHttp {
        fn send(&self, _req: &Request) -> Result<Response, String> {
            Err("unreachable".into())
        }
    }

    /// A fake widget: counts its polls, uses the HTTP client and reports its poll number.
    struct Probe {
        calls: Arc<AtomicU32>,
    }

    impl Widget for Probe {
        fn name(&self) -> &str {
            "probe"
        }

        fn fetch(&mut self, http: &dyn Http) -> WidgetState {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            match http.send(&Request { url: format!("http://probe.test/{n}"), ..Default::default() }) {
                Ok(r) if (200..300).contains(&r.status) => {
                    WidgetState { health: Health::Ok, main: format!("{n} ms"), detail: r.body, lines: Vec::new() }
                }
                Ok(r) => WidgetState::down(format!("HTTP {}", r.status)),
                Err(e) => WidgetState::down(e),
            }
        }
    }

    fn poller(tasks: Vec<Task>, http: &Arc<dyn Http>) -> Poller {
        Poller::start(tasks, vec![WidgetState::down("waiting")], http)
    }

    fn wait_until(mut done: impl FnMut() -> bool, timeout: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    #[test]
    fn polls_immediately_then_at_its_interval_and_stops_cleanly() {
        let calls = Arc::new(AtomicU32::new(0));
        let task = Task { index: 0, widget: Box::new(Probe { calls: Arc::clone(&calls) }), interval_s: 1 };
        let http: Arc<dyn Http> = Arc::new(FakeHttp);
        let poller = poller(vec![task], &http);
        let states = poller.states();
        let generation = poller.generation();
        assert!(wait_until(|| states.lock().unwrap()[0].health == Health::Ok, Duration::from_secs(2)));
        {
            let s = states.lock().unwrap();
            assert_eq!(s[0].main, "1 ms");
            assert_eq!(s[0].detail, "ok");
        }
        assert!(wait_until(|| generation.load(Ordering::Acquire) >= 2, Duration::from_secs(3)), "second poll after one second");
        assert!(calls.load(Ordering::SeqCst) >= 2);
        let stopped_at = Instant::now();
        poller.stop();
        assert!(stopped_at.elapsed() < Duration::from_millis(500), "stop wakes the sleeping thread");
        let after_stop = calls.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(calls.load(Ordering::SeqCst), after_stop, "no poll after stop");
    }

    #[test]
    fn refresh_wakes_the_thread_before_its_interval() {
        let calls = Arc::new(AtomicU32::new(0));
        let task = Task { index: 0, widget: Box::new(Probe { calls: Arc::clone(&calls) }), interval_s: 60 };
        let http: Arc<dyn Http> = Arc::new(FakeHttp);
        let poller = poller(vec![task], &http);
        assert!(wait_until(|| calls.load(Ordering::SeqCst) >= 1, Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a 60 s interval does not poll again at once");
        let at = Instant::now();
        poller.refresh();
        assert!(wait_until(|| calls.load(Ordering::SeqCst) >= 2, Duration::from_secs(2)));
        assert!(at.elapsed() < Duration::from_millis(500), "refresh woke the thread");
        let stopped_at = Instant::now();
        poller.stop();
        assert!(stopped_at.elapsed() < Duration::from_millis(500), "stop wakes a long-interval thread");
    }

    struct Actuator {
        calls: Arc<AtomicU32>,
        fetches: Arc<AtomicU32>,
    }

    impl Widget for Actuator {
        fn name(&self) -> &str {
            "actuator"
        }

        fn fetch(&mut self, _http: &dyn Http) -> WidgetState {
            let n = self.fetches.fetch_add(1, Ordering::SeqCst) + 1;
            WidgetState { health: Health::Ok, main: format!("fetch {n}"), detail: String::new(), lines: Vec::new() }
        }

        fn actions(&self) -> Vec<zerolab_core::widget::ActionInfo> {
            vec![zerolab_core::widget::ActionInfo { id: "toggle", key: 'P', label: "toggle", confirm: true }]
        }

        fn perform(&mut self, id: &str, _http: &dyn Http) -> Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match id {
                "toggle" => Ok("toggled".to_string()),
                "fail" => Err("refused".to_string()),
                other => Err(format!("unknown action: {other}")),
            }
        }
    }

    #[test]
    fn perform_runs_on_the_widget_thread_and_refreshes_before_the_result() {
        let calls = Arc::new(AtomicU32::new(0));
        let fetches = Arc::new(AtomicU32::new(0));
        let task =
            Task { index: 0, widget: Box::new(Actuator { calls: Arc::clone(&calls), fetches: Arc::clone(&fetches) }), interval_s: 60 };
        let http: Arc<dyn Http> = Arc::new(FakeHttp);
        let poller = poller(vec![task], &http);
        let states = poller.states();
        assert!(wait_until(|| states.lock().unwrap()[0].main == "fetch 1", Duration::from_secs(2)));
        let rx = poller.perform(0, "toggle");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(Ok("toggled".to_string())));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(wait_until(|| states.lock().unwrap()[0].main == "fetch 2", Duration::from_secs(2)), "fetched again after the action");
        let rx = poller.perform(0, "fail");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(Err("refused".to_string())));
        let rx = poller.perform(9, "toggle");
        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_err(), "unknown slot answers an error at once");
        poller.stop();
    }

    #[test]
    fn a_failing_http_gives_a_down_state() {
        let calls = Arc::new(AtomicU32::new(0));
        let task = Task { index: 0, widget: Box::new(Probe { calls: Arc::clone(&calls) }), interval_s: 60 };
        let http: Arc<dyn Http> = Arc::new(FailHttp);
        let poller = poller(vec![task], &http);
        let states = poller.states();
        assert!(wait_until(
            || {
                let s = states.lock().unwrap();
                s[0].health == Health::Down && s[0].detail == "unreachable"
            },
            Duration::from_secs(2)
        ));
        poller.stop();
    }
}
