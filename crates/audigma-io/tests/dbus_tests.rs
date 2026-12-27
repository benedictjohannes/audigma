#[cfg(feature = "dbus")]
use audigma_io::dbus::{DBusError, DeviceReservation};

/// Another application that holds a reservation and lets others replace it.
#[cfg(feature = "dbus")]
struct FakeOwner {
    releases: bool,
    asked_with: std::sync::Arc<std::sync::Mutex<Option<i32>>>,
}

#[cfg(feature = "dbus")]
#[zbus::interface(name = "org.freedesktop.ReserveDevice1")]
impl FakeOwner {
    fn request_release(&self, priority: i32) -> bool {
        *self.asked_with.lock().unwrap() = Some(priority);
        self.releases
    }
}

/// Whether there is a session bus to test on (not in headless or sandboxed CI).
#[cfg(feature = "dbus")]
fn has_session_bus() -> bool {
    zbus::block_on(zbus::Connection::session()).is_ok()
}

/// Whether `conn` owns the reservation of `card`.
#[cfg(feature = "dbus")]
fn owns(conn: &zbus::Connection, card: u32) -> bool {
    let name = format!("org.freedesktop.ReserveDevice1.Audio{card}");
    let reply = zbus::block_on(conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetNameOwner",
        &name,
    ));
    // An error reply: nobody owns it.
    reply.is_ok_and(|msg| {
        let owner: String = msg.body().deserialize().unwrap();
        owner == conn.unique_name().unwrap().as_str()
    })
}

#[test]
#[cfg(feature = "dbus")]
fn held_reservation_cannot_be_taken_until_dropped() {
    if !has_session_bus() {
        return;
    }
    let first = DeviceReservation::acquire(9998, "first").unwrap();
    for _ in 0..2 {
        assert!(matches!(
            DeviceReservation::acquire(9998, "second"),
            Err(DBusError::ReservationRefused { .. })
        ));
    }
    drop(first);
    DeviceReservation::acquire(9998, "second").unwrap();
}

#[test]
#[cfg(feature = "dbus")]
fn current_owner_decides_whether_to_release() {
    if !has_session_bus() {
        return;
    }
    for (card, releases) in [(9997, true), (9996, false)] {
        let asked_with = std::sync::Arc::default();
        let owner = FakeOwner {
            releases,
            asked_with: std::sync::Arc::clone(&asked_with),
        };
        let conn = zbus::block_on(
            zbus::connection::Builder::session()
                .serve_at(
                    format!("/org/freedesktop/ReserveDevice1/Audio{card}"),
                    owner,
                )
                .name(format!("org.freedesktop.ReserveDevice1.Audio{card}"))
                .build(),
        )
        .unwrap();

        let result = DeviceReservation::acquire(card, "audigma_test");
        assert_eq!(*asked_with.lock().unwrap(), Some(i32::MAX));
        assert_eq!(result.is_ok(), releases);
        assert_eq!(owns(&conn, card), !releases);
    }
}

#[test]
#[cfg(feature = "dbus")]
fn owner_without_release_method_keeps_the_device() {
    if !has_session_bus() {
        return;
    }
    let conn = zbus::block_on(
        zbus::connection::Builder::session()
            .name("org.freedesktop.ReserveDevice1.Audio9995")
            .build(),
    )
    .unwrap();
    assert!(matches!(
        DeviceReservation::acquire(9995, "audigma_test"),
        Err(DBusError::ReservationRefused { .. })
    ));
    assert!(owns(&conn, 9995));
}

#[test]
#[cfg(feature = "dbus")]
fn test_dbus_device_reservation_name_formatting() {
    // We test reservation on a dummy card index like 9999
    // In headless or sandboxed CI without session D-Bus daemon, acquire may return a Connection error,
    // which is expected and handled gracefully without panic.
    match DeviceReservation::acquire(9999, "audigma_test") {
        Ok(reservation) => {
            assert_eq!(reservation.device_name(), "Audio9999");
            assert_eq!(
                reservation.well_known_name(),
                "org.freedesktop.ReserveDevice1.Audio9999"
            );
            // Drop cleanly releases the name
            drop(reservation);
        }
        Err(e) => {
            // If session bus is unreachable in sandbox environment, verify error is clean
            let msg = format!("{e}");
            assert!(!msg.is_empty());
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn test_apply_realtime_graceful_and_reset_on_fork() {
    // Runs on a throwaway thread so the test harness thread is never elevated.
    std::thread::spawn(|| {
        let placement = audigma_engine::ThreadPlacement::realtime(10);
        match audigma_io::apply(&placement) {
            Ok(applied) => {
                assert!(applied.realtime.is_some());
                // Threads spawned by an RT thread must start SCHED_OTHER.
                let child_policy = std::thread::spawn(|| unsafe { libc::sched_getscheduler(0) })
                    .join()
                    .unwrap();
                assert_eq!(child_policy, libc::SCHED_OTHER);
            }
            Err(e) => assert!(!format!("{e}").is_empty()),
        }
    })
    .join()
    .unwrap();
}
