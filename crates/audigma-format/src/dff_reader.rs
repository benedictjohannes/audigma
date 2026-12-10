//! Streaming DSDIFF (`.dff`) v1.5 file decoder and de-interleaver (`Design.md §5.2`).

use crate::FormatError;
use crate::dff::DffHeader;
use crate::metadata::AudioMetadata;
use std::io::{Read, Seek, SeekFrom};

/// Frames read from the stream per staging pass in [`DffReader::read_dsd_bytes`]; bounds the
/// staging buffer to `channels × 4096` bytes whatever the caller asks for.
const READ_CHUNK_FRAMES: usize = 4096;

/// A streaming reader for uncompressed DSDIFF v1.5 files, the counterpart of
/// [`DsfReader`](crate::DsfReader).
///
/// Walks the chunk structure on open, then de-interleaves the `DSD ` chunk's one-byte-per-channel
/// frames into per-channel MSB-first chronological DSD bytes, the same canonical form
/// `DsfReader` delivers. DST-compressed files are rejected with [`FormatError::DffDstCompressed`].
pub struct DffReader<R> {
    reader: R,
    header: DffHeader,
    frames_read: u64,
    frame_buffer: Vec<u8>,
    metadata: Option<AudioMetadata>,
}

impl<R: Read + Seek> DffReader<R> {
    /// Opens and validates a DSDIFF stream that starts at byte 0, and reads its `ID3 ` tag if any.
    pub fn try_new(mut reader: R) -> Result<Self, FormatError> {
        let header = DffHeader::parse(&mut reader)?;

        // A broken tag never fails the file, as in `DsfReader`.
        let metadata = header.metadata_offset.and_then(|offset| {
            reader.seek(SeekFrom::Start(offset)).ok()?;
            let tag = id3::Tag::read_from2(&mut reader).ok()?;
            Some(AudioMetadata::from_id3_tag(&tag)).filter(|m| !m.is_empty())
        });

        reader.seek(SeekFrom::Start(header.data_offset))?;
        Ok(Self {
            reader,
            header,
            frames_read: 0,
            frame_buffer: Vec::new(),
            metadata,
        })
    }

    /// Returns container audio metadata (ID3v2 tags and pictures) if present.
    #[inline]
    pub fn metadata(&self) -> Option<&AudioMetadata> {
        self.metadata.as_ref()
    }

    /// Returns the parsed DSDIFF header.
    #[inline]
    pub const fn header(&self) -> &DffHeader {
        &self.header
    }

    /// Returns the exact total number of 1-bit DSD samples per channel in this file.
    #[inline]
    pub fn total_samples_per_channel(&self) -> u64 {
        self.header.sample_count_per_channel()
    }

    /// Rewinds the reader to the beginning of the sound data.
    pub fn rewind(&mut self) -> Result<(), FormatError> {
        self.reader.seek(SeekFrom::Start(self.header.data_offset))?;
        self.frames_read = 0;
        Ok(())
    }

    /// Reads up to `channels[0].len()` MSB-first chronological DSD bytes for each channel.
    ///
    /// `channels` must hold one slice per file channel, in `CHNL` order
    /// ([`DffHeader::channel_ids`]); the shortest slice bounds the read.
    /// Returns the number of DSD bytes read per channel (`0` at EOF).
    pub fn read_dsd_bytes(&mut self, channels: &mut [&mut [u8]]) -> Result<usize, FormatError> {
        let ch_count = self.header.channels();
        if channels.len() != ch_count {
            return Err(FormatError::ChannelLengthMismatch {
                left: channels.len(),
                right: ch_count,
            });
        }
        let requested = channels.iter().map(|s| s.len()).min().unwrap_or(0);
        let remaining = self.header.frames() - self.frames_read;
        let target = requested.min(usize::try_from(remaining).unwrap_or(usize::MAX));

        let mut delivered = 0;
        while delivered < target {
            let frames = (target - delivered).min(READ_CHUNK_FRAMES);
            self.frame_buffer.resize(frames * ch_count, 0);
            self.reader.read_exact(&mut self.frame_buffer)?;

            for (f, frame) in self.frame_buffer.chunks_exact(ch_count).enumerate() {
                for (out, &byte) in channels.iter_mut().zip(frame) {
                    out[delivered + f] = byte;
                }
            }

            delivered += frames;
            self.frames_read += frames as u64;
        }

        Ok(delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dff::{DffChannelId, DffStartTime};
    use audigma_dsp::DsdBitRateHz;
    use std::io::Cursor;

    /// Encodes one chunk: header, data, and a pad byte when the data size is odd.
    fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(13 + data.len());
        out.extend_from_slice(id);
        out.extend_from_slice(&(data.len() as u64).to_be_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    fn fver() -> Vec<u8> {
        chunk(b"FVER", &0x0105_0000u32.to_be_bytes())
    }

    fn chnl(ids: &[&[u8; 4]]) -> Vec<u8> {
        let mut data = (ids.len() as u16).to_be_bytes().to_vec();
        for id in ids {
            data.extend_from_slice(*id);
        }
        chunk(b"CHNL", &data)
    }

    fn cmpr(kind: &[u8; 4]) -> Vec<u8> {
        // Compression name as a pstring: count byte + text, padded to even length.
        chunk(b"CMPR", &[&kind[..], b"\x0enot compressed\0"].concat())
    }

    fn prop(sub_chunks: &[Vec<u8>]) -> Vec<u8> {
        chunk(b"PROP", &[b"SND ".to_vec(), concat(sub_chunks)].concat())
    }

    fn frm8(local_chunks: &[Vec<u8>]) -> Vec<u8> {
        chunk(b"FRM8", &[b"DSD ".to_vec(), concat(local_chunks)].concat())
    }

    /// Interleaves per-channel byte streams one byte per channel per frame.
    fn interleave(channels: &[Vec<u8>]) -> Vec<u8> {
        (0..channels[0].len())
            .flat_map(|f| channels.iter().map(move |c| c[f]))
            .collect()
    }

    fn read_all(reader: &mut DffReader<Cursor<Vec<u8>>>, step: usize) -> Vec<Vec<u8>> {
        let ch = reader.header().channels();
        let mut bufs = vec![vec![0u8; step]; ch];
        let mut out = vec![Vec::new(); ch];
        loop {
            let mut slices: Vec<&mut [u8]> = bufs.iter_mut().map(|b| &mut b[..]).collect();
            let n = reader.read_dsd_bytes(&mut slices).unwrap();
            if n == 0 {
                return out;
            }
            for (o, b) in out.iter_mut().zip(&bufs) {
                o.extend_from_slice(&b[..n]);
            }
        }
    }

    fn open(bytes: Vec<u8>) -> Result<DffReader<Cursor<Vec<u8>>>, FormatError> {
        DffReader::try_new(Cursor::new(bytes))
    }

    #[test]
    fn six_channel_file_deinterleaves_in_chnl_order() {
        // 5000 frames spans more than one staging pass; an unknown chunk sits before the audio.
        let ids = [b"MLFT", b"MRGT", b"C   ", b"LFE ", b"LS  ", b"RS  "];
        let channels: Vec<Vec<u8>> = (0..6u32)
            .map(|c| (0..5000u32).map(|i| (i * (2 * c + 1) + c) as u8).collect())
            .collect();
        let abss = [0x00, 0x01, 0x02, 0x03, 0x00, 0x00, 0x01, 0x00];
        let file = frm8(&[
            fver(),
            prop(&[
                chunk(b"FS  ", &5_644_800u32.to_be_bytes()),
                chnl(&ids),
                cmpr(b"DSD "),
                chunk(b"ABSS", &abss),
                chunk(b"LSCO", &4u16.to_be_bytes()),
            ]),
            chunk(b"COMT", &[0u8; 10]),
            chunk(b"DSD ", &interleave(&channels)),
        ]);

        let mut reader = open(file).unwrap();
        let header = reader.header();
        assert_eq!(header.bit_rate, DsdBitRateHz::DSD128);
        assert_eq!(
            header.channel_ids,
            [
                DffChannelId::MLFT,
                DffChannelId::MRGT,
                DffChannelId::C,
                DffChannelId::LFE,
                DffChannelId::LS,
                DffChannelId::RS
            ]
        );
        assert_eq!(header.loudspeaker_config, Some(4));
        assert_eq!(
            header.start_time,
            Some(DffStartTime {
                hours: 1,
                minutes: 2,
                seconds: 3,
                samples: 256
            })
        );
        assert_eq!(reader.total_samples_per_channel(), 5000 * 8);
        assert_eq!(read_all(&mut reader, 1777), channels);

        reader.rewind().unwrap();
        assert_eq!(read_all(&mut reader, 5000), channels);
    }

    #[test]
    fn odd_chunk_sizes_are_padded_and_trailing_id3_is_read() {
        // 3 channels × 5 frames = 15-byte sound chunk (odd), followed by an `ID3 ` chunk; an
        // odd-sized unknown chunk precedes `CHNL` inside `PROP`.
        let channels: Vec<Vec<u8>> = vec![
            vec![1, 2, 3, 4, 5],
            vec![0x10, 0x20, 0x30, 0x40, 0x50],
            vec![0xF0, 0xE0, 0xD0, 0xC0, 0xB0],
        ];
        let meta = AudioMetadata {
            title: Some("Odd".into()),
            ..AudioMetadata::default()
        };
        let tag = meta.encode_dsf_id3v2_tag().unwrap();
        let file = frm8(&[
            fver(),
            prop(&[
                chunk(b"FS  ", &2_822_400u32.to_be_bytes()),
                chunk(b"XTRA", &[9, 9, 9]),
                chnl(&[b"SLFT", b"SRGT", b"C   "]),
            ]),
            chunk(b"DSD ", &interleave(&channels)),
            chunk(b"ID3 ", &tag),
        ]);

        let mut reader = open(file).unwrap();
        assert_eq!(reader.header().channels(), 3);
        assert_eq!(reader.metadata().unwrap().title.as_deref(), Some("Odd"));
        assert_eq!(read_all(&mut reader, 2), channels);
    }

    #[test]
    fn id3_appended_after_frm8_is_read() {
        let meta = AudioMetadata {
            title: Some("Outside".into()),
            ..AudioMetadata::default()
        };
        let mut file = frm8(&[
            fver(),
            prop(&[
                chunk(b"FS  ", &2_822_400u32.to_be_bytes()),
                chnl(&[b"SLFT", b"SRGT"]),
            ]),
            chunk(b"DSD ", &[0x69; 8]),
        ]);
        file.extend_from_slice(&chunk(b"ID3 ", &meta.encode_dsf_id3v2_tag().unwrap()));

        let reader = open(file).unwrap();
        assert_eq!(reader.metadata().unwrap().title.as_deref(), Some("Outside"));
    }

    #[test]
    fn dst_compression_is_rejected_with_its_own_error() {
        let base_prop = |kind: &[u8; 4]| {
            prop(&[
                chunk(b"FS  ", &2_822_400u32.to_be_bytes()),
                chnl(&[b"SLFT", b"SRGT"]),
                cmpr(kind),
            ])
        };
        let by_cmpr = frm8(&[fver(), base_prop(b"DST "), chunk(b"DST ", &[0; 8])]);
        assert_eq!(open(by_cmpr).err(), Some(FormatError::DffDstCompressed));

        // A `DST ` sound chunk is rejected even when `CMPR` claims plain DSD.
        let by_chunk = frm8(&[fver(), base_prop(b"DSD "), chunk(b"DST ", &[0; 8])]);
        assert_eq!(open(by_chunk).err(), Some(FormatError::DffDstCompressed));
    }

    fn stereo_file(sound: &[u8]) -> Vec<u8> {
        frm8(&[
            fver(),
            prop(&[
                chunk(b"FS  ", &2_822_400u32.to_be_bytes()),
                chnl(&[b"SLFT", b"SRGT"]),
            ]),
            chunk(b"DSD ", sound),
        ])
    }

    fn is_invalid_header(result: Result<DffReader<Cursor<Vec<u8>>>, FormatError>) -> bool {
        matches!(result, Err(FormatError::InvalidDffHeader(_)))
    }

    #[test]
    fn truncated_file_is_rejected() {
        let file = stereo_file(&[0x69; 64]);
        for cut in [4, 11, 20, 40, file.len() - 1] {
            assert!(
                is_invalid_header(open(file[..cut].to_vec())),
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn oversized_chunk_sizes_are_rejected_without_allocating() {
        let file = stereo_file(&[0x69; 64]);
        let size_at = |id: &[u8; 4]| file.windows(4).position(|w| w == id).unwrap() + 4;

        for (id, size) in [
            (b"FRM8", u64::MAX),
            (b"PROP", u64::MAX - 3),
            (b"CHNL", 1 << 40),
            (b"DSD ", u64::MAX),
            (b"DSD ", 65),
        ] {
            let mut bad = file.clone();
            let at = size_at(id);
            bad[at..at + 8].copy_from_slice(&size.to_be_bytes());
            assert!(is_invalid_header(open(bad)), "{id:?} size {size}");
        }

        // A CHNL count larger than the chunk holds.
        let mut bad = file.clone();
        let at = size_at(b"CHNL") + 8;
        bad[at..at + 2].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(is_invalid_header(open(bad)));
    }
}
