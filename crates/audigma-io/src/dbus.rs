//! D-Bus interfaces for real-time thread scheduling and ALSA device reservation (`docs/backends/ALSA.md §1`, `Design.md §3.4`).
//!
//! Provides:
//! - `rtkit_make_realtime`: RealtimeKit fallback used by `sched::apply`.
//! - `DeviceReservation`: Implements `org.freedesktop.ReserveDevice1` over the session D-Bus to dynamically
//!   request sound servers (WirePlumber / PipeWire) yield the ALSA hardware DAC, and restores ownership
//!   when dropped.

use std::time::Duration;
use thiserror::Error;
use zbus::connection::Builder;
use zbus::connection::Connection;
use zbus::fdo::{self, RequestNameFlags};
use zbus::interface;

/// Errors arising from D-Bus interactions.
#[derive(Debug, Error)]
pub enum DBusError {
    #[error("D-Bus connection error: {0}")]
    Connection(#[from] zbus::Error),

    /// Another application holds the device and did not agree to release it.
    #[error("{device_name} is reserved by another application: {reason}")]
    ReservationRefused { device_name: String, reason: String },

    #[error("RealtimeKit request rejected: {0}")]
    RealtimeKitFailed(String),
}

static SYSTEM_BUS: std::sync::OnceLock<Connection> = std::sync::OnceLock::new();

/// One system-bus connection per process for RealtimeKit requests (not one per call).
/// A concurrent first use may connect twice; the loser's connection is dropped.
async fn shared_system_bus() -> Result<Connection, zbus::Error> {
    if let Some(conn) = SYSTEM_BUS.get() {
        return Ok(conn.clone());
    }
    let conn = Connection::system().await?;
    Ok(SYSTEM_BUS.get_or_init(|| conn).clone())
}

/// Asks RealtimeKit (`org.freedesktop.RealtimeKit1`) to make the calling thread realtime.
///
/// Used by `sched::apply` when direct `sched_setattr` is refused.
pub fn rtkit_make_realtime(priority: u32) -> Result<(), DBusError> {
    #[cfg(target_os = "linux")]
    let thread_id = unsafe { libc::syscall(libc::SYS_gettid) as u64 };
    #[cfg(not(target_os = "linux"))]
    let thread_id = 0u64;

    zbus::block_on(async {
        let conn = shared_system_bus().await?;
        let pid = std::process::id() as u64;

        conn.call_method(
            Some("org.freedesktop.RealtimeKit1"),
            "/org/freedesktop/RealtimeKit1",
            Some("org.freedesktop.RealtimeKit1"),
            "MakeThreadRealtimeWithPID",
            &(pid, thread_id, priority),
        )
        .await
        .map(|_| ())
        .map_err(|e| {
            DBusError::RealtimeKitFailed(format!(
                "Failed to acquire RT priority {priority} for thread {thread_id}: {e}"
            ))
        })
    })
}

/// The protocol's "always wins" priority. audigma never yields the DAC mid-stream, and only an
/// owner of this priority may refuse every release request and disallow replacement of its name;
/// any other has to watch for the loss of the name and give up the device.
const RESERVATION_PRIORITY: i32 = i32::MAX;

/// How long the current owner may take to release the device (as in the reference implementation).
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// D-Bus interface implementation for `org.freedesktop.ReserveDevice1`.
struct ReserveDeviceInterface {
    application_name: String,
}

#[interface(name = "org.freedesktop.ReserveDevice1")]
impl ReserveDeviceInterface {
    /// Priority property of the reservation holder.
    #[zbus(property)]
    fn priority(&self) -> i32 {
        RESERVATION_PRIORITY
    }

    /// Application name property.
    #[zbus(property)]
    fn application_name(&self) -> &str {
        &self.application_name
    }

    /// Application device name property.
    #[zbus(property)]
    fn application_device_name(&self) -> &str {
        &self.application_name
    }

    /// Called by another client requesting us to yield the device: always refused.
    fn request_release(&self, _priority: i32) -> bool {
        false
    }
}

/// Asks the current owner of `name` to release the device. `Err` holds why it did not: the
/// protocol counts a missing method, no reply and a timeout as refusals.
async fn request_release(conn: &Connection, name: &str, path: &str) -> Result<(), String> {
    let reply = conn
        .call_method(
            Some(name),
            path,
            Some("org.freedesktop.ReserveDevice1"),
            "RequestRelease",
            &RESERVATION_PRIORITY,
        )
        .await;
    match reply.and_then(|msg| msg.body().deserialize::<bool>()) {
        Ok(true) => Ok(()),
        Ok(false) => Err("release request denied".to_string()),
        // The owner left between our request for the name and this call.
        Err(zbus::Error::FDO(e))
            if matches!(
                *e,
                fdo::Error::ServiceUnknown(_) | fdo::Error::NameHasNoOwner(_)
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(format!("release request failed: {e}")),
    }
}

/// Manages dynamic ALSA hardware device reservation via `org.freedesktop.ReserveDevice1`.
///
/// When instantiated, acquires `org.freedesktop.ReserveDevice1.Audio<card_index>` on the session bus.
/// WirePlumber monitors this well-known bus name and suspends its ALSA PCM monitor while held.
/// No other application can take the name while it is held.
/// When dropped, the name is automatically released and WirePlumber restores desktop routing.
pub struct DeviceReservation {
    card_index: u32,
    device_name: String,
    well_known_name: String,
    conn: Option<Connection>,
}

impl DeviceReservation {
    /// Attempts to acquire device reservation for an ALSA card (e.g. `card_index = 0` -> `Audio0`).
    ///
    /// A current owner is asked to release the device first, so that it closes the device before
    /// the name changes hands. [`DBusError::ReservationRefused`] means that it keeps the device,
    /// which must then not be opened.
    pub fn acquire(card_index: u32, app_name: &str) -> Result<Self, DBusError> {
        let device_name = format!("Audio{card_index}");
        let well_known_name = format!("org.freedesktop.ReserveDevice1.{device_name}");
        let object_path = format!("/org/freedesktop/ReserveDevice1/{device_name}");

        let iface = ReserveDeviceInterface {
            application_name: app_name.to_string(),
        };
        let refused = |reason: String| DBusError::ReservationRefused {
            device_name: device_name.clone(),
            reason,
        };

        // The interface must keep answering after this returns: zbus's default runtime hands a
        // live connection to a helper thread. Its `tokio` feature would not (it serves only while
        // a thread is inside `block_on`), so no crate in the build may enable it.
        let conn = zbus::block_on(async {
            let conn = Builder::session()
                .method_timeout(RELEASE_TIMEOUT)
                .serve_at(object_path.as_str(), iface)
                .build()
                .await?;
            let name = well_known_name.as_str();
            let flags = RequestNameFlags::DO_NOT_QUEUE;
            match conn.request_name_with_flags(name, flags).await {
                Ok(_) => return Ok(conn),
                Err(zbus::Error::NameTaken) => {}
                Err(e) => return Err(e.into()),
            }

            request_release(&conn, name, &object_path)
                .await
                .map_err(&refused)?;
            // WirePlumber requests the name again as soon as it released it, so replace it.
            let flags = flags | RequestNameFlags::REPLACE_EXISTING;
            match conn.request_name_with_flags(name, flags).await {
                Ok(_) => Ok(conn),
                Err(zbus::Error::NameTaken) => {
                    Err(refused("released, but the name is still taken".to_string()))
                }
                Err(e) => Err(DBusError::from(e)),
            }
        })?;

        Ok(Self {
            card_index,
            device_name,
            well_known_name,
            conn: Some(conn),
        })
    }

    /// Returns the ALSA index of the reserved card.
    #[inline]
    pub fn card_index(&self) -> u32 {
        self.card_index
    }

    /// Returns the reserved device name (e.g. `Audio0`).
    #[inline]
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// Returns the well-known bus name held.
    #[inline]
    pub fn well_known_name(&self) -> &str {
        &self.well_known_name
    }
}

impl Drop for DeviceReservation {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // Releasing the well-known name restores ownership to WirePlumber / sound servers
            let name = self.well_known_name.clone();
            zbus::block_on(async move {
                let _ = conn.release_name(name.as_str()).await;
            });
        }
    }
}
