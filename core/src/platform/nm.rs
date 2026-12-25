//! NetworkManager asked over the system bus: whether it calls a link
//! metered, and the access points it has seen (2026-12-15).
//!
//! Each was an `nmcli` a minute, 32 ms of processor time for a few bytes,
//! most of it the dynamic linker and libnm reading every object there is.
//! The kernel's own scan list cannot answer the second: it forgets an
//! access point about 30 s after a scan, and NetworkManager's does not.
//!
//! Nothing here starts NetworkManager or asks it to scan.

use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::sync::{Mutex, MutexGuard};
use std::task::Poll;
use std::time::Duration;

use zbus::proxy::MethodFlags;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue};
use zbus::{Connection, Proxy, connection};

const NAME: &str = "org.freedesktop.NetworkManager";
const PATH: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// What one question may take, connecting, every call it needs and a second
/// try included. zbus has a timeout of its own, and it does not cover a call
/// made with flags.
const LIMIT: Duration = Duration::from_secs(2);
/// A list longer than this is not a list of access points.
const ACCESS_POINTS_MAX: usize = 512;

/// One access point as NetworkManager lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessPoint {
    pub freq_mhz: u32,
    /// 0–100, NetworkManager's own figure.
    pub strength: u32,
    pub bssid: String,
}

/// The system bus, its connection kept: it costs nothing while nobody asks,
/// and opening one is most of a question.
struct Bus {
    /// Another bus than the system's, in a test.
    address: Option<String>,
    kept: Mutex<Option<Connection>>,
}

static SYSTEM: Bus = Bus {
    address: None,
    kept: Mutex::new(None),
};

/// `f`, or `None` when it has not finished within `limit`.
async fn within<T>(limit: Duration, f: impl Future<Output = T>) -> Option<T> {
    let mut f = pin!(f);
    let mut limit = pin!(async_io::Timer::after(limit));
    std::future::poll_fn(|cx| match f.as_mut().poll(cx) {
        Poll::Ready(v) => Poll::Ready(Some(v)),
        Poll::Pending => limit.as_mut().poll(cx).map(|_| None),
    })
    .await
}

impl Bus {
    fn kept(&self) -> MutexGuard<'_, Option<Connection>> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn open(&self) -> zbus::Result<Connection> {
        let builder = match &self.address {
            Some(a) => connection::Builder::address(a.as_str())?,
            None => connection::Builder::system()?,
        };
        let conn = builder.build().await?;
        *self.kept() = Some(conn.clone());
        Ok(conn)
    }

    /// Ask over the kept connection. An error the bus or NetworkManager
    /// answered with is an answer (no such device, no NetworkManager); any
    /// other, or no answer in time, drops the connection. One that had been
    /// kept may have died while nobody asked, so the question is put once
    /// more over a new one.
    fn ask<T>(&self, f: impl AsyncFn(&Connection) -> zbus::Result<Option<T>>) -> Option<T> {
        let answered = |r: &zbus::Result<_>| matches!(r, Ok(_) | Err(zbus::Error::MethodError(..)));
        let got = async_io::block_on(within(LIMIT, async {
            let kept = self.kept().clone();
            if let Some(conn) = kept {
                let r = f(&conn).await;
                if answered(&r) {
                    return r;
                }
                *self.kept() = None;
            }
            f(&self.open().await?).await
        }));
        match got {
            Some(r) => {
                if !answered(&r) {
                    *self.kept() = None;
                }
                r.map_err(|e| log::debug!("networkmanager: {e}"))
                    .ok()
                    .flatten()
            }
            None => {
                log::debug!("networkmanager: no answer in {LIMIT:?}");
                *self.kept() = None;
                None
            }
        }
    }
}

async fn call<B, R>(
    conn: &Connection,
    path: &str,
    interface: &'static str,
    method: &'static str,
    body: &B,
) -> zbus::Result<R>
where
    B: serde::Serialize + DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    Proxy::new(conn, NAME, path, interface)
        .await?
        .call_with_flags(method, MethodFlags::NoAutoStart.into(), body)
        .await?
        .ok_or(zbus::Error::InvalidReply)
}

async fn device(conn: &Connection, iface: &str) -> zbus::Result<OwnedObjectPath> {
    call(conn, PATH, NAME, "GetDeviceByIpIface", &(iface,)).await
}

async fn property(
    conn: &Connection,
    path: &str,
    interface: &'static str,
    name: &str,
) -> zbus::Result<OwnedValue> {
    call(conn, path, PROPERTIES, "Get", &(interface, name)).await
}

/// Whether `e` says the object asked about is not there, and nothing else:
/// a NetworkManager that stopped answering is a method error too.
fn gone(e: &zbus::Error) -> bool {
    matches!(e, zbus::Error::MethodError(name, ..)
        if name.ends_with(".UnknownMethod") || name.ends_with(".UnknownObject"))
}

/// The device's `Metered` property; `super::metered_from_nm_state` decides
/// what counts. `None` without a NetworkManager that manages it.
pub fn metered(iface: &str) -> Option<u32> {
    SYSTEM.ask(async |conn| {
        let device = device(conn, iface).await?;
        let state = property(conn, &device, DEVICE, "Metered").await?;
        Ok(Some(u32::try_from(state)?))
    })
}

/// The access points NetworkManager lists for the interface, from the scans
/// already made. `None` when there is no list to read, or only part of one:
/// a short count would be a wrong count.
pub fn access_points(iface: &str) -> Option<Vec<AccessPoint>> {
    access_points_on(&SYSTEM, iface)
}

fn access_points_on(bus: &Bus, iface: &str) -> Option<Vec<AccessPoint>> {
    bus.ask(async |conn| {
        let device = device(conn, iface).await?;
        let paths = property(conn, &device, WIRELESS, "AccessPoints").await?;
        let paths = Vec::<OwnedObjectPath>::try_from(paths)?;
        if paths.len() > ACCESS_POINTS_MAX {
            return Ok(None);
        }
        let mut out = Vec::with_capacity(paths.len());
        for path in &paths {
            match call(conn, path, PROPERTIES, "GetAll", &(ACCESS_POINT,)).await {
                Ok(props) => out.extend(access_point(props)),
                // Not heard any more since the list was read.
                Err(e) if gone(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Some(out))
    })
}

fn access_point(mut props: HashMap<String, OwnedValue>) -> Option<AccessPoint> {
    Some(AccessPoint {
        freq_mhz: props.remove("Frequency")?.try_into().ok()?,
        strength: u8::try_from(props.remove("Strength")?).ok()?.into(),
        bssid: props.remove("HwAddress")?.try_into().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn props(of: &[(&str, Value<'_>)]) -> HashMap<String, OwnedValue> {
        of.iter()
            .map(|(k, v)| (k.to_string(), v.try_to_owned().unwrap()))
            .collect()
    }

    #[test]
    fn an_access_point_is_its_three_properties_or_nothing() {
        let whole = [
            ("Frequency", Value::from(5745u32)),
            ("Strength", Value::from(72u8)),
            ("HwAddress", Value::from("02:00:00:00:00:01")),
            ("MaxBitrate", Value::from(540_000u32)),
        ];
        assert_eq!(
            access_point(props(&whole)),
            Some(AccessPoint {
                freq_mhz: 5745,
                strength: 72,
                bssid: "02:00:00:00:00:01".into()
            })
        );
        assert_eq!(access_point(props(&whole[..2])), None);
        // Another type is not the property.
        let mut odd = whole.to_vec();
        odd[1] = ("Strength", Value::from("72"));
        assert_eq!(access_point(props(&odd)), None);
    }

    /// A bus that takes the connection and never says a word, and one that
    /// is not there: no answer, within the limit, and nothing kept.
    #[test]
    fn a_silent_bus_is_given_up_on_in_time() {
        let path = std::env::temp_dir().join(format!("hs-nm-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let at = |p: &std::path::Path| Bus {
            address: Some(format!("unix:path={}", p.display())),
            kept: Mutex::new(None),
        };
        let silent = at(&path);
        let t0 = std::time::Instant::now();
        assert_eq!(silent.ask(async |_| Ok(Some(1))), None);
        let took = t0.elapsed();
        assert!(took >= LIMIT && took < LIMIT * 3, "{took:?}");
        assert!(silent.kept().is_none());
        drop(listener);
        std::fs::remove_file(&path).unwrap();
        let t0 = std::time::Instant::now();
        assert_eq!(at(&path).ask(async |_| Ok(Some(1))), None);
        assert!(t0.elapsed() < LIMIT);
    }

    /// The bug this limit is for: the connection is fine and the answer
    /// never comes.
    #[test]
    fn a_question_nobody_answers_ends() {
        let t0 = std::time::Instant::now();
        let limit = Duration::from_millis(50);
        assert_eq!(
            async_io::block_on(within(limit, std::future::pending::<()>())),
            None
        );
        assert!(t0.elapsed() >= limit && t0.elapsed() < LIMIT);
        assert_eq!(async_io::block_on(within(limit, async { 7 })), Some(7));
    }

    #[test]
    fn only_a_missing_object_is_an_access_point_that_went_away() {
        let error = |name: &str| {
            let name = ["org", "freedesktop", "DBus", "Error", name].join(".");
            let call = zbus::Message::method_call("/a", "Get").unwrap();
            let call = call.build(&()).unwrap();
            let reply = zbus::Message::error(&call.header(), name).unwrap();
            zbus::Error::from(reply.build(&"why").unwrap())
        };
        assert!(gone(&error("UnknownMethod")) && gone(&error("UnknownObject")));
        for not in ["NoReply", "ServiceUnknown", "AccessDenied"] {
            assert!(!gone(&error(not)), "{not}");
        }
        assert!(!gone(&zbus::Error::InvalidReply));
    }

    /// A NetworkManager at the other end of a socket pair that lists
    /// `count` access points. Asked about one, it answers, or with the error
    /// `why` names for it. The bus can be reached no other way, so whether
    /// its connection was kept shows.
    fn listing(count: usize, why: fn(usize) -> Option<&'static str>) -> Bus {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (ready, is_ready) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let nm = zbus::blocking::connection::Builder::unix_stream(theirs)
                .server(zbus::Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .unwrap();
            let questions = zbus::blocking::MessageIterator::from(&nm);
            ready.send(()).unwrap();
            let object = |path: String| OwnedObjectPath::try_from(path).unwrap();
            for question in questions.flatten() {
                let head = question.header();
                match head.member().unwrap().as_str() {
                    "GetDeviceByIpIface" => nm.reply(&head, &object("/device".into())),
                    "Get" => {
                        let list: Vec<_> = (0..count).map(|i| object(format!("/ap/{i}"))).collect();
                        nm.reply(&head, &Value::from(list))
                    }
                    "GetAll" => {
                        let path = head.path().unwrap().as_str();
                        let i = path.rsplit('/').next().unwrap().parse().unwrap();
                        match why(i) {
                            Some(error) => {
                                let error = ["org", "freedesktop", "DBus", "Error", error];
                                nm.reply_error(&head, error.join("."), &"why")
                            }
                            None => nm.reply(
                                &head,
                                &HashMap::from([
                                    ("Frequency", Value::from(2412 + i as u32)),
                                    ("Strength", Value::from(50u8)),
                                    ("HwAddress", Value::from("02:00:00:00:00:01")),
                                ]),
                            ),
                        }
                    }
                    other => panic!("{other} was asked"),
                }
                .unwrap();
            }
        });
        let builder = connection::Builder::unix_stream(ours).p2p();
        let conn = async_io::block_on(builder.build()).unwrap();
        is_ready.recv().unwrap();
        Bus {
            address: Some("unix:path=/nonexistent/bus".into()),
            kept: Mutex::new(Some(conn)),
        }
    }

    /// Scanning goes on while the list is read: the one that went away is
    /// left out and the others stand.
    #[test]
    fn an_access_point_that_went_away_is_left_out_of_the_list() {
        let bus = listing(3, |i| (i == 1).then_some("UnknownMethod"));
        let heard = access_points_on(&bus, "wlan0").unwrap();
        let on: Vec<u32> = heard.iter().map(|a| a.freq_mhz).collect();
        assert_eq!(on, [2412, 2414]);
        assert!(bus.kept().is_some());
    }

    #[test]
    fn any_other_error_is_no_list_never_a_shorter_one() {
        let bus = listing(3, |i| (i == 1).then_some("NoReply"));
        assert_eq!(access_points_on(&bus, "wlan0"), None);
        let bus = listing(3, |i| (i == 2).then_some("AccessDenied"));
        assert_eq!(access_points_on(&bus, "wlan0"), None);
    }

    /// A list past the cap is refused, and refusing it is not a fault of
    /// the connection.
    #[test]
    fn a_list_too_long_is_no_list_and_the_connection_stays() {
        let whole = listing(ACCESS_POINTS_MAX, |_| None);
        let heard = access_points_on(&whole, "wlan0");
        assert_eq!(heard.map(|l| l.len()), Some(ACCESS_POINTS_MAX));
        let bus = listing(ACCESS_POINTS_MAX + 1, |_| None);
        assert_eq!(access_points_on(&bus, "wlan0"), None);
        assert!(bus.kept().is_some());
    }

    /// Both readers on this machine, side by side (`cargo test -p
    /// hopsense-core --features networkmanager -- --ignored nm::tests::
    /// --nocapture`): the same answers as `nmcli` gives.
    #[test]
    #[ignore]
    fn the_bus_says_what_nmcli_says() {
        let iface = std::env::var("WIFI").unwrap_or_else(|_| "wlo1".into());
        let nmcli = |args: &[&str]| {
            let out = std::process::Command::new("nmcli").args(args).output();
            String::from_utf8(out.unwrap().stdout).unwrap()
        };
        let words = nmcli(&["-t", "-f", "GENERAL.METERED", "dev", "show", &iface]);
        let state = metered(&iface);
        println!("metered: {state:?}, nmcli {}", words.trim());
        assert_eq!(
            state.and_then(crate::platform::metered_from_nm_state),
            crate::platform::metered_from_nm(&words)
        );
        // One moment's list each; a scan between them is the machine's.
        let aps = access_points(&iface).unwrap();
        let list = nmcli(&[
            "-t",
            "-f",
            "FREQ,SIGNAL,BSSID",
            "dev",
            "wifi",
            "list",
            "ifname",
            &iface,
            "--rescan",
            "no",
        ]);
        let mut freqs: Vec<u32> = aps.iter().map(|a| a.freq_mhz).collect();
        freqs.sort_unstable();
        freqs.dedup();
        println!("{} access points on {freqs:?} MHz", aps.len());
        assert_eq!(aps.len(), list.lines().count());
        for f in freqs {
            let bus = crate::wifi::neighbours(
                aps.iter()
                    .map(|a| (a.freq_mhz, a.strength, a.bssid.as_str())),
                None,
                f,
            );
            assert_eq!(
                bus,
                crate::wifi::parse_nmcli_neighbours(&list, None, f),
                "{f}"
            );
        }
        assert_eq!(metered("no-such-link"), None);
        assert_eq!(access_points("lo"), None);
    }
}
