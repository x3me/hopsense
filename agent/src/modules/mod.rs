//! Measurement modules: measurements beyond the always-on probes, switched
//! on by the sink's probe config (its `modules` section) per tenant,
//! cohort or machine, and by the person at the computer
//! (`hopsense_core::modules`, design/modules.md). A module never touches
//! the index. The ones built, `capacity` to Cloudflare and `trace`, run
//! only on a machine in server mode.

pub(crate) mod apps;
pub(crate) mod budget;
pub(crate) mod cli;
pub(crate) mod kicks;
pub(crate) mod peak;
pub(crate) mod peak_cli;
pub(crate) mod runner;
pub(crate) mod switch;
pub(crate) mod trace;

/// Whether this install is a server, as a command typed at it sees it:
/// the brand's user unit is a server's (`autostart install --server`).
/// [`server_mode`] also asks that systemd started this very process from
/// it, which a terminal's process never is. Never off Linux.
pub(crate) fn server_install() -> bool {
    #[cfg(target_os = "linux")]
    {
        use crate::autostart::linux::{Layout, is_server};
        Layout::from_env()
            .is_some_and(|layout| is_server(&layout.unit_path(&crate::config::brand().slug)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Whether this agent runs as a server (a Linux machine with no desktop):
/// started by systemd from this brand's user unit, naming this binary
/// (`linuxupdate::managed_by_unit`), and that unit carrying
/// [`SERVER_MARK`](crate::autostart::linux::SERVER_MARK). Decided by the
/// machine itself, never by the sink or a cohort. Never off Linux.
pub(crate) fn server_mode() -> bool {
    #[cfg(target_os = "linux")]
    {
        use crate::autostart::linux::{Layout, is_server};
        crate::linuxupdate::managed_by_unit()
            && Layout::from_env()
                .is_some_and(|layout| is_server(&layout.unit_path(&crate::config::brand().slug)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::autostart::linux::{Layout, server_unit, systemd_unit};

    /// Runs `server_mode` in a copy of this test binary, with `unit`
    /// written as this brand's user unit under a config folder of its
    /// own, and `INVOCATION_ID` as given: the variable is set in a shell
    /// started by systemd, so it cannot be left to the environment, and
    /// changing a running process's environment is unsound.
    fn server_mode_in_child(unit: &str, invocation_id: Option<&str>) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout {
            config_home: dir.path().join("config"),
            data_home: dir.path().join("data"),
        };
        let path = layout.unit_path(&crate::config::brand().slug);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, unit).unwrap();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "modules::tests::server_mode_in_a_child",
            "--ignored",
            "--nocapture",
        ])
        .env("HOPSENSE_SERVER_MODE_CHILD", "1")
        .env("XDG_CONFIG_HOME", &layout.config_home)
        .env("XDG_DATA_HOME", &layout.data_home);
        match invocation_id {
            Some(id) => cmd.env("INVOCATION_ID", id),
            None => cmd.env_remove("INVOCATION_ID"),
        };
        let out = cmd.output().unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{said}");
        assert!(said.contains("1 passed"), "the child ran nothing: {said}");
        said.contains("server mode: true")
    }

    /// The child's half of [`server_mode_in_child`].
    #[test]
    #[ignore = "run by server_mode_in_child"]
    fn server_mode_in_a_child() {
        if std::env::var_os("HOPSENSE_SERVER_MODE_CHILD").is_none() {
            return;
        }
        println!("server mode: {}", server_mode());
    }

    fn this_binary() -> std::path::PathBuf {
        std::env::current_exe().unwrap()
    }

    #[test]
    fn server_mode_is_false_without_invocation_id() {
        let server = server_unit("HopSense", &this_binary(), "");
        assert!(!server_mode_in_child(&server, None));
    }

    /// The other half, so the answer above is not merely always false:
    /// systemd started this binary from its server unit. Its desktop unit
    /// is not a server's.
    #[test]
    fn server_mode_is_true_only_under_a_server_unit() {
        let server = server_unit("HopSense", &this_binary(), "");
        assert!(server_mode_in_child(&server, Some("0123456789abcdef")));
        let desktop = systemd_unit("HopSense", &this_binary(), "");
        assert!(!server_mode_in_child(&desktop, Some("0123456789abcdef")));
    }
}
