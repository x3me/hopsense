# HopSense for Linux

This archive holds the agent (`hopsense-agent`, with the tray), the details
window (`hopsense-panel`) and `install.sh`, which copies both to
`~/.local/bin` and registers a systemd user unit that starts the agent with
your graphical session. No root is needed and nothing leaves your home
directory.

    ./install.sh
    ~/.local/bin/hopsense-agent enrol --link <the setup link from your dashboard>

The tray icon appears in bars that host StatusNotifierItems (Waybar, the
Omarchy shell, KDE, GNOME with an extension). Without one, the agent still
measures. The details window needs WebKitGTK 4.1; `install.sh` names the
package for your distribution if it is missing. The agent needs nothing.

To remove: `hopsense-agent uninstall`, which asks first, leaves the service
and keeps the history unless told otherwise. On a release before it,
`hopsense-agent autostart remove`, then delete the two binaries.
The state directory (`~/.local/state/hopsense`) holds this device's key
and its history; delete it only if you want the device to start over.

`hopsense-agent status` reports the enrolment, the upload queue and whether
a newer version is offered.

An official release, once installed with `install.sh`, updates itself when
the service it is enrolled with says so: a newer signed release offered on
an automatic schedule, or someone pressing *Update now*. It downloads the
tarball from that service only, checks its signature against the release key
built into it, checks that the new agent runs, and then replaces the two
binaries, keeping the old ones as `hopsense-agent.previous` and
`hopsense-panel.previous`. Then it restarts its own user service.
`hopsense-agent updates off` turns this off on this computer; the service is
told, and the owner's *Update now* then says so. `hopsense-agent update`
asks the running agent to do it now and waits to say how it went, for a
computer reached from a terminal. A build from source never installs
anything by itself.
