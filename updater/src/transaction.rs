//! The supervised-agent handoff. Network and signature checks finish before
//! this starts. Keep recovery files until the replacement reports healthy.
use anyhow::{Context, Result, bail};

pub trait Installation {
    fn stop(&mut self) -> Result<()>;
    fn replace(&mut self) -> Result<()>;
    fn restore(&mut self) -> Result<()>;
    fn start(&mut self) -> Result<()>;
    fn healthy(&mut self) -> Result<()>;
}

pub fn install(ops: &mut impl Installation) -> Result<()> {
    if let Err(e) = ops.stop() {
        // Stop can fail after the supervisor has already unloaded the job.
        let restart = ops.start();
        return match restart {
            Ok(()) => Err(e.context("The app was not replaced.")),
            Err(restart) => Err(e.context(format!(
                "The app was not replaced; open it to resume measurement ({restart:#})."
            ))),
        };
    }
    if let Err(e) = ops.replace() {
        ops.restore().with_context(|| {
            format!("Installation failed ({e:#}); restoring the previous app also failed.")
        })?;
        ops.start()
            .context("The previous app was restored; open it to resume measurement.")?;
        bail!("The update could not be installed. The previous app was restored: {e:#}");
    }
    // Never downgrade once the replacement may have migrated its database.
    ops.start()
        .context("The update is installed; open the app to resume measurement.")?;
    ops.healthy()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Fake {
        events: Vec<&'static str>,
        fail: Vec<&'static str>,
    }
    impl Fake {
        fn step(&mut self, name: &'static str) -> Result<()> {
            self.events.push(name);
            if self.fail.contains(&name) {
                bail!("{name} failed");
            }
            Ok(())
        }
    }
    impl Installation for Fake {
        fn stop(&mut self) -> Result<()> {
            self.step("stop")
        }
        fn replace(&mut self) -> Result<()> {
            self.step("replace")
        }
        fn restore(&mut self) -> Result<()> {
            self.step("restore")
        }
        fn start(&mut self) -> Result<()> {
            self.step("start")
        }
        fn healthy(&mut self) -> Result<()> {
            self.step("healthy")
        }
    }
    #[test]
    fn replacement_starts_only_after_stop_and_is_not_success_until_healthy() {
        let mut f = Fake::default();
        install(&mut f).unwrap();
        assert_eq!(f.events, ["stop", "replace", "start", "healthy"]);
    }
    #[test]
    fn failed_stop_never_replaces_the_app_and_attempts_to_resume() {
        let mut f = Fake {
            fail: vec!["stop"],
            ..Default::default()
        };
        assert!(install(&mut f).is_err());
        assert_eq!(f.events, ["stop", "start"]);
    }
    #[test]
    fn a_failed_replacement_restores_before_starting_the_agent() {
        let mut f = Fake {
            fail: vec!["replace"],
            ..Default::default()
        };
        assert!(install(&mut f).is_err());
        assert_eq!(f.events, ["stop", "replace", "restore", "start"]);
    }
    #[test]
    fn failed_restoration_does_not_start_a_partial_installation() {
        let mut f = Fake {
            fail: vec!["replace", "restore"],
            ..Default::default()
        };
        assert!(install(&mut f).is_err());
        assert_eq!(f.events, ["stop", "replace", "restore"]);
    }
    #[test]
    fn no_automatic_downgrade_after_the_new_agent_may_have_opened_its_database() {
        for failure in ["start", "healthy"] {
            let mut f = Fake {
                fail: vec![failure],
                ..Default::default()
            };
            assert!(install(&mut f).is_err());
            assert!(!f.events.contains(&"restore"));
        }
    }
}
