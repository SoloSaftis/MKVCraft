// Per-worker observation only. A closed window never interrupts a device command.
pub use pioneer_optical::{Component, Phase, Progress};
use std::{cell::RefCell, sync::mpsc::Sender};

#[derive(Clone, Copy, Debug)]
pub enum Event {
    Stage(&'static str),
    Bytes(Progress),
}
thread_local! {
    static REPORT: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
}
pub fn observe<T>(tx: Sender<Event>, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Sender<Event>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REPORT.set(self.0.take());
        }
    }
    let _guard = Restore(REPORT.replace(Some(tx)));
    work()
}
fn emit(e: Event) {
    REPORT.with_borrow(|slot| {
        if let Some(tx) = slot {
            let _ = tx.send(e);
        }
    });
}
pub fn stage(label: &'static str) {
    emit(Event::Stage(label));
}
pub(crate) fn bytes(p: Progress) {
    emit(Event::Bytes(p));
}

#[cfg(test)]
#[test]
fn observer_is_scoped_and_disconnect_is_harmless() {
    let (tx, rx) = std::sync::mpsc::channel();
    observe(tx, || {
        stage("Backup");
        bytes(Progress::bytes(Phase::Reading, Component::Kernel, 32, 64));
        assert!(matches!(rx.recv().unwrap(), Event::Stage("Backup")));
        assert!(matches!(rx.recv().unwrap(),Event::Bytes(p) if p.done==Some(32)));
        drop(rx);
        stage("Restart");
    });
    assert!(REPORT.with_borrow(Option::is_none));
}
