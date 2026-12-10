//! DSDIFF (`.dff`) v1.5 container header: chunk walk over `FRM8` / `FVER` / `PROP` / `DSD `
//! (`Design.md §5.2`).
//!
//! DSDIFF layout (all integers big-endian, every chunk `ckID[4] + ckDataSize u64 + data`, plus one
//! pad byte after odd-sized data that `ckDataSize` does not count):
//! - `FRM8` form chunk with form type `DSD `, holding the local chunks below.
//! - `FVER` format version (`0x01050000` for v1.5).
//! - `PROP` property chunk with property type `SND `, holding `FS  ` (sample rate), `CHNL`
//!   (channel count and IDs), `CMPR` (compression type), `ABSS` (absolute start time) and
//!   `LSCO` (loudspeaker configuration).
//! - `DSD ` sound data: one byte per channel per frame, interleaved in `CHNL` order, MSB-first
//!   (oldest sample in bit 7). A `DST ` chunk in its place holds DST-compressed audio.
//! - `ID3 ` (not part of v1.5, written by common tools): an ID3v2 tag, inside `FRM8` or appended
//!   after it.
//!
//! The chunk walk derived its chunk list from `dff-meta` 0.2.0 (MIT/Apache-2.0); the code is our own.

use crate::FormatError;
use audigma_dsp::DsdBitRateHz;
use std::fmt;
use std::io::{Read, Seek, SeekFrom};

/// Size of a DSDIFF chunk header (`ckID[4]` + `ckDataSize` u64).
const CHUNK_HEADER_BYTES: u64 = 12;

/// One DSDIFF `CHNL` channel ID (four ASCII bytes, space-padded, e.g. `SLFT`, `LFE `).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DffChannelId(pub [u8; 4]);

impl DffChannelId {
    /// Stereo left.
    pub const SLFT: Self = Self(*b"SLFT");
    /// Stereo right.
    pub const SRGT: Self = Self(*b"SRGT");
    /// Multi-channel left.
    pub const MLFT: Self = Self(*b"MLFT");
    /// Multi-channel right.
    pub const MRGT: Self = Self(*b"MRGT");
    /// Left surround.
    pub const LS: Self = Self(*b"LS  ");
    /// Right surround.
    pub const RS: Self = Self(*b"RS  ");
    /// Center.
    pub const C: Self = Self(*b"C   ");
    /// Low-frequency effects.
    pub const LFE: Self = Self(*b"LFE ");

    /// Returns the raw four ID bytes as stored in the file.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; 4] {
        &self.0
    }
}

impl fmt::Display for DffChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.trim_ascii_end().escape_ascii())
    }
}

impl fmt::Debug for DffChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DffChannelId(\"{}\")", self.0.escape_ascii())
    }
}

/// DSDIFF `ABSS` absolute start time of the first sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DffStartTime {
    pub hours: u16,
    pub minutes: u8,
    pub seconds: u8,
    /// Sample offset within the second, at the file's DSD rate.
    pub samples: u32,
}

/// Parsed DSDIFF v1.5 file header (uncompressed DSD only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DffHeader {
    /// `FVER` version, e.g. `0x01050000` for v1.5.
    pub format_version: u32,
    pub bit_rate: DsdBitRateHz,
    /// Channel IDs in `CHNL` order, which is also the interleave order of the sound data.
    pub channel_ids: Vec<DffChannelId>,
    /// `LSCO` loudspeaker configuration (`0` stereo, `3` 5-channel, `4` 5.1, `65535` undefined).
    pub loudspeaker_config: Option<u16>,
    pub start_time: Option<DffStartTime>,
    /// Byte offset of the first sound data byte (`DSD ` chunk data).
    pub data_offset: u64,
    /// `DSD ` chunk data size in bytes (all channels).
    pub data_bytes: u64,
    /// Byte offset of the `ID3 ` chunk data, if the file has one.
    pub metadata_offset: Option<u64>,
}

impl DffHeader {
    /// Returns the channel count (`CHNL` `numChannels`, at least 1).
    #[inline]
    pub fn channels(&self) -> usize {
        self.channel_ids.len()
    }

    /// Returns the number of whole frames (one byte per channel) in the sound data.
    ///
    /// A trailing partial frame, which a well-formed file never has, is not counted.
    #[inline]
    pub fn frames(&self) -> u64 {
        self.data_bytes / self.channels() as u64
    }

    /// Returns the number of 1-bit DSD samples per channel (`frames × 8`).
    #[inline]
    pub fn sample_count_per_channel(&self) -> u64 {
        self.frames() * 8
    }

    /// Parses the DSDIFF chunk structure of a stream that starts at byte 0.
    ///
    /// Leaves the stream position unspecified. Every chunk size is checked against its container
    /// (and the stream length) before anything is read from it, so the only allocation is the
    /// `CHNL` ID list, bounded by its `u16` count.
    pub fn parse<R: Read + Seek>(reader: &mut R) -> Result<Self, FormatError> {
        let file_len = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;

        let form = ChunkHeader::read(reader, 0, file_len)?;
        if &form.id != b"FRM8" {
            return Err(FormatError::InvalidDffHeader("missing 'FRM8' magic"));
        }
        if form.size < 4 || &read_array::<4>(reader)? != b"DSD " {
            return Err(FormatError::InvalidDffHeader(
                "FRM8 form type is not 'DSD '",
            ));
        }
        let form_end = form.end();

        let mut format_version = None;
        let mut prop = None;
        let mut sound = None;
        let mut metadata_offset = None;

        let mut pos = form.data_start + 4;
        while form_end - pos >= CHUNK_HEADER_BYTES {
            let ck = ChunkHeader::read(reader, pos, form_end)?;
            match &ck.id {
                b"FVER" => {
                    ck.require_size(4, "FVER chunk shorter than 4 bytes")?;
                    format_version = Some(read_u32(reader)?);
                }
                b"PROP" => prop = Some(Prop::parse(reader, &ck)?),
                b"DSD " => sound = Some(ck),
                b"DST " => return Err(FormatError::DffDstCompressed),
                b"ID3 " => metadata_offset = Some(ck.data_start),
                _ => {}
            }
            pos = ck.next(form_end);
        }

        // Some taggers append the `ID3 ` chunk after `FRM8` instead of inside it. The tag is
        // optional, so a malformed chunk out there ends the search instead of failing the file.
        let mut pos = form.next(file_len);
        while metadata_offset.is_none() && file_len - pos >= CHUNK_HEADER_BYTES {
            let Ok(ck) = ChunkHeader::read(reader, pos, file_len) else {
                break;
            };
            if &ck.id == b"ID3 " {
                metadata_offset = Some(ck.data_start);
            }
            pos = ck.next(file_len);
        }

        let format_version =
            format_version.ok_or(FormatError::InvalidDffHeader("missing 'FVER' chunk"))?;
        if format_version >> 24 != 1 {
            return Err(FormatError::InvalidDffHeader(
                "unsupported DSDIFF major version",
            ));
        }
        let prop = prop.ok_or(FormatError::InvalidDffHeader("missing 'PROP' chunk"))?;
        let sound = sound.ok_or(FormatError::InvalidDffHeader("missing 'DSD ' chunk"))?;

        Ok(Self {
            format_version,
            bit_rate: prop.bit_rate,
            channel_ids: prop.channel_ids,
            loudspeaker_config: prop.loudspeaker_config,
            start_time: prop.start_time,
            data_offset: sound.data_start,
            data_bytes: sound.size,
            metadata_offset,
        })
    }
}

/// Contents of the `PROP` (`SND `) chunk.
struct Prop {
    bit_rate: DsdBitRateHz,
    channel_ids: Vec<DffChannelId>,
    loudspeaker_config: Option<u16>,
    start_time: Option<DffStartTime>,
}

impl Prop {
    /// Parses the `PROP` chunk `ck`; the stream is positioned at its data.
    fn parse<R: Read + Seek>(reader: &mut R, ck: &ChunkHeader) -> Result<Self, FormatError> {
        if ck.size < 4 || &read_array::<4>(reader)? != b"SND " {
            return Err(FormatError::InvalidDffHeader(
                "PROP property type is not 'SND '",
            ));
        }
        let prop_end = ck.end();

        let mut bit_rate = None;
        let mut channel_ids = None;
        let mut loudspeaker_config = None;
        let mut start_time = None;

        let mut pos = ck.data_start + 4;
        while prop_end - pos >= CHUNK_HEADER_BYTES {
            let sub = ChunkHeader::read(reader, pos, prop_end)?;
            match &sub.id {
                b"FS  " => {
                    sub.require_size(4, "FS chunk shorter than 4 bytes")?;
                    bit_rate = Some(DsdBitRateHz::new(read_u32(reader)?).ok_or(
                        FormatError::InvalidDffHeader("invalid DSD sampling frequency"),
                    )?);
                }
                b"CHNL" => {
                    sub.require_size(2, "CHNL chunk shorter than 2 bytes")?;
                    let count = u16::from_be_bytes(read_array(reader)?);
                    if count == 0 {
                        return Err(FormatError::InvalidDffHeader("CHNL has zero channels"));
                    }
                    sub.require_size(
                        2 + 4 * u64::from(count),
                        "CHNL chunk shorter than its channel IDs",
                    )?;
                    let mut ids = Vec::with_capacity(usize::from(count));
                    for _ in 0..count {
                        ids.push(DffChannelId(read_array(reader)?));
                    }
                    channel_ids = Some(ids);
                }
                b"CMPR" => {
                    sub.require_size(4, "CMPR chunk shorter than 4 bytes")?;
                    match &read_array::<4>(reader)? {
                        b"DSD " => {}
                        b"DST " => return Err(FormatError::DffDstCompressed),
                        _ => {
                            return Err(FormatError::InvalidDffHeader(
                                "unsupported CMPR compression type",
                            ));
                        }
                    }
                }
                b"ABSS" => {
                    sub.require_size(8, "ABSS chunk shorter than 8 bytes")?;
                    let b = read_array::<8>(reader)?;
                    start_time = Some(DffStartTime {
                        hours: u16::from_be_bytes([b[0], b[1]]),
                        minutes: b[2],
                        seconds: b[3],
                        samples: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
                    });
                }
                b"LSCO" => {
                    sub.require_size(2, "LSCO chunk shorter than 2 bytes")?;
                    loudspeaker_config = Some(u16::from_be_bytes(read_array(reader)?));
                }
                _ => {}
            }
            pos = sub.next(prop_end);
        }

        Ok(Self {
            bit_rate: bit_rate.ok_or(FormatError::InvalidDffHeader("missing 'FS  ' chunk"))?,
            channel_ids: channel_ids
                .ok_or(FormatError::InvalidDffHeader("missing 'CHNL' chunk"))?,
            loudspeaker_config,
            start_time,
        })
    }
}

/// A chunk header whose data range is known to lie inside its container.
#[derive(Clone, Copy)]
struct ChunkHeader {
    id: [u8; 4],
    /// Offset of the first data byte.
    data_start: u64,
    /// `ckDataSize` (excludes the pad byte).
    size: u64,
}

impl ChunkHeader {
    /// Seeks to `pos` and reads the chunk header there, rejecting data that runs past `container_end`.
    fn read<R: Read + Seek>(
        reader: &mut R,
        pos: u64,
        container_end: u64,
    ) -> Result<Self, FormatError> {
        if container_end.saturating_sub(pos) < CHUNK_HEADER_BYTES {
            return Err(FormatError::InvalidDffHeader("truncated chunk header"));
        }
        reader.seek(SeekFrom::Start(pos))?;
        let id = read_array::<4>(reader)?;
        let size = u64::from_be_bytes(read_array(reader)?);
        let data_start = pos + CHUNK_HEADER_BYTES;
        if size > container_end - data_start {
            return Err(FormatError::InvalidDffHeader(
                "chunk runs past the end of its container",
            ));
        }
        Ok(Self {
            id,
            data_start,
            size,
        })
    }

    /// Offset one past the last data byte (before any pad byte).
    #[inline]
    const fn end(&self) -> u64 {
        self.data_start + self.size
    }

    /// Offset of the next sibling chunk: past the data and its pad byte if the size is odd.
    ///
    /// A pad byte missing at the very end of the container is tolerated.
    #[inline]
    fn next(&self, container_end: u64) -> u64 {
        (self.end() + (self.size & 1)).min(container_end)
    }

    #[inline]
    const fn require_size(&self, min: u64, msg: &'static str) -> Result<(), FormatError> {
        if self.size < min {
            Err(FormatError::InvalidDffHeader(msg))
        } else {
            Ok(())
        }
    }
}

#[inline]
fn read_array<const N: usize>(reader: &mut impl Read) -> Result<[u8; N], FormatError> {
    let mut buf = [0u8; N];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

#[inline]
fn read_u32(reader: &mut impl Read) -> Result<u32, FormatError> {
    Ok(u32::from_be_bytes(read_array(reader)?))
}
