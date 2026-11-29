//! Output transport framing, carrier emission, and device disconnect translation
//! (`Design.md §4.5`).

use audigma_format::dop::DopPacker;
use audigma_format::dsd_u32::pack_stereo_dsd_u32_be;

use crate::lifecycle::IdleCarrierFormat;
use crate::traits::{AudioOutput, DeviceLost, EngineError};

/// Writes a data buffer to the audio output sink, translating a backend's [`DeviceLost`]
/// marker to `EngineError::DeviceDisconnected`.
#[inline]
pub fn write_output_all(output: &mut dyn AudioOutput, data: &[u8]) -> Result<(), EngineError> {
    output
        .write_all(data)
        .map_err(|e| match DeviceLost::find(&e) {
            Some(lost) => EngineError::DeviceDisconnected(lost.0.clone()),
            None => EngineError::Io(e),
        })
}

/// Packs chronological MSB-first stereo DSD byte slices into the target output transport
/// carrier (`NativeDsd` or `DoP`) and emits them to `output`.
///
/// Returns the number of 1-bit audio frames written.
pub fn pack_and_write_stereo_dsd(
    carrier: IdleCarrierFormat,
    dop_packer: &mut Option<DopPacker>,
    left_dsd: &[u8],
    right_dsd: &[u8],
    transport_staging: &mut [u8],
    output: &mut dyn AudioOutput,
) -> Result<usize, EngineError> {
    let frame_count = left_dsd.len() * 8;
    match carrier {
        IdleCarrierFormat::NativeDsd => {
            let packed_bytes =
                pack_stereo_dsd_u32_be(left_dsd, right_dsd, false, transport_staging)?;
            write_output_all(output, &transport_staging[..packed_bytes])?;
            Ok(frame_count)
        }
        IdleCarrierFormat::DoP(_) => {
            if let Some(packer) = dop_packer {
                let packed_bytes =
                    packer.pack_stereo_frames(left_dsd, right_dsd, transport_staging)?;
                write_output_all(output, &transport_staging[..packed_bytes])?;
                Ok(frame_count)
            } else {
                Ok(0)
            }
        }
        IdleCarrierFormat::Pcm => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, ErrorKind, Write};

    struct FailingSink(fn() -> io::Error);

    impl Write for FailingSink {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err((self.0)())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl AudioOutput for FailingSink {}

    #[test]
    fn device_lost_marker_maps_to_device_disconnected() {
        let mut sink = FailingSink(|| DeviceLost("gone".into()).into_io());
        match write_output_all(&mut sink, &[0; 4]) {
            Err(EngineError::DeviceDisconnected(reason)) => assert_eq!(reason, "gone"),
            other => panic!("expected DeviceDisconnected, got {other:?}"),
        }
    }

    #[test]
    fn unmarked_errors_stay_io() {
        // Neither the error kind nor a raw errno is classified by the engine.
        for make in [
            (|| io::Error::new(ErrorKind::BrokenPipe, "pipe closed")) as fn() -> io::Error,
            || io::Error::from_raw_os_error(19), // ENODEV on Linux
        ] {
            let mut sink = FailingSink(make);
            assert!(matches!(
                write_output_all(&mut sink, &[0; 4]),
                Err(EngineError::Io(_))
            ));
        }
    }
}
