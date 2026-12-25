//! The `kicks` module on the loop (`design/wifi-drops.md`): the Wi-Fi's
//! disconnection notices listened for while the rule says it runs, and
//! nothing at all while it does not.
//!
//! The listener is the platform's (`hopsense_core::platform::listen_mlme`,
//! Linux only): a thread blocked on its own `nl80211` socket, so a quiet
//! Wi-Fi costs no wakeup. The loop asks the rule at most every
//! [`LOOK_EVERY_S`], or at once when a choice or the sink's section
//! changed ([`Kicks::recheck`]), and hands the link watch the frames and
//! whether a cause may leave.

use hopsense_core::kicks::{self, Shared};

/// The longest a `modules off kicks` waits for the loop to stop listening:
/// the module reads only frames addressed to this computer and keeps
/// nothing until an event uses them, so a few seconds is soon enough, and
/// asking less often keeps the store unread.
pub(crate) const LOOK_EVERY_S: f64 = 10.0;

pub(crate) struct Kicks {
    pub frames: Shared,
    listener: Option<Box<dyn Send>>,
    /// When the rule was last asked; `None` asks on the next tick.
    looked_at: Option<f64>,
    /// The platform refused the subscription: not asked again until the
    /// rule changes its answer.
    refused: bool,
    /// The rule's last answer.
    pub runs: bool,
    pub uploads: bool,
    #[cfg(test)]
    pub starts: usize,
}

impl Default for Kicks {
    fn default() -> Self {
        Kicks {
            frames: kicks::shared(),
            listener: None,
            looked_at: None,
            refused: false,
            runs: false,
            uploads: false,
            #[cfg(test)]
            starts: 0,
        }
    }
}

impl Kicks {
    /// Whether the rule is due to be asked.
    pub fn due(&self, now: f64) -> bool {
        self.looked_at
            .is_none_or(|t| now < t || now - t >= LOOK_EVERY_S)
    }

    /// Ask again on the next tick: a choice or the sink's section changed.
    pub fn recheck(&mut self) {
        self.looked_at = None;
    }

    /// Listening, as far as the platform said.
    #[cfg(test)]
    pub fn listening(&self) -> bool {
        self.listener.is_some()
    }

    /// Follow the rule's answer: start listening through `listen` when it
    /// runs and nothing listens, stop and forget every frame when it does
    /// not. Returns whether the state changed.
    pub fn follow(
        &mut self,
        now: f64,
        runs: bool,
        uploads: bool,
        listen: impl FnOnce(Shared) -> Option<Box<dyn Send>>,
    ) -> bool {
        self.looked_at = Some(now);
        self.uploads = runs && uploads;
        if runs == self.runs && (self.listener.is_some() || !runs || self.refused) {
            return false;
        }
        self.runs = runs;
        if runs {
            #[cfg(test)]
            {
                self.starts += 1;
            }
            self.listener = listen(self.frames.clone());
            self.refused = self.listener.is_none();
            if self.listener.is_some() {
                log::info!("kicks: listening for the Wi-Fi's disconnection notices");
            }
        } else {
            // Dropping it ends the thread and closes the socket.
            let was = self.listener.take().is_some();
            self.refused = false;
            if let Ok(mut f) = self.frames.lock() {
                f.clear();
            }
            if was {
                log::info!("kicks: stopped listening");
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Handle(Arc<AtomicUsize>);
    impl Drop for Handle {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn it_listens_only_while_the_rule_says_it_runs() {
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut k = Kicks::default();
        assert!(k.due(0.0));
        let d = dropped.clone();
        assert!(k.follow(0.0, true, false, move |_| Some(Box::new(Handle(d)))));
        assert!(k.listening() && !k.uploads);
        assert!(!k.due(5.0) && k.due(10.0));
        // The same answer again starts nothing.
        assert!(!k.follow(10.0, true, true, |_| panic!("started twice")));
        assert!(k.uploads, "the gate follows the rule each time");
        k.frames
            .lock()
            .unwrap()
            .note(9.0, hopsense_core::platform::nl80211::Mlme::Next);
        // Off: the listener is dropped, and nothing it heard is kept.
        assert!(k.follow(20.0, false, true, |_| panic!("started while off")));
        assert!(!k.listening() && !k.uploads);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        assert!(k.frames.lock().unwrap().is_empty());
        k.recheck();
        assert!(k.due(21.0));
    }

    #[test]
    fn a_refused_subscription_is_not_asked_for_every_tick() {
        let mut k = Kicks::default();
        assert!(k.follow(0.0, true, true, |_| None));
        assert!(!k.listening() && k.runs);
        assert!(!k.follow(10.0, true, true, |_| panic!("asked again")));
        // Asked again once the answer changed and came back.
        k.follow(20.0, false, false, |_| None);
        k.follow(30.0, true, false, |_| None);
        assert_eq!(k.starts, 2);
    }
}
